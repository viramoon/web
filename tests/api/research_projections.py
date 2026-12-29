#!/usr/bin/env python3
"""Compare authenticated Web with an isolated Finance server, using only synthetic Python publishers."""
from collections import Counter
from contextlib import ExitStack
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request
import argparse
import json
import os
import secrets
import subprocess
import sys

from core_http import reserve_port
from http_fixture import local_http, web_env
from study_evidence import serve

PLANS = "/api/v1/research/plans"
FACTOR = "/api/v1/factors"
CAPACITY = "/api/v1/research/capacity"
CATALOG = "/api/v1/research/catalog"
LINEAGE = "/api/v1/research/lineage"


def reject_decimal(_):
    raise ValueError("unquoted decimal")


def parse(data):
    return json.loads(data, parse_float=reject_decimal, parse_constant=reject_decimal)


def canonical(data):
    return json.dumps(data, separators=(",", ":"), ensure_ascii=False, sort_keys=True).encode()


def call(port, path, *, expected=200, token="", upstream=False, method="GET", origin=""):
    headers = {}
    if token:
        headers["Authorization"] = "Bearer " + token
    if origin:
        headers["Origin"] = origin
    req = Request(f"http://127.0.0.1:{port}{path}", headers=headers, method=method)
    try:
        reply = local_http.open(req, timeout=24)
    except HTTPError as err:
        reply = err
    with reply:
        assert reply.status == expected, (path.partition("?")[0], reply.status, expected)
        assert reply.headers["Cache-Control"] == ("private, no-store" if upstream else "no-store")
        raw = reply.read()
        if method == "HEAD":
            assert not raw
        if token:
            assert token.encode() not in raw
        return parse(raw) if raw else None


class Gateway:
    def __init__(self, root, stack, upstream, web, data, *, accounts):
        self.port, self.upstream = reserve_port(), reserve_port()
        assert self.port != self.upstream
        self.token = secrets.token_urlsafe(32)
        secret = root / "web.env"
        secret.touch(mode=0o600)
        secret.write_text(f"WEB_ADMIN_TOKEN={self.token}\n")
        static = root / "static"
        static.mkdir(mode=0o700)
        (static / "index.html").write_text("<main>synthetic</main>")
        log = root / "finance.log"
        flags = {"FERTILE_ENABLE_ACCOUNTS": "1"} if accounts else {}
        stack.enter_context(serve([upstream, "serve-isolated", data, data, str(self.upstream)], flags, log,
                                  lambda: f"127.0.0.1:{self.upstream}".encode() in log.read_bytes().splitlines()))
        env = web_env(root, self.port, self.upstream, token_file=secret, static=static,
                      profile={"security": {"max_requests": 128, "window_ms": 1000}})

        env.update(flags)

        def ready():
            with local_http.open(f"http://127.0.0.1:{self.port}/healthz/live", timeout=2) as result:
                return result.status == 200
        stack.enter_context(serve([web, "serve"], env, root / "web.log", ready))

    def deny(self, path):
        for method in ("GET", "HEAD"):
            call(self.port, path, method=method, expected=401)
            call(self.port, path, token=self.token, method=method, expected=403, origin="https://other.example.test")

    def read(self, path, **params):
        if params:
            path += "?" + urlencode(params)
        original = call(self.upstream, path, upstream=True)
        result = call(self.port, path, token=self.token)
        assert canonical(original) == canonical(result), ("projection drift", path.partition("?")[0])
        return result

    def bad(self, path, status=400, *, method="GET"):
        call(self.port, path, token=self.token, expected=status, method=method)

    def pages(self, path):
        current, seen = self.read(path), set()
        while True:
            yield current["items"]
            cursor = current.get("next_cursor")
            if cursor is None:
                break
            assert len(seen) < 32 and cursor and cursor not in seen
            seen.add(cursor)
            current = self.read(path, after=cursor)


def horizons(gw):
    path = FACTOR + "/fixture.review/evaluations"
    gw.deny(path)
    assert gw.read(FACTOR)["items"]
    pages = list(gw.pages(path))
    reports = [item for page in pages for item in page]
    assert len(pages) > 1 and len(reports) == 6
    assert [item["evaluation_id"] for item in reports] == [f"run{i}" for i in range(6)]
    for item in reports:
        assert "series_sha256" not in item
        for window in item["windows"][:2]:
            assert window["series_truncated"] is True
            assert Counter(p["horizon"] for p in window["rolling_ic_series"]) == {h: 1500 for h in (2, 7, 13, 37)}
            assert Counter(p["quantile"] for p in window["quantile_equity_series"]) == {q: 1500 for q in range(1, 6)}
        assert "rolling_ic_series" not in item["windows"][2]
        ref = item["object_ref"]
        material = {k: v for k, v in item.items() if k != "object_ref"}
        assert ref["digest"] == "sha256:" + sha256(canonical(material)).hexdigest()
    assert gw.read(path + "/run0", version="1.0.0")["item"] == reports[0]


