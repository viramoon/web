#!/usr/bin/env python3
"""Run the real Strategy Lab package and Web with the SDK's synthetic workspace."""

import argparse
import json
import os
from hashlib import sha256
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request

from core_http import reserve_port
from http_fixture import local_http, web_env
from study_evidence import serve, SESSION

LAB = "/api/v1/strategy-lab"
CURVE = LAB + "/study-curve"


def canonical(value):
    return (json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False) + "\n").encode()


def invalid_number(_):
    raise AssertionError("lab returned non-integral JSON number")


def read(data):
    return json.loads(data, parse_float=invalid_number, parse_constant=invalid_number)


def projection(value):
    shown = {k: v for k, v in value.items() if k != "projection_digest"}
    assert value["projection_digest"] == sha256(canonical(shown)).hexdigest()
    assert value["digest"] != value["projection_digest"]
    assert b"benchmark_return" not in canonical(value)


def check(root, finance, launcher, *, derived_only=False):
    lab = root / "lab"
    subprocess.run(
        [sys.executable, "-B", Path(__file__).resolve().with_name("strategy_lab_history.py"), lab]
        + (["--derived-only"] if derived_only else []),
        env={"PYTHONPATH": os.pathsep.join(str(finance / d) for d in ("python", "tests"))},
        cwd=root, timeout=120, check=True,
    )

    def cli(action, payload):
        return read(subprocess.check_output(
            [launcher, "-I", "-B", "-m", "fertile_finance.runtime.strategy_lab", action],
            env={"FERTILE_LAB_ROOT": str(lab)}, input=canonical(payload), cwd="/", timeout=20,
        ))

    token = secrets.token_urlsafe(32)
    secret = root / "test.env"
    secret.touch(mode=0o600)
    secret.write_text(f"WEB_ADMIN_TOKEN={token}\n")
    static = root / "dist"
    static.mkdir()
    (static / "index.html").write_text("<main>synthetic</main>")
    port = reserve_port()
    origin = f"http://127.0.0.1:{port}"
    env = web_env(root, port, reserve_port(), static=static, token_file=secret)
    env.update(WEB_STRATEGY_LAB_PYTHON=str(launcher), FERTILE_LAB_ROOT=str(lab))

    def live():
        with local_http.open(origin + "/healthz/live", timeout=2) as response:
            return response.status == 200

    def request(path, headers, status=200, method="GET", data=None):
        req = Request(origin + path, headers=headers, method=method,
                      data=canonical(data) if data is not None else None)
        try:
            response = local_http.open(req, timeout=20)
        except HTTPError as e:
            response = e
        with response:
            raw = response.read()
            assert response.status == status, (path.split("?")[0], response.status, status)
            assert response.headers["Cache-Control"] == "no-store"
            if status >= 400:
                assert str(root).encode() not in raw and b"curve_digest" not in raw
            return read(raw) if raw else None, response.headers

    with serve([os.environ["WEB_BIN"], "serve"], env, root / "web.log", live):
        auth = {"Origin": origin, "Authorization": "Bearer " + token}
        session, http = request(SESSION, auth, 201, method="POST")
        holder = {"Origin": origin, "Cookie": http["Set-Cookie"].split(";", 1)[0]}
        for path in [LAB, LAB + "/studies", LAB + "/feedback", CURVE]:
            for method in ["GET", "HEAD"]:
                request(path, {}, 401, method=method)
                request(path, {**holder, "Origin": "https://other.example.test"}, 403, method=method)
        request(CURVE, holder, 405, method="POST")
        book, _ = request(LAB, holder)
        assert book == cli("catalog", {})
        assert not book["can_activate"]
        assert book["strategies"][0]["object_ref"]["kind"] == "strategy_template"
        assert book["factors"][0]["object_ref"]["kind"] == "factor_definition"
        payload = dict(strategy_id="anchor", version="1", scope=book["scope"],
                       config=book["strategies"][0]["config"])
        headers = {**holder, "Content-Type": "application/json",
                   "X-CSRF-Token": session["csrf_token"], "Idempotency-Key": secrets.token_hex(16)}
        result, _ = request(LAB + "/backtest", headers, method="POST", data=payload)
        assert result == cli("backtest", payload)
        assert len(result["equity_curve"]) == 1500
        assert result["equity_curve"][-1]["total_return"] == result["metrics"]["total_return"]
        if derived_only:
            assert b"benchmark_return" not in canonical(result)
            page, _ = request(LAB + "/studies", holder)
            assert page == cli("studies", {})
            study, = page["studies"]
            item, = study["rounds"]
            projection(item)
            trial = item["trials"][0]
            params = dict(study=study["id"], number=item["number"], digest=item["digest"], trial=0)
            detail, _ = request(CURVE + "?" + urlencode(params), holder)
            assert detail == cli("study-curve", params)
            projection(detail)
            assert len(detail["curve"]) == 1500
            assert detail["curve_digest"] == trial["curve_digest"]
            assert detail["digest"] == item["digest"]
            by_date = {p["date"]: p for p in detail["curve"]}
            assert all(by_date[p["date"]] == p for p in trial["curve"])
            print("PASS derived-only direct and enhanced strategy curves, 1500 points without benchmarks")
            return
        assert all("benchmark_return" in point for point in result["equity_curve"])
        assert result["equity_curve"][0]["benchmark_return"] == "0"

        rows = {}
        refs = {}
        pages = []
        cursor = {}
        while True:
            path = LAB + "/studies" + ("?" + urlencode(cursor) if cursor else "")
            page, _ = request(path, holder)
            assert page == cli("studies", cursor)
            pages.append([])
            for study in page["studies"]:
                assert study["object_ref"]["kind"] == "study_run"
                key = study["id"]
                assert refs.setdefault(key, study["object_ref"]) == study["object_ref"]
                history = rows.setdefault(key, {})
                for item in study["rounds"]:
                    if history:
                        previous = history[next(reversed(history))]
                        assert previous["number"] == item["number"] + 1
                        assert previous["parent"] == item["digest"]
                    history[item["number"]] = item
                    if key == "dense-research":
                        pages[-1].append(item["number"])
            if page["next_cursor"] is None:
                break
            cursor = {"cursor": page["next_cursor"]}
        assert pages == [[2], [1]]
        newer = rows["dense-research"][2]
        assert len(newer["trials"]) == 11
        dense = rows["dense-research"][1]
        assert len(dense["trials"]) == 9
        assert [len(e["rows"]) for e in dense["exhibits"][:2]] == [21, 120]
        assert "121" in dense["exhibits"][1]["description"]
        assert len({v["holding_bars"] for v in dense["trials"]}) > 1
        assert any("搜索" in e["title"] for e in dense["exhibits"])

        def review(item, i, trial):
            params = dict(study="dense-research", number=item["number"], digest=item["digest"], trial=i)
            path = CURVE + "?" + urlencode(params)
            detail, _ = request(path, holder)
            assert detail == cli("study-curve", params)
            assert all(detail[k] == v for k, v in params.items())
            result = trial["result"]
            assert detail["original_points"] == result["training_periods"] + result["validation_periods"] + 1
            points = detail["curve"]
            assert len(points) == 1500 and 120 < len(trial["curve"]) < len(points)
            assert detail["label"] == trial["label"]
            assert trial["curve_digest"] == detail["curve_digest"] == sha256(canonical(points)).hexdigest()
            assert detail["validation_start"] == item["data"]["validation_start"]
            assert points[-1]["total_return"] == result["metrics"]["total_return"]
            by_date = {p["date"]: p for p in points}
            assert all(by_date[p["date"]] == p for p in trial["curve"])
            assert (points[0], points[-1]) == (trial["curve"][0], trial["curve"][-1])
            return path, params

        for row in (newer, dense):
            for i, trial in enumerate(row["trials"]):
                path, params = review(row, i, trial)
        request(CURVE + "?" + urlencode({**params, "digest": newer["digest"]}), holder, 409)
        request(path + "&trial=0", holder, 422)
        request(path + "&label=private", holder, 422)
        # A stale reading copy cannot satisfy the next request after withdrawal.
        curve = lab / "studies/dense-research/curves" / (trial["curve_digest"] + ".json")
        curve.rename(root / "withdrawn")
        request(path, holder, 503)
        assert request(LAB + "/studies?" + urlencode(cursor), holder)[0] == page
        minute = rows["minute-research"][1]
        assert minute["data"]["validation_start_at"].endswith("Z")
        assert minute["trials"][0]["missing_labels"] > 0
        # The fixture permits derivation on minute data, but not displaying
        # the price path. Preserve the review identity, verify the reading
        # digest separately, and keep the strategy points.
        projection(minute)
        assert minute["trials"][0]["curve"]
        assert "projection_digest" not in dense
        assert dense["trials"][0]["curve"][0]["benchmark_return"] == "0"
        assert rows["late-observation"][1]["data"]["observations_only"]
        assert rows["late-observation"][1]["trials"] == []
        network = rows["network-explanation"][1]
        assert len(network["plan_digests"]) == 1
        model, = network["models"]
        assert len(model["loss_curve"]) == 8 and len(model["feature_importance"]) == 5
        assert {b["output"] for b in model["calibration_bins"]} == {
            "forecast_return", "volatility", "drawdown",
        }
        feedback, _ = request(LAB + "/feedback", holder)
        assert feedback == cli("feedback", {})
        transfer, = feedback["transfers"]
        assert dense["transfer_requests"] == [transfer["request"]]
        assert transfer["source_coverage"][0]["state"] == "partial"
        # Revoke the synthetic primary after a successful read in the same session.
        # The enhanced path must fail, but the immutable archived summary survives.
        (root / "withdrawn").rename(curve)
        index = lab / "dev" / "research-dataset-index.v1.json"
        document = read(index.read_bytes())
        domain = dense["data"]["domain"]
        version = dense["data"]["version"]
        source = document["datasets"][f"dataset_bars:{domain}:{version}"]
        assert source["license_flags"]["display_allowed"] is True
        source["license_flags"]["revoked"] = True
        index.write_bytes(canonical(document))
        request(path, holder, 422)
        restricted, _ = request(LAB + "/studies", holder)
        assert restricted == cli("studies", {}) and restricted["scope"] is None
        same = next(s for s in restricted["studies"] if s["id"] == "dense-research")
        assert same["object_ref"] == refs["dense-research"]
        # Removing benchmarks can shrink two pages to one, changing the
        # in-page offset. Resolve a round by its durable identity.
        projected = next(r for r in same["rounds"] if r["number"] == newer["number"])
        assert projected["digest"] == newer["digest"] and projected["parent"] == dense["digest"]
        projection(projected)
        assert len(projected["trials"]) == len(newer["trials"])
        for before, after in zip(newer["trials"], projected["trials"]):
            assert before["curve_digest"] == after["curve_digest"]
            assert after["curve"] == [{k: v for k, v in point.items() if k != "benchmark_return"}
                                      for point in before["curve"]]
        assert not (lab / "execution.json").exists()
        assert not any(p.is_file() for p in (lab / "isolated").rglob("*"))
        # A reading machine may have received the archive without a local
        # strategy catalog. Preserve the same licensed projection and identity.
        (lab / "catalog.json").rename(root / "detached-catalog")
        request(LAB, holder, 503)
        archive, _ = request(LAB + "/studies", holder)
        assert archive == restricted == cli("studies", {})
        request(LAB + "/studies", {}, 401)
    log = (root / "web.log").read_text()
    assert token not in log and dense["digest"] not in log and str(lab) not in log
    print("PASS synthetic SDK → Web HTTP: 2 pages, (11+9)×1500 reviewed points, direct 1500, sparse minutes, "
          "observations, 21/121 rows, models, transfers, private access and withdrawal")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--finance", type=Path, required=True, help="matching Finance checkout")
    parser.add_argument("--launcher", type=Path, required=True, help="isolated strategy-lab-python")
    options = parser.parse_args()
    for derived_only in (True, False):
        with tempfile.TemporaryDirectory() as directory:
            check(Path(directory).resolve(), options.finance.resolve(), options.launcher.resolve(),
                  derived_only=derived_only)
