#!/usr/bin/env python3
"""Offline Web process, managed reading and optional paired Finance process."""
from contextlib import contextmanager, ExitStack
from hashlib import sha256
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
            if path != SESSION:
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
    call(PLANS, 403, body=doc, headers=cookie)
    denied = json.loads(example(cards["partial"])["content"])
    denied.update(snapshot="e" * 64, expires_at=4000000000)
    error, _ = call(PLANS, 403, body={"content": encode(denied).decode()},
                    headers={**cookie, "X-CSRF-Token": session["csrf_token"]})
    assert error["error"]["code"] == "study_not_permitted"
    if finance:
        def readback():
            listed = subprocess.run([finance, "research", "list", registry], env={}, capture_output=True,
                                    timeout=10, check=True)
            items = call(PLANS, headers=admin)[0]
            assert json.loads(listed.stdout) == items
            return items

        for name in [*TEMPLATES, "earnings"]:
            body = example(cards[name])
            plan, _ = call(PLANS + "/preview", body=body, headers=admin)
            canonical = encode(json.loads(body["content"]))
            assert plan["canonical"] == canonical.decode()
            assert plan["digest"] == sha256(canonical).hexdigest()
            assert call(PLANS, body=body, headers=admin)[0]["plan"] == plan
            if finance_python:
                workspace = root / name
                workspace.mkdir(mode=0o700)
                evaluate(workspace, registry, finance_python, plan, readback)
        before_withdrawal = readback()["items"]
        assert len(before_withdrawal) == 8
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
    call(PLANS, 503, body=doc, headers=admin)
    if finance:
        assert readback()["items"] == before_withdrawal
        entry, = (item for item in before_withdrawal
                  if item["plan"]["research_id"] == "intraday-direction-v1")
        control = {"digest": entry["plan"]["digest"], "expected_revision": 0, "action": "cancel", "value": 0}
        stopped = call(PLANS + "/control", body=control, headers=admin)[0]
        assert stopped["plan"] == entry["plan"] and stopped["revision"] == 1
        assert stopped["state"] == "cancelled" and "progress" not in stopped
        assert readback()["items"] == [stopped if item == entry else item for item in before_withdrawal]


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
          (" with Finance registration and control" if args.finance else " without Finance") +
          (" and eight verified reports" if args.finance_python else ""))