def ledger(gw):
    # Both approvals and detail pages are read through the real generated client.
    items = gw.read(FACTOR, factor_id="fixture.review")["items"]
    assert len(items) == 5
    for i, (item, horizon) in enumerate(zip(items, (37, 1, 2, 2**31, 2**32 - 1), strict=True)):
        assert item["version"] == f"1.0.{i}" and not item["tradable"]
        assert item["selectable_for_backtest"] == (i == 0)
        details = item["details"].copy()
        assert details.get("approval_horizon", 1) == horizon
        assert ("approval_horizon" in details) == (horizon != 1)
        details.pop("history")
        material = dict(factor_id=item["factor_id"], version=item["version"], details=details)
        assert item["object_ref"] == dict(
            kind="factor_definition", id=item["factor_id"], version=item["version"],
            digest="sha256:" + sha256(canonical(material)).hexdigest(),
        )
    assert items[0]["state"] == "backtest_selectable"
    path = FACTOR + "/fixture.review/evaluations"
    reports = gw.read(path, version="1.0.0")["items"]
    assert len(reports) == 2
    long, = [item for item in reports if item["windows"][0].get("series_truncated")]
    assert {item["cost_bps"] for item in reports} == {"0.15", "0.150000000000000001"}
    for item in reports:
        assert gw.read(path + "/" + item["evaluation_id"], version="1.0.0")["item"] == item
        assert set(item["windows"][-1]["ic"]) == {"2", "7", "13", "37"}
        assert not {"rolling_ic_series", "quantile_equity_series", "series_truncated"} & item["windows"][-1].keys()
        assert not {"series_sha256", "parts", "periods", "target_weights", "asset_returns"} & item.keys()
        material = {k: v for k, v in item.items() if k != "object_ref"}
        assert item["object_ref"]["digest"] == "sha256:" + sha256(canonical(material)).hexdigest()
    for window in long["windows"][:2]:
        assert window["series_truncated"] is True
        assert Counter(p["horizon"] for p in window["rolling_ic_series"]) == {h: 1500 for h in (2, 7, 13, 37)}
        assert Counter(p["quantile"] for p in window["quantile_equity_series"]) == {q: 1500 for q in range(1, 6)}


def sections(gw):
    screener = FACTOR + "/screener"
    gw.deny(screener)
    ranking = gw.read(screener)["items"][0]["universes"][0]
    assert ranking["rows"] == [] and "section_sha256" not in ranking
    bins = ranking["histogram_bins"]
    assert len(bins) == 32 and sum(b["count"] for b in bins) == 523
    section = gw.read(screener, factor_id="alpha/factor_00", version="1", universe="full")["items"][0]["universes"][0]
    assert len(section["rows"]) == 512 and section["rows"][0]["value"] == "522.00000000000000000000000000000001"
    graph = gw.read(LINEAGE, kind="factor_corr_matrix", id="corr/demo", version="1")
    identity = graph["root"]["envelope"]["canonical_uri"]
    path = FACTOR + "/correlations"
    gw.deny(path)
    table = gw.read(path, corr_matrix_ref=identity)
    part = gw.read(path, corr_matrix_ref=identity, row_start=1, column_start=2, limit=2)
    assert table["factor_count"] == 4 and len(table["cells"]) == 10 and table["rows"] == table["columns"]
    assert len(part["cells"]) == 4 and all(c in table["cells"] for c in part["cells"])
    assert part["rows"][0] == table["rows"][1]
    source = next(n for n in graph["forward_dependencies"] if n["object_ref"] == table["rows"][0])
    assert (source["validation_score"], source["deflated_score"]) == ("0.12345678901234567890123456789012", "0.0625")
    assert source["gap_count"] == 2 and source["metadata"]["gap_spans"][0]["reason"] == "settled_sparse"
    q = urlencode({"corr_matrix_ref": identity})
    for suffix in ("&column_start=4", "&limit=65", "&row_start=0&row_start=0", "&dir=bad"):
        gw.bad(path + "?" + q + suffix)


