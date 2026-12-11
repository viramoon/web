"""Optional notification behavior with temporary credentials and fake transport."""

from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch


OPS = Path(__file__).resolve().parents[1] / "ops/site-watchdog"
sys.path.insert(0, str(OPS))
from watchdog import State, list_events, open_private, read_config
from watchdog_notify import Destination, NoticePolicy, Notifier, post_https, read_destination, request_https


FIXTURE_URL = "https://example.invalid/fixture?key=fake"
FIXTURE_AUTH = "FixtureScheme raw=fictional  "


class NotificationTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.directory = Path(scratch.name)
        self.credentials = self.directory / "fixture.env"
        self.policy = NoticePolicy(self.credentials)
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

    def write_credentials(self, mode=0o600, auth=FIXTURE_AUTH, url=FIXTURE_URL):
        self.credentials.write_bytes(f"ALERT_AUTHORIZATION={auth}\r\nALERT_WEBHOOK_URL={url}\r\n".encode())
        self.credentials.chmod(mode)

    def event(self, target="public_apex", kind="failure"):
        with self.connection:
            self.state.event(0, target, kind, "failed" if kind == "failure" else "ok", "undelivered")

    def delivery(self):
        return self.connection.execute("""
            SELECT e.kind, e.delivery, n.attempts, n.outcome FROM events AS e
            LEFT JOIN notice_attempts AS n ON e.id = n.event_id WHERE e.kind IN ('failure', 'recovery') ORDER BY e.id
        """).fetchall()

    def test_default_configuration_has_no_notification_and_explicit_config_is_local(self):
        example = OPS / "config.example.json"
        self.assertIsNone(read_config(example).notifications)
        candidate = self.directory / "settings.json"
        data = json.loads(example.read_bytes())
        data["notifications"] = {"credentials_file": str(self.credentials), "retry_seconds": 90}
        candidate.write_text(json.dumps(data))
        self.assertEqual(read_config(candidate).notifications, NoticePolicy(self.credentials, retry_seconds=90))
        self.assertFalse(self.credentials.exists())
        data["notifications"]["retry_seconds"] = 0
        candidate.write_text(json.dumps(data))
        with self.assertRaises(ValueError):
            read_config(candidate)

    def test_missing_or_insecure_credentials_keep_local_event_and_deduplicate_status(self):
        self.event()
        transport = Mock(return_value="delivered")
        notifier = Notifier(self.connection, self.policy, transport)
        notifier.send_due(0)
        self.write_credentials(mode=0o644)
        notifier.send_due(15)
        notifier.send_due(30)
        self.assertEqual(self.delivery(), [("failure", "undelivered", None, None)])
        self.assertEqual(self.connection.execute("SELECT status FROM events WHERE target = 'notifications'").fetchall(),
                         [("unavailable",)])
        transport.assert_not_called()
        self.credentials.chmod(0o600)
        notifier.send_due(45)
        self.assertEqual(self.delivery(), [("failure", "delivered", 1, "delivered")])
        self.assertTrue(transport.call_args.args[0].authorization == FIXTURE_AUTH, "Authorization value changed")
        self.assertEqual(transport.call_args.args[1], {
            "event_id": 1, "observed_at": 0, "target": "public_apex", "kind": "failure", "status": "failed",
        })
        self.assertEqual(transport.call_args.args[2], 5)

    def test_credentials_require_owner_regular_file_and_reject_header_injection(self):
        self.write_credentials()
        self.assertIsNotNone(read_destination(self.credentials))
        with patch("watchdog_notify.os.geteuid", return_value=os.geteuid() + 1):
            self.assertIsNone(read_destination(self.credentials))
        link = self.directory / "fixture.link"
        link.symlink_to(self.credentials)
        self.assertIsNone(read_destination(link))
        fifo = self.directory / "fixture.fifo"
        os.mkfifo(fifo, 0o600)
        self.assertIsNone(read_destination(fifo))
        for auth, url in (
            ("Fixture\rX-Injected: fake", FIXTURE_URL), ("Fixture\nX_INJECTED=fake", FIXTURE_URL),
            (FIXTURE_AUTH, "http://example.invalid/fixture"), (FIXTURE_AUTH, "https://fixture@example.invalid/path"),
        ):
            self.write_credentials(auth=auth, url=url)
            self.assertIsNone(read_destination(self.credentials))

    def test_retry_and_global_pacing_persist_then_stop_after_delivery_or_budget(self):
        self.write_credentials()
        self.event()
        self.event("public_www", "recovery")
        transport = Mock(side_effect=["retryable", "retryable", "delivered", "retryable", "retryable"])
        notifier = Notifier(self.connection, self.policy, transport)
        notifier.send_due(0)
        notifier.send_due(14)
        self.assertEqual(transport.call_count, 1)
        notifier.send_due(15)
        notifier.send_due(59)
        self.assertEqual(transport.call_count, 2)
        self.reopen()
        notifier = Notifier(self.connection, self.policy, transport)
        for now in (60, 74, 75, 120, 135, 195, 500):
            notifier.send_due(now)
        self.assertEqual(transport.call_count, 5)
        self.assertEqual(self.delivery(), [
            ("failure", "delivered", 2, "delivered"), ("recovery", "undelivered", 3, "exhausted"),
        ])
        with redirect_stdout(StringIO()) as output:
            list_events(self.directory, 20)
        history = output.getvalue()
        self.assertTrue(FIXTURE_URL not in history and FIXTURE_AUTH not in history, "notification credential leaked")

    def test_interruption_after_reservation_is_unconfirmed_and_is_not_retried(self):
        self.write_credentials()
        self.event()
        transport = Mock(side_effect=RuntimeError("synthetic shutdown"))
        with self.assertRaises(RuntimeError):
            Notifier(self.connection, self.policy, transport).send_due(0)
        self.assertEqual(self.delivery(), [("failure", "sending", 1, "sending")])
        self.reopen()
        Notifier(self.connection, self.policy, transport).send_due(1000)
        self.assertEqual(transport.call_count, 1)
        self.assertEqual(self.delivery(), [("failure", "unconfirmed", 1, "unconfirmed")])

    def test_recovery_does_not_overtake_the_same_targets_failure_retry(self):
        self.write_credentials()
        self.event()
        self.event(kind="recovery")
        transport = Mock(side_effect=["retryable", "delivered", "delivered"])
        notifier = Notifier(self.connection, self.policy, transport)
        for now in (0, 15, 59, 60, 74, 75, 600):
            notifier.send_due(now)
        self.assertEqual([call.args[1]["kind"] for call in transport.call_args_list], ["failure", "failure", "recovery"])


