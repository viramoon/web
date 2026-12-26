#!/usr/bin/env python3
"""Offline Web process, managed reading and optional paired Finance process."""
from contextlib import contextmanager, ExitStack
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import argparse
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from threading import Thread
from urllib.error import HTTPError, URLError
from urllib.request import Request

from core_http import reserve_port
from http_fixture import local_http, web_env

TESTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TESTS))
from test_research_library_studies import TEMPLATES, mapped_example  # noqa: E402

PLANS = "/api/v1/research/plans"
LIBRARY = "/api/v1/research/library"
SESSION = "/api/v1/admin/session"


def encode(value):
    return json.dumps(value, separators=(",", ":"), sort_keys=True).encode()


@contextmanager
def drive_status(port):
    """Serve an isolated Finance status projection and record every study request."""
    canonical = encode({
        "allow_partial_symbols": False, "end_date": "2025-11-28", "expires_at": 1900000000,
        "frequency": "1m", "hardware": "CPU", "manifest_sha256": "a" * 64, "option_count": 2,
        "schema": "colab-task.v1", "start_date": "2025-11-26", "symbol_count": 3,
        "task_id": "demo-abc", "timeout_seconds": 600,
    })
    assert sha256(canonical).hexdigest() == "d53fe41ff29beddd46364c2f6ba7b521d735b751e9b24bfc77c1cf5fae5defbc"
    state = "PULLING_THETADATA"
    index = {"items": [{
        "plan": {"research_id": "demo-abc", "version": 1, "digest": sha256(canonical).hexdigest(),
                 "canonical": canonical.decode(), "rounds": 1, "max_attempts": 1},
        "actions": [], "revision": 0, "priority": 1, "attempt_limit": 1, "state": state,
        "progress": {"accepted": [], "pending": [], "sessions": [], "attempts": 0,
                     "failures": 0, "conflicts": 0, "duplicates": 0, "synced_at": 1700000000,
                     "reason": "none", "revision": 0, "status": state, "coverage": "2/5/0",
                     "permission": "unknown", "paper": "unknown", "verdict": "unknown",
                     "resource_trend": "unknown", "report": ""},
    }]}
    calls = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if not self.path.startswith(PLANS):
                self.send_error(404)
                return
            calls.append((self.command, self.path))
            assert not any(self.headers.get(name) for name in
                           ("Cookie", "Authorization", "Origin", "X-CSRF-Token"))
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(encode(index))

        do_POST = do_GET

    with ThreadingHTTPServer(("127.0.0.1", port), Handler) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield index, calls
        finally:
            server.shutdown()
            thread.join()


@contextmanager
def serve(command, env, log, ready):
    with log.open("xb") as stream:
        proc = subprocess.Popen(command, env=env, stdout=stream, stderr=stream)
        try:
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                assert proc.poll() is None, "isolated server exited"
                try:
                    if ready():
                        break
                except (OSError, URLError):
                    pass
                time.sleep(.05)
            else:
                raise AssertionError("isolated server did not start")
            yield
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


def example(card):
    spec = {
        "schema": "research.v3", "snapshot": "synthetic", "seed": 42, "lookbacks": [2, 3, 5],
        "method": "bayes", "trials": 3, "batch_size": 2, "retries": 2, "priority": 3,
        "compute": "cpu", "cpu_fallback": False, "budget": "bounded", "expires_at": 4102444800,
        **card["study_scope"],
    }
    for key in ("research_id", "version", "template", "card_digest", "as_of_ns", "cost_bps"):
        spec[key] = card[key]
    assert len(spec) == 30
    return {"content": "\n" + json.dumps(spec, indent=1) + "  "}


