"""Synthetic fault injection across the private publisher's trust and commit boundaries."""
from contextlib import contextmanager
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

from test_research_library_sources import example, lib, load, paragraph, save


def edit(path, change):
    data = load(path)
    change(data)
    return save(path, data)


@contextmanager
def fixture():
    with TemporaryDirectory() as directory:
        source, dest, grant = example(Path(directory))

        def run(action="publish", target=None):
            manifest = source if action in ("publish", "dry_run") else None
            return lib.manage(dest, grant, manifest=manifest, action=action, target=target)["state"]

        yield source, dest, grant, run


def card(source, version):
    edit(source, lambda data: data["cards"][0].update(version=version))


def version_files(dest):
    return {f.stem for f in lib.history(dest).glob("*.json") if len(f.stem) == 64}


class AuthorizationTests(unittest.TestCase):
    def test_duplicates_reject_including_denied_first_and_other_parents(self):
        for first, second in ((False, True), (True, False), (False, False), (True, True)):
            for parent in ("folder", "another"):
                with self.subTest(first=first, second=second, parent=parent), fixture() as (_, d, p, run):
                    grant = load(p)
                    rule = grant["sources"][0]
                    rule["display"] = first
                    grant["sources"].append({**rule, "parent_id": parent, "display": second})
                    save(p, grant)
                    for action in ("dry_run", "publish"):
                        with self.assertRaisesRegex(lib.Problem, "access_unavailable"):
                            run(action)
                    self.assertEqual(lib.status_signal(d), "access_unavailable")
                    self.assertFalse(d.exists())

    def test_narrow_before_import_and_never_extend_on_failure(self):
        with fixture() as (m, d, p, run):
            run()
            before = lib.catalog(d)
            deadline = "2098-01-01T00:00:00Z"
            edit(p, lambda g: g.update(valid_until=deadline))
            original = lib.compile_sources

            def narrowed(*args, **kwargs):
                self.assertEqual(load(d)["valid_until"], deadline)
                return original(*args, **kwargs)

            (m.parent / "原表.json").write_bytes(b"incomplete")
            for until in (deadline, "2099-01-01T00:00:00Z"):
                edit(p, lambda g: g.update(valid_until=until))
                with patch.object(lib, "compile_sources", narrowed):
                    with self.assertRaisesRegex(lib.Problem, "source_changed"):
                        run()
                self.assertEqual(load(d)["valid_until"], deadline)
                self.assertEqual(run("verify"), "source_changed")
                self.assertEqual(before, lib.catalog(d))

    def test_permission_errors_are_closed_before_during_and_after_source_failure(self):
        for damage in ("missing", "corrupt", "large", "expired", "revoked", "shorter"):
            for moment in ("before", "after", "conversion_error"):
                if moment == "before" and damage == "shorter":
                    continue
                with self.subTest(damage=damage, moment=moment), fixture() as (_, d, p, run):
                    run()
                    original = lib.compile_sources

                    def change():
                        if damage == "missing":
                            p.unlink()
                        elif damage == "corrupt":
                            p.write_bytes(b"{}")
                        elif damage == "large":
                            p.write_bytes(b" " * (lib.LIMIT + 1))
                        elif damage == "expired":
                            edit(p, lambda g: g.update(valid_until="2001-01-01T00:00:00Z"))
                        elif damage == "revoked":
                            edit(p, lambda g: g["sources"][1].update(display=False))
                        else:
                            edit(p, lambda g: g.update(valid_until="2098-01-01T00:00:00Z"))

                    def converting(*args, **kwargs):
                        output = original(*args, **kwargs)
                        change()
                        if moment == "conversion_error":
                            raise ValueError("synthetic failure")
                        return output

                    if moment == "before":
                        change()
                    with patch.object(lib, "compile_sources", converting):
                        with self.assertRaisesRegex(lib.Problem, "access_"):
                            run()
                    self.assertIn(lib.status_signal(d), lib.CLOSED)
                    if damage in ("expired", "revoked"):
                        self.assertFalse(d.exists())
                        self.assertFalse(version_files(d))
                    else:
                        self.assertEqual(lib.status_signal(d), "access_unavailable")

    def test_status_and_parser_do_not_print_arbitrary_input(self):
        with fixture() as (_, d, p, run):
            run()
            token = "SYNTHETIC_DIAGNOSTIC"
            for status in ({"reason": token}, {"reason": "source_changed", "detail": token},
                           {"reason": [token]}, {"unknown": token}):
                save(lib.marker(d), status)
                command = ["--verify", str(d), "--policy", str(p)]
                for args in (command, [f"--unknown={token}"], [*command, token], ["--publ", token],
                             ["--verify", "--publish", token]):
                    check = subprocess.run([sys.executable, "-IB", lib.__file__, *args],
                                           text=True, capture_output=True)
                    self.assertEqual(check.returncode, 1)
                    self.assertFalse(check.stdout)
                    self.assertNotIn(token, check.stderr)
                    self.assertNotIn(str(d), check.stderr)
                    self.assertIn(json.loads(check.stderr)["reason"],
                                  ("invalid_arguments", "invalid_export", "status_unavailable"))

    def test_derivation_withdrawn_before_readback_leaves_no_typed_copy(self):
        with fixture() as (m, d, p, _):
            output = d.parent.parent / "analysis" / "values.json"
            edit(p, lambda grant: grant["sources"][1].update(derive=True))
            atomic = lib.atomic

            def withdraw(path, raw):
                atomic(path, raw)
                edit(p, lambda grant: grant["sources"][1].update(derive=False))

            with patch.object(lib, "atomic", withdraw):
                with self.assertRaisesRegex(lib.Problem, "access_unavailable"):
                    lib.export_typed(m, output, p)
            self.assertFalse(output.exists())


