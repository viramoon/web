"""Synthetic offline exports for Python and Rust contract checks. No provider access."""
import copy
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import stat
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile, ZipInfo

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts import research_library as lib  # noqa: E402


def save(path, value):
    path.touch(mode=0o600, exist_ok=True)
    path.write_bytes(lib.canonical(value))
    return lib.digest(value)


def load(path):
    return json.loads(path.read_bytes())


def column(name, kind="text", unit="text"):
    return {"name": name, "label": name, "kind": kind, "unit": unit,
            "zone": "America/New_York", "missing": ["", "N/A"]}


def paragraph(text, style="NORMAL_TEXT"):
    return {"paragraph": {
        "paragraphStyle": {"namedStyleType": style},
        "elements": [{"textRun": {"content": text + "\n"}}],
    }}


def example(root):
    """Create a private example and return (manifest, destination, access)."""
    for name in ("authorized", "exports", "published", "analysis"):
        (root / name).mkdir(mode=0o700)
    input_dir = root / "exports"
    policy = root / "authorized" / "access.json"
    doc = {"parent_id": "folder", "file_id": "document", "tab": "t.0"}
    grid = {"parent_id": "folder", "file_id": "book", "gid": 901}
    save(policy, {"schema": "library-access.v1", "valid_until": "2099-03-04T00:00:00Z",
                  "sources": [{**s, "display": True, "derive": False} for s in [doc, grid]]})
    article = {**doc, "title": "示例", "observed_revision": "r1", "body": {"content": [
        paragraph("Heading", "HEADING_1"), paragraph("Plain <script> is data."),
        {"table": {"tableRows": [
            {"tableCells": [{"content": [paragraph(value)]}]} for value in ("Question", "Timing")
        ]}}, paragraph("Footnote"),
    ]}}
    sheet = {**grid, "title": "示例", "observed_revision": "r2", "values": [
        [], ["Read before use"], [], [None, "Date", "Rate", "Value", "ID", "Text"],
        [None, "2025-03-09", "7.500%", "1,000.00000000000000001", "9007199254740993", "=EXP(1)"],
        [None, "2025-03-10", "N/A", "-2.0", "08"], [], ["Guide"], ["First note"],
    ]}
    study = {"research_id": "sample-study", "version": 1, "template": "prediction-audit-v1",
             "documents": ["article"], "tables": ["records", "notes"], "as_of_ns": "1111111111111111111",
             "hypothesis": "Does direction persist?", "counterexamples": ["Delayed feed"],
             "formula": "hits / settled", "baseline": "previous direction", "cost_bps": "0.0500",
             "data_gaps": ["out of sample"], "status": "awaiting_data", "calendar": "XNYS",
             "cutoffs": "split before testing", "freeze_rule": "lock before holdout"}
    sources = [
        {**doc, "revision": "r1", "cutoff_ns": "1111111111111111110", "kind": "kol",
         "input": "文章.json", "sha256": save(input_dir / "文章.json", article),
         "views": [{"id": "article", "title": "示例", "role": "body"}]},
        {**grid, "revision": "r2", "cutoff_ns": "1111111111111111111", "kind": "kol",
         "input": "原表.json", "sha256": save(input_dir / "原表.json", sheet),
         "views": [
             {"id": "records", "title": "示例", "description": "The first region.", "role": "data",
              "first_column": 2, "header_row": 4, "first_row": 5, "last_row": 6,
              "date_column": "Date", "columns": [
                  column("Date", "date", "day"), column("Rate", "percent", "%"),
                  column("Value", "decimal", "points"), column("ID", "identifier"), column("Text")]},
             {"id": "notes", "title": "Guide", "description": "", "role": "guide",
              "first_column": 1, "header_row": 8, "first_row": 9, "last_row": 9,
              "columns": [column("Guide")]},
         ]},
    ]
    manifest = input_dir / "manifest.json"
    save(manifest, {"schema": "library-sources.v2", "target_version": 2, "as_of": "2025-03-11",
                    "sources": sources, "cards": [study]})
    return manifest, root / "published" / "library.json", policy