def drive(gw):
    gw.deny(PLANS)
    gw.bad(PLANS, 405, method="POST")
    for q in ("state=maybe", "schema=json", "study_id=u87", "limit=0", "limit=65", "after=1", "limit=2&limit=2"):
        gw.bad(PLANS + "?" + q)
    pages = list(gw.pages(PLANS))
    assert list(map(len, pages)) == [64, 6]
    assert len({item["plan"]["digest"] for page in pages for item in page}) == 70
    labels = gw.read(PLANS, schema="colab-task.v1", study_id="round-test")["items"]
    assert len(labels) == 2 and labels[1]["plan"]["research_id"] == "task-2"
    result = gw.read(PLANS, schema="colab-task.v1", study_id="round-test", state="BLOCKED", limit=1)
    row = labels[0]
    assert result == {"items": [row]} and row["round_number"] == 70
    assert row["title"] == "合成测试" and row["parent_plan_digest"] == "b" * 64
    digest = sha256(row["plan"]["canonical"].encode()).hexdigest()
    assert row["plan"]["digest"] == digest
    assert row["object_ref"] == dict(kind="study_plan", id="task-69", version="1", digest="sha256:" + digest)
    assert row["progress"]["source_coverage"] == [
        dict(source="databento", required=1, verified=1, state="ready", code="verified"),
        dict(source="ibkr_reference", required=2, verified=1, state="partial", code="syncing"),
        dict(source="thetadata", required=1, verified=0, state="blocked", code="not_entitled"),
    ]


def dispatch(gw):
    gw.deny(CAPACITY)
    item, = gw.read(PLANS)["items"]
    progress = item["progress"]
    assert item["lifecycle_stage"] == "claimed"
    assert [s["stage"] for s in item["stage_timestamps"]] == ["published", "claimed"]
    assert progress["active_venue_tier"] == "T4"
    assert [progress[k] for k in ("total_shards", "completed_shards", "failed_shards")] == [1, 0, 0]
    capacity = gw.read(CAPACITY)
    assert capacity["state"] == "current"
    assert capacity["dispatcher"]["active_plans"] == [
        dict(plan_digest=item["plan"]["digest"], active_venue_tier="T4", lease_expires_at=progress["lease_expires_at"], shard_count=1)
    ]


def dense(gw):
    row, = gw.read(PLANS)["items"]
    p = row["progress"]
    assert p["observed_trials"] == len(p["accepted"]) == 4096
    finding = p["matrix_finding"]
    bins = finding["trial_score_histogram"]
    assert len(bins) == 32 and sum(b["count"] for b in bins) == 4096
    top = finding["top_trials"]
    assert len(top) == 16 and top[0]["trial_index"] == 4096
    assert top[1]["score"] == "0.04149999999999999999999999999999999"


def reviews(gw):
    row, = gw.read(PLANS)["items"]
    assert parse(row["plan"]["canonical"])["search_space"]["trials"] == 8
    assert row["progress"]["observed_trials"] == 4
    assert row["progress"]["accepted"] == [1, 2, 3, 4]
    assert row["progress"]["matrix_finding"]["top_trials"][0]["score"] == "-0.425"
    assert {item["status"] for item in row["dispositions"]} == {
        "pending_review", "adopted_to_validation", "rejected_counterexample", "deflated_below_threshold",
    }


def chain(gw):
    assert not gw.read(CATALOG)["items"]
    rows = gw.read(PLANS)["items"]
    assert len(rows) == 3 and all("dispositions" not in row for row in rows)
    kinds = {row["progress"]["matrix_finding"]["task_type"]: row["progress"] for row in rows}
    assert kinds["factor_mining"]["observed_trials"] == 4
    assert kinds["factor_mining"]["matrix_finding"]["top_trials"][0]["score"] == "-0.3407407407407407407407407407407407"
    assert kinds["factor_combination_search"]["observed_trials"] == 4
    assert kinds["factor_combination_search"]["matrix_finding"]["top_trials"][0]["parameters"]["weight_1"] == "0.48333333"
    deep = kinds["deep_learning_factor"]
    assert deep["accepted"] == [1] and deep["observed_trials"] == 1
    assert len(deep["matrix_finding"]["loss_curve"]) == 10
    assert not deep["matrix_finding"].get("top_trials")


