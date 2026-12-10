"""Optional, bounded HTTPS delivery of the watchdog's local incident records."""

from dataclasses import dataclass, field
import http.client
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
from urllib.parse import urlsplit


@dataclass(frozen=True)
class NoticePolicy:
    credentials_file: Path
    timeout_seconds: int = 5
    retry_seconds: int = 60
    minimum_interval_seconds: int = 15
    attempt_limit: int = 3


@dataclass(frozen=True)
class Destination:
    host: str = field(repr=False)
    port: int | None = field(repr=False)
    path: str = field(repr=False)
    authorization: str = field(repr=False)


def read_destination(file):
    try:
        fd = os.open(file, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
        with os.fdopen(fd, "rb") as stream:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o600:
                return None
            blob = stream.read(16385)
        if len(blob) > 16384:
            return None
        values = {}
        keys = {"ALERT_WEBHOOK_URL", "ALERT_AUTHORIZATION"}
        for raw in blob.decode("ascii").split("\n"):
            line = raw.removesuffix("\r")
            if not line or line.startswith("#"):
                continue
            key, separator, value = line.partition("=")
            if not separator or key not in keys or key in values:
                return None
            values[key] = value
        url, auth = (values.get(key, "") for key in ("ALERT_WEBHOOK_URL", "ALERT_AUTHORIZATION"))
        if not auth.strip() or any(not (32 <= ord(char) <= 126 or char == "\t") for char in auth):
            return None
        if not url or any(not 33 <= ord(char) <= 126 for char in url):
            return None
        parts = urlsplit(url)
        if (parts.scheme != "https" or not parts.hostname or parts.port == 0 or parts.username is not None
                or parts.password is not None or parts.fragment or "\\" in url):
            return None
        path = parts.path or "/"
        if parts.query:
            path += "?" + parts.query
        return Destination(parts.hostname, parts.port, path, auth)
    except (OSError, ValueError):
        return None


def request_https(destination, payload, timeout):
    connection = http.client.HTTPSConnection(destination.host, destination.port, timeout=timeout)
    try:
        try:
            connection.connect()
        except (OSError, http.client.HTTPException):
            # This connection never sent an HTTP request.
            return "retryable"
        try:
            connection.request("POST", destination.path, body=json.dumps(payload).encode(), headers={
                "Content-Type": "application/json",
                "Authorization": destination.authorization,
            })
            status = connection.getresponse().status
        except (OSError, ValueError, http.client.HTTPException):
            return "unconfirmed"
        if 200 <= status <= 299:
            return "delivered"
        if status == 429 or 500 <= status <= 599:
            return "retryable"
        return "rejected"
    finally:
        connection.close()


def post_https(destination, payload, timeout):
    # A child process also bounds DNS and TLS operations that can outlast the
    # socket timeout. Credentials travel in stdin and never appear in argv.
    request = {"destination": vars(destination), "payload": payload, "timeout": timeout}
    try:
        output = subprocess.run(
            [sys.executable, "-I", str(Path(__file__).resolve())], input=json.dumps(request), text=True,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=timeout + 1, check=False,
        )
    except OSError:
        return "retryable"
    except subprocess.TimeoutExpired:
        return "unconfirmed"
    result = output.stdout.strip()
    if output.returncode != 0 or result not in {"delivered", "retryable", "rejected", "unconfirmed"}:
        return "unconfirmed"
    return result


class Notifier:
    def __init__(self, connection, policy, transport=post_https):
        self.connection = connection
        self.policy = policy
        self.transport = transport

    def status(self, now, status):
        prior = self.connection.execute("""
            SELECT status FROM events WHERE target = 'notifications' AND kind = 'status' ORDER BY id DESC LIMIT 1
        """).fetchone()
        if prior is None or prior[0] != status:
            with self.connection:
                self.connection.execute("""
                    INSERT INTO events(observed_at, target, kind, status) VALUES (?, 'notifications', 'status', ?)
                """, (now, status))

    def send_due(self, now):
        policy = self.policy
        last = self.connection.execute("SELECT MAX(attempted_at) FROM notice_attempts").fetchone()[0]
        if last is not None and now - last < policy.minimum_interval_seconds:
            return
        record = self.connection.execute("""
            SELECT e.id, e.observed_at, e.target, e.kind, e.status, COALESCE(n.attempts, 0)
            FROM events AS e LEFT JOIN notice_attempts AS n ON n.event_id = e.id
            WHERE e.delivery = 'undelivered' AND (n.event_id IS NULL OR
                (n.outcome = 'retryable' AND n.attempts < ? AND n.attempted_at <= ?))
            AND NOT EXISTS (
                SELECT 1 FROM events AS earlier LEFT JOIN notice_attempts AS previous ON previous.event_id = earlier.id
                WHERE earlier.target = e.target AND earlier.id < e.id AND earlier.delivery = 'undelivered'
                AND (previous.event_id IS NULL OR (previous.outcome = 'retryable' AND previous.attempts < ?))
            )
            ORDER BY e.id LIMIT 1
        """, (policy.attempt_limit, now - policy.retry_seconds, policy.attempt_limit)).fetchone()
        if record is None:
            return
        destination = read_destination(policy.credentials_file)
        if destination is None:
            self.status(now, "unavailable")
            return
        self.status(now, "ready")
        event_id, observed_at, target, kind, status, attempts = record
        attempts += 1
        with self.connection:
            self.connection.execute("INSERT OR REPLACE INTO notice_attempts VALUES (?, ?, ?, 'sending')",
                                    (event_id, attempts, now))
            self.connection.execute("UPDATE events SET delivery = 'sending' WHERE id = ?", (event_id,))
        result = self.transport(destination, {
            "event_id": event_id, "observed_at": observed_at, "target": target, "kind": kind, "status": status,
        }, policy.timeout_seconds)
        if result not in {"delivered", "retryable", "rejected", "unconfirmed"}:
            result = "unconfirmed"
        if result == "retryable" and attempts >= policy.attempt_limit:
            result = "exhausted"
        delivery = result if result in {"delivered", "unconfirmed"} else "undelivered"
        with self.connection:
            self.connection.execute("UPDATE notice_attempts SET outcome = ? WHERE event_id = ?", (result, event_id))
            self.connection.execute("UPDATE events SET delivery = ? WHERE id = ?", (delivery, event_id))


if __name__ == "__main__":
    try:
        packet = json.load(sys.stdin)
        print(request_https(Destination(**packet["destination"]), packet["payload"], packet["timeout"]))
    except (KeyError, TypeError, OSError, ValueError):
        print("unconfirmed")
