#!/usr/bin/env python3
"""Check, publish and restore private, authorized document and sheet exports."""
import argparse
from contextlib import contextmanager
import csv
import datetime as dt
from decimal import Decimal
import errno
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
FAILURES = (ValueError, KeyError, StopIteration, AttributeError, OSError, csv.Error, TypeError,
            IndexError, OverflowError, RuntimeError, zipfile.BadZipFile, EOFError, zlib.error, struct.error)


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


def structured_document(body):
    """Read only representable v2 text and tables. Keep the v1 renderer unchanged."""
    sections, headings, prose = [], [], []
    structures = {"paragraph", "table", "sectionBreak", "tableOfContents"}

    def structure(node):
        require(isinstance(node, dict))
        kinds = structures.intersection(node)
        require(len(kinds) == 1 and "tableOfContents" not in kinds)
        return next(iter(kinds))

    def text(item):
        elements = item["elements"]
        require(isinstance(elements, list))
        # A provider adapter must explicitly project unsupported visual elements.
        return "".join(run["textRun"]["content"] for run in elements).strip()

    def cell_text(cell):
        nodes = cell["content"]
        style = cell.get("tableCellStyle", {})
        for field in ("columnSpan", "rowSpan"):
            number(style.get(field, 1), 1, 1)
        require(isinstance(nodes, list) and nodes)
        # Nested or merged cells have no lossless rectangular representation.
        require(all(structure(node) == "paragraph" for node in nodes))
        return "\n".join(text(node["paragraph"]) for node in nodes).strip()

    def table_rows(block):
        rows = block["tableRows"]
        require(isinstance(rows, list) and 1 <= len(rows) <= 20_000)
        table = []
        for row in rows:
            cells = row["tableCells"]
            require(isinstance(cells, list) and 1 <= len(cells) <= 48)
            require(not table or len(cells) == len(table[0]))
            table.append([clean(cell_text(cell), 16384 if table else 512, bool(table))
                          for cell in cells])
        for field, actual in (("rows", len(table)), ("columns", len(table[0]))):
            if field in block:
                number(block[field], actual, actual)
        return table

    def finish(table=None):
        title = "\n".join(headings)
        content = "\n".join(prose)
        if not content and not table:
            if not title:
                return
            # A final standalone title is still readable content.
            title, content = "标题", title
        heading = title or ("读表说明" if sections and sections[-1]["table"] else "摘要")
        require(len(sections) < 200)
        sections.append({"heading": clean(heading), "body": clean(content, 131072, True),
                         "table": table or []})
        headings.clear()
        prose.clear()

    blocks = body["content"]
    require(isinstance(blocks, list))
    for block in blocks:
        kind = structure(block)
        if kind == "sectionBreak":
            continue
        if kind == "table":
            finish(table_rows(block["table"]))
            continue
        item = block["paragraph"]
        value = text(item)
        if not value:
            continue
        style = item.get("paragraphStyle", {}).get("namedStyleType", "")
        if style == "TITLE" or style.startswith("HEADING_"):
            if prose:
                finish()
            headings.append(clean(value))
        else:
            prose.append(value)
    finish()
    require(sections)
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
    with directory_lock(destination.parent):
        require(not history(destination).exists() and not marker(destination).exists())
        atomic(destination, blob)


# v2 reads only local structured exports. Provider access is deliberately separate.


class Problem(ValueError):
    def __init__(self, reason):
        super().__init__(reason)
        self.reason = reason


class BatchConflict(Problem):
    def __init__(self, conflicts, report=None):
        super().__init__("revision_conflict")
        self.conflicts = conflicts
        self.report = report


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
def directory_lock(root, *, shared=False):
    private_dir(root)
    fd = os.open(root, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_SH if shared else fcntl.LOCK_EX)
        yield fd
    finally:
        os.close(fd)


def file_hash(data):
    return hashlib.sha256(data).hexdigest()


def pending_prefix(path):
    return ".library-" + file_hash(os.fsencode(path.name)) + "-"


def discard_pending(path, accepts):
    """Only collect complete temporaries belonging to this exact target."""
    prefix = pending_prefix(path)
    for pending in path.parent.glob(prefix + "*.stage"):
        checksum = pending.name[len(prefix):-len(".stage")]
        try:
            payload = read(pending)
            require(file_hash(payload) == checksum and accepts(pending, decode(payload)))
        except FAILURES:
            # A partial write or a look-alike is not proof of ownership.
            continue
        pending.unlink()


