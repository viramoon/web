"""Test-only pre-Drive history. Never expose a registry writer through either service."""

from contextlib import closing
from hashlib import sha256
import json
import sqlite3
import subprocess
import time


class HistoricalStudies:
    """Seed an empty, private test directory, then read via the current Finance CLI."""

    def __init__(self, finance, root):
        self.finance = finance
        self.root = root
        folder = root / "research-v2"
        folder.mkdir(mode=0o700)  # Refuse to open an existing registry.
        self.path = folder / "requests.sqlite"
        self.path.touch(mode=0o600, exist_ok=False)
        # Fixture for Finance sql/research-requests.sql. The real reader recompiles
        # canonical requests and validates the control journal and all summaries.
        with closing(sqlite3.connect(self.path)) as db:
            db.executescript("""
                CREATE TABLE requests (
                    digest TEXT PRIMARY KEY NOT NULL, research_id TEXT NOT NULL,
                    version INTEGER NOT NULL, canonical TEXT NOT NULL,
                    created INTEGER NOT NULL, UNIQUE (research_id, version)
                ) STRICT;
                CREATE TABLE controls (
                    digest TEXT NOT NULL REFERENCES requests(digest),
                    revision INTEGER NOT NULL, action TEXT NOT NULL,
                    value INTEGER NOT NULL, created INTEGER NOT NULL,
                    PRIMARY KEY (digest, revision)
                ) STRICT;
                CREATE TABLE summaries (
                    digest TEXT PRIMARY KEY NOT NULL REFERENCES requests(digest),
                    revision INTEGER NOT NULL, snapshot TEXT NOT NULL
                ) STRICT;
            """)

    def read(self):
        result = subprocess.run([self.finance, "research", "list", self.root], env={},
                                capture_output=True, timeout=10, check=True)
        return json.loads(result.stdout)

    def seed(self, body):
        spec = json.loads(body["content"])
        canonical = json.dumps(spec, separators=(",", ":"), sort_keys=True)
        digest = sha256(canonical.encode()).hexdigest()
        with closing(sqlite3.connect(self.path)) as db, db:
            db.execute("INSERT INTO requests VALUES(?,?,?,?,?)",
                       (digest, spec["research_id"], spec["version"], canonical, int(time.time())))
        entry, = (row for row in self.read()["items"] if row["plan"]["digest"] == digest)
        return entry

    def change(self, control):
        digest = control["digest"]
        revision = control["expected_revision"] + 1
        with closing(sqlite3.connect(self.path)) as db, db:
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("INSERT INTO controls VALUES(?,?,?,?,?)",
                       (digest, revision, control["action"], control["value"], int(time.time())))
        entry, = (row for row in self.read()["items"] if row["plan"]["digest"] == digest)
        assert entry["revision"] == revision
        return entry

    def assert_read_only(self, document, control):
        before = self.read()
        for action, body in (("register", document), ("preview", document), ("control", control)):
            result = subprocess.run([self.finance, "research", action, self.root], env={},
                                    input=json.dumps(body).encode(), capture_output=True, timeout=10)
            assert result.returncode != 0 and b"usage:" in result.stderr, action
        assert self.read() == before