def evaluate(root, registry, source, plan, read):
    """Run only synthetic Finance roles, without network configuration or a data vault."""
    digest = plan["digest"]
    exchange = root / "exchange"
    review = root / "reviewer"
    assert json.loads(plan["canonical"])["snapshot"] == "synthetic"

    def study(action, directory, *options):
        args = [sys.executable, "-B", "-S", "-P", "-m", "fertile_finance.runtime.research.distributed",
                action, "--root", directory, "--fixture", exchange, "--request", digest, *options]
        proc = subprocess.run(args, cwd=root, env={"PYTHONPATH": str(source)}, timeout=60,
                              capture_output=True, check=True)
        return json.loads(proc.stdout)

    def sync(directory, *options):
        result = study("sync", directory, "--registry", registry, *options)
        return result["studies"][digest]

    def progress():
        entry, = (item for item in read()["items"] if item["plan"]["digest"] == digest)
        assert entry["plan"] == plan
        assert entry["revision"] == entry["progress"]["revision"] == 0
        return entry["progress"]

    assert sync(root / "publisher") == "queued"
    assert study("worker", root / "candidates", "--phase", "candidate", "--steps", "4")[
        "outcomes"] == {"accepted": 3, "idle": 1}
    verify = ("--verify", "--verify-existing")
    assert sync(review, *verify) == "running"
    pending = progress()
    assert not pending.get("event_finding") and not pending["report"]
    assert study("worker", review, "--steps", "1")["outcomes"] == {"accepted": 1}
    assert sync(review, *verify) == "complete"
    result = progress()
    assert (result["status"], result["verdict"], result["permission"]) == (
        "complete", "simulation", "generated")
    finding = result["event_finding"]
    assert not result.get("finding") and not result.get("event_gaps")
    assert finding["evaluated"] > 0 and finding["evaluated"] + finding["excluded"] == 8
    report = (review / ("report-" + result["report"] + ".json")).read_bytes()
    assert sha256(report).hexdigest() == result["report"]
    published = json.loads(report)
    assert published["request"] == digest and published["schema"] == "event-evidence.v1"
    assert published["spec"] == json.loads(plan["canonical"])
    frozen, chosen = published["plan"], published["diagnostics"]
    assert frozen["cost_bps"] == published["spec"]["cost_bps"] == "5.0000000000000001"
    assert published["verdict"] == result["verdict"]
    final = published["final"]["out_of_sample"]
    # Compare decimal strings and nulls verbatim. Only the approved fields
    # may cross the HTTP boundary, even for pricing and intraday reports.
    assert finding == {
        "chosen_lag": chosen["best_lag"], "at_boundary": chosen["boundary"], "tied": chosen["tied"],
        "source_sha256": frozen["source_sha256"], "development_sha256": frozen["study"],
        "holdout_sha256": frozen["holdout"], "code_sha256": frozen["runner"],
        "checkpoint": frozen["checkpoint"], "exclusions": final["reasons"],
        **{key: final[key] for key in (
            "evaluated", "excluded", "overlapping", "joint_misses", "hit_rate", "baseline_rate",
            "brier", "baseline_brier", "score", "mean_net_return",
        )},
    }