class HttpsTransportTests(unittest.TestCase):
    def setUp(self):
        self.destination = Destination("example.invalid", 9443, "/fixture?key=fake", FIXTURE_AUTH)

    def test_https_transport_never_follows_redirects_and_preserves_exact_header(self):
        for status, outcome in ((204, "delivered"), (302, "rejected"), (429, "retryable"), (503, "retryable")):
            with self.subTest(status=status), patch("watchdog_notify.http.client.HTTPSConnection") as dial:
                connection = dial.return_value
                connection.getresponse.return_value.status = status
                self.assertEqual(request_https(self.destination, {"event_id": 2}, 5), outcome)
                dial.assert_called_once_with("example.invalid", 9443, timeout=5)
                self.assertEqual(connection.request.call_count, 1)
                request = connection.request.call_args
                self.assertEqual(request.args, ("POST", "/fixture?key=fake"))
                self.assertTrue(request.kwargs["headers"]["Authorization"] == FIXTURE_AUTH, "Authorization value changed")
                self.assertEqual(json.loads(request.kwargs["body"]), {"event_id": 2})
                connection.close.assert_called_once()

    def test_connection_failure_can_retry_but_timeout_after_post_is_unconfirmed(self):
        with patch("watchdog_notify.http.client.HTTPSConnection") as dial:
            connection = dial.return_value
            connection.connect.side_effect = TimeoutError
            self.assertEqual(request_https(self.destination, {"event_id": 2}, 5), "retryable")
            connection.request.assert_not_called()
            connection.connect.side_effect = None
            connection.getresponse.side_effect = TimeoutError
            self.assertEqual(request_https(self.destination, {"event_id": 2}, 5), "unconfirmed")
            self.assertEqual(connection.request.call_count, 1)

    def test_wall_time_limit_and_private_input_to_transport_helper(self):
        with patch("watchdog_notify.subprocess.run") as command:
            command.return_value = subprocess.CompletedProcess([], 0, stdout="delivered\n")
            self.assertEqual(post_https(self.destination, {"event_id": 2}, 5), "delivered")
            args = command.call_args.args[0]
            self.assertTrue(all("example.invalid" not in part and FIXTURE_AUTH not in part for part in args),
                            "notification destination leaked into command arguments")
            self.assertEqual(command.call_args.kwargs["timeout"], 6)
            self.assertEqual(command.call_args.kwargs["stderr"], subprocess.DEVNULL)
            self.assertTrue(json.loads(command.call_args.kwargs["input"])["destination"]["authorization"] == FIXTURE_AUTH,
                            "Authorization value changed")
            command.side_effect = subprocess.TimeoutExpired("fixture", 6)
            self.assertEqual(post_https(self.destination, {"event_id": 2}, 5), "unconfirmed")


if __name__ == "__main__":
    unittest.main()
