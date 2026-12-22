"""Abrupt termination tests use disposable subprocesses, never the runner itself."""
import errno
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_research_library_recovery import card, edit, fixture, lib, load, save  # noqa: E402
from test_research_library_sources import paragraph  # noqa: E402


def stop_at(source, destination, policy, phase):
    """Skip all finally blocks exactly at the specified filesystem operation."""
    move, unlink = os.replace, Path.unlink
    root = lib.history(destination)

    def move_or_stop(path, target):
        if ((phase == "journal" and target == root / "next.json")
                or (phase == "archive" and len(target.stem) == 64)
                or (phase == "reading" and target == destination)
                or (phase == "withdraw_plan" and target == root / "withdrawal.json")
                or (phase == "withdraw_status" and target == lib.marker(destination))):
            os._exit(37)
        move(path, target)
        if phase == "installed" and target == destination:
            os._exit(37)

    def remove_or_stop(path, *args, **kwargs):
        unlink(path, *args, **kwargs)
        if ((phase == "withdraw_reading" and path == destination)
                or (phase == "withdraw_archive" and len(path.stem) == 64)
                or (phase == "withdraw_index" and path == root / "index.json")
                or (phase == "withdraw_last" and path == root / "withdrawal.json")
                or (phase == "withdraw_permit" and path == lib.permit(destination))):
            os._exit(37)

    with patch.object(os, "replace", move_or_stop), patch.object(Path, "unlink", remove_or_stop):
        if phase.startswith("withdraw_"):
            lib.run(["--revoke", str(destination)])
        else:
            lib.manage(destination, policy, action="publish", manifest=source)
    raise AssertionError("injection point not reached")


def interrupt(source, dest, policy, phase):
    child = subprocess.run([sys.executable, "-IB", __file__, "--child",
                            str(source), str(dest), str(policy), phase], capture_output=True)
    if child.returncode != 37:
        raise AssertionError(f"exit {child.returncode} before synthetic interruption at {phase}")


def withdraw(dest):
    return lib.run(["--revoke", str(dest)])["state"]


class ProcessInterruptionTests(unittest.TestCase):
    def assert_clean(self, dest):
        self.assertFalse(dest.exists())
        self.assertFalse(lib.permit(dest).exists())
        self.assertEqual(lib.status_signal(dest), "revoked")
        self.assertEqual(list(lib.history(dest).iterdir()), [])
        self.assertEqual(set(dest.parent.iterdir()), {lib.history(dest), lib.marker(dest)})

    def test_staged_copies_are_collected_by_republish_or_direct_withdrawal(self):
        for phase in ("journal", "archive", "reading", "installed"):
            for retry in (True, False):
                with self.subTest(phase=phase, retry=retry), fixture() as (m, d, p, run):
                    run()
                    card(m, 2)
                    interrupt(m, d, p, phase)
                    self.assertFalse(lib.permit(d).exists())
                    with self.assertRaises(lib.Problem):
                        run("verify")
                    if retry:
                        self.assertIn(run(), {"published", "unchanged"})
                        self.assertEqual(run("verify"), "verified")
                        self.assertEqual(load(d)["cards"][0]["version"], 2)
                    self.assertEqual(withdraw(d), "revoked")
                    self.assert_clean(d)

    def test_withdrawal_can_resume_after_every_destructive_step(self):
        for phase in ("permit", "plan", "status", "reading", "archive", "index", "last"):
            with self.subTest(phase=phase), fixture() as (m, d, p, run):
                run()
                card(m, 2)
                run()
                interrupt(m, d, p, "withdraw_" + phase)
                self.assertFalse(lib.permit(d).exists())
                self.assertEqual(withdraw(d), "revoked")
                self.assertEqual(withdraw(d), "revoked")
                self.assert_clean(d)
                self.assertEqual(run(), "published")
                self.assertEqual(run("verify"), "verified")

    def test_narrowing_invalidates_even_a_previously_stale_grant_before_replace(self):
        with fixture() as (m, d, p, run):
            run()
            original = d.read_bytes()
            save(lib.marker(d), {"reason": "source_changed"})
            edit(p, lambda data: data.update(valid_until="2097-01-01T00:00:00Z"))
            interrupt(m, d, p, "reading")
            self.assertEqual(d.read_bytes(), original)
            self.assertFalse(lib.permit(d).exists())
            with self.assertRaises(lib.Problem):
                run("verify")
            self.assertIn(run(), {"published", "unchanged"})
            self.assertEqual(load(d)["valid_until"], "2097-01-01T00:00:00Z")
            self.assertEqual(run("verify"), "verified")

    def test_unknown_and_changed_files_are_not_claimed_by_recovery(self):
        with fixture() as (m, d, p, run):
            run()
            card(m, 2)
            interrupt(m, d, p, "reading")
            unknown = [d.parent / "tmp-unrelated", lib.history(d) / ("a" * 64 + ".json"),
                       d.parent / (lib.pending_prefix(d) + "0" * 64 + ".stage"),
                       d.parent / (lib.pending_prefix(d) + lib.file_hash(b"unrelated") + ".stage")]
            for path in unknown:
                path.write_bytes(b"unrelated")
                path.chmod(0o600)
            self.assertEqual(withdraw(d), "revoked_with_quarantine")
            self.assertFalse(lib.permit(d).exists())
            for path in unknown:
                self.assertEqual(path.read_bytes(), b"unrelated")
        with fixture() as (m, d, p, run):
            run()
            interrupt(m, d, p, "withdraw_reading")
            target, = lib.history(d).glob("?" * 64 + ".json")
            target.write_bytes(b"unexpected replacement")
            with self.assertRaisesRegex(lib.Problem, "withdrawal_pending"):
                withdraw(d)
            self.assertEqual(target.read_bytes(), b"unexpected replacement")
            self.assertFalse(lib.permit(d).exists())

    def test_truncated_or_alien_receipt_cannot_grant_access_or_authorize_deletion(self):
        with fixture() as (_, d, _, run):
            run()
            ready = lib.permit(d)
            original = ready.read_bytes()
            ready.write_bytes(original[:20])
            with self.assertRaisesRegex(lib.Problem, "access_unavailable"):
                run("verify")
            self.assertEqual(withdraw(d), "revoked_with_quarantine")
            self.assertEqual(ready.read_bytes(), original[:20])
            self.assertEqual(lib.status_signal(d), "revoked")
            self.assertFalse(d.exists())
            self.assertFalse(list(lib.history(d).iterdir()))