def run(root, stack, finance, finance_python):
    manifest, destination, policy = mapped_example(root)
    tool = root / "installation/web/scripts/research_library.py"
    tool.parent.mkdir(mode=0o700, parents=True)
    shutil.copyfile(TESTS.parent / "scripts/research_library.py", tool)

    def manage(*args):
        result = subprocess.run([sys.executable, "-I", "-B", tool, *args], env={}, cwd=root,
                                timeout=15, check=True, capture_output=True)
        return json.loads(result.stdout)["state"]

    assert manage("--publish", manifest, destination, "--policy", policy) == "published"
    assert manage("--verify", destination, "--policy", policy) == "verified"
    registry, data, static = [root / name for name in ("registry", "data", "static")]
    for path in (registry, data, static):
        path.mkdir(mode=0o700)
    (static / "index.html").write_text("<main>synthetic</main>")
    upstream = reserve_port()
    if finance:
        log = root / "finance.log"
        stack.enter_context(serve([finance, "serve-isolated", data, registry, str(upstream)], {}, log,
                                  lambda: f"127.0.0.1:{upstream}".encode() in log.read_bytes().splitlines()))
    else:
        projected, calls = stack.enter_context(drive_status(upstream))
    port = reserve_port()
    origin = f"http://127.0.0.1:{port}"
    token = secrets.token_urlsafe(32)
    secret = root / "web.env"
    secret.touch(mode=0o600)
    secret.write_text(f"WEB_ADMIN_TOKEN={token}\n")
    env = web_env(root, port, upstream, static=static, token_file=secret,
                  profile={"security": {"max_requests": 96, "window_ms": 1000}})
    env.update(WEB_RESEARCH_LIBRARY_FILE=str(destination), WEB_ADMIN_SESSION_TTL_SECONDS="2")

    def live():
        with local_http.open(origin + "/healthz/live", timeout=2) as response:
            return response.status == 200

    stack.enter_context(serve([os.environ["WEB_BIN"], "serve"], env, root / "web.log", live))

    def call(path, status=200, *, method=None, body=None, headers=None):
        request = Request(origin + path, headers=headers or {}, method=method,
                          data=None if body is None else encode(body))
        if body is not None:
            request.add_header("Content-Type", "application/json")
        try:
            response = local_http.open(request, timeout=8)
        except HTTPError as error:
            response = error
        with response:
            assert response.status == status, (path, response.status)
            if path in (PLANS, LIBRARY):
                assert response.headers["Cache-Control"] == "no-store"
            payload = response.read()
            if method == "HEAD":
                assert not payload
            return (json.loads(payload) if payload else None, response.headers)

    admin = {"Authorization": "Bearer " + token}
    for path in (LIBRARY, PLANS):
        for method in ("GET", "HEAD"):
            call(path, 401, method=method)
            call(path, 403, method=method, headers={**admin, "Origin": "https://other.example.test"})
    session, headers = call(SESSION, 201, method="POST", headers={**admin, "Origin": origin})
    cookie = {"Origin": origin, "Cookie": headers["Set-Cookie"].split(";", 1)[0]}
    library = call(LIBRARY, headers=cookie)[0]
    cards = {card["research_id"]: card for card in library["cards"]}
    doc = example(cards["news-window-v1"])
    control = {"digest": "a" * 64, "expected_revision": 0, "action": "cancel", "value": 0}
    denied = json.loads(example(cards["partial"])["content"])
    denied.update(snapshot="e" * 64, expires_at=4000000000)
    for auth in ({}, admin, cookie, {**cookie, "X-CSRF-Token": session["csrf_token"]}):
        assert call(PLANS, 405, body=doc, headers=auth)[0] is None
        call(PLANS, 405, body={"content": encode(denied).decode()}, headers=auth)
        for suffix, body in (("/preview", doc), ("/control", control)):
            error, _ = call(PLANS + suffix, 404, body=body, headers=auth)
            assert error["error"]["code"] == "not_found"
    if finance:
        def fixture(action, body=None):
            # Seed the isolated historical registry via the pinned offline CLI.
            # Web only exercises GET against this registry.
            result = subprocess.run([finance, "research", action, registry], env={},
                                    input=encode(body) if body else b"", capture_output=True,
                                    timeout=10, check=True)
            return json.loads(result.stdout)

        def readback():
            items = call(PLANS, headers=admin)[0]
            assert fixture("list") == items
            return items

        assert readback() == {"items": []}
        for name in [*TEMPLATES, "earnings"]:
            body = example(cards[name])
            plan = fixture("register", body)["plan"]
            canonical = encode(json.loads(body["content"]))
            assert plan["canonical"] == canonical.decode()
            assert plan["digest"] == sha256(canonical).hexdigest()
            assert any(item["plan"] == plan for item in readback()["items"])
            if finance_python:
                workspace = root / name
                workspace.mkdir(mode=0o700)
                evaluate(workspace, registry, finance_python, plan, readback)
        before_withdrawal = readback()["items"]
        assert len(before_withdrawal) == 8
    else:
        assert not calls
        assert call(PLANS, headers=cookie)[0] == projected
        assert calls == [("GET", PLANS)]
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        try:
            with local_http.open(Request(origin + LIBRARY, headers=cookie), timeout=2):
                pass
        except HTTPError as error:
            with error:
                assert error.code == 401 and error.headers["Cache-Control"] == "no-store"
                break
        time.sleep(.1)
    else:
        raise AssertionError("expired session remained usable")
    call(PLANS, 401, method="HEAD", headers=cookie)
    assert manage("--revoke", destination) == "revoked"
    call(LIBRARY, 503, headers=admin)
    call(PLANS, 405, body=doc, headers=admin)
    if finance:
        assert readback()["items"] == before_withdrawal
        entry, = (item for item in before_withdrawal
                  if item["plan"]["research_id"] == "intraday-direction-v1")
        control = {"digest": entry["plan"]["digest"], "expected_revision": 0, "action": "cancel", "value": 0}
        call(PLANS + "/control", 404, body=control, headers=admin)
        assert readback()["items"] == before_withdrawal
        stopped = fixture("control", control)
        assert stopped["plan"] == entry["plan"] and stopped["revision"] == 1
        assert stopped["state"] == "cancelled" and "progress" not in stopped
        assert readback()["items"] == [stopped if item == entry else item for item in before_withdrawal]
    else:
        assert call(PLANS, headers=admin)[0] == projected
        assert calls == [("GET", PLANS)] * 2


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--finance", type=Path)
    parser.add_argument("--finance-python", type=Path,
                        help="Python source directory from the same Finance revision")
    args = parser.parse_args()
    if args.finance_python:
        if not args.finance:
            parser.error("--finance-python requires --finance")
        args.finance_python = args.finance_python.resolve(strict=True)
    with tempfile.TemporaryDirectory() as directory, ExitStack() as processes:
        run(Path(directory), processes, args.finance, args.finance_python)
    print("PASS Web reading, session expiry, and withdrawal" +
          (" with the historical Finance registry" if args.finance else " with Drive status") +
          (" and eight verified reports" if args.finance_python else ""))
