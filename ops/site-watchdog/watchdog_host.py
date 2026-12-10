"""Linux process inspection and bounded external operations for the site watchdog."""

from dataclasses import dataclass
import json
import os
from pathlib import Path
import subprocess
import sys


@dataclass(frozen=True)
class Process:
    executable: str
    argv: tuple[str, ...]
    cwd: str


@dataclass(frozen=True)
class HttpSample:
    status: str
    connected: bool | None


# The short-lived helper owns fork/exec. A timeout stops the helper and leaves a
# successfully detached service alone. The next tick inspects the service again.
LAUNCH = """
import json, subprocess, sys
spec = json.load(sys.stdin)
subprocess.Popen(spec['argv'], executable=spec['executable'], cwd=spec['cwd'],
                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                 stderr=subprocess.DEVNULL, start_new_session=True, close_fds=True)
"""


class Host:
    def __init__(self, proc=Path("/proc")):
        self.proc = proc

    def processes(self, configured):
        """Return ok, dead or unknown for each exact owner/argv/executable/cwd."""
        running = set()
        observed_argv = set()
        ambiguous = set()
        incomplete = False
        locations = {}
        for process in configured.values():
            locations.setdefault((process.executable, process.cwd), set()).add(tuple(map(os.fsencode, process.argv)))
        candidates = set().union(*locations.values())
        executables = {executable for executable, cwd in locations}
        owner = os.geteuid()
        try:
            entries = list(self.proc.iterdir())
        except OSError:
            return dict.fromkeys(configured, "unknown")
        for entry in entries:
            if not entry.name.isdecimal():
                continue
            try:
                lines = (entry / "status").read_text(encoding="utf-8", errors="replace").splitlines()
                uid = next((line.split()[1:] for line in lines if line.startswith("Uid:")), [])
                if len(uid) < 2:
                    incomplete |= entry.stat().st_uid == owner
                    continue
                if uid[1] != str(owner):
                    continue
                state = next((line.split()[1:2] for line in lines if line.startswith("State:")), [])
                if state in (["Z"], ["X"]):
                    continue
                argv = tuple((entry / "cmdline").read_bytes().removesuffix(b"\0").split(b"\0"))
                if argv in candidates:
                    observed_argv.add(argv)
                executable = os.readlink(entry / "exe")
                if executable in executables:
                    location = (executable, os.readlink(entry / "cwd"))
                    expected = locations.get(location)
                    if expected is not None:
                        if argv in expected:
                            running.add((argv, *location))
                        else:
                            ambiguous.add(location)
            except (FileNotFoundError, ProcessLookupError):
                continue
            except OSError:
                try:
                    incomplete |= entry.stat().st_uid == owner
                except OSError:
                    incomplete = True
        result = {}
        for name, process in configured.items():
            argv = tuple(map(os.fsencode, process.argv))
            if (argv, process.executable, process.cwd) in running:
                result[name] = "ok"
            elif incomplete or argv in observed_argv or (process.executable, process.cwd) in ambiguous:
                result[name] = "unknown"
            else:
                result[name] = "dead"
        return result

    def http(self, url, timeout):
        try:
            result = subprocess.run(
                ["curl", "--disable", "--silent", "--noproxy", "*", "--proto", "=http,https",
                 "--max-time", str(timeout), "--output", os.devnull,
                 "--write-out", "%{http_code} %{num_connects}", "--", url],
                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                timeout=timeout + 1, check=False,
            )
            status, connections = map(int, result.stdout.split())
        except (OSError, ValueError, subprocess.TimeoutExpired):
            return HttpSample("unknown", None)
        if not 0 <= connections <= 1 or status != 0 and not 100 <= status <= 599:
            return HttpSample("unknown", None)
        if result.returncode == 0 and 200 <= status <= 299:
            return HttpSample("ok", True)
        return HttpSample("failed", bool(connections or status))

    def start(self, process, timeout):
        try:
            helper = subprocess.run(
                [sys.executable, "-I", "-c", LAUNCH],
                input=json.dumps({"executable": process.executable, "argv": process.argv, "cwd": process.cwd}),
                text=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=timeout, check=False,
            )
        except subprocess.TimeoutExpired:
            return "launch_timeout"
        except OSError:
            return "launch_failed"
        return "launched" if helper.returncode == 0 else "launch_failed"