class HistoryTests(unittest.TestCase):
    def test_missing_damaged_or_truncated_catalog_never_resets_revision_or_exposes_scope(self):
        for defect in ("missing", "invalid", "cards", "scopes", "extra", "archive"):
            with self.subTest(defect=defect), fixture() as (m, d, p, run):
                run()
                before = d.read_bytes()
                root = lib.history(d)
                index = root / "index.json"
                if defect == "missing":
                    index.unlink()
                elif defect == "invalid":
                    index.write_bytes(b"{}")
                    edit(p, lambda grant: grant["sources"][1].update(display=False))
                elif defect == "extra":
                    save(root / ("f"*64 + ".json"), {})
                elif defect == "archive":
                    (root / (lib.catalog(d)["current"] + ".json")).unlink()
                else:
                    edit(index, lambda data: data[defect].clear())
                edit(m, lambda data: data["cards"][0].update(formula="changed without version"))
                for operation in ("dry_run", "publish", "verify"):
                    with self.assertRaisesRegex(lib.Problem, "catalog_unavailable"):
                        run(operation)
                self.assertEqual(before, d.read_bytes())
                self.assertEqual(lib.status_signal(d), "catalog_unavailable")

    def test_older_card_requires_explicit_rollback_then_exact_replay_works(self):
        with fixture() as (m, d, _, run):
            original = m.read_bytes()
            run()
            first = lib.catalog(d)["current"]
            card(m, 2)
            run()
            m.write_bytes(original)
            edit(m, lambda data: data.update(as_of="2025-03-12"))
            for operation in ("dry_run", "publish"):
                with self.assertRaisesRegex(lib.Problem, "revision_conflict"):
                    run(operation)
            self.assertEqual(load(d)["cards"][0]["version"], 2)
            self.assertEqual(run("rollback", first), "published")
            with self.assertRaisesRegex(lib.Problem, "revision_conflict"):
                run()
            m.write_bytes(original)
            self.assertEqual(run(), "unchanged")
            self.assertEqual(load(d)["cards"][0]["version"], 1)

    def test_historical_metadata_is_immutable_including_well_formed_tampering(self):
        with fixture() as (m, d, _, run):
            run()
            first = lib.catalog(d)["current"]
            old = lib.history(d) / f"{first}.json"
            card(m, 2)
            run()
            second = d.read_bytes()
            for field, value in (("published_at", "not-a-date"), ("published_at", "2000-01-01T00:00:00Z"),
                                 ("valid_until", "2097-01-01T00:00:00Z")):
                edit(old, lambda data: data.update({field: value}))
                with self.assertRaisesRegex(lib.Problem, "history_corrupt"):
                    run("rollback", first)
                self.assertEqual(d.read_bytes(), second)
                self.assertEqual(run("verify"), "history_corrupt")

    def test_replace_and_directory_sync_failures_report_the_actual_commit_point(self):
        for operation, count in (("replace", 4), ("sync", 5)):
            for step in range(1, count+1):
                for failure in (OSError, SystemExit):
                    with (self.subTest(operation=operation, step=step, failure=failure),
                          fixture() as (m, d, _, run)):
                        run()
                        original = d.read_bytes()
                        card(m, 2)
                        obj, function = (lib.os, "replace") if operation == "replace" else (lib, "sync_directory")
                        execute = getattr(obj, function)
                        calls = 0

                        def interrupt(*args):
                            nonlocal calls
                            calls += 1
                            if calls == step:
                                raise failure("interrupted")
                            execute(*args)

                        with patch.object(obj, function, interrupt):
                            if failure is SystemExit:
                                with self.assertRaises(SystemExit):
                                    run()
                            elif step <= 3:
                                with self.assertRaises(lib.PublicationError):
                                    run()
                                self.assertEqual(d.read_bytes(), original)
                                self.assertEqual(lib.status_signal(d), "publication_failed")
                            else:
                                self.assertEqual(run(), "published_pending_recovery")
                                self.assertEqual(load(d)["cards"][0]["version"], 2)
                                self.assertEqual(lib.status_signal(d), "publication_pending")
                        self.assertGreaterEqual(calls, step)
                        self.assertIn(run(), {"published", "unchanged"})
                        self.assertEqual(run("verify"), "verified")
                        self.assertEqual(len(version_files(d)), 2)
                        self.assertFalse((lib.history(d) / "next.json").exists())
                        self.assertEqual(load(d)["cards"][0]["version"], 2)

    def test_uncommitted_new_scope_is_removed_before_retry_with_old_grant(self):
        for failure in (OSError, SystemExit):
            with self.subTest(failure=failure), fixture() as (m, d, p, run):
                run()
                sheet = m.parent / "原表.json"
                original = {path: path.read_bytes() for path in (m, sheet, p)}
                card(m, 2)
                sha = edit(sheet, lambda table: table.update(file_id="other"))
                edit(m, lambda data: data["sources"][1].update(file_id="other", sha256=sha))
                edit(p, lambda grant: grant["sources"].append({**grant["sources"][1], "file_id": "other"}))
                # A new scope may not take over the old table entry IDs.
                with self.assertRaises(lib.BatchConflict):
                    run("dry_run")
                data = load(m)
                for view in data["sources"][1]["views"]:
                    view["id"] = "new-" + view["id"]
                data["cards"][0]["tables"] = [view["id"] for view in data["sources"][1]["views"]]
                save(m, data)
                move = lib.os.replace

                def interrupt(tmp, path):
                    if path == d:
                        raise failure("interrupted")
                    move(tmp, path)

                with patch.object(lib.os, "replace", interrupt), self.assertRaises(failure):
                    run()
                for path, raw in original.items():
                    path.write_bytes(raw)
                card(m, 2)
                self.assertEqual(run(), "published")
                index = lib.catalog(d)
                self.assertEqual(version_files(d), set(index["versions"]))
                self.assertEqual(len(index["scopes"]), 2)
                self.assertEqual(len(index["versions"]), 2)


