#!/usr/bin/env python3
"""Independent, single-owner watchdog for the Node site and its two tunnels."""

import argparse
from contextlib import contextmanager
from dataclasses import dataclass
import fcntl
import json
import os
from pathlib import Path
import sqlite3
import stat
import sys
import time
from urllib.parse import urlsplit

from watchdog_host import Host, Process
from watchdog_notify import NoticePolicy, Notifier


LOCAL_CHECKS = {"node": "local_health", "quic": "quic_ready", "http2": "http2_ready"}
CHECKS = {
    "local_health": "http://127.0.0.1:8080/healthz",
    "quic_ready": "http://127.0.0.1:20241/ready",
    "http2_ready": "http://127.0.0.1:20242/ready",
    "public_apex": "https://viramoon.com/healthz",
    "public_www": "https://www.viramoon.com/healthz",
}
DEFAULTS = {
    "interval_seconds": 15,
    "http_timeout_seconds": 3,
    "startup_timeout_seconds": 5,
    "failure_seconds": 300,
    "recovery_seconds": 30,
    "restart_window_seconds": 600,
    "restart_limit": 3,
    "restart_stagger_seconds": 15,
}


class AlreadyRunning(RuntimeError):
    pass


@dataclass(frozen=True)
class Config:
    processes: dict[str, Process]
    checks: dict[str, str]
    interval_seconds: int
    http_timeout_seconds: int
    startup_timeout_seconds: int
    failure_seconds: int
    recovery_seconds: int
    restart_window_seconds: int
    restart_limit: int
    restart_stagger_seconds: int
    notifications: NoticePolicy | None = None

    @property
    def max_sample_gap(self):
        # One scheduled interval plus the entire allowed work of a tick.
        probes = len(self.checks) + len(self.processes)
        return self.interval_seconds + probes * (self.http_timeout_seconds + 1) + self.startup_timeout_seconds + 1


def absolute_path(value):
    if not isinstance(value, str) or not os.path.isabs(value) or "\0" in value:
        raise ValueError("absolute path required")
    return os.path.normpath(value)


def read_config(path):
    data = json.loads(path.read_text(encoding="utf-8"))
    if type(data) is not dict or set(data) - (DEFAULTS.keys() | {"root", "processes", "checks", "notifications"}):
        raise ValueError("unknown configuration field")
    root = absolute_path(data.get("root"))
    configured = data.get("processes")
    if type(configured) is not dict or configured.keys() != LOCAL_CHECKS.keys():
        raise ValueError("exactly three process definitions required")
    processes = {}
    for name in LOCAL_CHECKS:
        spec = configured[name]
        if type(spec) is not dict or set(spec) - {"executable", "argv", "cwd"}:
            raise ValueError("invalid process definition")
        argv = spec.get("argv")
        if type(argv) is not list or not argv or not all(isinstance(arg, str) and "\0" not in arg for arg in argv):
            raise ValueError("invalid process arguments")
        cwd = spec.get("cwd", ".")
        if not argv[0] or not isinstance(cwd, str):
            raise ValueError("invalid process definition")
        processes[name] = Process(absolute_path(spec.get("executable")), tuple(argv), absolute_path(os.path.join(root, cwd)))
    if len(set(processes.values())) != len(processes):
        raise ValueError("duplicate process definitions")
    overrides = data.get("checks", {})
    if type(overrides) is not dict or overrides.keys() - CHECKS.keys():
        raise ValueError("unknown health check")
    checks = CHECKS | overrides
    for name, url in checks.items():
        if not isinstance(url, str) or any(ord(char) <= 32 or ord(char) >= 127 for char in url):
            raise ValueError("invalid health URL")
        parts = urlsplit(url)
        if not parts.hostname or parts.username is not None or parts.password is not None or parts.query or parts.fragment:
            raise ValueError("invalid health URL")
        if name in LOCAL_CHECKS.values():
            if parts.scheme != "http" or parts.hostname != "127.0.0.1" or not parts.port:
                raise ValueError("loopback HTTP health URL required")
        elif parts.scheme != "https" or parts.port == 0:
            raise ValueError("HTTPS health URL required")
    values = {key: data.get(key, default) for key, default in DEFAULTS.items()}
    if not all(type(value) is int and value > 0 for value in values.values()):
        raise ValueError("positive integer thresholds required")
    notifications = None
    if "notifications" in data:
        notification = data["notifications"]
        fields = {"timeout_seconds", "retry_seconds", "minimum_interval_seconds", "attempt_limit"}
        if type(notification) is not dict or set(notification) - fields - {"credentials_file"}:
            raise ValueError("unknown notification configuration field")
        timing = {key: notification[key] for key in fields & notification.keys()}
        if not all(type(value) is int and value > 0 for value in timing.values()):
            raise ValueError("positive integer notification thresholds required")
        notifications = NoticePolicy(Path(absolute_path(notification.get("credentials_file"))), **timing)
    return Config(processes, checks, **values, notifications=notifications)


