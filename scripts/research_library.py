#!/usr/bin/env python3
"""Check, publish and restore private, authorized document and sheet exports."""
import argparse
from contextlib import contextmanager
import csv
import datetime as dt
from decimal import Decimal
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import struct
import sys
import tempfile
import time
import unicodedata
import zipfile
import zlib
from zoneinfo import ZoneInfo

LIMIT = 6 * 1024 * 1024


def require(condition):
    if not condition:
        raise ValueError("Invalid input")


def unique(pairs):
    result = {}
    for name, value in pairs:
        require(name not in result)
        result[name] = value
    return result


def decode(blob):
    def reject(_value):
        raise ValueError("Invalid number")

    return json.loads(blob.decode("utf-8-sig"), object_pairs_hook=unique, parse_constant=reject)


def canonical(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"),
                      allow_nan=False).encode("utf-8")


def digest(value):
    return hashlib.sha256(canonical(value)).hexdigest()


def clean(value, size=512, empty=False):
    require(isinstance(value, str) and (empty or value.strip()))
    require(len(value.encode("utf-8")) <= size)
    require(not any(ord(c) < 32 and c not in "\t\n" or 127 <= ord(c) <= 159 for c in value))
    return value


def local(root, name):
    require(isinstance(name, str) and Path(name).name == name)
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
    data = decode(local(directory, manifest.name).read_bytes())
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
                item["sections"] = document(decode(path.read_bytes()))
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
    # The legacy command must not replace a managed snapshot or bypass its revocation.
    with exclusive(destination.parent):
        require(not history(destination).exists() and not marker(destination).exists())
        atomic(destination, blob)


# v2 reads only local structured exports. Provider access is deliberately separate.


class Problem(ValueError):
    def __init__(self, reason):
        super().__init__(reason)
        self.reason = reason


class PublicationError(OSError):
    """The selected output could not be committed and verified."""


def check(ok, reason):
    if not ok:
        raise Problem(reason)


def keys(obj, names, optional=()):
    require(isinstance(obj, dict) and set(names) <= obj.keys() <= set(names) | set(optional))


def number(value, low, high):
    require(type(value) is int and low <= value <= high)
    return value


def ns(value):
    require(re.fullmatch(r"[1-9][0-9]{0,18}", value) and int(value) < 2**63)
    return int(value)


def entry_id(value):
    require(re.fullmatch(r"[A-Za-z0-9][\w.-]{0,95}", value, re.ASCII))
    return value


def checked_sha(value):
    require(isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value))
    return value


def private_dir(root):
    info = root.lstat()
    require(root.is_absolute() and root.resolve() == root and stat.S_ISDIR(info.st_mode))
    require(info.st_uid == os.geteuid() and stat.S_IMODE(info.st_mode) == 0o700)


def read(path, limit=LIMIT):
    private_dir(path.parent)
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(fd)
        require(stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid() and info.st_nlink == 1)
        require(stat.S_IMODE(info.st_mode) == 0o600)
        check(info.st_size <= limit, "limit_exceeded")
        data = stream.read(limit + 1)
        require(len(data) == info.st_size)
        return data