def run(name, verify, upstream, repo, web):
    with TemporaryDirectory() as temp, ExitStack() as stack:
        root = Path(temp)
        data = root / "workspace"
        data.mkdir(mode=0o700)
        tmp = root / "tmp"
        tmp.mkdir(mode=0o700)
        source = Path(__file__).with_name("research_publishers.py")
        env = dict(HOME=str(root), TMPDIR=str(tmp), LC_ALL="C.UTF-8", PATH=os.defpath, PYTHONDONTWRITEBYTECODE="1",
                   FERTILE_RESEARCH_ROOT=str(data), FERTILE_DATA_ROOT=str(data), OPENBLAS_NUM_THREADS="1",
                   OMP_NUM_THREADS="1", PYTHONPATH=os.pathsep.join(str(repo / d) for d in ("python", "tests")))
        subprocess.run([sys.executable, "-B", source, name, data], check=True, timeout=240, env=env, cwd=root)
        verify(Gateway(root, stack, upstream, web, data, accounts=name == "attribution"))
        print("PASS", name, flush=True)


def attribution(gw):
    path = "/api/v1/accounts/subaccounts/history"
    gw.deny(path)
    gw.deny("/api/v1/portfolio?account=demo")
    for child in ("alpha", "beta"):
        page = gw.read(path, daily_sub_account_id=child, daily_limit=1500)
        rows = page["daily_attribution_series"]
        assert len(rows) == 1500 and rows[0]["date"] == "2019-01-02"
        assert all(row["sub_account_id"] == child for row in rows)
        assert all(a["date"] < b["date"] for a, b in zip(rows, rows[1:]))
        assert all(bucket["unrealized_pnl"] is None for row in rows for bucket in row["attribution"].values())
        if child == "alpha":
            changed = rows[0]["attribution"]["simulation"]
            assert changed["event_count"] == 2 and changed["known_fees"] == "0." + "0" * 31 + "3"
            assert changed["net_realized_pnl"] == "0.1"
        prior = gw.read(path, daily_sub_account_id=child, daily_limit=1500,
                        daily_after=page["daily_attribution_next_cursor"])
        first, = prior["daily_attribution_series"]
        assert first["date"] == "2019-01-01" and "daily_attribution_next_cursor" not in prior
        assert prior["attribution"] == page["attribution"]
    recent = gw.read(path, daily_limit=1)
    earlier = gw.read(path, daily_limit=1, daily_after=recent["daily_attribution_next_cursor"])
    end, prev = (entry["daily_attribution_series"][0] for entry in (recent, earlier))
    assert end["date"] == prev["date"] and [end["sub_account_id"], prev["sub_account_id"]] == ["beta", "alpha"]
    for query in ("daily_limit=1501", "daily_sub_account_id=du1234", "daily_limit=1&daily_limit=2",
                  "daily_after=bad", "daily_sub_account_id=alpha&daily_after=2020-01-01%40beta"):
        gw.bad(path + "?" + query)
    upstream = call(gw.upstream, "/api/v1/accounts?account=demo", upstream=True)["accounts"][0]["history"]
    curve = call(gw.port, "/api/v1/portfolio?account=demo", token=gw.token)["snapshot"]["equity_history"]
    assert len(curve) == len(upstream) == 1500 and curve[-1]["twr_return_pct"] == "149.9"
    for before, after in zip(upstream, curve):
        for field in ("equity", "net_cash_flow", "twr_return_pct"):
            assert before.get(field) == after.get(field)


def main():
    suites = {fn.__name__: fn for fn in (drive, dispatch, dense, reviews, chain, sections, horizons, ledger, attribution)}
    parser = argparse.ArgumentParser()
    parser.add_argument("--finance", type=Path, required=True, help="verified isolated Finance binary")
    parser.add_argument("--repo", type=Path, required=True, help="matching Finance source checkout")
    parser.add_argument("--only", action="append", choices=sorted(suites))
    args = parser.parse_args()
    repo = args.repo.resolve(strict=True)
    commit = (Path(__file__).resolve().parents[2] / "openapi/finance.commit").read_text().strip()
    assert subprocess.check_output(["git", "-C", repo, "rev-parse", "HEAD"], text=True).strip() == commit
    assert not subprocess.check_output(["git", "-C", repo, "status", "--porcelain"])
    web = Path(os.environ["WEB_BIN"]).resolve(strict=True)
    for name in (args.only or suites):
        run(name, suites[name], args.finance.resolve(strict=True), repo, web)


if __name__ == "__main__":
    main()