def open_private(path):
    fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
    info = os.fstat(fd)
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o600:
        os.close(fd)
        raise ValueError("private state file required")
    return fd


def check_private_dir(directory):
    info = directory.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o700:
        raise ValueError("private state directory required")


@contextmanager
def locked(directory):
    directory.mkdir(mode=0o700, exist_ok=True)
    check_private_dir(directory)
    fd = open_private(directory / "watchdog.lock")
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise AlreadyRunning from None
        yield
    finally:
        os.close(fd)


@dataclass(frozen=True)
class Observation:
    status: str
    since: int
    sampled_at: int
    incident: bool


class State:
    def __init__(self, connection):
        self.connection = connection
        connection.executescript("""
            CREATE TABLE IF NOT EXISTS observations (
                target TEXT PRIMARY KEY, status TEXT, since INTEGER, sampled_at INTEGER, incident INTEGER
            );
            CREATE TABLE IF NOT EXISTS events (
                id INTEGER PRIMARY KEY, observed_at INTEGER, target TEXT, kind TEXT, status TEXT, delivery TEXT
            );
            CREATE INDEX IF NOT EXISTS restart_attempts ON events(observed_at, target) WHERE kind = 'restart_attempt';
            CREATE TABLE IF NOT EXISTS notice_attempts (
                event_id INTEGER PRIMARY KEY, attempts INTEGER, attempted_at INTEGER, outcome TEXT
            );
        """)
        with connection:
            # An interrupted POST has no known outcome. Leave it for local review.
            connection.execute("UPDATE notice_attempts SET outcome = 'unconfirmed' WHERE outcome = 'sending'")
            connection.execute("UPDATE events SET delivery = 'unconfirmed' WHERE delivery = 'sending'")

    def event(self, now, target, kind, status, delivery=None):
        self.connection.execute(
            "INSERT INTO events(observed_at, target, kind, status, delivery) VALUES (?, ?, ?, ?, ?)",
            (now, target, kind, status, delivery),
        )

    def observe(self, now, target, status, config, *, deferred_by=None):
        row = self.connection.execute(
            "SELECT status, since, sampled_at, incident FROM observations WHERE target = ?", (target,),
        ).fetchone()
        previous = Observation(*row) if row else None
        continuous = (
            previous is not None and previous.status == status
            and 0 <= now - previous.sampled_at <= config.max_sample_gap
        )
        since = previous.since if continuous else now
        incident = previous.incident if previous else False
        if previous is None or status != previous.status:
            self.event(now, target, "status", status)
        if status in {"failed", "dead"} and not incident and now - since >= config.failure_seconds:
            if deferred_by is None or self.connection.execute("""
                SELECT 1 FROM events WHERE kind = 'restart_attempt' AND observed_at >= ? AND observed_at < ?
                AND (? = '*' OR target = ?) LIMIT 1
            """, (since, now, deferred_by, deferred_by)).fetchone():
                self.event(now, target, "failure", status, "undelivered")
                incident = True
        elif status == "ok" and incident and now - since >= config.recovery_seconds:
            self.event(now, target, "recovery", status, "undelivered")
            incident = False
        self.connection.execute(
            "INSERT OR REPLACE INTO observations VALUES (?, ?, ?, ?, ?)",
            (target, status, since, now, incident),
        )

    def restart_candidates(self, now, config):
        last = self.connection.execute(
            "SELECT MAX(observed_at) FROM events WHERE kind = 'restart_attempt'",
        ).fetchone()[0]
        if last is not None and now - last < config.restart_stagger_seconds:
            return []
        seen = dict(self.connection.execute("""
            SELECT target, COUNT(*) FROM events WHERE kind = 'restart_attempt' AND observed_at > ? GROUP BY target
        """, (now - config.restart_window_seconds,)))
        eligible = (name for name in LOCAL_CHECKS if seen.get(name, 0) < config.restart_limit)
        return sorted(eligible, key=lambda name: seen.get(name, 0))