def create_synced(path, data):
    """Link an already complete inode where supported, otherwise use an exclusive name."""
    directory = os.open(path.parent, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        try:
            with os.fdopen(os.open(path.parent, os.O_RDWR | os.O_TMPFILE, 0o600), "w+b") as f:
                f.write(data)
                f.flush()
                os.fsync(f.fileno())
                os.link(f"/proc/self/fd/{f.fileno()}", path.name, dst_dir_fd=directory)
        except OSError as exc:
            if exc.errno not in (errno.EOPNOTSUPP, errno.EINVAL, errno.EISDIR, errno.ENOENT,
                                  errno.EPERM, errno.EXDEV):
                raise
            with open(path, "xb", opener=lambda p, flags: os.open(p, flags, 0o600)) as f:
                f.write(data)
                f.flush()
                os.fsync(f.fileno())
    finally:
        os.close(directory)


def atomic(path, data):
    private_dir(path.parent)
    require(not path.is_symlink() and (not path.exists() or path.is_file()))
    tmp = path.with_name(pending_prefix(path) + file_hash(data) + ".stage")
    create_synced(tmp, data)
    try:
        check(read(tmp) == data, "publication_failed")
        os.replace(tmp, path)
        sync_directory(path.parent)
    finally:
        tmp.unlink(missing_ok=True)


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


def utc_instant(value):
    require(re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z", value))
    return dt.datetime.fromisoformat(value)


def read_grant(policy):
    # Check consent before opening any export. No discovery by title or directory scan.
    grant = decode(read(policy))
    keys(grant, ("schema", "valid_until", "sources"))
    require(grant["schema"] == "library-access.v1")
    expiry = grant["valid_until"]
    check(utc_instant(expiry) > dt.datetime.now(dt.timezone.utc), "access_expired")
    require(isinstance(grant["sources"], list) and len(grant["sources"]) <= 200)
    scopes, seen = {}, set()
    for rule in grant["sources"]:
        who = identity(rule)
        keys(rule, [*who, "display", "derive"])
        scope = digest(who)
        tab = (who["file_id"], who.get("gid"), who.get("tab"))
        require(tab not in seen)
        seen.add(tab)
        require(type(rule["display"]) is bool and type(rule["derive"]) is bool)
        if rule["display"]:
            scopes[scope] = rule["derive"]
    check(scopes, "access_denied")
    return expiry, scopes


def authorize(policy):
    """All grant failures, including read limits and races, must fail closed."""
    try:
        return read_grant(policy)
    except FAILURES as exc:
        if isinstance(exc, Problem) and exc.reason in ("access_denied", "access_expired"):
            raise
        raise Problem("access_unavailable") from None


def confirm_policy(path, expected):
    current = authorize(path)
    check(expected[1].keys() <= current[1].keys(), "access_denied")
    check(expected == current, "access_unavailable")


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
        if column["kind"] in ("decimal", "percent"):
            require(not re.fullmatch(r"[+-]?0+(?:,000)*(?:\.0+)?%?", token.strip()))
    require(len(set(column["missing"])) == len(column["missing"]))
    if column["kind"] == "percent":
        require(column["unit"] == "%")
    zone = clean(column["zone"], 64, empty=True)
    if zone:
        # ZoneInfo also accepts host-dependent aliases such as "localtime".
        require(zone in ("UTC", "Etc/UTC") or zone.partition("/")[0] in {
            "Africa", "America", "Antarctica", "Arctic", "Asia", "Atlantic",
            "Australia", "Europe", "Indian", "Pacific",
        })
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
            item["sections"] = structured_document(data["body"])
            fields["locator"] = f"sections:1-{len(item['sections'])}"
            cells = sum(len(r) for section in item["sections"] for r in section["table"])
            group, rows = "documents", None
        fields["digest"] = digest([fields, item])
        if rows is not None:
            derived.append({"source": fields, "rows": rows})
        yield group, item, fields, cells


TEMPLATES = {
    "prediction-audit-v1": ("prediction",),
    "drawdown-audit-v1": ("drawdown",),
    "expiry-pricing-v1": ("expiry",),
    "intraday-direction-v1": ("intraday",),
    "event-surprise-v1": ("macro", "earnings"),
    "decision-window-v1": ("macro",),
    "news-window-v1": ("news",),
}
BASELINES = {"matched-direction-v1": None, "equal-width-v1": "prediction",
             "matched-probability-v1": "drawdown"}
CARD_TEXT = ("hypothesis", "formula", "baseline", "calendar", "cutoffs", "freeze_rule")


def study_scope(card):
    """An explicit mapping by the curator. Never interpret narrative fields as instructions."""
    scope = card["study_scope"]
    keys(scope, ("category", "verification", "visibility", "source_id", "instrument",
                 "window_ns", "latency_ns", "timezone", "baseline", "train", "validation"))
    category = scope["category"]
    require(category in TEMPLATES[card["template"]])
    require(scope["verification"] == "verified" and scope["timezone"] == "UTC")
    require(scope["visibility"] in ("public", "recorded"))
    require(re.fullmatch(r"[a-z0-9][a-z0-9_.-]{0,63}", scope["source_id"]))
    require(re.fullmatch(r"[A-Z][A-Z0-9.-]{0,23}", scope["instrument"]))
    require(BASELINES[scope["baseline"]] in (None, category))
    require(card["baseline"] not in BASELINES or card["baseline"] == scope["baseline"])
    day = 86_400_000_000_000
    width = ns(scope["window_ns"])
    require(width <= 366 * day and (category != "intraday" or width == 1_800_000_000_000))
    require(scope["latency_ns"] == "0" or ns(scope["latency_ns"]) <= day)
    number(scope["train"], 5, 12_000)
    number(scope["validation"], 3, 12_000)


def card_record(card, entries):
    keys(card, (*CARD_TEXT, "research_id", "version", "template", "as_of_ns", "status",
                "counterexamples", "data_gaps", "documents", "tables", "cost_bps"), ("study_scope",))
    require(re.fullmatch(r"[a-z][a-z0-9-]{0,47}", card["research_id"]))
    number(card["version"], 1, 1_000_000)
    require(card["template"] in TEMPLATES)
    require(card["status"] in ("historical", "awaiting_data", "refuted"))
    require(re.fullmatch(r"(?:0|[1-9][0-9]{0,3})(?:\.[0-9]{1,16})?", card["cost_bps"]))
    require(Decimal(card["cost_bps"]) <= 1000)
    for name in CARD_TEXT:
        clean(card[name], 2048)
    if "study_scope" in card:
        study_scope(card)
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


def resolve_batch_manifest(target):
    require(isinstance(target, Path) and target.is_absolute() and not target.is_symlink())
    info = target.lstat()
    if stat.S_ISDIR(info.st_mode):
        private_dir(target)
        return target / "manifest.json"
    private_dir(target.parent)
    return target


def parse_revision_key(revision):
    matched = re.fullmatch(r"([A-Za-z_-]*)([0-9]+(?:\.[0-9]+)*)", revision)
    if not matched:
        return None
    prefix, numbers = matched.groups()
    parts = numbers.split(".")
    if any(len(part) > 1 and part.startswith("0") for part in parts):
        return None
    return prefix, tuple(int(part) for part in parts)


def is_revision_downgrade(previous_rev, incoming_rev, previous_cutoff, incoming_cutoff, seen_revisions):
    if incoming_rev in seen_revisions:
        return True
    prev_key = parse_revision_key(previous_rev)
    inc_key = parse_revision_key(incoming_rev)
    if prev_key is not None and inc_key is not None and prev_key[0] == inc_key[0]:
        if inc_key[1] <= prev_key[1]:
            return True
    if ns(incoming_cutoff) < ns(previous_cutoff):
        return True
    return False


def evaluate_card_readiness(library, policy, *, stale_reason=None):
    """Mirror Web's ADR-0005 read-time study_ready rules without storing study_ready in files."""
    _, scopes = policy
    derivable_scopes = {
        s["scope"] for s in library["sources"]
        if s["role"] == "data" and scopes.get(s["scope"], False)
    }
    tables_by_id = {t["id"]: t for t in library["tables"]}
    sources_by_id = {s["entry_id"]: s for s in library["sources"]}
    non_empty_data = {}
    for s in library["sources"]:
        if s["role"] == "data":
            table = tables_by_id.get(s["entry_id"])
            non_empty_data[s["entry_id"]] = bool(table) and any(
                any(val.strip() and val not in col["missing"]
                    for val, col in zip(row, s["columns"], strict=True))
                for row in table["rows"]
            )
    card_reports = []
    missing_scope = []
    for card in library["cards"]:
        has_scope = "study_scope" in card
        if not has_scope:
            entry = {
                "research_id": card["research_id"],
                "version": card["version"],
                "template": card["template"],
                "status": card["status"],
                "has_study_scope": False,
                "study_ready": None,
                "blocking_reasons": ["missing_study_scope"],
                "explanation": (
                    "study_scope is not declared; per ADR-0005 Web leaves study_ready as None "
                    "and disables real-data study submission (only snapshot=synthetic simulation "
                    "is permitted) until an explicit study_scope is curated and card version is bumped."
                ),
            }
            missing_scope.append({
                "research_id": card["research_id"],
                "version": card["version"],
                "status": card["status"],
                "study_ready": None,
                "reason": "missing_study_scope",
                "explanation": entry["explanation"],
            })
            card_reports.append(entry)
            continue
        reasons = []
        if stale_reason is not None:
            reasons.append("library_stale")
        if card["status"] != "historical":
            reasons.append(f"status_{card['status']}")
        if card["data_gaps"]:
            reasons.append("has_data_gaps")
        data_tables = [tid for tid in card["tables"] if sources_by_id[tid]["role"] == "data"]
        if not data_tables:
            reasons.append("no_data_table")
        else:
            if any(sources_by_id[tid]["scope"] not in derivable_scopes for tid in data_tables):
                reasons.append("derive_permission_denied")
            if any(not non_empty_data.get(tid, False) for tid in data_tables):
                reasons.append("empty_data_table")
        ready = len(reasons) == 0
        card_reports.append({
            "research_id": card["research_id"],
            "version": card["version"],
            "template": card["template"],
            "status": card["status"],
            "has_study_scope": True,
            "study_ready": ready,
            "blocking_reasons": reasons,
            "explanation": (
                "study_scope is declared and current library/derivation prerequisites are satisfied."
                if ready else
                "study_scope is declared, but status, data_gaps, or data-table derive grants block study_ready."
            ),
        })
    return {
        "study_ready_count": sum(item["study_ready"] is True for item in card_reports),
        "study_not_ready_count": sum(item["study_ready"] is False for item in card_reports),
        "missing_study_scope_count": len(missing_scope),
        "missing_study_scope": missing_scope,
        "cards": card_reports,
    }


def compile_batches(paths, policy, *, typed_output=False, cache=None, stale_reason=None):
    expiry, scopes = policy
    manifests = [resolve_batch_manifest(p)
                 for p in ([paths] if isinstance(paths, Path) else list(paths))]
    require(1 <= len(manifests) <= 64)
    now = time.time_ns()

    def checked_cutoff(value, limit_day):
        cutoff = ns(value)
        require(cutoff <= now)
        require(dt.datetime.fromtimestamp(cutoff // 10**9, dt.timezone.utc).date() <= limit_day)

    parsed_batches = []
    for manifest_path in manifests:
        data = decode(read(manifest_path))
        keys(data, ("schema", "as_of", "target_version", "sources", "cards"))
        require(data["schema"] == "library-sources.v2")
        number(data["target_version"], 2, 2)
        day = dt.date.fromisoformat(data["as_of"])
        require(isinstance(data["sources"], list) and 1 <= len(data["sources"]) <= 200)
        require(isinstance(data["cards"], list) and 1 <= len(data["cards"]) <= 100)
        seen_tabs = set()
        for spec in data["sources"]:
            who = identity(spec)
            keys(spec, [*who, "input", "sha256", "revision", "cutoff_ns", "kind", "views"])
            # One explicit selection per real tab within a single batch manifest.
            tab = (who["file_id"], who.get("gid"), who.get("tab"))
            check(tab not in seen_tabs, "duplicate_source")
            seen_tabs.add(tab)
            scope = digest(who)
            # Current and archived scopes have already been checked. A newly proposed,
            # unauthorized identity must not erase the still-authorized reading copy.
            check(scope in scopes, "source_changed")
            checked_cutoff(spec["cutoff_ns"], day)
            if typed_output and any(v["role"] == "data" for v in spec["views"]):
                check(scopes[scope], "derivation_denied")
        parsed_batches.append((manifest_path, day, data))

    merged_day = max(day for _, day, _ in parsed_batches)
    active_sources = {}
    active_entries = {}
    entry_owners = {}
    active_cards = {}
    duplicates = []
    upgraded = []
    conflicts = []
    cached_by_id = {s["entry_id"]: s for s in cache[1]["sources"]} if cache else {}

    for batch_idx, (manifest_path, batch_day, data) in enumerate(parsed_batches):
        batch_view_ids = set()
        batch_raw_remaining = 4 * LIMIT
        for spec in data["sources"]:
            name = spec["input"]
            require(isinstance(name, str) and name and Path(name).name == name)
            raw = read(manifest_path.parent / name, min(LIMIT, batch_raw_remaining))
            batch_raw_remaining -= len(raw)
            check(hashlib.sha256(raw).hexdigest() == checked_sha(spec["sha256"]), "source_changed")
            who = identity(spec)
            tab = (who["file_id"], who.get("gid"), who.get("tab"))
            scope = digest(who)
            sel = selection(spec)
            spec_derived = [] if typed_output else None
            if (cache and not typed_output and cache[0].get(scope) == sel
                    and all(v["id"] in cached_by_id for v in spec["views"])):
                compiled_views = list(cached_items(spec, cache[1]))
            else:
                compiled_views = list(source_items(spec, decode(raw), spec_derived))
            for _, item, _, _ in compiled_views:
                check(item["id"] not in batch_view_ids, "duplicate_source")
                batch_view_ids.add(item["id"])
            ordered_views = sorted(compiled_views, key=lambda x: x[1]["id"])
            source_label = ",".join(item["id"] for _, item, _, _ in ordered_views)
            bundle_digest = digest([[src_fields, item] for _, item, src_fields, _ in ordered_views])
            primary_digest = (ordered_views[0][2]["digest"]
                              if len(ordered_views) == 1 else bundle_digest)

            if tab in active_sources:
                prev = active_sources[tab]
                if prev["who"] != who:
                    conflicts.append({
                        "kind": "source",
                        "id": source_label,
                        "reason": "ambiguous_source_identity",
                        "batch": batch_idx,
                        "previous_version": prev["revision"],
                        "incoming_version": spec["revision"],
                        "previous_digest": prev["scope"],
                        "incoming_digest": scope,
                    })
                    continue
                if spec["revision"] == prev["revision"]:
                    if bundle_digest == prev["bundle_digest"]:
                        duplicates.append({
                            "kind": "source",
                            "id": source_label,
                            "version": spec["revision"],
                            "digest": primary_digest,
                            "batch": batch_idx,
                        })
                    else:
                        conflicts.append({
                            "kind": "source",
                            "id": source_label,
                            "reason": "digest_mismatch",
                            "batch": batch_idx,
                            "previous_version": prev["revision"],
                            "incoming_version": spec["revision"],
                            "previous_digest": prev["primary_digest"],
                            "incoming_digest": primary_digest,
                        })
                    continue
                if is_revision_downgrade(prev["revision"], spec["revision"],
                                         prev["cutoff_ns"], spec["cutoff_ns"],
                                         prev["seen_revisions"]):
                    conflicts.append({
                        "kind": "source",
                        "id": source_label,
                        "reason": "version_downgrade",
                        "batch": batch_idx,
                        "previous_version": prev["revision"],
                        "incoming_version": spec["revision"],
                        "previous_digest": prev["primary_digest"],
                        "incoming_digest": primary_digest,
                    })
                    continue
                colliding = [item["id"] for _, item, _, _ in compiled_views
                             if item["id"] in entry_owners and entry_owners[item["id"]] != tab]
                if colliding:
                    existing = active_entries[colliding[0]][2]
                    conflicts.append({
                        "kind": "source",
                        "id": colliding[0],
                        "reason": "entry_id_conflict",
                        "batch": batch_idx,
                        "previous_version": existing["revision"],
                        "incoming_version": spec["revision"],
                        "previous_digest": existing["digest"],
                        "incoming_digest": primary_digest,
                    })
                    continue
                old_revision = prev["revision"]
                for old_entry_id in prev["entry_ids"]:
                    active_entries.pop(old_entry_id, None)
                    entry_owners.pop(old_entry_id, None)
                for group, item, source_fields, used_cells in compiled_views:
                    active_entries[item["id"]] = (group, item, source_fields, used_cells)
                    entry_owners[item["id"]] = tab
                prev["seen_revisions"].add(spec["revision"])
                prev["lineage"].append({"version": spec["revision"], "digest": primary_digest})
                prev.update(
                    revision=spec["revision"],
                    cutoff_ns=spec["cutoff_ns"],
                    selection=sel,
                    raw_bytes=len(raw),
                    bundle_digest=bundle_digest,
                    primary_digest=primary_digest,
                    entry_ids=[item["id"] for _, item, _, _ in compiled_views],
                    derived=spec_derived,
                )
                upgraded.append({
                    "kind": "source",
                    "id": source_label,
                    "from_version": old_revision,
                    "to_version": spec["revision"],
                    "lineage": list(prev["lineage"]),
                    "batch": batch_idx,
                })
                continue

            colliding = [
                (item["id"], src_fields)
                for _, item, src_fields, _ in compiled_views
                if item["id"] in entry_owners
            ]
            if colliding:
                entry_name, incoming_fields = colliding[0]
                existing_fields = active_entries[entry_name][2]
                conflicts.append({
                    "kind": "source",
                    "id": entry_name,
                    "reason": ("digest_mismatch"
                               if existing_fields["revision"] == spec["revision"]
                               else "entry_id_conflict"),
                    "batch": batch_idx,
                    "previous_version": existing_fields["revision"],
                    "incoming_version": spec["revision"],
                    "previous_digest": existing_fields["digest"],
                    "incoming_digest": incoming_fields["digest"],
                })
                continue

            for group, item, source_fields, used_cells in compiled_views:
                active_entries[item["id"]] = (group, item, source_fields, used_cells)
                entry_owners[item["id"]] = tab
            active_sources[tab] = {
                "who": who,
                "scope": scope,
                "revision": spec["revision"],
                "cutoff_ns": spec["cutoff_ns"],
                "selection": sel,
                "raw_bytes": len(raw),
                "bundle_digest": bundle_digest,
                "primary_digest": primary_digest,
                "entry_ids": [item["id"] for _, item, _, _ in compiled_views],
                "derived": spec_derived,
                "seen_revisions": {spec["revision"]},
                "lineage": [{"version": spec["revision"], "digest": primary_digest}],
            }

        entry_lookup = {k: (v[0], v[2]) for k, v in active_entries.items()}
        batch_card_ids = set()
        for card in data["cards"]:
            record = card_record(card, entry_lookup)
            checked_cutoff(record["as_of_ns"], batch_day)
            card_id = record["research_id"]
            require(card_id not in batch_card_ids)
            batch_card_ids.add(card_id)
            if card_id in active_cards:
                prev_state = active_cards[card_id]
                prev_record = prev_state["record"]
                if record["version"] == prev_record["version"]:
                    if record["card_digest"] == prev_record["card_digest"]:
                        duplicates.append({
                            "kind": "card",
                            "id": card_id,
                            "version": record["version"],
                            "digest": record["card_digest"],
                            "batch": batch_idx,
                        })
                    else:
                        conflicts.append({
                            "kind": "card",
                            "id": card_id,
                            "reason": "digest_mismatch",
                            "batch": batch_idx,
                            "previous_version": prev_record["version"],
                            "incoming_version": record["version"],
                            "previous_digest": prev_record["card_digest"],
                            "incoming_digest": record["card_digest"],
                        })
                elif (record["version"] < prev_record["version"]
                      or ns(record["as_of_ns"]) < ns(prev_record["as_of_ns"])):
                    conflicts.append({
                        "kind": "card",
                        "id": card_id,
                        "reason": "version_downgrade",
                        "batch": batch_idx,
                        "previous_version": prev_record["version"],
                        "incoming_version": record["version"],
                        "previous_digest": prev_record["card_digest"],
                        "incoming_digest": record["card_digest"],
                    })
                else:
                    old_version = prev_record["version"]
                    prev_state["lineage"].append({
                        "version": record["version"],
                        "card_digest": record["card_digest"],
                    })
                    prev_state.update(raw=card, record=record, batch=batch_idx)
                    upgraded.append({
                        "kind": "card",
                        "id": card_id,
                        "from_version": old_version,
                        "to_version": record["version"],
                        "lineage": list(prev_state["lineage"]),
                        "batch": batch_idx,
                    })
            else:
                active_cards[card_id] = {
                    "raw": card,
                    "record": record,
                    "batch": batch_idx,
                    "lineage": [{"version": record["version"], "card_digest": record["card_digest"]}],
                }

    final_lookup = {k: (v[0], v[2]) for k, v in active_entries.items()}
    for card_id, state in sorted(active_cards.items()):
        try:
            rechecked = card_record(state["raw"], final_lookup)
        except FAILURES:
            conflicts.append({
                "kind": "card",
                "id": card_id,
                "reason": "unbumped_card_dependency",
                "batch": state["batch"],
                "previous_version": state["record"]["version"],
                "incoming_version": state["record"]["version"],
                "previous_digest": state["record"]["card_digest"],
                "incoming_digest": None,
            })
            continue
        if rechecked["card_digest"] != state["record"]["card_digest"]:
            conflicts.append({
                "kind": "card",
                "id": card_id,
                "reason": "unbumped_card_dependency",
                "batch": state["batch"],
                "previous_version": state["record"]["version"],
                "incoming_version": state["record"]["version"],
                "previous_digest": state["record"]["card_digest"],
                "incoming_digest": rechecked["card_digest"],
            })

    if conflicts:
        raise BatchConflict(conflicts, {
            "batches": len(manifests),
            "sources": len(active_entries),
            "cards": len(active_cards),
            "duplicates": duplicates,
            "upgraded": upgraded,
            "conflicts": conflicts,
        })

    check(sum(s["raw_bytes"] for s in active_sources.values()) <= 4 * LIMIT, "limit_exceeded")
    check(1 <= len(active_sources) <= 200 and 1 <= len(active_cards) <= 100, "limit_exceeded")
    result = {
        "version": 2,
        "as_of": merged_day.isoformat(),
        "valid_until": expiry,
        "documents": [],
        "tables": [],
        "cards": [],
        "sources": [],
    }
    cells, size = 240_000, LIMIT
    for _, (group, item, source_fields, used_cells) in sorted(active_entries.items()):
        cells -= used_cells
        size -= len(canonical([item, source_fields]))
        check(cells >= 0 and size >= 0 and len(result[group]) < 100, "limit_exceeded")
        result[group].append(item)
        result["sources"].append(source_fields)
    for group in ("documents", "tables"):
        result[group].sort(key=lambda x: x["id"])
    result["sources"].sort(key=lambda x: x["entry_id"])
    for _, state in sorted(active_cards.items()):
        result["cards"].append(state["record"])
    result["cards"].sort(key=lambda x: x["research_id"])
    check(len(canonical(result)) + 64 <= LIMIT, "limit_exceeded")

    selected = {s["scope"]: s["selection"] for s in active_sources.values()}
    derived = None
    if typed_output:
        derived = [entry for s in active_sources.values() for entry in (s["derived"] or ())]
        derived.sort(key=lambda x: x["source"]["entry_id"])
    card_lineage = {card_id: list(state["lineage"]) for card_id, state in active_cards.items()}
    readiness = evaluate_card_readiness(result, policy, stale_reason=stale_reason)
    diagnostics = {
        "batches": len(manifests),
        "sources": len(result["sources"]),
        "duplicates": duplicates,
        "upgraded": upgraded,
        "conflicts": [],
        "card_lineage": card_lineage,
        "missing_study_scope": readiness["missing_study_scope"],
        "readiness": readiness,
    }
    return result, derived, selected, diagnostics


def compile_sources(path, policy, *, typed_output=False, cache=None):
    result, derived, selected, _ = compile_batches(
        path, policy, typed_output=typed_output, cache=cache,
    )
    return result, derived, selected


def verify_archive(path, sha256):
    """Validate an authorized v1 reading package. Never extract paths or run embedded code."""
    raw = read(path, 2 * LIMIT)
    check(hashlib.sha256(raw).hexdigest() == checked_sha(sha256), "archive_changed")
    with zipfile.ZipFile(io.BytesIO(raw)) as archive, tempfile.TemporaryDirectory(dir=path.parent) as tmp:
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
        check(canonical(saved) == canonical(rebuilt), "archive_mismatch")
        return summary("archive_verified", rebuilt)


def summary(state, library):
    return {"state": state, "documents": len(library["documents"]), "tables": len(library["tables"]),
            "rows": sum(len(item["rows"]) for item in library["tables"]),
            "cards": len(library.get("cards", []))}


def history(destination):
    return destination.with_name(destination.name + ".versions")


def marker(destination):
    return destination.with_name(destination.name + ".status")


def permit(destination):
    return destination.with_name(destination.name + ".readable")


def mark(destination, reason):
    atomic(marker(destination), canonical({"reason": reason}))


def key_for(library):
    return digest({k: v for k, v in library.items() if k not in ("published_at", "valid_until")})


CLOSED = {"revoked", "access_denied", "access_expired", "access_unavailable",
          "catalog_unavailable", "publication_pending", "withdrawal_pending"}
STALE = {"source_changed", "source_unavailable", "invalid_export", "revision_conflict",
         "overlapping_ranges", "duplicate_source", "history_corrupt", "publication_failed",
         "limit_exceeded", "version_missing", "use_rollback"}


def empty_catalog():
    return {"schema": "library-history.v1", "current": None, "versions": [], "files": {},
            "cards": {}, "scopes": []}


def sealed_catalog(index, reading):
    # Licence updates do not create a new logical archive, but they must
    # change the physical index as well as the positive reading receipt.
    data = {**index, "snapshot_sha256": digest(reading), "valid_until": reading["valid_until"]}
    return canonical({**data, "index_sha256": digest(data)})


def read_catalog(path):
    encoded = read(path)
    data = decode(encoded)
    require(encoded == canonical(data))
    keys(data, (*empty_catalog(), "index_sha256", "snapshot_sha256", "valid_until"),
         ("selected", "derivable"))
    checksum = data.pop("index_sha256")
    require(checksum == digest(data))
    checked_sha(data.pop("snapshot_sha256"))
    utc_instant(data.pop("valid_until"))
    require(data["schema"] == "library-history.v1")
    versions, files = data["versions"], data["files"]
    require(isinstance(versions, list) and isinstance(files, dict))
    require(len(versions) == len(files) and set(versions) == files.keys())
    require(checked_sha(data["current"]) in files)
    for revision, sha in files.items():
        checked_sha(revision)
        checked_sha(sha)
    require(data["scopes"] and data["scopes"] == sorted(set(data["scopes"])))
    for scope in data["scopes"]:
        checked_sha(scope)
    derived = data.get("derivable", [])
    require(derived == sorted(set(derived)) and set(derived) <= set(data["scopes"]))
    require(data["cards"])
    for name, versions in data["cards"].items():
        require(re.fullmatch(r"[a-z][a-z0-9-]{0,47}", name) and versions)
        for version, sha in versions.items():
            require(str(number(int(version), 1, 1_000_000)) == version)
            checked_sha(sha)
    for scope, sha in data.get("selected", {}).items():
        require(scope in data["scopes"])
        checked_sha(sha)
    return data


def suspend(destination, directory, *, withdrawing=False):
    """Invalidate the positive grant before parsing status, policy or any input."""
    ready = permit(destination)
    try:
        if ready.is_symlink():
            raise ValueError("invalid receipt")
        if ready.exists():
            receipt = decode(read(ready, 1024))
            require(receipt["schema"] == "library-readable.v1")
            keys(receipt, ("schema", "current", "valid_until", "snapshot_sha256",
                           "index_sha256", "archive_sha256"))
            utc_instant(receipt["valid_until"])
            for field in ("current", "snapshot_sha256", "index_sha256", "archive_sha256"):
                checked_sha(receipt[field])
            ready.unlink()
        os.fsync(directory)
    except FAILURES:
        try:
            mark(destination, "access_unavailable")
        except FAILURES:
            raise Problem("stop_service_required") from None
        if not withdrawing:
            raise Problem("access_unavailable") from None


def binding(index, library):
    current = index["current"]
    return canonical({"schema": "library-readable.v1", "current": current,
                      "valid_until": library["valid_until"], "snapshot_sha256": digest(library),
                      "index_sha256": file_hash(sealed_catalog(index, library)),
                      "archive_sha256": index["files"][current]})


def enable(destination, index, library, directory):
    """Make one verified set visible. Never overwrite another publisher's grant."""
    ready = permit(destination)
    content = binding(index, library)
    create_synced(ready, content)
    check(read(ready, 1024) == content, "publication_failed")
    os.fsync(directory)


def check_binding(destination, index, library):
    try:
        require(read(permit(destination), 1024) == binding(index, library))
    except FAILURES:
        raise Problem("access_unavailable") from None


def recover_pending(destination):
    try:
        discard_pending(marker(destination),
                        lambda _, data: set(data) == {"reason"} and data["reason"] in STALE | CLOSED)
        root = history(destination)
        if not root.exists():
            return
        private_dir(root)
        targets = set()
        for filename in ("index.json", "next.json"):
            path = root / filename
            discard_pending(path, lambda pending, _: read_catalog(pending))
            if path.exists():
                index = read_catalog(path)
                targets.add(index["current"])
                if filename == "next.json":
                    target = index["current"]
                    discard_pending(root / f"{target}.json",
                                    lambda _, data: digest(data) == index["files"][target])
        discard_pending(destination,
                        lambda _, data: data["version"] == 2 and key_for(data) in targets)
        discard_pending(root / "withdrawal.json",
                        lambda _, data: data["schema"] == "library-withdrawal.v1"
                        and data.pop("checksum") == digest(data))
    except FAILURES:
        raise Problem("catalog_unavailable") from None


def archive_bytes(root, target, index):
    blob = read(root / f"{target}.json")
    require(hashlib.sha256(blob).hexdigest() == index["files"][target])
    return blob


def resolve_catalog(destination, repair):
    """Under the publisher lock, identify the transaction selected by the reading copy."""
    root = history(destination)
    if not root.exists():
        require(not root.is_symlink() and not destination.exists())
        return empty_catalog()
    private_dir(root)
    staged, committed = root / "next.json", root / "index.json"
    names = {p.name for p in root.iterdir()}
    check("withdrawal.json" not in names, "withdrawal_pending")
    index = read_catalog(committed) if "index.json" in names else empty_catalog()
    names.discard("index.json")
    if "next.json" in names:
        names.remove("next.json")
        next_index = read_catalog(staged)
        target = next_index["current"]
        # Only one new archive can belong to this interrupted transaction.
        expected = index["versions"] + ([] if target in index["files"] else [target])
        require(next_index["versions"] == expected)
        require(index["files"].items() <= next_index["files"].items())
        reading = decode(read(destination)) if destination.exists() else None
        active = key_for(reading) if reading is not None else None
        if active == target and read(staged) == sealed_catalog(next_index, reading):
            index = next_index
            if repair:
                os.replace(staged, committed)
                sync_directory(root)
        else:
            require(active == index["current"])
            name = f"{target}.json"
            if target not in index["files"] and name in names:
                # An uncommitted archive is removable only if we can prove
                # ownership from the journal and the exact original bytes.
                archive_bytes(root, target, next_index)
                names.remove(name)
                if repair:
                    (root / name).unlink()
                    sync_directory(root)
            if repair:
                staged.unlink()
                sync_directory(root)
    # A lost index, interrupted withdrawal or unknown file is never a fresh store.
    require(names == {f"{key}.json" for key in index["versions"]})
    require(bool(index["current"]) == destination.exists())
    return index


def catalog(destination, *, repair=False):
    try:
        return resolve_catalog(destination, repair)
    except FAILURES:
        if (history(destination) / "withdrawal.json").exists():
            raise Problem("withdrawal_pending") from None
        raise Problem("catalog_unavailable") from None


def published_revisions(destination, policy, index, library):
    """Compare immutable source scopes and card evidence across verified archives."""
    prior = {}
    seen = {}
    owners = {}
    cards = {}
    relevant = {s["scope"] for s in library["sources"]}
    entries = {s["entry_id"] for s in library["sources"]}
    for target in index["versions"]:
        snapshot = restore_copy(destination, target, policy, index)
        for card in snapshot["cards"]:
            name = card["research_id"]
            if name not in cards or card["version"] > cards[name]["version"]:
                cards[name] = card
        grouped = {}
        for source in snapshot["sources"]:
            scope = source["scope"]
            if source["entry_id"] in entries:
                owners[source["entry_id"]] = source
            if scope in relevant:
                grouped.setdefault(scope, []).append(source)
                seen.setdefault(scope, set()).add(source["revision"])
        prior.update(grouped)

    conflicts = []
    incoming = {}
    for source in library["sources"]:
        scope, name = source["scope"], source["entry_id"]
        owner = owners.get(name)
        if owner and owner["scope"] != scope:
            conflicts.append(dict(kind="source", id=name, reason="entry_id_conflict", batch=None,
                                  previous_version=owner["revision"], incoming_version=source["revision"],
                                  previous_digest=owner["digest"], incoming_digest=source["digest"]))
        incoming.setdefault(scope, []).append(source)
    for scope, views in incoming.items():
        if scope not in prior:
            continue
        old, new = prior[scope], views
        previous, current = old[0], new[0]
        if previous["revision"] == current["revision"]:
            if old == new:
                continue
            reason = "digest_mismatch"
        elif is_revision_downgrade(previous["revision"], current["revision"],
                                   previous["cutoff_ns"], current["cutoff_ns"], seen[scope]):
            reason = "version_downgrade"
        else:
            continue
        conflicts.append(dict(kind="source", id=",".join(v["entry_id"] for v in views),
                              reason=reason, batch=None, previous_version=previous["revision"],
                              incoming_version=current["revision"],
                              previous_digest=previous["digest"] if len(old) == 1 else digest(old),
                              incoming_digest=current["digest"] if len(new) == 1 else digest(new)))
    for card in library["cards"]:
        previous = cards.get(card["research_id"])
        if previous and ns(card["as_of_ns"]) < ns(previous["as_of_ns"]):
            conflicts.append(dict(kind="card", id=card["research_id"], reason="version_downgrade",
                                  batch=None, previous_version=previous["version"],
                                  incoming_version=card["version"], previous_digest=previous["card_digest"],
                                  incoming_digest=card["card_digest"]))
    return conflicts


def check_revisions(index, library, *, allow_older=False, card_lineage=None, conflicts=()):
    conflicts = list(conflicts)
    for card in library["cards"]:
        card_id = card["research_id"]
        revisions = index["cards"].setdefault(card_id, {})
        for hist in (card_lineage or {}).get(card_id, ())[:-1]:
            hist_ver = str(hist["version"])
            if hist_ver in revisions:
                if revisions[hist_ver] != hist["card_digest"]:
                    conflicts.append({
                        "kind": "card",
                        "id": card_id,
                        "reason": "digest_mismatch",
                        "batch": None,
                        "previous_version": hist["version"],
                        "incoming_version": hist["version"],
                        "previous_digest": revisions[hist_ver],
                        "incoming_digest": hist["card_digest"],
                    })
            else:
                revisions[hist_ver] = hist["card_digest"]
        version = str(card["version"])
        latest = max(map(int, revisions), default=0)
        if version in revisions:
            if revisions[version] != card["card_digest"]:
                conflicts.append({
                    "kind": "card",
                    "id": card_id,
                    "reason": "digest_mismatch",
                    "batch": None,
                    "previous_version": card["version"],
                    "incoming_version": card["version"],
                    "previous_digest": revisions[version],
                    "incoming_digest": card["card_digest"],
                })
            elif not (allow_older or card["version"] == latest):
                conflicts.append({
                    "kind": "card",
                    "id": card_id,
                    "reason": "version_downgrade",
                    "batch": None,
                    "previous_version": latest,
                    "incoming_version": card["version"],
                    "previous_digest": revisions[str(latest)],
                    "incoming_digest": card["card_digest"],
                })
        else:
            if card["version"] <= latest:
                conflicts.append({
                    "kind": "card",
                    "id": card_id,
                    "reason": "version_downgrade",
                    "batch": None,
                    "previous_version": latest,
                    "incoming_version": card["version"],
                    "previous_digest": revisions[str(latest)] if latest else None,
                    "incoming_digest": card["card_digest"],
                })
            else:
                revisions[version] = card["card_digest"]
    if conflicts:
        raise BatchConflict(conflicts)


def restore_copy(destination, target, policy, index):
    check(checked_sha(target) in index["versions"], "version_missing")
    try:
        blob = archive_bytes(history(destination), target, index)
        snapshot = decode(blob)
        require(canonical(snapshot) == blob and key_for(snapshot) == target)
        number(snapshot["version"], 2, 2)
        published = utc_instant(snapshot["published_at"])
        require(published <= dt.datetime.now(dt.timezone.utc))
        require(published < utc_instant(snapshot["valid_until"]))
        require(all(s["scope"] in index["scopes"] for s in snapshot["sources"]))
        require(all(index["cards"][c["research_id"]][str(c["version"])] == c["card_digest"]
                    for c in snapshot["cards"]))
    except FAILURES:
        raise Problem("history_corrupt") from None
    check(all(s["scope"] in policy[1] for s in snapshot["sources"]), "access_denied")
    snapshot["valid_until"] = policy[0]
    return snapshot


def active_copy(destination, index, policy, action):
    if index["current"] is None:
        return None
    try:
        original = restore_copy(destination, index["current"], policy, index)
        blob = read(destination)
        active = decode(blob)
        expiry = utc_instant(active["valid_until"])
        require(canonical({**original, "valid_until": active["valid_until"]}) == blob)
        require(expiry > utc_instant(active["published_at"]))
        # An unsuccessful data refresh must never prolong access. Narrow the
        # previous copy before parsing a single new source, even on rollback.
        if action in ("publish", "rollback") and active["valid_until"] > policy[0]:
            atomic(destination, canonical(original))
            active = original
        current_index = history(destination) / "index.json"
        expected = sealed_catalog(index, active)
        if action in ("publish", "rollback"):
            # Narrow the active grant even if the subsequent import fails.
            # The previous snapshot may remain readable, never newly eligible.
            if "derivable" in index:
                index["derivable"] = [s for s in index["derivable"] if policy[1].get(s)]
                expected = sealed_catalog(index, active)
            if read(current_index) != expected:
                atomic(current_index, expected)
        else:
            # Read-only verification also permits the fully checked journal
            # selected by a crash after replacing the reading file.
            journal = history(destination) / "next.json"
            require((current_index.exists() and read(current_index) == expected)
                    or (journal.exists() and read(journal) == expected))
    except FAILURES:
        raise Problem("catalog_unavailable") from None
    if action == "verify":
        check(active["valid_until"] <= policy[0], "access_unavailable")
        check(all(policy[1].get(s) for s in index.get("derivable", [])), "access_unavailable")
        check(expiry > dt.datetime.now(dt.timezone.utc), "access_expired")
    return active


def commit(destination, library, index, policy_file, policy, directory):
    root = history(destination)
    target = key_for(library)
    fresh = target not in index["files"]
    if fresh:
        library["published_at"] = dt.datetime.now(dt.timezone.utc).isoformat(
            timespec="seconds").replace("+00:00", "Z")
    else:
        library["published_at"] = restore_copy(destination, target, policy, index)["published_at"]
    blob = canonical(library)
    check(len(blob) <= LIMIT, "limit_exceeded")
    if fresh:
        index["versions"].append(target)
        index["files"][target] = hashlib.sha256(blob).hexdigest()
    index["scopes"] = sorted(set(index["scopes"]) | {s["scope"] for s in library["sources"]})
    # Bind current derivative permissions to the sealed index and receipt,
    # not to the immutable archive or the card's identity. Never inherit an
    # earlier grant on rollback. Prose, guides and duplicate views are read-only.
    index["derivable"] = sorted({s["scope"] for s in library["sources"]
                                 if s["role"] == "data" and policy[1][s["scope"]]})
    index["current"] = target
    journal = sealed_catalog(index, library)
    check(len(journal) <= LIMIT, "limit_exceeded")
    previous = read(destination) if destination.exists() else None
    unchanged = previous == blob
    staged = root / "next.json"
    try:
        root.mkdir(mode=0o700, exist_ok=True)
        private_dir(root)
        # Journal first. No new version file can escape the journal's scope.
        atomic(staged, journal)
        if fresh:
            atomic(root / f"{target}.json", blob)
        archive_bytes(root, target, index)
        confirm_policy(policy_file, policy)
        if not unchanged:
            atomic(destination, blob)
        check(read(destination) == blob, "publication_failed")
        confirm_policy(policy_file, policy)
        # The receipt names the exact journal bytes. Until the final rename
        # Web cannot use it with the prior index or an unrelated reading file.
        enable(destination, index, library, directory)
    except FAILURES as exc:
        suspend(destination, directory)
        try:
            if previous is None:
                destination.unlink(missing_ok=True)
                sync_directory(destination.parent)
            elif not destination.exists() or read(destination) != previous:
                atomic(destination, previous)
            catalog(destination, repair=True)
        except FAILURES:
            raise Problem("catalog_unavailable") from None
        if isinstance(exc, Problem) and exc.reason in CLOSED:
            raise
        raise PublicationError("publication_failed") from None
    # From here the verified new reading copy is authoritative. Do not report
    # an import failure or silently roll it back after the commit point.
    try:
        os.replace(staged, root / "index.json")
        sync_directory(root)
        marker(destination).unlink(missing_ok=True)
        sync_directory(destination.parent)
    except OSError:
        suspend(destination, directory)
        try:
            mark(destination, "publication_pending")
        except OSError:
            # A second storage error cannot undo the committed reading copy.
            pass
        return summary("published_pending_recovery", library)
    return summary("unchanged" if unchanged else "published", library)


def withdrawal_plan(destination):
    # A durable, immutable deletion set, distinct from the publication index.
    # Missing files are expected only when resuming an interrupted withdrawal.
    root = history(destination)
    journal = root / "withdrawal.json"
    if journal.exists():
        plan = decode(read(journal))
        keys(plan, ("schema", "reading", "files", "checksum"))
        checksum = plan.pop("checksum")
        require(plan["schema"] == "library-withdrawal.v1" and checksum == digest(plan))
        if plan["reading"] is not None:
            checked_sha(plan["reading"])
        for name, value in plan["files"].items():
            require(name in ("index.json", "next.json") or re.fullmatch(r"[0-9a-f]{64}\.json", name))
            checked_sha(value)
        return plan
    files, targets = {}, set()
    for name in ("index.json", "next.json"):
        path = root / name
        if path.exists():
            index = read_catalog(path)
            files[name] = file_hash(read(path))
            targets.update(index["files"])
    for target in targets:
        path = root / f"{target}.json"
        if path.exists():
            blob = read(path)
            require(key_for(decode(blob)) == target)
            files[path.name] = file_hash(blob)
    reading = None
    if destination.exists():
        blob = read(destination)
        require(key_for(decode(blob)) in targets)
        reading = file_hash(blob)
    plan = {"schema": "library-withdrawal.v1", "files": files, "reading": reading}
    atomic(journal, canonical({**plan, "checksum": digest(plan)}))
    return plan


def remove_verified(path, expected):
    if path.exists() or path.is_symlink():
        require(expected is not None and file_hash(read(path)) == expected)
        path.unlink()


def revoke(destination, directory):
    suspend(destination, directory, withdrawing=True)
    root = history(destination)
    try:
        recover_pending(destination)
        plan = withdrawal_plan(destination) if root.exists() else None
        mark(destination, "revoked")
        quarantined = permit(destination).exists() or permit(destination).is_symlink()
        for target in (destination, marker(destination)):
            quarantined |= any(target.parent.glob(pending_prefix(target) + "*.stage"))
        if plan is None:
            quarantined |= destination.exists()
            return {"state": "revoked_with_quarantine" if quarantined else "revoked"}
        remove_verified(destination, plan["reading"])
        for name, expected in plan["files"].items():
            remove_verified(root / name, expected)
        sync_directory(destination.parent)
        sync_directory(root)
        (root / "withdrawal.json").unlink()
        sync_directory(root)
        state = "revoked_with_quarantine" if quarantined or any(root.iterdir()) else "revoked"
        return {"state": state}
    except FAILURES:
        raise Problem("withdrawal_pending") from None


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
    try:
        data = decode(read(flag, 1024))
        keys(data, ("reason",))
        require(data["reason"] in STALE | CLOSED)
        return data["reason"]
    except FAILURES:
        raise Problem("status_unavailable") from None


def record_failure(destination, signal, reason, directory, policy_file, policy):
    if reason in ("access_denied", "access_expired"):
        revoke(destination, directory)
    elif signal not in CLOSED:
        mark(destination, reason if reason in STALE | CLOSED else "access_unavailable")
        if policy is not None and reason in STALE and destination.exists():
            # A stale warning alone never grants access. Confirm the retained
            # copy and its licence independently before restoring visibility.
            index = catalog(destination)
            check(set(index["scopes"]) <= policy[1].keys(), "access_denied")
            active = active_copy(destination, index, policy, "verify")
            confirm_policy(policy_file, policy)
            enable(destination, index, active, directory)


def raw_manifest_inputs(manifest, manifests):
    require((manifest is None) != (manifests is None))
    raw = ([manifest] if isinstance(manifest, Path) else list(manifest)
           if manifest is not None else list(manifests))
    require(raw and all(isinstance(p, Path) and p.is_absolute() and not p.is_symlink() for p in raw))
    return raw, manifests is not None or not isinstance(manifest, Path)


def batch_root_for(target):
    try:
        if stat.S_ISDIR(target.lstat().st_mode):
            return target
    except OSError:
        pass
    return target.parent


def manage(destination, policy_file, *, manifest=None, manifests=None, action, target=None):
    private_dir(destination.parent)
    require(not destination.is_symlink())
    require(policy_file.parent != destination.parent)
    raw_batches, multi_batch = (None, False)
    if manifest is not None or manifests is not None:
        raw_batches, multi_batch = raw_manifest_inputs(manifest, manifests)
        require(all(batch_root_for(p) not in (destination.parent, policy_file.parent)
                    for p in raw_batches))
    mutate = action in ("publish", "rollback")
    with directory_lock(destination.parent, shared=not mutate) as directory:
        if mutate:
            suspend(destination, directory)
        signal = status_signal(destination)
        policy = None
        try:
            policy = authorize(policy_file)
            if mutate:
                recover_pending(destination)
            if signal in CLOSED and action not in ("publish", "dry_run", "inspect"):
                raise Problem("access_denied" if signal == "revoked" else signal)
            index = catalog(destination, repair=mutate)
            check(set(index["scopes"]) <= policy[1].keys(), "access_denied")
            old = active_copy(destination, index, policy, action)
            if action == "verify":
                check(old is not None, "version_missing")
                check_binding(destination, index, old)
                confirm_policy(policy_file, policy)
                return summary(signal or "verified", old)
            diagnostics = None
            if action == "rollback":
                library = restore_copy(destination, target, policy, index)
                index.pop("selected", None)
            else:
                require(raw_batches is not None)
                batch_manifests = [resolve_batch_manifest(p) for p in raw_batches]
                require(all(m.parent not in (destination.parent, policy_file.parent)
                            for m in batch_manifests))
                cache = (index.get("selected", {}), old) if old is not None else None
                if not multi_batch and action != "inspect":
                    library, _, index["selected"] = compile_sources(
                        batch_manifests[0], policy, cache=cache,
                    )
                else:
                    stale = signal if action == "inspect" and signal in STALE else None
                    library, _, index["selected"], diagnostics = compile_batches(
                        batch_manifests, policy, cache=cache, stale_reason=stale,
                    )
                target = key_for(library)
            check_revisions(
                index, library,
                allow_older=action == "rollback" or target == index["current"],
                conflicts=() if action == "rollback" or target == index["current"]
                else published_revisions(destination, policy, index, library),
                card_lineage=diagnostics["card_lineage"] if diagnostics is not None else None,
            )
            confirm_policy(policy_file, policy)
            if action in ("dry_run", "inspect"):
                previous = {}
                if old is not None:
                    previous = {s["entry_id"]: s["digest"] for s in old["sources"]}
                current = {s["entry_id"]: s["digest"] for s in library["sources"]}
                base = {
                    **summary("inspected" if action == "inspect" else "checked", library),
                    "added": len(current.keys() - previous.keys()),
                    "removed": len(previous.keys() - current.keys()),
                    "changed": sum(previous[k] != current[k] for k in current.keys() & previous.keys()),
                    "known_version": target in index["versions"],
                }
                if action == "inspect" or multi_batch:
                    base.update(
                        batches=diagnostics["batches"],
                        sources=diagnostics["sources"],
                        duplicates=diagnostics["duplicates"],
                        upgraded=diagnostics["upgraded"],
                        conflicts=diagnostics["conflicts"],
                        missing_study_scope=diagnostics["missing_study_scope"],
                        readiness=diagnostics["readiness"],
                    )
                return base
            check(action == "rollback" or target not in index["versions"]
                  or target == index["current"], "use_rollback")
            return commit(destination, library, index, policy_file, policy, directory)
        except FAILURES as exc:
            if mutate:
                reason = reason_for(exc)
                if policy is not None and reason not in CLOSED:
                    # A failed conversion can race a grant change too.
                    try:
                        confirm_policy(policy_file, policy)
                    except Problem as auth:
                        record_failure(destination, signal, auth.reason, directory, policy_file, policy)
                        raise auth from None
                record_failure(destination, signal, reason, directory, policy_file, policy)
            raise


def inspect_batches(manifests, policy_file, *, destination=None):
    raw_batches, _ = raw_manifest_inputs(None, (
        [manifests] if isinstance(manifests, Path) else list(manifests)
    ))
    if destination is not None:
        return manage(destination, policy_file, manifests=raw_batches, action="inspect")
    require(all(batch_root_for(p) != policy_file.parent for p in raw_batches))
    policy = authorize(policy_file)
    batch_manifests = [resolve_batch_manifest(p) for p in raw_batches]
    require(all(m.parent != policy_file.parent for m in batch_manifests))
    library, _, _, diagnostics = compile_batches(batch_manifests, policy)
    confirm_policy(policy_file, policy)
    return {
        **summary("inspected", library),
        "batches": diagnostics["batches"],
        "sources": diagnostics["sources"],
        "duplicates": diagnostics["duplicates"],
        "upgraded": diagnostics["upgraded"],
        "conflicts": diagnostics["conflicts"],
        "missing_study_scope": diagnostics["missing_study_scope"],
        "readiness": diagnostics["readiness"],
    }


def export_typed(manifest, destination, policy_file):
    raw_batches, multi_batch = raw_manifest_inputs(manifest, None)
    require(destination.parent != policy_file.parent)
    require(all(batch_root_for(p) not in (destination.parent, policy_file.parent)
                for p in raw_batches))
    policy = authorize(policy_file)
    batch_manifests = [resolve_batch_manifest(p) for p in raw_batches]
    require(all(m.parent not in (destination.parent, policy_file.parent) for m in batch_manifests))
    if not multi_batch:
        data, tables, _ = compile_sources(batch_manifests[0], policy, typed_output=True)
    else:
        data, tables, _, _ = compile_batches(batch_manifests, policy, typed_output=True)
    require(tables)
    body = canonical({"schema": "library-values.v1", "valid_until": policy[0],
                      "library": key_for(data), "tables": tables})
    check(len(body) <= LIMIT, "limit_exceeded")
    with directory_lock(destination.parent):
        confirm_policy(policy_file, policy)
        require(not destination.exists() and not destination.is_symlink())
        try:
            atomic(destination, body)
            confirm_policy(policy_file, policy)
        except FAILURES:
            if destination.exists() and read(destination) == body:
                destination.unlink()
                sync_directory(destination.parent)
            raise
    return {"state": "exported", "tables": len(tables)}


def is_batch_target(target):
    require(isinstance(target, Path) and target.is_absolute() and not target.is_symlink())
    if not target.exists():
        return False
    info = target.lstat()
    if stat.S_ISDIR(info.st_mode):
        return True
    if any(fn(target).exists() for fn in (history, permit, marker)):
        return False
    payload = decode(read(target))
    return isinstance(payload, dict) and payload.get("schema") == "library-sources.v2"


class PrivateParser(argparse.ArgumentParser):
    def error(self, message):
        raise Problem("invalid_arguments")


def run(argv):
    parser = PrivateParser(description=__doc__, prog="research-library", allow_abbrev=False)
    choices = parser.add_mutually_exclusive_group()
    for action in ("dry-run", "publish", "verify", "revoke", "typed", "inspect-batches"):
        choices.add_argument("--" + action, action="store_true")
    choices.add_argument("--rollback", metavar="VERSION")
    choices.add_argument("--verify-archive", metavar="ZIP", type=Path)
    parser.add_argument("--merge-batch", action="append", default=[], type=Path, metavar="BATCH")
    parser.add_argument("--policy", type=Path)
    parser.add_argument("--sha256-file", type=Path)
    parser.add_argument("paths", nargs="*", type=Path, metavar="PATH")
    args = parser.parse_intermixed_args(argv)
    if args.verify_archive:
        require(args.sha256_file and not args.paths and not args.policy and not args.merge_batch)
        return verify_archive(args.verify_archive, read(args.sha256_file, 128).decode().strip())
    require(not args.sha256_file)
    if args.revoke:
        require(not args.merge_batch)
        destination, = args.paths
        require(not args.policy)
        with directory_lock(destination.parent) as directory:
            return revoke(destination, directory)
    if args.verify or args.rollback is not None:
        require(not args.merge_batch)
        destination, = args.paths
        require(args.policy)
        return manage(destination, args.policy, action="verify" if args.verify else "rollback",
                      target=args.rollback)
    if args.inspect_batches:
        require(args.policy)
        destination = None
        positional = list(args.paths)
        if positional and not is_batch_target(positional[-1]):
            destination = positional.pop()
        batches = [*positional, *args.merge_batch]
        require(batches)
        return inspect_batches(batches, args.policy, destination=destination)
    if args.merge_batch or len(args.paths) > 2:
        require(args.policy and (args.publish or args.dry_run or args.typed))
        require(len(args.paths) >= 1)
        destination = args.paths[-1]
        batches = [*args.paths[:-1], *args.merge_batch]
        require(batches)
        if args.typed:
            return export_typed(batches, destination, args.policy)
        return manage(destination, args.policy, manifests=batches,
                      action="publish" if args.publish else "dry_run")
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
        result = run(sys.argv[1:])
        print(json.dumps(result))
        if result["state"] == "published_pending_recovery":
            sys.exit(2)
    except FAILURES as err:
        payload = {"state": "blocked", "reason": reason_for(err)}
        if isinstance(err, BatchConflict):
            payload["conflicts"] = [
                {k: v for k, v in item.items() if not k.endswith("_digest")}
                for item in err.conflicts
            ]
        print(json.dumps(payload), file=sys.stderr)
        sys.exit(1)