class PublicationBindingTests(unittest.TestCase):
    def test_stale_metadata_or_failed_denial_marker_never_preserves_authority(self):
        with fixture() as (_, d, p, run):
            run()
            flag = lib.marker(d)
            save(flag, {"reason": "source_changed"})
            flag.chmod(0o644)
            edit(p, lambda data: data["sources"][1].update(display=False))
            with self.assertRaisesRegex(lib.Problem, "status_unavailable"):
                run()
            self.assertFalse(lib.permit(d).exists())
            self.assertEqual(withdraw(d), "revoked")
        with fixture() as (_, d, p, run):
            run()
            edit(p, lambda data: data["sources"][1].update(display=False))
            replace = os.replace

            def fail_status(source, target):
                if target == lib.marker(d):
                    raise OSError("unavailable marker")
                replace(source, target)

            with patch.object(os, "replace", fail_status):
                for action in (run, lambda: withdraw(d)):
                    with self.assertRaisesRegex(lib.Problem, "withdrawal_pending"):
                        action()
                    self.assertFalse(lib.permit(d).exists())
                    self.assertTrue((lib.history(d) / "withdrawal.json").is_file())
            self.assertEqual(withdraw(d), "revoked")

    def test_if_neither_denial_mechanism_can_be_saved_report_immediate_shutdown(self):
        with fixture() as (_, d, _, run):
            run()
            with (patch.object(Path, "unlink", side_effect=OSError("unavailable storage")),
                  patch.object(lib, "mark", side_effect=OSError("unavailable storage"))):
                with self.assertRaisesRegex(lib.Problem, "stop_service_required"):
                    withdraw(d)
            self.assertEqual(withdraw(d), "revoked")

    def test_a_restored_reading_and_stale_receipt_cannot_override_the_current_index(self):
        with fixture() as (_, d, p, run):
            run()
            old = d.read_bytes()
            old_record = lib.permit(d).read_bytes()
            edit(p, lambda data: data.update(valid_until="2098-01-01T00:00:00Z"))
            run()
            self.assertEqual(run("verify"), "verified")
            d.write_bytes(old)
            lib.permit(d).write_bytes(old_record)
            with self.assertRaises(lib.Problem):
                run("verify")
            self.assertEqual(d.read_bytes(), old)
            self.assertEqual(lib.permit(d).read_bytes(), old_record)
            run()
            self.assertEqual(run("verify"), "verified")
            self.assertEqual(load(d)["valid_until"], "2098-01-01T00:00:00Z")

    def test_fallback_filesystem_still_uses_private_exclusive_staging(self):
        with fixture() as (_, d, _, run):
            original = os.open

            def no_anonymous_file(path, flags, *args, **kwargs):
                if flags & os.O_TMPFILE == os.O_TMPFILE:
                    raise OSError(errno.EOPNOTSUPP, "no anonymous temporaries")
                return original(path, flags, *args, **kwargs)

            with patch.object(os, "open", no_anonymous_file):
                run()
                self.assertEqual(run("verify"), "verified")
                self.assertEqual(lib.permit(d).stat().st_mode & 0o777, 0o600)
                self.assertEqual(withdraw(d), "revoked")


class DocumentShapeTests(unittest.TestCase):
    def test_optional_dimensions_and_exclusive_structural_variants(self):
        with fixture() as (m, _, _, run):
            article = m.parent / "文章.json"
            source = load(article)
            table = next(node for node in source["body"]["content"] if "table" in node)["table"]

            def submit():
                sha = save(article, source)
                edit(m, lambda data: data["sources"][0].update(sha256=sha))
                return run("dry_run")

            self.assertEqual(submit(), "checked")
            table.update(rows=2, columns=1)
            self.assertEqual(submit(), "checked")
            for field, wrong in (("rows", 3), ("rows", 2.0), ("columns", 2),
                                 ("columns", True), ("columns", "1")):
                table[field] = wrong
                with self.assertRaises(ValueError):
                    submit()
                table.update(rows=2, columns=1)
            cell = table["tableRows"][1]["tableCells"][0]["content"][0]
            cell["tableOfContents"] = {"content": [paragraph("other")]}
            with self.assertRaises(ValueError):
                submit()
            del cell["tableOfContents"]
            source["body"]["content"][0]["tableOfContents"] = {"content": []}
            with self.assertRaises(ValueError):
                submit()


if __name__ == "__main__" and sys.argv[1:2] == ["--child"]:
    stop_at(*map(Path, sys.argv[2:5]), sys.argv[5])