def tick(config, state, host, now, *, clock=None):
    if clock is None:
        clock = lambda: now
    processes = host.processes(config.processes)
    http = {name: host.http(url, config.http_timeout_seconds) for name, url in config.checks.items()}
    eligible = [
        name for name in state.restart_candidates(clock(), config)
        if processes[name] == "dead" and http[LOCAL_CHECKS[name]].connected is False
    ]
    attempted = None
    for name in eligible:
        local_url = config.checks[LOCAL_CHECKS[name]]
        if host.http(local_url, config.http_timeout_seconds).connected is not False:
            continue
        # Recheck after the HTTP probe so a service that appeared meanwhile is left alone.
        if host.processes(config.processes)[name] != "dead":
            continue
        # Slow probes do not consume any of the future stagger/window.
        with state.connection:
            reserved_at = clock()
            if name not in state.restart_candidates(reserved_at, config):
                continue
            state.event(reserved_at, name, "restart_attempt", "reserved")
        result = host.start(config.processes[name], config.startup_timeout_seconds)
        with state.connection:
            state.event(clock(), name, "restart_result", result)
        attempted = name
        break
    with state.connection:
        for name, status in processes.items():
            state.observe(now, f"{name}_process", status, config, deferred_by=name if name == attempted else None)
        for name, sample in http.items():
            # Escalation after an attempted repair uses a subsequent sample,
            # which can tell whether the endpoint is still failing.
            defer = None
            if attempted is not None:
                if name.startswith("public_"):
                    defer = "*"
                elif name == LOCAL_CHECKS[attempted]:
                    defer = attempted
            state.observe(now, name, sample.status, config, deferred_by=defer)


def run(config, directory, once):
    with locked(directory):
        db = directory / "watchdog.sqlite3"
        os.close(open_private(db))
        connection = sqlite3.connect(db, timeout=1)
        try:
            state = State(connection)
            host = Host()
            notifier = Notifier(connection, config.notifications) if config.notifications else None
            while True:
                tick(config, state, host, int(time.time()), clock=time.time)
                if notifier is not None:
                    notifier.send_due(int(time.time()))
                if once:
                    return
                time.sleep(config.interval_seconds)
        finally:
            connection.close()


def list_events(directory, limit):
    check_private_dir(directory)
    db = directory / "watchdog.sqlite3"
    info = db.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o600:
        raise ValueError("private state file required")
    connection = sqlite3.connect(f"{db.absolute().as_uri()}?mode=ro", uri=True, timeout=1)
    try:
        connection.row_factory = sqlite3.Row
        rows = connection.execute("""
            SELECT e.*, n.attempts, n.outcome AS attempt_outcome FROM events AS e
            LEFT JOIN notice_attempts AS n ON e.id = n.event_id ORDER BY e.id DESC LIMIT ?
        """, (limit,)).fetchall()
        for row in reversed(rows):
            print(json.dumps(dict(row)))
    finally:
        connection.close()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("check", help="validate configuration without probing or starting services").add_argument("config", type=Path)
    runner = commands.add_parser("run", help="monitor the configured services")
    runner.add_argument("config", type=Path)
    runner.add_argument("state_dir", type=Path)
    runner.add_argument("--once", action="store_true")
    events = commands.add_parser("events", help="read local state and undelivered event history")
    events.add_argument("state_dir", type=Path)
    events.add_argument("--limit", type=int, default=50)
    args = parser.parse_args(argv)
    try:
        if args.command == "events":
            if args.limit < 1:
                raise ValueError("positive event limit required")
            list_events(args.state_dir, args.limit)
        else:
            config = read_config(args.config)
            if args.command == "check":
                print("configuration_ok")
            else:
                run(config, args.state_dir, args.once)
    except AlreadyRunning:
        print("watchdog_already_running", file=sys.stderr)
        return 2
    except (OSError, ValueError, sqlite3.Error):
        # Raw exceptions can contain URL, process arguments or filesystem paths.
        print("watchdog_operation_failed", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 0
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