class ProjectionTests(unittest.TestCase):
    def test_typed_zero_is_never_an_empty_marker(self):
        with fixture() as (m, d, p, run):
            edit(p, lambda grant: grant["sources"][1].update(derive=True))
            output = d.parent.parent / "analysis" / "values.json"
            for idx, suffix in ((1, "%"), (2, "")):
                for zero in ("0", "0.000", "-0.0", "+0.0", "0,000.00"):
                    data = load(m)
                    spec = data["sources"][1]
                    token = zero + suffix
                    spec["views"][0]["columns"][idx]["missing"] = ["", "N/A", token]
                    spec["sha256"] = edit(m.parent / "原表.json",
                                          lambda grid: grid["values"][4].__setitem__(idx+1, token))
                    save(m, data)
                    with self.assertRaises(ValueError):
                        run()
                    with self.assertRaises(ValueError):
                        lib.export_typed(m, output, p)
                    self.assertFalse(output.exists())
                    spec["views"][0]["columns"][idx]["missing"] = ["", "N/A"]
                    save(m, data)
                    _, rows, _ = lib.compile_sources(m, lib.authorize(p), typed_output=True)
                    self.assertIsNotNone(rows[0]["rows"][0][idx])

    def test_zone_rules_reject_machine_aliases(self):
        with fixture() as (m, _, _, run):
            for zone in ("UTC", "Etc/UTC", "America/New_York", "Asia/Shanghai"):
                edit(m, lambda data: data["sources"][1]["views"][0]["columns"][0].update(zone=zone))
                self.assertEqual(run("dry_run"), "checked")
            for zone in ("localtime", "posix/America/New_York", "right/UTC", "US/Eastern"):
                edit(m, lambda data: data["sources"][1]["views"][0]["columns"][0].update(zone=zone))
                with self.assertRaises(ValueError):
                    run("dry_run")

    def test_v2_preserves_titles_and_quarantines_unrepresentable_tables(self):
        with fixture() as (m, d, _, run):
            doc = m.parent / "文章.json"
            original = load(doc)["body"]["content"]
            headings = [paragraph("Original title", "TITLE"), paragraph("Parent", "HEADING_1"),
                        paragraph("Child", "HEADING_2")]
            table = next(node for node in original if "table" in node)
            content = [*headings, paragraph("Text"), table, paragraph("Ending", "HEADING_1")]

            def replace(blocks):
                sha = edit(doc, lambda article: article["body"].update(content=blocks))
                edit(m, lambda data: data["sources"][0].update(sha256=sha))

            replace(content)
            run()
            old = d.read_bytes()
            first, final = load(d)["documents"][0]["sections"]
            self.assertEqual(first["heading"], "Original title\nParent\nChild")
            self.assertEqual(first["body"], "Text")
            self.assertEqual(first["table"], [["Question"], ["Timing"]])
            self.assertEqual(final["body"], "Ending")
            card(m, 2)
            for bad in ("text", [table], [], [{"paragraph": {"elements": "text"}}]):
                nested = {"table": {"tableRows": [{"tableCells": [{"content": [paragraph("Head")]}]},
                                                   {"tableCells": [{"content": bad}]}]}}
                replace([paragraph("Text"), nested])
                with self.assertRaises((ValueError, TypeError)):
                    run()
                self.assertEqual(d.read_bytes(), old)

    def test_legacy_verification_compares_json_types(self):
        with fixture() as (m, _, _, _):
            save(m, {"as_of": "2025-01-02", "documents": [], "tables": []})
            sample = lib.decode(lib.pack(m))
            for version in (1, True, 1.0, 2):
                saved = lib.canonical({**sample, "version": version})
                archive = m.parent / "reading.zip"
                with ZipFile(archive, "w") as package:
                    receipts = []
                    for name, raw in (("library.json", saved), ("source/manifest.json", m.read_bytes())):
                        package.writestr("reading/" + name, raw)
                        receipts.append(f"{sha256(raw).hexdigest()}  {name}")
                    package.writestr("reading/files.sha256", "\n".join(receipts))
                archive.chmod(0o600)
                receipt = sha256(archive.read_bytes()).hexdigest()
                if type(version) is int and version == 1:
                    self.assertEqual(lib.verify_archive(archive, receipt)["state"], "archive_verified")
                else:
                    with self.assertRaisesRegex(lib.Problem, "archive_mismatch"):
                        lib.verify_archive(archive, receipt)