class SourcesTest(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.manifest, self.output, self.access = example(self.root)
        self.sheet = self.manifest.parent / "原表.json"

    def issue(self, flag="--publish", *extra):
        paths = [self.manifest, self.output] if flag in ("--publish", "--dry-run") else [self.output]
        return lib.run([flag, *extra, *map(str, paths), "--policy", str(self.access)])

    def test_dry_run_and_reorder_are_idempotent(self):
        self.assertEqual(self.issue("--dry-run"), {
            "state": "checked", "documents": 1, "tables": 2, "rows": 3, "cards": 1,
            "added": 3, "changed": 0, "removed": 0, "known_version": False,
        })
        self.assertEqual(list(self.output.parent.iterdir()), [])
        self.issue()
        stamp = self.output.stat().st_mtime_ns
        snapshot = load(self.output)
        self.assertEqual(snapshot["documents"][0]["sections"][0]["table"], [["Question"], ["Timing"]])
        self.assertEqual(snapshot["documents"][0]["sections"][1]["body"], "Footnote")
        self.assertTrue(snapshot["documents"][0]["source_url"].endswith("edit?tab=t.0"))
        rows = next(t for t in snapshot["tables"] if t["id"] == "records")["rows"]
        self.assertEqual(rows[0][1:], ["7.500%", "1,000.00000000000000001", "9007199254740993", "=EXP(1)"])
        self.assertEqual(rows[1][-1], "")
        self.assertEqual(next(s for s in snapshot["sources"] if s["entry_id"] == "records")["locator"],
                         "B5:F6@4")
        data = load(self.manifest)
        data["sources"][1]["views"].reverse()
        data["sources"].reverse()
        save(self.manifest, data)
        self.assertEqual(self.issue()["state"], "unchanged")
        self.assertEqual(self.output.stat().st_mtime_ns, stamp)
        self.assertEqual(self.issue("--verify")["state"], "verified")
        self.assertEqual(len(lib.catalog(self.output)["versions"]), 1)
        self.assertEqual(self.output.stat().st_mode & 0o777, 0o600)

    def test_invalid_refresh_keeps_bytes_and_records_reason(self):
        self.issue()
        original = self.output.read_bytes()
        self.sheet.write_bytes(b"opaque source bytes")
        with self.assertRaisesRegex(lib.Problem, "source_changed"):
            self.issue("--dry-run")
        self.assertFalse(lib.marker(self.output).exists())
        with self.assertRaisesRegex(lib.Problem, "source_changed"):
            self.issue()
        self.assertEqual(self.output.read_bytes(), original)
        self.assertEqual(lib.status_signal(self.output), "source_changed")
        self.assertEqual(self.issue("--verify")["state"], "source_changed")
        self.assertNotIn(b"opaque", lib.marker(self.output).read_bytes())

    def test_incremental_refresh_rechecks_bytes_but_reuses_unchanged_selections(self):
        self.issue()
        with patch.object(lib, "source_items", side_effect=AssertionError("unchanged source")):
            self.assertEqual(self.issue()["state"], "unchanged")
        data = load(self.manifest)
        data["cards"][0]["version"] = 2
        data["sources"][0]["views"][0]["title"] = "new title"
        save(self.manifest, data)
        with self.assertRaises(lib.BatchConflict):
            self.issue("--dry-run")
        doc = self.manifest.parent / data["sources"][0]["input"]
        updated = {**load(doc), "observed_revision": "r2"}
        data["sources"][0].update(revision="r2", sha256=save(doc, updated))
        save(self.manifest, data)
        with patch.object(lib, "source_items", wraps=lib.source_items) as imported:
            self.assertEqual(self.issue()["state"], "published")
            self.assertEqual(imported.call_count, 1)
            self.assertEqual(imported.call_args.args[0]["file_id"], "document")

    def test_competing_publishers_create_one_version(self):
        with ThreadPoolExecutor(max_workers=2) as workers:
            states = list(workers.map(lambda _: self.issue()["state"], range(2)))
        self.assertCountEqual(states, ["published", "unchanged"])
        self.assertEqual(len(lib.catalog(self.output)["versions"]), 1)
        self.assertEqual(self.issue("--verify")["state"], "verified")

    def test_crash_after_replacing_file_recovers_staged_catalog(self):
        self.issue()
        data = load(self.manifest)
        data["cards"][0].update(version=2, hypothesis="a separate revision")
        save(self.manifest, data)
        move = lib.os.replace

        def interrupted(tmp, path):
            if Path(path).name == "index.json":
                raise SystemExit(42)
            move(tmp, path)
        with patch.object(lib.os, "replace", interrupted), self.assertRaises(SystemExit):
            self.issue()
        self.assertTrue((lib.history(self.output) / "next.json").exists())
        self.assertEqual(self.issue("--verify")["state"], "verified")
        self.assertEqual(self.issue()["state"], "unchanged")
        self.assertFalse((lib.history(self.output) / "next.json").exists())
        self.assertEqual(len(lib.catalog(self.output)["versions"]), 2)

    def test_interrupted_copy_keeps_previous_verified_catalog(self):
        self.issue()
        before = lib.catalog(self.output)["current"]
        data = load(self.manifest)
        data["cards"][0].update(version=2, formula="alternative")
        save(self.manifest, data)
        move = lib.os.replace

        def interrupted(tmp, path):
            if path == self.output:
                raise OSError("no space")
            move(tmp, path)
        with patch.object(lib.os, "replace", interrupted), self.assertRaises(OSError):
            self.issue()
        self.assertEqual(lib.catalog(self.output)["current"], before)
        self.assertEqual(self.issue("--verify")["state"], "publication_failed")
        self.assertEqual(self.issue()["state"], "published")
        self.assertEqual(self.issue("--verify")["state"], "verified")

    def test_revision_change_conflict_and_verified_rollback(self):
        self.issue()
        old = self.output.read_bytes()
        key = lib.catalog(self.output)["current"]
        data = load(self.manifest)
        sheet = load(self.sheet)
        sheet["title"] = "renamed"
        sheet["observed_revision"] = "r3"
        data["sources"][1].update(revision="r3", sha256=save(self.sheet, sheet))
        save(self.manifest, data)
        with self.assertRaisesRegex(lib.Problem, "revision_conflict"):
            self.issue()
        self.assertEqual(self.output.read_bytes(), old)
        data["cards"][0]["version"] = 2
        save(self.manifest, data)
        self.assertEqual(self.issue("--dry-run")["changed"], 2)
        self.issue()
        newer = load(self.output)
        self.assertNotEqual(json.loads(old)["cards"][0]["card_digest"], newer["cards"][0]["card_digest"])
        self.assertEqual(len(lib.catalog(self.output)["versions"]), 2)
        self.assertFalse(lib.marker(self.output).exists())
        new_key = lib.catalog(self.output)["current"]
        self.issue("--rollback", key)
        self.assertEqual(self.output.read_bytes(), old)
        self.assertEqual(self.issue("--verify")["state"], "verified")
        with self.assertRaisesRegex(lib.Problem, "use_rollback"):
            self.issue()
        newer["cards"][0]["hypothesis"] = "forged"
        save(lib.history(self.output) / f"{new_key}.json", newer)
        with self.assertRaisesRegex(lib.Problem, "history_corrupt"):
            self.issue("--rollback", new_key)
        self.assertEqual(self.output.read_bytes(), old)

    def test_derive_requires_its_own_permission_and_preserves_decimal(self):
        typed = self.root / "analysis" / "values.json"
        args = ["--typed", str(self.manifest), str(typed), "--policy", str(self.access)]
        with self.assertRaisesRegex(lib.Problem, "derivation_denied"):
            lib.run(args)
        self.assertFalse(typed.exists())
        policy = load(self.access)
        policy["sources"][1]["derive"] = True
        save(self.access, policy)
        self.assertEqual(lib.run(args)["tables"], 1)
        data = load(typed)["tables"][0]
        self.assertEqual(data["rows"][0][1:], ["7.500", "1000.00000000000000001",
                                               "9007199254740993", "=EXP(1)"])
        self.assertIsNone(data["rows"][1][1])
        self.assertEqual(data["source"]["columns"][1]["unit"], "%")
        self.assertFalse(self.output.exists())
        with self.assertRaises(ValueError):
            lib.run(args)

    def test_revoke_before_missing_source_and_cache_removal(self):
        self.issue()
        token = lib.catalog(self.output)["current"]
        self.sheet.unlink()
        policy = load(self.access)
        policy["sources"][1]["display"] = False
        save(self.access, policy)
        with self.assertRaisesRegex(lib.Problem, "access_denied"):
            self.issue()
        self.assertFalse(self.output.exists())
        self.assertEqual(lib.status_signal(self.output), "revoked")
        self.assertEqual(list(lib.history(self.output).iterdir()), [])
        with self.assertRaisesRegex(lib.Problem, "access_denied"):
            self.issue("--rollback", token)
        self.assertTrue(self.manifest.exists())
        self.assertTrue(self.access.exists())

    def test_invalid_policy_fails_closed_and_dry_run_does_not_revoke(self):
        self.issue()
        self.access.write_text('{"schema":"unknown"}')
        with self.assertRaisesRegex(lib.Problem, "access_unavailable"):
            self.issue()
        self.assertEqual(lib.status_signal(self.output), "access_unavailable")
        self.assertTrue(self.output.exists())
        self.access.write_text('{"schema":"library-access.v1","valid_until":"2000-01-01T00:00:00Z","sources":[]}')
        with self.assertRaisesRegex(lib.Problem, "access_expired"):
            self.issue("--dry-run")
        self.assertTrue(self.output.exists())
        with self.assertRaisesRegex(lib.Problem, "access_expired"):
            self.issue()
        self.assertFalse(self.output.exists())
        self.assertEqual(lib.run(["--revoke", str(self.output)]), {"state": "revoked"})

    def test_invalid_inputs_and_capacity(self):
        original = load(self.manifest)
        for edit in [
            lambda m: m["sources"].append(m["sources"][1]),
            lambda m: m["sources"][1]["views"].append(copy.deepcopy(m["sources"][1]["views"][0])),
            lambda m: m["sources"][1].update(input="../原表.json"),
            lambda m: m["sources"][1].update(gid=True),
            lambda m: m["sources"][1].update(parent_id="wrong"),
            lambda m: m["sources"][1]["views"][0].update(last_row=22000),
            lambda m: m["sources"][1]["views"][0].update(header_row=1),
            lambda m: m["sources"][1]["views"][0]["columns"][0].update(zone=""),
            lambda m: m["sources"][1]["views"][0]["columns"].extend([column("x")] * 49),
            lambda m: m["cards"][0].update(command="do nothing"),
            lambda m: m["cards"][0].update(status="reviewed"),
            lambda m: m["cards"][0].update(tables=["article"]),
            lambda m: m["cards"][0].update(as_of_ns="1111111111111111110"),
            lambda m: m["cards"][0].update(as_of_ns=1111111111111111111),
            lambda m: m["cards"][0].update(version=True),
            lambda m: m["cards"][0].update(cost_bps="0.00000000000000001"),
            lambda m: m["cards"][0].update(template="run-script"),
        ]:
            with self.subTest(edit=edit):
                data = copy.deepcopy(original)
                edit(data)
                save(self.manifest, data)
                with self.assertRaises((ValueError, TypeError)):
                    self.issue()
                self.assertFalse(self.output.exists())
        self.manifest.write_bytes(b'{"a":1,"a":2}')
        with self.assertRaises(ValueError):
            self.issue()
        self.manifest.write_bytes(b"x" * (lib.LIMIT + 1))
        with self.assertRaisesRegex(lib.Problem, "limit_exceeded"):
            self.issue()

    def test_changed_identity_is_quarantined_even_with_matching_transport_digest(self):
        data = load(self.manifest)
        sheet = load(self.sheet)
        sheet["gid"] += 1
        data["sources"][1]["sha256"] = save(self.sheet, sheet)
        save(self.manifest, data)
        with self.assertRaisesRegex(lib.Problem, "source_changed"):
            self.issue()
        self.assertFalse(self.output.exists())

    def test_unapproved_new_source_does_not_revoke_approved_history(self):
        self.issue()
        old = self.output.read_bytes()
        data = load(self.manifest)
        data["sources"][1]["parent_id"] = "ambiguous"
        save(self.manifest, data)
        self.sheet.unlink()
        with self.assertRaisesRegex(lib.Problem, "source_changed"):
            self.issue()
        self.assertEqual(old, self.output.read_bytes())
        self.assertEqual(self.issue("--verify")["state"], "source_changed")

    def test_bad_numeric_values_and_duplicate_headers(self):
        data = load(self.manifest)
        sheet = load(self.sheet)
        for value in ["NaN", "1.2e2", "10,10.2", "1.2 ", 12]:
            sheet["values"][4][3] = value
            data["sources"][1]["sha256"] = save(self.sheet, sheet)
            save(self.manifest, data)
            with self.assertRaises(ValueError):
                self.issue()
        sheet["values"][4][3] = "1.0"
        sheet["values"][3][3] = "Rate"
        data["sources"][1]["sha256"] = save(self.sheet, sheet)
        column_spec = data["sources"][1]["views"][0]["columns"][2]
        column_spec.update(label="Rate", name="Rate")
        save(self.manifest, data)
        with self.assertRaises(ValueError):
            self.issue()
        column_spec.update(name="Rate [D]")
        save(self.manifest, data)
        self.issue()

    def test_invalid_permissions_links_and_atomic_interruption(self):
        self.issue()
        before = self.output.read_bytes()
        self.sheet.chmod(0o644)
        with self.assertRaises(ValueError):
            self.issue()
        self.sheet.chmod(0o600)
        copy_path = self.sheet.with_suffix(".hold")
        self.sheet.rename(copy_path)
        self.sheet.symlink_to(copy_path)
        with self.assertRaises(OSError):
            self.issue()
        self.sheet.unlink()
        copy_path.rename(self.sheet)
        data = load(self.manifest)
        data["cards"][0].update(version=2, formula="another version")
        save(self.manifest, data)
        move = lib.os.replace

        def interrupted(tmp, path):
            if path == self.output:
                raise OSError("interrupted")
            move(tmp, path)
        with patch.object(lib.os, "replace", interrupted):
            with self.assertRaises(OSError):
                self.issue()
        self.assertEqual(self.output.read_bytes(), before)
        self.assertEqual(self.issue()["state"], "published")
        self.assertEqual(self.issue("--verify")["state"], "verified")

    def test_isolated_cli_never_prints_paths_or_content(self):
        self.sheet.write_text("private-marker")
        command = [sys.executable, "-I", "-B", str(ROOT / "scripts/research_library.py"), "--publish",
                   str(self.manifest), str(self.output), "--policy", str(self.access)]
        check = subprocess.run(command, cwd=self.root, text=True, capture_output=True)
        self.assertEqual(check.returncode, 1)
        self.assertFalse(check.stdout)
        self.assertEqual(json.loads(check.stderr), {"state": "blocked", "reason": "source_changed"})


class ArchiveTest(unittest.TestCase):
    def test_legacy_zip_is_checked_not_extracted_or_executed(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            target = root / "legacy.zip"
            receipt = root / "checksum"
            source = root / "source"
            source.mkdir()
            manifest = {"as_of": "2025-01-01", "documents": [], "tables": [{
                "id": "values", "title": "Synthetic", "kind": "strategy", "gid": 1,
                "input": "sample.csv", "file_id": "grid", "description": ""}]}
            save(source / "manifest.json", manifest)
            (source / "sample.csv").write_bytes(b"A,B\none,1.2340\n")
            files = {"source/" + p.name: p.read_bytes() for p in source.iterdir()}
            files.update({"library.json": lib.pack(source / "manifest.json"),
                          "index.html": b"<script>throw 1</script>", "run.py": b"raise RuntimeError"})

            def build(*, extra=None, tamper=False):
                checks = "".join(f"{hashlib.sha256(b).hexdigest()}  {key}\n" for key, b in files.items())
                with ZipFile(target, "w") as z:
                    for name, payload in files.items():
                        z.writestr("example/" + name, payload)
                    z.writestr("example/checks.sha256", checks + ("x" if tamper else ""))
                    if extra is not None:
                        z.writestr(extra, "unused")
                target.chmod(0o600)
                receipt.touch(mode=0o600, exist_ok=True)
                receipt.write_text(hashlib.sha256(target.read_bytes()).hexdigest())
                return lib.run(["--verify-archive", str(target), "--sha256-file", str(receipt)])

            self.assertEqual(build()["rows"], 1)
            link = ZipInfo("example/link")
            link.external_attr = (stat.S_IFLNK | 0o777) << 16
            for path in ["../bad", "/bad", "example\\bad", "example/sub/file/deep", link]:
                with self.assertRaises(ValueError):
                    build(extra=path)
            with self.assertRaises(ValueError):
                build(tamper=True)
            files["source/sample.csv"] = b"A,B\none,1.2341\n"
            with self.assertRaisesRegex(lib.Problem, "archive_mismatch"):
                build()


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--sample":
        manifest, output, access = example(Path(sys.argv[2]))
        lib.manage(output, access, manifest=manifest, action="publish")
    else:
        unittest.main()