def sync_directory(root):
    fd = os.open(root, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


@contextmanager
def exclusive(root):
    private_dir(root)
    fd = os.open(root, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def atomic(path, data):
    private_dir(path.parent)
    require(not path.is_symlink() and (not path.exists() or path.is_file()))
    tmp = tempfile.NamedTemporaryFile(dir=path.parent, delete=False)
    try:
        with tmp:
            tmp.write(data)
            tmp.flush()
            os.fsync(tmp.fileno())
        check(read(Path(tmp.name)) == data, "publication_failed")
        os.replace(tmp.name, path)
        sync_directory(path.parent)
    finally:
        Path(tmp.name).unlink(missing_ok=True)


def identity(record):
    tag = "gid" if "gid" in record else "tab"
    value = record[tag]
    require(("tab" in record) != ("gid" in record))
    if tag == "gid":
        number(value, 0, 4294967295)
    else:
        entry_id(value)
    for name in ("parent_id", "file_id"):
        require(re.fullmatch("[A-Za-z0-9_-]{1,160}", record[name]))
    return {key: record[key] for key in ("parent_id", "file_id", tag)}


def authorize(policy):
    # Check consent before opening any export. No discovery by title or directory scan.
    grant = decode(read(policy))
    keys(grant, ("schema", "valid_until", "sources"))
    require(grant["schema"] == "library-access.v1")
    expiry = grant["valid_until"]
    require(re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", expiry))
    check(dt.datetime.fromisoformat(expiry) > dt.datetime.now(dt.timezone.utc), "access_expired")
    require(isinstance(grant["sources"], list) and len(grant["sources"]) <= 200)
    scopes = {}
    for rule in grant["sources"]:
        who = identity(rule)
        keys(rule, [*who, "display", "derive"])
        scope = digest(who)
        require(scope not in scopes)
        require(type(rule["display"]) is bool and type(rule["derive"]) is bool)
        if rule["display"]:
            scopes[scope] = rule["derive"]
    check(scopes, "access_denied")
    return expiry, scopes


def typed(column, value):
    """Exact, unit-preserving scalar. No formula or expression evaluation."""
    if value in column["missing"]:
        return None
    kind = column["kind"]
    if kind == "date":
        require(dt.date.fromisoformat(value).isoformat() == value)
    elif kind in ("decimal", "percent"):
        if kind == "percent":
            require(value.endswith("%"))
            value = value[:-1]
        require(len(value) <= 128 and re.fullmatch(
            r"[+-]?(?:[0-9]+|[0-9]{1,3}(?:,[0-9]{3})+)(?:\.[0-9]+)?", value
        ))
        return format(Decimal(value.replace(",", "")), "f")
    return value


def checked_column(column, original):
    keys(column, ("name", "label", "kind", "unit", "zone", "missing"))
    check(column["label"] == original, "source_changed")
    clean(column["label"])
    clean(column["name"])
    clean(column["unit"], 64)
    require(column["kind"] in ("text", "identifier", "decimal", "percent", "date"))
    require(isinstance(column["missing"], list) and len(column["missing"]) <= 12)
    for token in column["missing"]:
        clean(token, 64, empty=True)
    require(len(set(column["missing"])) == len(column["missing"]))
    if column["kind"] == "percent":
        require(column["unit"] == "%")
    zone = clean(column["zone"], 64, empty=True)
    if zone:
        ZoneInfo(zone)
    elif column["kind"] == "date":
        raise ValueError("Date requires time zone")
    return column["name"]


def column_name(index):
    name = ""
    while index:
        index, suffix = divmod(index - 1, 26)
        name = chr(65 + suffix) + name
    return name


def region(view, raw, item, fields, export):
    # 1-based inclusive coordinates. Include empty rows so original row numbers remain exact.
    keys(view, ("id", "title", "role", "description", "first_column", "first_row",
                "last_row", "header_row", "columns"), ("date_column", "category_column"))
    require(view["role"] in ("data", "guide", "view"))
    columns = view["columns"]
    require(isinstance(columns, list) and 1 <= len(columns) <= 48)
    first = number(view["first_row"], 1, len(raw))
    last = number(view["last_row"], first, len(raw))
    header = number(view["header_row"], 0, first - 1)
    require(header > 0 or view["role"] == "guide")
    left = number(view["first_column"], 1, 48)
    right = number(left + len(columns) - 1, left, 48)
    check(last - first + 1 <= 20_000 and len(columns) * (last - first + 1) <= 240_000,
          "limit_exceeded")

    def select(row):
        return [clean(c, 16_384, empty=True) if c is not None else ""
                for c in (row[left-1:right] + [None] * len(columns))[:len(columns)]]

    labels = select(raw[header-1]) if header else [column_name(i) for i in range(left, right + 1)]
    names = [checked_column(c, label) for c, label in zip(columns, labels, strict=True)]
    require(len(set(names)) == len(names))
    item.update(description=clean(view["description"], 2048, True), columns=names, rows=[])
    for key in ("date_column", "category_column"):
        item[key] = view.get(key)
        require(item[key] is None or item[key] in names)
    for row in raw[first-1:last]:
        values = select(row)
        item["rows"].append(values)
        result = [typed(c, v) for c, v in zip(columns, values, strict=True)]
        if export is not None:
            export.append(result)
    fields["columns"] = columns
    fields["locator"] = (f"{column_name(left)}{first}:{column_name(right)}{last}"
                         f"@{header}")
    return (first, last, left, right)


def validate_grid(raw):
    require(isinstance(raw, list) and 0 < len(raw) <= 50_000)
    for row in raw:
        require(isinstance(row, list) and len(row) <= 48)
        for value in row:
            if value is not None:
                clean(value, 16_384, True)


def overlap(a, b):
    return a[0] <= b[1] and b[0] <= a[1] and a[2] <= b[3] and b[2] <= a[3]


def source_items(spec, data, derived):
    who = identity(spec)
    is_sheet = "gid" in who
    keys(data, [*who, "title", "observed_revision", "values" if is_sheet else "body"])
    check(who == identity(data) and data["observed_revision"] == spec["revision"], "source_changed")
    clean(data["title"])
    clean(spec["revision"], 160)
    ns(spec["cutoff_ns"])
    require(spec["kind"] in ("kol", "strategy"))
    require(isinstance(spec["views"], list) and 1 <= len(spec["views"]) <= (100 if is_sheet else 1))
    seen = []
    if is_sheet:
        validate_grid(data["values"])
    for view in spec["views"]:
        name = entry_id(view["id"])
        item = {"id": name, "kind": spec["kind"], "title": clean(view["title"])}
        fields = {
            "entry_id": name, "scope": digest(who), "role": view["role"],
            "revision": spec["revision"], "cutoff_ns": spec["cutoff_ns"],
            "export_sha256": spec["sha256"], "columns": [],
        }
        original = spec["file_id"]
        if is_sheet:
            item["source_url"] = f"https://docs.google.com/spreadsheets/d/{original}/edit#gid={spec['gid']}"
            rows = [] if derived is not None and view["role"] == "data" else None
            box = region(view, data["values"], item, fields, rows)
            check(not any(overlap(box, old) for old in seen), "overlapping_ranges")
            seen.append(box)
            cells = len(item["columns"]) * len(item["rows"])
            group = "tables"
        else:
            keys(view, ("id", "title", "role"))
            require(view["role"] == "body")
            item["source_url"] = f"https://docs.google.com/document/d/{original}/edit?tab={spec['tab']}"
            item["sections"] = document(data)
            fields["locator"] = f"sections:1-{len(item['sections'])}"
            cells = sum(len(r) for section in item["sections"] for r in section["table"])
            group, rows = "documents", None
        fields["digest"] = digest([fields, item])
        if rows is not None:
            derived.append({"source": fields, "rows": rows})
        yield group, item, fields, cells


TEMPLATES = {"prediction-audit-v1", "drawdown-audit-v1", "expiry-pricing-v1",
             "intraday-direction-v1", "event-surprise-v1"}
CARD_TEXT = ("hypothesis", "formula", "baseline", "calendar", "cutoffs", "freeze_rule")


def card_record(card, entries):
    keys(card, (*CARD_TEXT, "research_id", "version", "template", "as_of_ns", "status",
                "counterexamples", "data_gaps", "documents", "tables", "cost_bps"))
    require(re.fullmatch(r"[a-z][a-z0-9-]{0,47}", card["research_id"]))
    number(card["version"], 1, 1_000_000)
    require(card["template"] in TEMPLATES)
    require(card["status"] in ("historical", "awaiting_data", "refuted"))
    require(re.fullmatch(r"(?:0|[1-9][0-9]{0,3})(?:\.[0-9]{1,16})?", card["cost_bps"]))
    require(Decimal(card["cost_bps"]) <= 1000)
    for name in CARD_TEXT:
        clean(card[name], 2048)
    for name in ("counterexamples", "data_gaps"):
        values = card[name]
        require(isinstance(values, list) and len(values) <= 48)
        for value in values:
            clean(value, 1024)
    require(card["counterexamples"] and (card["status"] != "awaiting_data" or card["data_gaps"]))
    cutoff = ns(card["as_of_ns"])
    fingerprints = []
    for group in ("documents", "tables"):
        names = card[group]
        require(isinstance(names, list) and 1 <= len(names) <= 100 and len(names) == len(set(names)))
        for name in names:
            category, source = entries[name]
            require(category == group and ns(source["cutoff_ns"]) <= cutoff)
            fingerprints.append(source["digest"])
    return {**card, "card_digest": digest([card, fingerprints])}


def selection(spec):
    # Paths and declaration order are staging details. The byte digest, pinned
    # identity, revision, labels, range and type rules are part of the selection.
    fields = {k: v for k, v in spec.items() if k not in ("input", "views")}
    fields["views"] = sorted(spec["views"], key=lambda view: view["id"])
    return digest(fields)


def cached_items(spec, previous):
    by_id = {s["entry_id"]: s for s in previous["sources"]}
    group = "documents" if "tab" in spec else "tables"
    for view in spec["views"]:
        name = view["id"]
        source = by_id[name]
        item = next(x for x in previous[group] if x["id"] == name)
        require(source["scope"] == digest(identity(spec)) and source["export_sha256"] == spec["sha256"])
        if group == "tables":
            cells = len(item["columns"]) * len(item["rows"])
        else:
            cells = sum(len(r) for section in item["sections"] for r in section["table"])
        yield group, item, source, cells


def compile_sources(path, policy, *, typed_output=False, cache=None):
    expiry, scopes = policy
    data = decode(read(path))
    keys(data, ("schema", "as_of", "target_version", "sources", "cards"))
    require(data["schema"] == "library-sources.v2")
    number(data["target_version"], 2, 2)
    day = dt.date.fromisoformat(data["as_of"])
    require(isinstance(data["sources"], list) and 1 <= len(data["sources"]) <= 200)
    require(isinstance(data["cards"], list) and 1 <= len(data["cards"]) <= 100)
    seen = set()
    now = time.time_ns()

    def checked_cutoff(value):
        cutoff = ns(value)
        require(cutoff <= now)
        require(dt.datetime.fromtimestamp(cutoff // 10**9, dt.timezone.utc).date() <= day)

    for spec in data["sources"]:
        who = identity(spec)
        keys(spec, [*who, "input", "sha256", "revision", "cutoff_ns", "kind", "views"])
        # One explicit selection per real tab. A duplicate under another parent is ambiguous.
        tab = (who["file_id"], who.get("gid"), who.get("tab"))
        check(tab not in seen, "duplicate_source")
        seen.add(tab)
        scope = digest(who)
        # Current and archived scopes have already been checked. A newly proposed,
        # unauthorized identity must not erase the still-authorized reading copy.
        check(scope in scopes, "source_changed")
        checked_cutoff(spec["cutoff_ns"])
        if typed_output and any(v["role"] == "data" for v in spec["views"]):
            check(scopes[scope], "derivation_denied")

    result = {"version": 2, "as_of": day.isoformat(), "valid_until": expiry, "documents": [],
              "tables": [], "cards": [], "sources": []}
    entries = {}
    selected = {}
    derived = [] if typed_output else None
    cells, remaining, size = 240_000, 4 * LIMIT, LIMIT
    for spec in data["sources"]:
        name = spec["input"]
        require(isinstance(name, str) and name and Path(name).name == name)
        raw = read(path.parent / name, min(LIMIT, remaining))
        remaining -= len(raw)
        check(hashlib.sha256(raw).hexdigest() == checked_sha(spec["sha256"]), "source_changed")
        scope = digest(identity(spec))
        selected[scope] = selection(spec)
        if cache and not typed_output and cache[0].get(scope) == selected[scope]:
            items = cached_items(spec, cache[1])
        else:
            items = source_items(spec, decode(raw), derived)
        for group, item, source, used in items:
            check(item["id"] not in entries, "duplicate_source")
            entries[item["id"]] = (group, source)
            cells -= used
            size -= len(canonical([item, source]))
            check(cells >= 0 and size >= 0 and len(result[group]) < 100, "limit_exceeded")
            result[group].append(item)
            result["sources"].append(source)
    for group in ("documents", "tables"):
        result[group].sort(key=lambda x: x["id"])
    result["sources"].sort(key=lambda x: x["entry_id"])
    ids = set()
    for card in data["cards"]:
        record = card_record(card, entries)
        checked_cutoff(record["as_of_ns"])
        require(record["research_id"] not in ids)
        ids.add(record["research_id"])
        result["cards"].append(record)
    result["cards"].sort(key=lambda x: x["research_id"])
    check(len(canonical(result)) + 64 <= LIMIT, "limit_exceeded")
    return result, derived, selected


def verify_archive(path, sha256):
    """Validate an authorized v1 reading package. Never extract paths or run embedded code."""
    raw = read(path, 2 * LIMIT)
    check(hashlib.sha256(raw).hexdigest() == checked_sha(sha256), "archive_changed")
    with zipfile.ZipFile(io.BytesIO(raw)) as archive, tempfile.TemporaryDirectory() as tmp:
        items = archive.infolist()
        require(1 <= len(items) <= 256 and sum(x.file_size for x in items) <= 4 * LIMIT)
        by_name, spellings = {}, set()
        for item in items:
            name = PurePosixPath(item.filename)
            require(item.orig_filename == item.filename == str(name))
            require(not name.is_absolute() and ".." not in name.parts and "\\" not in item.filename)
            require(":" not in item.filename and all(c.isprintable() for c in item.filename))
            spelling = unicodedata.normalize("NFC", item.filename).casefold()
            require(spelling not in spellings)
            spellings.add(spelling)
            require(len(name.parts) in (2, 3) and not item.is_dir() and not item.flag_bits & 1)
            require(item.compress_type in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED))
            require(stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG))
            require(name not in by_name and len(item.filename.encode()) <= 512)
            require(item.file_size <= LIMIT and item.file_size <= 200 * max(1, item.compress_size))
            by_name[name] = item
        receipt, = [n for n in by_name if n.suffix == ".sha256" and len(n.parts) == 2]
        root = receipt.parent
        checks = {}
        for line in archive.read(by_name[receipt]).decode("utf-8").splitlines():
            require(re.fullmatch(r"[0-9a-f]{64}  .+", line))
            name = root / line[66:]
            require(str(name.relative_to(root)) == line[66:] and name not in checks)
            checks[name] = line[:64]
        require(set(checks) == set(by_name) - {receipt})
        for name, expected in checks.items():
            payload = archive.read(by_name[name])
            check(hashlib.sha256(payload).hexdigest() == expected, "archive_changed")
            if name.parent == root / "source":
                require(name.suffix in (".csv", ".json"))
                with (Path(tmp) / name.name).open("xb") as output:
                    output.write(payload)
        saved = decode(archive.read(by_name[root / "library.json"]))
        rebuilt = decode(pack(Path(tmp) / "manifest.json"))
        saved.pop("published_at")
        rebuilt.pop("published_at")
        check(saved == rebuilt, "archive_mismatch")
        return summary("archive_verified", rebuilt)


def summary(state, library):
    return {"state": state, "documents": len(library["documents"]), "tables": len(library["tables"]),
            "rows": sum(len(item["rows"]) for item in library["tables"]),
            "cards": len(library.get("cards", []))}


def history(destination):
    return destination.with_name(destination.name + ".versions")


def marker(destination):
    return destination.with_name(destination.name + ".status")


def mark(destination, reason):
    atomic(marker(destination), canonical({"reason": reason}))


def key_for(library):
    return digest({k: v for k, v in library.items() if k not in ("published_at", "valid_until")})


def read_catalog(path):
    data = decode(read(path))
    keys(data, ("current", "versions", "cards", "scopes"), ("selected",))
    checked_sha(data["current"])
    require(data["current"] in data["versions"])
    for revision in data["versions"]:
        checked_sha(revision)
    return data


def catalog(destination):
    root = history(destination)
    staged, committed = root / "next.json", root / "index.json"
    # Replacement of the reading copy is the commit point. A recovery after
    # power loss must choose the matching catalog, never a failed newer one.
    if staged.exists() and destination.exists():
        data = read_catalog(staged)
        if data["current"] == key_for(decode(read(destination))):
            return data
    if committed.exists():
        return read_catalog(committed)
    return {"current": None, "versions": [], "cards": {}, "scopes": []}


def check_revisions(index, library):
    for card in library["cards"]:
        revisions = index["cards"].setdefault(card["research_id"], {})
        version = str(card["version"])
        if version in revisions:
            check(revisions[version] == card["card_digest"], "revision_conflict")
        else:
            check(card["version"] > max(map(int, revisions), default=0), "revision_conflict")
            revisions[version] = card["card_digest"]


def restore_copy(destination, target, policy, index):
    check(checked_sha(target) in index["versions"], "version_missing")
    snapshot = decode(read(history(destination) / f"{target}.json"))
    check(key_for(snapshot) == target, "history_corrupt")
    check(all(s["scope"] in policy[1] for s in snapshot["sources"]), "access_denied")
    snapshot["valid_until"] = policy[0]
    return snapshot


def commit(destination, library, index):
    root = history(destination)
    root.mkdir(mode=0o700, exist_ok=True)
    private_dir(root)
    target = key_for(library)
    path = root / f"{target}.json"
    if path.exists():
        copy = decode(read(path))
        check(key_for(copy) == target, "history_corrupt")
        library["published_at"] = copy["published_at"]
    else:
        library["published_at"] = dt.datetime.now(dt.timezone.utc).isoformat(
            timespec="seconds").replace("+00:00", "Z")
        check(len(canonical(library)) <= LIMIT, "limit_exceeded")
        atomic(path, canonical(library))
    blob = canonical(library)
    if target not in index["versions"]:
        index["versions"].append(target)
    index["scopes"] = sorted(set(index["scopes"]) | {s["scope"] for s in library["sources"]})
    previous = read(destination) if destination.exists() else None
    unchanged = previous == blob
    # Finish any earlier interrupted transaction before reusing its staging slot.
    staged = root / "next.json"
    if staged.exists() and previous and read_catalog(staged)["current"] == key_for(decode(previous)):
        os.replace(staged, root / "index.json")
        sync_directory(root)
    index["current"] = target
    atomic(staged, canonical(index))
    try:
        if not unchanged:
            atomic(destination, blob)
        check(read(destination) == blob, "publication_failed")
        os.replace(staged, root / "index.json")
    except (ValueError, OSError):
        if previous is None:
            destination.unlink(missing_ok=True)
        elif not destination.exists() or read(destination) != previous:
            atomic(destination, previous)
        raise PublicationError("publication_failed") from None
    sync_directory(root)
    marker(destination).unlink(missing_ok=True)
    sync_directory(destination.parent)
    return summary("unchanged" if unchanged else "published", library)


def revoke(destination):
    # Never remove an input, a v1 snapshot or an unrelated file.
    mark(destination, "revoked")
    root = history(destination)
    if not root.exists():
        return {"state": "revoked"}
    private_dir(root)
    index = catalog(destination)
    if destination.exists():
        data = decode(read(destination))
        check(key_for(data) in index["versions"], "history_corrupt")
        destination.unlink()
    for path in root.iterdir():
        if re.fullmatch(r"[a-f0-9]{64}\.json", path.name):
            check(path.stem == key_for(decode(read(path))), "history_corrupt")
            path.unlink()
    (root / "next.json").unlink(missing_ok=True)
    (root / "index.json").unlink(missing_ok=True)
    sync_directory(root)
    sync_directory(destination.parent)
    return {"state": "revoked"}


CLOSED = {"revoked", "access_denied", "access_expired", "access_unavailable"}
FAILURES = (ValueError, KeyError, StopIteration, AttributeError, OSError, csv.Error, TypeError,
            IndexError, OverflowError, RuntimeError, zipfile.BadZipFile, EOFError, zlib.error, struct.error)


def reason_for(exc):
    if isinstance(exc, Problem):
        return exc.reason
    if isinstance(exc, PublicationError):
        return "publication_failed"
    if isinstance(exc, OSError):
        return "source_unavailable"
    return "invalid_export"


def status_signal(destination):
    flag = marker(destination)
    if not flag.exists() and not flag.is_symlink():
        return None
    return decode(read(flag, 1024))["reason"]


def manage(destination, policy_file, *, manifest=None, action, target=None):
    private_dir(destination.parent)
    require(not destination.is_symlink())
    require(policy_file.parent != destination.parent)
    if manifest is not None:
        require(manifest.parent not in (destination.parent, policy_file.parent))
    with exclusive(destination.parent):
        signal = status_signal(destination)
        try:
            try:
                policy = authorize(policy_file)
            except Problem:
                raise
            except FAILURES:
                raise Problem("access_unavailable") from None
            check(signal not in CLOSED or action in ("publish", "dry_run"), "access_denied")
            index = catalog(destination)
            check(set(index["scopes"]) <= policy[1].keys(), "access_denied")
            if action == "verify":
                expected = restore_copy(destination, index["current"], policy, index)
                check(read(destination) == canonical(expected), "history_corrupt")
                return summary(signal or "verified", expected)
            if action == "rollback":
                library = restore_copy(destination, target, policy, index)
                index.pop("selected", None)
            else:
                old = None
                if index["current"]:
                    old = restore_copy(destination, index["current"], policy, index)
                cache = (index.get("selected", {}), old) if old is not None else None
                library, _, index["selected"] = compile_sources(manifest, policy, cache=cache)
                target = key_for(library)
            check_revisions(index, library)
            if action == "dry_run":
                previous = {}
                if old is not None:
                    previous = {s["entry_id"]: s["digest"] for s in old["sources"]}
                current = {s["entry_id"]: s["digest"] for s in library["sources"]}
                return {**summary("checked", library),
                        "added": len(current.keys() - previous.keys()),
                        "removed": len(previous.keys() - current.keys()),
                        "changed": sum(previous[k] != current[k] for k in current.keys() & previous.keys()),
                        "known_version": target in index["versions"]}
            check(action == "rollback" or target not in index["versions"]
                  or target == index["current"], "use_rollback")
            # Re-check before making data available after lengthy parsing.
            check(authorize(policy_file) == policy, "access_denied")
            return commit(destination, library, index)
        except FAILURES as exc:
            if action in ("publish", "rollback"):
                reason = reason_for(exc)
                if reason in ("access_denied", "access_expired"):
                    revoke(destination)
                elif signal not in CLOSED:
                    mark(destination, reason)
            raise


def export_typed(manifest, destination, policy_file):
    require(len({manifest.parent, destination.parent, policy_file.parent}) == 3)
    policy = authorize(policy_file)
    data, tables, _ = compile_sources(manifest, policy, typed_output=True)
    require(tables)
    body = canonical({"schema": "library-values.v1", "valid_until": policy[0],
                      "library": key_for(data), "tables": tables})
    check(len(body) <= LIMIT, "limit_exceeded")
    with exclusive(destination.parent):
        check(authorize(policy_file) == policy, "access_denied")
        require(not destination.exists())
        atomic(destination, body)
    return {"state": "exported", "tables": len(tables)}


def run(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    choices = parser.add_mutually_exclusive_group()
    for action in ("dry-run", "publish", "verify", "revoke", "typed"):
        choices.add_argument("--" + action, action="store_true")
    choices.add_argument("--rollback", metavar="VERSION")
    choices.add_argument("--verify-archive", metavar="ZIP", type=Path)
    parser.add_argument("--policy", type=Path)
    parser.add_argument("--sha256-file", type=Path)
    parser.add_argument("paths", nargs="*", type=Path, metavar="PATH")
    args = parser.parse_args(argv)
    if args.verify_archive:
        require(args.sha256_file and not args.paths and not args.policy)
        return verify_archive(args.verify_archive, read(args.sha256_file, 128).decode().strip())
    require(not args.sha256_file)
    if args.revoke:
        destination, = args.paths
        require(not args.policy)
        with exclusive(destination.parent):
            return revoke(destination)
    if args.verify or args.rollback is not None:
        destination, = args.paths
        require(args.policy)
        return manage(destination, args.policy, action="verify" if args.verify else "rollback",
                      target=args.rollback)
    manifest, destination = args.paths
    if args.typed:
        require(args.policy)
        return export_typed(manifest, destination, args.policy)
    if args.publish or args.dry_run:
        require(args.policy)
        return manage(destination, args.policy, manifest=manifest,
                      action="publish" if args.publish else "dry_run")
    require(not args.policy)
    publish(manifest, destination)
    return {"state": "published"}


if __name__ == "__main__":
    try:
        print(json.dumps(run(sys.argv[1:])))
    except FAILURES as err:
        print(json.dumps({"state": "blocked", "reason": reason_for(err)}), file=sys.stderr)
        sys.exit(1)
