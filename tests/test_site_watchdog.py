"""Exercise the repository-only watchdog using temporary files and host doubles."""

from collections import Counter
from contextlib import redirect_stderr, redirect_stdout
from dataclasses import replace
from io import StringIO
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch


OPS = Path(__file__).resolve().parents[1] / "ops/site-watchdog"
sys.path.insert(0, str(OPS))
from watchdog import AlreadyRunning, State, locked, main, open_private, read_config, tick
from watchdog_host import Host, HttpSample, Process


EXAMPLE = OPS / "config.example.json"


class FakeHost:
    def __init__(self, config):
        self.names = {url: name for name, url in config.checks.items()}
        self.statuses = dict.fromkeys(config.processes, "ok")
        self.responses = dict.fromkeys(config.checks, HttpSample("ok", True))
        self.checks = []
        self.started = []
        self.on_probe = None

    def processes(self, configured):
        return self.statuses.copy()

    def http(self, url, timeout):
        name = self.names[url]
        self.checks.append((name, timeout))
        if self.on_probe:
            self.on_probe(name)
        return self.responses[name]

    def start(self, process, timeout):
        self.started.append((process, timeout))
        return "launch_failed"


class WatchdogTests(unittest.TestCase):
    def setUp(self):
        storage = tempfile.TemporaryDirectory()
        self.addCleanup(storage.cleanup)
        self.directory = Path(storage.name)
        self.config = read_config(EXAMPLE)
        self.host = FakeHost(self.config)
        self.db = self.directory / "watchdog.sqlite3"
        os.close(open_private(self.db))
        self.connect()
        self.addCleanup(lambda: self.connection.close())

    def connect(self):
        self.connection = sqlite3.connect(self.db)
        self.state = State(self.connection)

    def reopen(self):
        self.connection.close()
        self.connect()

    def sample(self, times):
        for now in times:
            tick(self.config, self.state, self.host, now)

    def events(self, kind):
        return self.connection.execute(
            "SELECT observed_at, target, status, delivery FROM events WHERE kind = ? ORDER BY id", (kind,),
        ).fetchall()

    def missing(self, name, check):
        self.host.statuses[name] = "dead"
        self.host.responses[check] = HttpSample("failed", False)

    def test_candidate_targets_and_defaults(self):
        self.assertEqual(set(self.config.processes), {"node", "quic", "http2"})
        self.assertEqual(self.config.checks["local_health"], "http://127.0.0.1:8080/healthz")
        self.assertEqual(self.config.checks["quic_ready"], "http://127.0.0.1:20241/ready")
        self.assertEqual(self.config.checks["http2_ready"], "http://127.0.0.1:20242/ready")
        self.assertEqual(self.config.checks["public_apex"], "https://viramoon.com/healthz")
        self.assertEqual(self.config.checks["public_www"], "https://www.viramoon.com/healthz")
        self.assertEqual((self.config.failure_seconds, self.config.restart_window_seconds, self.config.restart_limit),
                         (300, 600, 3))

    def test_public_jitter_does_not_restart_or_change_local_state(self):
        self.host.responses["public_apex"] = HttpSample("failed", False)
        self.sample([0, 15, 30])
        self.host.responses["public_apex"] = HttpSample("ok", True)
        self.sample([45, 60])
        self.assertEqual(self.host.started, [])
        self.assertEqual(self.events("failure"), [])
        self.assertEqual(self.events("recovery"), [])
        self.assertEqual(Counter(name for name, timeout in self.host.checks), dict.fromkeys(self.config.checks, 5))
        self.assertEqual({timeout for name, timeout in self.host.checks}, {3})
        self.assertEqual([row[:3] for row in self.events("status") if row[1] == "public_apex"],
                         [(0, "public_apex", "failed"), (45, "public_apex", "ok")])
        self.assertEqual([row[:3] for row in self.events("status") if row[1] == "local_health"],
                         [(0, "local_health", "ok")])

    def test_living_services_with_unhealthy_http_are_never_restarted(self):
        self.host.responses.update(local_health=HttpSample("failed", False), quic_ready=HttpSample("failed", True))
        self.sample(range(0, 316, 15))
        self.assertEqual(self.host.started, [])
        self.assertEqual(self.events("failure"), [
            (300, "local_health", "failed", "undelivered"), (300, "quic_ready", "failed", "undelivered"),
        ])

    def test_failure_and_stable_recovery_are_deduplicated_across_restart(self):
        self.host.responses["public_www"] = HttpSample("failed", False)
        self.sample(range(0, 300, 15))
        self.sample([299])
        self.assertEqual(self.events("failure"), [])
        self.reopen()
        self.sample([300, 315, 330])
        self.host.responses["public_www"] = HttpSample("ok", True)
        self.sample([345])
        self.host.responses["public_www"] = HttpSample("failed", False)
        self.sample([360])
        self.host.responses["public_www"] = HttpSample("ok", True)
        self.sample([375, 390, 404])
        self.assertEqual(self.events("recovery"), [])
        self.reopen()
        self.sample([405, 420])
        self.assertEqual(self.events("failure"), [(300, "public_www", "failed", "undelivered")])
        self.assertEqual(self.events("recovery"), [(405, "public_www", "ok", "undelivered")])

    def test_unsampled_intervals_do_not_count_toward_failure(self):
        self.host.responses["public_apex"] = HttpSample("failed", False)
        self.sample([0, 15])
        self.reopen()
        self.sample(range(300, 600, 15))
        self.assertEqual(self.events("failure"), [])
        self.sample([600])
        self.assertEqual(self.events("failure"), [(600, "public_apex", "failed", "undelivered")])

    def test_unavailable_probe_resets_the_confirmed_failure_streak(self):
        self.host.responses["public_apex"] = HttpSample("failed", False)
        self.sample(range(0, 300, 15))
        self.host.responses["public_apex"] = HttpSample("unknown", None)
        self.sample(range(300, 615, 15))
        self.assertEqual(self.events("failure"), [])
        self.host.responses["public_apex"] = HttpSample("failed", False)
        self.sample(range(615, 915, 15))
        self.assertEqual(self.events("failure"), [])
        self.sample([915])
        self.assertEqual(self.events("failure"), [(915, "public_apex", "failed", "undelivered")])

    def test_restart_only_the_dead_tunnel(self):
        self.missing("quic", "quic_ready")
        self.sample([0])
        self.assertEqual(self.host.started, [(self.config.processes["quic"], 5)])
        self.assertEqual(self.events("restart_result"), [(0, "quic", "launch_failed", None)])

    def test_occupied_or_unobservable_local_endpoint_suppresses_restart(self):
        self.missing("quic", "quic_ready")
        self.host.responses["quic_ready"] = HttpSample("failed", True)
        self.sample([0])
        self.host.responses["quic_ready"] = HttpSample("unknown", None)
        self.sample([15])
        self.host.statuses["quic"] = "unknown"
        self.host.responses["quic_ready"] = HttpSample("failed", False)
        self.sample([30])
        self.assertEqual((self.host.started, self.events("restart_attempt")), ([], []))

    def test_process_appearing_during_last_http_probe_is_not_started_again(self):
        self.missing("node", "local_health")

        def appear(name):
            if self.host.checks.count(("local_health", 3)) == 2:
                self.host.statuses["node"] = "ok"

        self.host.on_probe = appear
        self.sample([0])
        self.assertEqual((self.host.started, self.events("restart_attempt")), ([], []))

    def test_separate_budgets_and_global_stagger_persist(self):
        for name, check in (("node", "local_health"), ("quic", "quic_ready"), ("http2", "http2_ready")):
            self.missing(name, check)
        for now in range(0, 135, 15):
            self.sample([now, now + 1])
        self.reopen()
        self.sample([100, 599])
        attempts = self.events("restart_attempt")
        self.assertEqual([row[0] for row in attempts], list(range(0, 135, 15)))
        self.assertEqual(Counter(row[1] for row in attempts), {"node": 3, "quic": 3, "http2": 3})
        self.sample([600])
        self.assertEqual(self.events("restart_attempt")[-1][:2], (600, "node"))

    def test_slow_probes_reserve_at_launch_and_stagger_after_reopen(self):
        self.config = replace(self.config, interval_seconds=5)
        self.missing("node", "local_health")
        self.missing("quic", "quic_ready")
        now = 0
        starts = []

        def slow(_name):
            nonlocal now
            now += 2

        def sample():
            tick(self.config, self.state, self.host, int(now), clock=lambda: now)

        self.host.on_probe = slow
        with patch.object(self.host, "start", side_effect=lambda *_: starts.append(now) or "launch_failed"):
            sample()
            self.assertEqual(starts, [12])
            self.reopen()
            self.host.on_probe = None
            for now in range(17, 640, 5):
                sample()
        attempts = self.events("restart_attempt")
        self.assertEqual([r[0] for r in attempts], starts)
        self.assertNotEqual(attempts[0][1], attempts[1][1])
        self.assertTrue(all(b - a >= 15 for a, b in zip(starts, starts[1:])))
        for start, name, *_ in attempts:
            count = sum(start <= t < start + 600 and n == name for t, n, *_ in attempts)
            self.assertLessEqual(count, 3)

    def test_escalation_waits_for_the_post_restart_sample(self):
        self.config = replace(self.config, failure_seconds=30)
        self.host.responses.update(public_apex=HttpSample("failed", False), public_www=HttpSample("failed", False))
        self.sample([0, 15])
        self.missing("node", "local_health")
        self.sample([30])
        self.assertEqual(self.events("failure"), [])
        self.sample([45])
        self.assertEqual(self.events("failure"), [
            (45, "public_apex", "failed", "undelivered"), (45, "public_www", "failed", "undelivered"),
        ])
        self.assertEqual(len(self.host.started), 2)

    def test_recovery_budget_is_committed_before_launch(self):
        self.missing("http2", "http2_ready")
        with patch.object(self.host, "start", side_effect=RuntimeError("fixture termination")):
            with self.assertRaises(RuntimeError):
                self.sample([100])
        self.reopen()
        self.sample([101])
        self.assertEqual(self.host.started, [])
        self.assertEqual(self.events("restart_attempt"), [(100, "http2", "reserved", None)])

    def test_private_state_and_lock_exclude_second_worker(self):
        directory = self.directory / "worker-state"
        with locked(directory):
            with self.assertRaises(AlreadyRunning), locked(directory):
                self.fail("second worker obtained the same lock")
        with locked(directory):
            self.assertEqual((directory.stat().st_mode & 0o777, (directory / "watchdog.lock").stat().st_mode & 0o777),
                             (0o700, 0o600))
        directory.chmod(0o755)
        with self.assertRaises(ValueError), locked(directory):
            self.fail("insecure state directory accepted")

    def test_cli_events_are_local_and_configuration_errors_are_redacted(self):
        with redirect_stdout(StringIO()) as output, patch("watchdog.Host") as host:
            self.assertEqual(main(["check", str(EXAMPLE)]), 0)
            self.assertEqual(output.getvalue(), "configuration_ok\n")
            host.assert_not_called()
        bad_config = self.directory / "invalid.json"
        data = json.loads(EXAMPLE.read_text())
        data["checks"]["public_apex"] = "https://fixture-private-label@example.invalid/healthz"
        bad_config.write_text(json.dumps(data))
        with redirect_stderr(StringIO()) as output:
            self.assertEqual(main(["check", str(bad_config)]), 1)
            self.assertEqual(output.getvalue(), "watchdog_operation_failed\n")
        self.sample([0])
        with redirect_stdout(StringIO()) as result:
            self.assertEqual(main(["events", str(self.directory), "--limit", "1"]), 0)
        row = json.loads(result.getvalue())
        self.assertEqual((row["target"], row["kind"], row["status"]), ("public_www", "status", "ok"))
        self.assertNotIn("viramoon.com", result.getvalue())


