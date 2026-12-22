#!/usr/bin/env python3
"""Pack authorized Google Docs JSON and Sheets CSV exports into a private snapshot."""
import argparse
import csv
import datetime as dt
import json
import os
from pathlib import Path
import re
import tempfile

LIMIT = 6 * 1024 * 1024


def require(condition):
    if not condition:
        raise ValueError("Invalid input")


def clean(value, size=512, empty=False):
    require(isinstance(value, str) and (empty or value.strip()))
    require(len(value.encode("utf-8")) <= size)
    require(not any(ord(c) < 32 and c not in "\t\n" or 127 <= ord(c) <= 159 for c in value))
    return value


def local(root, name):
    path = root / name
    require(path.parent == root and not path.is_symlink() and path.is_file())
    require(path.stat().st_size <= LIMIT)
    return path


def paragraph(item):
    return "".join(
        run.get("textRun", {}).get("content", "")
        for run in item.get("elements", [])
    ).strip()


def document(data):
    """Keep headings, paragraphs and rectangular tables in document order."""
    sections = []
    current = {"heading": "摘要", "body": "", "table": []}

    def finish():
        if current["body"] or current["table"]:
            clean(current["body"], 131072, empty=True)
            sections.append(current)

    # Each source is one explicit tab to avoid inadvertently publishing sibling tabs.
    if "tabs" in data:
        require(len(data["tabs"]) == 1 and not data["tabs"][0].get("childTabs"))
        content = data["tabs"][0]["documentTab"]["body"]["content"]
    else:
        content = data["body"]["content"]
    for block in content:
        if "table" in block:
            table = []
            for row in block["table"]["tableRows"]:
                cells = [
                    "\n".join(
                        paragraph(node["paragraph"])
                        for node in cell["content"] if "paragraph" in node
                    ).strip() for cell in row["tableCells"]
                ]
                require(1 <= len(cells) <= 48 and (not table or len(cells) == len(table[0])))
                table.append([clean(c, 16384 if table else 512, empty=bool(table)) for c in cells])
            require(1 <= len(table) <= 20000)
            current["table"] = table
            finish()
            current = {"heading": "读表说明", "body": "", "table": []}
            continue
        if "paragraph" not in block:
            continue
        p = block["paragraph"]
        style = p.get("paragraphStyle", {}).get("namedStyleType", "")
        value = paragraph(p)
        if not value or style == "TITLE":
            continue
        if style.startswith("HEADING_"):
            finish()
            current = {"heading": clean(value), "body": "", "table": []}
        else:
            current["body"] = (current["body"] + "\n" + value).strip()
    finish()
    require(1 <= len(sections) <= 200)
    return sections


def pack(manifest):
    directory = manifest.resolve().parent
    data = json.loads(local(directory, manifest.name).read_text(encoding="utf-8"))
    result = {
        "version": 1, "as_of": dt.date.fromisoformat(data["as_of"]).isoformat(),
        "published_at": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z"),
        "documents": [], "tables": [],
    }
    used = set()
    budget = 240000
    for group in ("documents", "tables"):
        require(isinstance(data[group], list) and len(data[group]) <= 100)
        for entry in data[group]:
            name = entry["id"]
            require(re.fullmatch(r"[A-Za-z0-9][\w.-]{0,95}", name, re.ASCII) and name not in used)
            used.add(name)
            require(entry["kind"] in ("strategy", "kol"))
            original = entry["file_id"]
            require(re.fullmatch(r"[A-Za-z0-9_-]{1,160}", original))
            item = {"title": clean(entry["title"]), "id": name, "kind": entry["kind"]}
            path = local(directory, entry["input"])
            if group == "documents":
                item["source_url"] = f"https://docs.google.com/document/d/{original}/edit"
                item["sections"] = document(json.loads(path.read_text(encoding="utf-8")))
                budget -= sum(len(r) for s in item["sections"] for r in s["table"])
            else:
                tab = str(entry["gid"])
                require(re.fullmatch("[0-9]{1,10}", tab) and int(tab) <= 4294967295)
                item["source_url"] = f"https://docs.google.com/spreadsheets/d/{original}/edit#gid={tab}"
                item["description"] = clean(entry["description"], 2048, empty=True)
                with path.open(encoding="utf-8-sig", newline="") as stream:
                    rows = csv.reader(stream, strict=True)
                    columns = [clean(v) for v in next(rows)]
                    require(1 <= len(columns) <= 48 and len(set(columns)) == len(columns))
                    item["columns"] = columns
                    for key in ("category_column", "date_column"):
                        item[key] = entry.get(key)
                        require(item[key] is None or item[key] in columns)
                    item["rows"] = []
                    for row in rows:
                        if not any(row):
                            continue
                        budget -= len(columns)
                        require(len(row) == len(columns) and len(item["rows"]) < 20000 and budget >= 0)
                        item["rows"].append([clean(c, 16384, True) for c in row])
            require(budget >= 0)
            result[group].append(item)
    blob = json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    require(len(blob) <= LIMIT)
    return blob


def publish(manifest, destination):
    """Replace only the designated file in a private directory, after full validation."""
    require(destination.is_absolute() and not destination.is_symlink())
    require(destination.parent.stat().st_mode & 0o077 == 0)
    require(not destination.exists() or destination.is_file())
    require(destination.parent.resolve() != manifest.resolve().parent)
    blob = pack(manifest)
    tmp = tempfile.NamedTemporaryFile(dir=destination.parent, delete=False)
    try:
        with tmp:
            tmp.write(blob)
            tmp.flush()
            os.fsync(tmp.fileno())
        os.replace(tmp.name, destination)
    finally:
        Path(tmp.name).unlink(missing_ok=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    try:
        publish(args.manifest, args.destination)
    except (ValueError, KeyError, StopIteration, AttributeError, OSError, csv.Error, TypeError, IndexError):
        parser.exit(1, "Library export failed. Check the private directory, manifest and exports.\n")
    print("Private library updated.")