class HostTests(unittest.TestCase):
    def test_proc_identity_is_exact_and_ignores_foreign_uids_and_zombies(self):
        node = Process("/fixture/bin/node", ("node", "fixture.js"), "/fixture/work")
        other = Process("/fixture/bin/tunnel", ("tunnel", "beta"), "/fixture/work")
        owner = os.geteuid()
        with tempfile.TemporaryDirectory() as folder:
            proc = Path(folder)
            for pid, process, uid, state in ((1, node, owner, "S"), (2, other, owner + 1, "S"), (3, other, owner, "Z")):
                entry = proc / str(pid)
                entry.mkdir()
                (entry / "status").write_text(f"State:\t{state}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n")
                (entry / "cmdline").write_bytes(b"\0".join(map(os.fsencode, process.argv)) + b"\0")
                (entry / "exe").symlink_to(process.executable)
                (entry / "cwd").symlink_to(process.cwd)
            host = Host(proc)
            self.assertEqual(host.processes({"node": node, "other": other}), {"node": "ok", "other": "dead"})
            self.assertEqual(host.processes({"node": replace(node, cwd="/fixture/wrong")}), {"node": "unknown"})
            self.assertEqual(host.processes({"node": replace(node, executable="/fixture/wrong")}), {"node": "unknown"})
            self.assertEqual(Host(proc / "missing").processes({"node": node}), {"node": "unknown"})

    def test_changed_argv_is_ambiguous_while_known_tunnel_peer_stays_independent(self):
        node = Process("/fixture/bin/node", ("node", "fixture.js"), "/fixture/work")
        quic = Process("/fixture/bin/tunnel", ("tunnel", "quic"), "/fixture/work")
        http2 = replace(quic, argv=("tunnel", "http2"))
        owner = os.geteuid()
        with tempfile.TemporaryDirectory() as folder:
            proc = Path(folder)
            for pid, process in ((1, replace(node, argv=("changed title",))), (2, quic)):
                entry = proc / str(pid)
                entry.mkdir()
                (entry / "status").write_text(f"State:\tS\nUid:\t{owner}\t{owner}\t{owner}\t{owner}\n")
                (entry / "cmdline").write_bytes(b"\0".join(map(os.fsencode, process.argv)) + b"\0")
                (entry / "exe").symlink_to(process.executable)
                (entry / "cwd").symlink_to(process.cwd)
            self.assertEqual(Host(proc).processes({"node": node, "quic": quic, "http2": http2}),
                             {"node": "unknown", "quic": "ok", "http2": "dead"})

    def test_http_subprocess_has_wall_timeout_and_ignores_redirects_and_proxy(self):
        for exit_code, stdout, expected in (
            (0, b"200 1", HttpSample("ok", True)), (0, b"302 1", HttpSample("failed", True)),
            (0, b"503 1", HttpSample("failed", True)), (7, b"000 0", HttpSample("failed", False)),
            (0, b"unexpected-output", HttpSample("unknown", None)),
        ):
            with self.subTest(stdout=stdout), patch("watchdog_host.subprocess.run") as command:
                command.return_value = subprocess.CompletedProcess([], exit_code, stdout=stdout)
                self.assertEqual(Host().http("https://example.invalid/healthz", 3), expected)
                argv = command.call_args.args[0]
                self.assertEqual(argv[:2], ["curl", "--disable"])
                self.assertEqual(argv[argv.index("--max-time") + 1], "3")
                self.assertEqual(argv[argv.index("--noproxy") + 1], "*")
                self.assertNotIn("--location", argv)
                self.assertEqual(command.call_args.kwargs["timeout"], 4)
                self.assertEqual(command.call_args.kwargs["stderr"], subprocess.DEVNULL)
        with patch("watchdog_host.subprocess.run", side_effect=subprocess.TimeoutExpired("fixture", 4)):
            self.assertEqual(Host().http("https://example.invalid/healthz", 3), HttpSample("unknown", None))

    def test_detached_start_uses_a_bounded_helper_and_private_stdin(self):
        process = Process("/fixture/bin/node", ("node", "fixture.js"), "/fixture/work")
        with patch("watchdog_host.subprocess.run") as command:
            command.return_value = subprocess.CompletedProcess([], 0)
            self.assertEqual(Host().start(process, 5), "launched")
            argv = command.call_args.args[0]
            self.assertNotIn(process.executable, argv)
            self.assertEqual(json.loads(command.call_args.kwargs["input"])["argv"], list(process.argv))
            self.assertEqual(command.call_args.kwargs["timeout"], 5)
            self.assertEqual(command.call_args.kwargs["stdout"], subprocess.DEVNULL)
        with patch("watchdog_host.subprocess.run", side_effect=subprocess.TimeoutExpired("fixture", 5)):
            self.assertEqual(Host().start(process, 5), "launch_timeout")

    def test_detached_helper_starts_only_the_temporary_fixture_command(self):
        with tempfile.TemporaryDirectory() as folder:
            fixture = Path(folder) / "mark.py"
            fixture.write_text(
                "from pathlib import Path\n"
                "staged = Path('staged')\n"
                "staged.write_text('fixture')\n"
                "staged.replace('started')\n"
            )
            process = Process(sys.executable, ("watchdog-fixture", str(fixture)), folder)
            self.assertEqual(Host().start(process, 5), "launched")
            marker = Path(folder) / "started"
            deadline = time.monotonic() + 5
            while not marker.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertEqual(marker.read_text(), "fixture")


if __name__ == "__main__":
    unittest.main()
