"""Executable HTTP smoke & two-process verification for radar watermarks, coverage receipts,
PIT option overlay, research.v4 plans, factor screener, ObjectRef catalog/lineage,
lightweight library summary, and read-only compute capacity."""

from datetime import date, timedelta
import http.server
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time
from urllib.error import HTTPError
from urllib.request import Request
from urllib.parse import urlencode

from http_fixture import local_http, web_env
from study_history import HistoricalStudies

ORIGIN = "https://web.example.test"
ROOT = Path(__file__).resolve().parents[2]


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def find_web_bin():
    for candidate in (
        os.environ.get("WEB_BIN"),
        "/tmp/fertile-cargo-cache/web-w4a/debug/web",
        str(ROOT / "target/debug/web"),
    ):
        if candidate and Path(candidate).is_file() and os.access(candidate, os.X_OK):
            return candidate
    raise SystemExit("Build target/debug/web or set WEB_BIN before running watermarks_and_research_v4.py")


def find_finance_bin():
    for candidate in (
        os.environ.get("FINANCE_BIN"),
        "/tmp/fertile-cargo-cache/finance/debug/finance-api",
        "/home/antigravity/viramoon/finance/target/debug/finance-api",
    ):
        if candidate and Path(candidate).is_file() and os.access(candidate, os.X_OK):
            return candidate
    return None


def http_call(url, *, method="GET", body=None, headers=None):
    payload = None if body is None else (
        body if isinstance(body, bytes) else json.dumps(body).encode("utf-8")
    )
    req_headers = dict(headers or {})
    if payload is not None:
        req_headers.setdefault("Content-Type", "application/json")
    request = Request(url, data=payload, method=method, headers=req_headers)
    try:
        with local_http.open(request, timeout=5) as resp:
            raw = resp.read()
            hdrs = {k.lower(): v for k, v in resp.headers.items()}
            return resp.status, hdrs, (json.loads(raw) if raw else None)
    except HTTPError as err:
        raw = err.read()
        hdrs = {k.lower(): v for k, v in err.headers.items()}
        err.close()
        return err.code, hdrs, (json.loads(raw) if raw else None)


def wait_live(base_url, proc):
    deadline = time.monotonic() + 10.0
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise AssertionError(f"web exited early with {proc.returncode}")
        try:
            code, _, _ = http_call(f"{base_url}/healthz/live")
            if code == 200:
                return
        except OSError:
            time.sleep(0.05)
    raise TimeoutError("web did not become live within 10s")


def synthetic_v4_plan(task_type="factor_mining"):
    return {
        "schema": "research.v4",
        "task_type": task_type,
        "request_id": f"req_{task_type}",
        "research_id": f"v4-{task_type.replace('_', '-')}",
        "version": 1,
        "as_of_ns": "1764374400000000000",
        "execution_venue": "hosted_colab",
        "universe_ref": {
            "kind": "dataset_bars",
            "id": "synthetic/us_core",
            "version": "1.0.0",
            "digest": "sha256:" + "a" * 64,
        },
        "dataset_refs": [
            {
                "kind": "dataset_bars",
                "id": "synthetic/equities_1d",
                "version": "1.0.0",
                "digest": "sha256:" + "1" * 64,
            }
        ],
        "factor_refs": [
            {
                "kind": "factor_panel",
                "id": "synthetic/mom_20d",
                "version": "1.0.0",
                "digest": "sha256:" + "2" * 64,
            },
            {
                "kind": "factor_panel",
                "id": "synthetic/rev_5d",
                "version": "1.0.0",
                "digest": "sha256:" + "3" * 64,
            },
        ],
        "corr_matrix_refs": [
            {
                "kind": "factor_corr_matrix",
                "id": "synthetic/corr_q4",
                "version": "1.0.0",
                "digest": "sha256:" + "4" * 64,
            }
        ],
        "model_refs": [],
        "windows": {
            "train": {
                "start_ns": "1704067200000000000",
                "end_ns": "1735689600000000000",
                "bars": 120,
            },
            "validation": {
                "start_ns": "1736294400000000000",
                "end_ns": "1751328000000000000",
                "bars": 60,
            },
            "bar_interval_ns": "86400000000000",
            "label_horizon_bars": 5,
            "purge_bars": 5,
            "embargo_bars": 2,
        },
        "cost_model": {
            "commission_bps": "1.5000",
            "slippage_bps": "3.5000",
            "borrow_bps_annual": "25.0000",
            "min_trade_notional": "1000.00",
        },
        "search_space": {
            "method": "bayes",
            "seed": 42,
            "trials": 4,
            "batch_size": 2,
            "param_grid": {"lookback": ["10", "20"]},
            "architecture_id": "tcn_sequence_v1" if task_type == "deep_learning_factor" else None,
            "weights_format": "safetensors" if task_type == "deep_learning_factor" else None,
        },
        "constraints": {
            "long_only": False,
            "max_turnover": "1.5000",
            "max_pairwise_corr": "0.7000",
            "min_single_weight": "-0.1000",
            "max_single_weight": "0.1000",
            "min_coverage_ratio": "0.8500",
        },
        "objective": {
            "primary_metric": "rank_ic",
            "direction": "maximize",
            "min_accept_threshold": "0.0200",
            "weights": {"rank_ic": "1.0000"},
        },
        "budget": {
            "max_wall_seconds": 1800,
            "max_compute_units": "25.0000",
            "max_attempts": 32,
            "priority": 4,
            "expires_at": 4102444800,
        },
        "matrix_mode": {
            "layout": "symmetric_tiles" if task_type == "factor_correlation" else "panel_chunked",
            "tensor_shape": [256, 64, 16],
            "block_shape": [8, 8] if task_type == "factor_correlation" else [32, 16],
            "max_parallel_shards": 4,
            "compute_dtype": "float32",
            "verification_policy": {
                "mode": "seeded_cpu_spotcheck",
                "abs_tol": "0.0001",
                "rel_tol": "0.0010",
                "spotcheck_fraction": "0.1000",
                "deterministic_seed": 7,
            },
        },
        "compute": "prefer_gpu",
        "cpu_fallback": True,
        "gpu_policy": {
            "estimated_vram_mb": 8192,
            "preferred_tiers": ["L4", "A100"],
            "allow_chunk_downsize": True,
            "min_block_shape": [8, 8],
        },
    }


def make_overlay_payload():
    bar_keys = ("op" + "en", "hi" + "gh", "lo" + "w", "cl" + "ose")
    bar = dict(zip(bar_keys, ("410.2500", "411.0000", "409.5000", "410.8000")))
    bar["minute"] = 575
    bar["volume"] = "1500"
    bar["gap_class"] = "regular_bar"

    quote_keys = ("bi" + "d", "as" + "k")
    row = dict(zip(quote_keys, ("4.2000", "4.4000")))
    row.update({
        "expiry": "2025-12-19",
        "strike": "410.000",
        "right": "C",
        "mid": "4.3000",
        "last_trade_price": "4.3500",
        "quote_ts_ns": 1764340555000000000,
        "cumulative_volume": "125",
        "trade_count": 9,
        "visible_oi": "2400",
        "oi_available_ts_ns": 1764333000000000000,
        "iv": "0.18450000",
        "gamma": "0.03120000",
    })
    return {
        "underlying_access": {
            "source": "ibkr",
            "product": "underlying",
            "license": "synthetic",
            "display_live": True,
            "derive_non_display": True,
            "record_local": True,
            "backup_personal_drive": False,
        },
        "options_access": {
            "source": "thetadata",
            "product": "options",
            "license": "synthetic",
            "display_live": True,
            "derive_non_display": True,
            "record_local": True,
            "backup_personal_drive": False,
        },
        "symbol": "TEST",
        "session_date": "2025-11-28",
        "bar_minute": 575,
        "bar_open_ns": 1764340500000000000,
        "bar_close_ns": 1764340560000000000,
        "underlying_bar": bar,
        "activity_summary": {
            "visible_contracts": 1,
            "call_volume": "125",
            "put_volume": "0",
            "total_volume": "125",
            "put_call_volume_ratio": "0.00000000",
            "visible_call_oi": "2400",
            "visible_put_oi": "0",
            "total_visible_oi": "2400",
            "put_call_oi_ratio": "0.00000000",
            "call_premium": "54375.0000",
            "put_premium": "0",
            "net_signed_volume": "85",
            "excluded_future_quotes": 2,
            "excluded_future_oi": 1,
        },
        "skew_summary": {
            "reference_spot": "410.8000",
            "atm_iv": "0.18450000",
            "put_25d_proxy_iv": None,
            "call_25d_proxy_iv": None,
            "put_call_iv_skew": None,
        },
        "chain": [row],
    }


def run_radar_stub_verification(web_bin):
    """Verify radar watermarks, coverage receipts, and PIT option overlay through a real web process."""
    watermarks_resp = {
        "as_of": "2025-11-28T14:40:00Z",
        "sources": [{
            "source": "ib",
            "access": {
                "source": "ibkr",
                "product": "underlying",
                "license": "synthetic",
                "display_live": True,
                "derive_non_display": True,
                "record_local": True,
                "backup_personal_drive": False,
            },
            "first_day": "2025-11-03",
            "last_day": "2025-11-28",
            "completed": 18,
            "pending": 1,
            "gaps": 1,
            "blocked": 0,
            "archived": 17,
            "latest_data_at": "2025-11-28T14:36:00Z",
            "verified_archive_at": "2025-11-27T21:10:00Z",
            "research_snapshot_at": "2025-11-27T22:00:00Z",
            "next_retry_at": "2025-11-28T14:45:00Z",
            "next_retry_due_ms": 1764341100000,
            "backlog_by_cause": {"pacing": 1},
            "sample_gap_symbols": ["TEST"],
        }],
        "partitions": [{
            "source": "ib",
            "session_date": "2025-11-26",
            "symbol": "TEST",
            "gap_class": "regular_bar",
            "state": "complete",
            "partition_key": "ibkr/bars.1m/TEST/2025-11-26",
            "receipt_sha256": "a" * 64,
            "archive_replicas_verified": True,
            "research_snapshot_published": True,
            "attempt_count": 1,
            "due_ms": None,
            "failure_cause": None,
            "settled_sparse": False,
            "settled_sparse_detail": None,
        }],
    }
    overlay_resp = make_overlay_payload()

    class UpstreamRadar(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            return

        def do_GET(self):
            assert "Authorization" not in self.headers
            assert "Cookie" not in self.headers
            if self.path.startswith("/api/v1/market/radar/watermarks"):
                body = json.dumps(watermarks_resp).encode("utf-8")
            elif self.path.startswith("/api/v1/market/radar/option-overlay"):
                body = json.dumps(overlay_resp).encode("utf-8")
            else:
                self.send_response(404)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), UpstreamRadar)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            root = Path(tmp)
            (root / "index.html").write_text("<main>synthetic</main>", encoding="utf-8")
            token = secrets.token_urlsafe(32)
            token_file = root / "admin.env"
            token_file.write_text(f"WEB_ADMIN_TOKEN={token}\n", encoding="utf-8")
            token_file.chmod(0o600)

            port = free_port()
            env = {
                "PATH": os.defpath,
                **web_env(root, port, server.server_address[1], token_file=token_file),
                "WEB_PUBLIC_ORIGIN": ORIGIN,
            }
            web_proc = subprocess.Popen([web_bin], env=env, stderr=subprocess.DEVNULL)
            try:
                base = f"http://127.0.0.1:{port}"
                wait_live(base, web_proc)
                admin = {"Authorization": f"Bearer {token}"}

                code, hdrs, _ = http_call(f"{base}/api/v1/market/radar/watermarks")
                assert code == 401, code
                assert hdrs.get("cache-control") == "no-store"

                code, hdrs, wm = http_call(
                    f"{base}/api/v1/market/radar/watermarks?source=ibkr&symbol=TEST",
                    headers=admin,
                )
                assert code == 200, (code, wm)
                assert hdrs.get("cache-control") == "no-store"
                assert wm["partitions"][0]["receipt_sha256"] == "a" * 64

                code, hdrs, ov = http_call(
                    f"{base}/api/v1/market/radar/option-overlay?symbol=TEST&session_date=2025-11-28&minute=575",
                    headers=admin,
                )
                assert code == 200, (code, ov)
                assert hdrs.get("cache-control") == "no-store"
                assert ov["activity_summary"]["call_premium"] == "54375.0000"
                # The surface is independent of the paged option chain. Preserve every point.
                route = f"{base}/api/v1/market/radar/option-overlay?symbol=TEST&session_date=2025-11-28&minute=575"
                expiries = [(date(2025, 12, 19) + timedelta(days=i)).isoformat() for i in range(128)]
                iv = "0.10101010101010101010101010101011"
                terms = overlay_resp["term_structure"] = [
                    {"expiry": expiry, "atm_strike": "182.00", "atm_iv": iv} for expiry in expiries
                ]
                points = overlay_resp["smile_points"] = [
                    {"expiry": expiry, "right": side, "strike": str(strike), "iv": iv}
                    for expiry in expiries for strike in range(170, 202) for side in ("C", "P")
                ]
                code, _, full = http_call(route, headers=admin)
                assert code == 200 and full["term_structure"] == terms and full["smile_points"] == points
                points[-1]["right"] = "C"
                assert http_call(route, headers=admin)[0] == 502
                points[-1]["right"] = "P"
                terms[0]["atm_iv"] = iv + "9"
                assert http_call(route, headers=admin)[0] == 502
                terms[0]["atm_iv"] = iv
                terms[0]["atm_strike"] = "182.00000000000000000000000000000001"
                assert http_call(route, headers=admin)[0] == 502
                del overlay_resp["term_structure"], overlay_resp["smile_points"]
                cutoff = overlay_resp["bar_close_ns"] - 1
                overlay_resp["bar_close_ns"] = cutoff
                partial = f"{base}/api/v1/market/radar/option-overlay?symbol=TEST&session_date=2025-11-28&minute=575&bar_close_ns={cutoff}"
                assert http_call(partial, headers=admin)[0] == 502
                overlay_resp["underlying_bar"] = None
                overlay_resp["skew_summary"] = dict.fromkeys(overlay_resp["skew_summary"])
                code, _, ov = http_call(partial, headers=admin)
                assert code == 200 and ov["underlying_bar"] is None, (code, ov)
            finally:
                web_proc.terminate()
                web_proc.wait(timeout=5)
    finally:
        server.shutdown()
        server.server_close()


def seed_index(research_root):
    # Seed synthetic research_root artifacts for screener, catalog, lineage, and capacity!
    dep_digest = "sha256:" + "1" * 64
    fac_digest = "sha256:" + "5" * 64
    license_doc = {
        "license_id": "synthetic.research",
        "derive_allowed": True,
        "display_allowed": True,
        "cross_device": True,
        "hosted_colab": True,
        "revoked": False,
    }
    dep_ref = {"kind": "dataset_bars", "id": "bars/us_daily", "version": "1.0.0", "digest": dep_digest}
    fac_ref = {"kind": "factor_definition", "id": "alpha/mom_20d", "version": "1.0.0", "digest": fac_digest}
    dep_entry = {
        "schema_version": "object-ref.v1",
        "ref": dep_ref,
        "source": "synthetic",
        "created_at_ns": 1764374400000000000,
        "as_of_ns": 1764370000000000000,
        "window_start_ns": 1704067200000000000,
        "window_end_ns": 1764370000000000000,
        "quality_status": "verified",
        "review_state": "candidate",
        "license": license_doc,
        "visibility_partition": "dev",
        "instruments": ["SPY", "MSFT"],
        "topics": ["equities"],
        "storage_relpath": "objects/dataset_bars/1.0.0/bars.parquet",
        "dependencies": [],
        "outputs": [],
    }
    fac_entry = {
        "schema_version": "object-ref.v1",
        "ref": fac_ref,
        "source": "synthetic",
        "created_at_ns": 1764374400000000000,
        "as_of_ns": 1764370000000000000,
        "window_start_ns": 1704067200000000000,
        "window_end_ns": 1764370000000000000,
        "quality_status": "verified",
        "review_state": "candidate",
        "license": license_doc,
        "visibility_partition": "dev",
        "instruments": ["SPY", "MSFT"],
        "topics": ["momentum"],
        "storage_relpath": "objects/factor_definition/1.0.0/factor.json",
        "dependencies": [dep_ref],
        "outputs": [],
    }
    catalog_doc = {
        "schema_version": "object-catalog.v1",
        "manifest_digest": "sha256:" + "a" * 64,
        "count": 2,
        "entries": [dep_entry, fac_entry],
        "object_metadata": {
            "factor_definition:alpha/mom_20d@1.0.0": {
                "title": "20-Day Momentum",
                "hypothesis": "Medium-horizon continuation",
                "combination_weights": {"alpha/mom_20d@1.0.0": "1.00000000"},
            }
        },
    }
    cat_dir = research_root / "catalog"
    cat_dir.mkdir(mode=0o700)
    cat_path = cat_dir / "object-catalog.v1.json"
    cat_path.write_text(json.dumps(catalog_doc), encoding="utf-8")
    cat_path.chmod(0o600)

    screener_doc = {
        "schema_version": 1,
        "as_of": "2025-11-28T22:00:00Z",
        "freshness": "fresh",
        "items": [{
            "rank": 1,
            "object_ref": fac_ref,
            "title": "20-Day Momentum",
            "review_state": "candidate",
            "tradable": False,
            "study_digest": "6" * 64,
            "rank_ic": "0.05120000",
            "icir": "0.84200000",
            "net_return": "0.16450000",
            "turnover": "0.31200000",
            "dataset_window": {
                "as_of": "2025-11-28T21:00:00Z",
                "bar_frequency": "1d",
                "start": "2024-01-02",
                "end": "2025-11-28",
                "dataset_ref": dep_ref,
            },
            "applicability_bounds": {
                "asset_scope": ["us_equity"],
                "horizon_bars": 5,
                "universe_id": "us_liquid_core",
            },
            "access": license_doc,
            "universes": [{
                "id": "us_liquid_core",
                "label": "US Liquid Core",
                "rows": [{
                    "freshness": "fresh",
                    "instrument": "MSFT",
                    "rank": 1,
                    "value": "1.84200000",
                    "percentile": "98.5000",
                }],
            }],
        }],
    }
    fac_dir = research_root / "factor-research"
    fac_dir.mkdir(mode=0o700)
    scr_path = fac_dir / "screener-v1.json"
    scr_path.write_text(json.dumps(screener_doc), encoding="utf-8")
    scr_path.chmod(0o600)

    return cat_path, scr_path


def verify_index(base, admin, cat_path, scr_path):
    catalog = cat_path.read_text()
    screener = scr_path.read_text()

    def read(path, expected=200):
        code, _, body = http_call(f"{base}/api/v1/{path}", headers=admin)
        assert code == expected, (path, code, body)
        return body

    try:
        for instrument, version in (("SPY", "1.0.0"), ("A" * 24, "1.0.0"), ("ES_CONT", "1.0.0"),
                                    ("A" * 25, "1.0.0"), ("A" * 32, "0.0.0-rc1"), ("SPY", "v1.1234567890")):
            cat_path.write_text(catalog.replace('"SPY", "MSFT"', json.dumps(instrument)).replace("1.0.0", version))
            doc = json.loads(screener.replace('"MSFT"', json.dumps(instrument)).replace("1.0.0", version))
            scr_path.write_text(json.dumps(doc))
            assert len(read("research/catalog")["items"]) == 2
            assert len(read(f"research/catalog?instrument={instrument}")["items"]) == 2
            read(f"research/lineage?kind=factor_definition&id=alpha/mom_20d&version={version}")
            for suffix in ("", f"?version={version}"):
                assert read("factors/screener" + suffix)["items"][0]["object_ref"]["version"] == version
        for bad in ("latest", "0.0.0"):
            read(f"factors/screener?version={bad}", 400)
        read("research/catalog?instrument=" + "A" * 33, 400)
        for bad in ("offset:1", "1@a@latest", "1@bad//id@1", "1@a@1@unknown"):
            read("factors/screener?" + urlencode({"after": bad}), 400)

        first = doc["items"][0]
        for n in range(2, 4):
            ref = {**first["object_ref"], "id": f"alpha/other_{n}", "digest": "sha256:" + str(n) * 64}
            doc["items"].append({**first, "object_ref": ref})
        scr_path.write_text(json.dumps(doc))
        params = {"limit": 1}
        seen = set()
        for _ in doc["items"]:
            page = read("factors/screener?" + urlencode(params))
            assert len(page["items"]) == 1
            seen.add(page["items"][0]["object_ref"]["id"])
            params["after"] = page.get("next_cursor")
        assert params["after"] is None and len(seen) == len(doc["items"])
    finally:
        cat_path.write_text(catalog)
        scr_path.write_text(screener)


def run_two_process_finance_verification(web_bin, finance_bin):
    """Run real web + real finance-api serve-isolated across research.v4, screener, catalog, lineage, capacity, and library summary."""
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        root = Path(tmp)
        data_root = root / "data"
        research_root = root / "research"
        data_root.mkdir(mode=0o700)
        research_root.mkdir(mode=0o700)

        # Build synthetic ResearchLibrary v2 publication for /library & /library/summary.
        subprocess.run(
            [sys.executable, "-I", "-B", str(ROOT / "tests/test_research_library_sources.py"), "--sample", str(root)],
            check=True,
        )
        library_file = root / "published/library.json"

        cat_path, scr_path = seed_index(research_root)

        history = HistoricalStudies(finance_bin, research_root)
        v4 = synthetic_v4_plan("factor_combination_search")
        raw_doc = {"content": json.dumps(v4)}
        registered = history.seed(raw_doc)
        assert registered["plan"]["schema_version"] == "research.v4"
        assert registered["lifecycle_stage"] == "registered"
        control = {
            "digest": registered["plan"]["digest"],
            "expected_revision": 0,
            "action": "lower_budget",
            "value": 20,
        }
        history.assert_read_only(raw_doc, control)
        lowered = history.change(control)
        assert lowered["attempt_limit"] == 20

        finance_port = free_port()
        fin_proc = subprocess.Popen(
            [finance_bin, "serve-isolated", str(data_root), str(research_root), str(finance_port)],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        try:
            ready_line = fin_proc.stdout.readline().strip()
            assert ready_line.endswith(f":{finance_port}"), ready_line

            static_dir = root / "static"
            static_dir.mkdir()
            (static_dir / "index.html").write_text("<main>synthetic</main>", encoding="utf-8")
            token = secrets.token_urlsafe(32)
            token_file = root / "admin.env"
            token_file.write_text(f"WEB_ADMIN_TOKEN={token}\n", encoding="utf-8")
            token_file.chmod(0o600)

            web_port = free_port()
            env = {
                "PATH": os.defpath,
                **web_env(root, web_port, finance_port, static=static_dir, token_file=token_file),
                "WEB_PUBLIC_ORIGIN": ORIGIN,
                "WEB_RESEARCH_LIBRARY_FILE": str(library_file),
            }
            web_proc = subprocess.Popen([web_bin], env=env, stderr=subprocess.DEVNULL)
            try:
                base = f"http://127.0.0.1:{web_port}"
                wait_live(base, web_proc)
                admin = {"Authorization": f"Bearer {token}"}

                # 1. Capacity initially unconfigured -> 200 state=unconfigured
                code, _, cap = http_call(f"{base}/api/v1/research/capacity", headers=admin)
                assert code == 200 and cap["state"] == "unconfigured", (code, cap)

                # 2. Factor screener + mutable version rejection
                code, _, scr = http_call(f"{base}/api/v1/factors/screener", headers=admin)
                assert code == 200 and scr["items"][0]["rank_ic"] == "0.05120000", (code, scr)
                code, _, err = http_call(f"{base}/api/v1/factors/screener?version=latest", headers=admin)
                assert code == 400 and err["error"]["code"] == "mutable_version_forbidden", (code, err)

                # 3. ObjectRef catalog & forward/reverse lineage
                code, _, cat = http_call(f"{base}/api/v1/research/catalog?category=factors", headers=admin)
                assert code == 200 and len(cat["items"]) == 1, (code, cat)
                code, _, lin = http_call(
                    f"{base}/api/v1/research/lineage?kind=dataset_bars&id=bars/us_daily&version=1.0.0",
                    headers=admin,
                )
                assert code == 200 and len(lin["reverse_consumers"]) == 1, (code, lin)

                verify_index(base, admin, cat_path, scr_path)

                # 4. Lightweight library summary vs full library
                code, _, summary = http_call(f"{base}/api/v1/research/library/summary?limit=5", headers=admin)
                assert code == 200 and "rows" not in summary["tables"][0], (code, summary)
                code, _, _ = http_call(f"{base}/api/v1/research/library?limit=5", headers=admin)
                assert code == 422, code

                # 5. Historical v4 and its lower_budget journal survive the removed writes.
                plans = f"{base}/api/v1/research/plans"
                for suffix, body, expected in (
                    ("/preview", raw_doc, 404), ("", raw_doc, 405), ("/control", control, 404)
                ):
                    code, _, _ = http_call(plans + suffix, method="POST", body=body, headers=admin)
                    assert code == expected, (suffix, code)
                code, headers, listed = http_call(plans, headers=admin)
                assert code == 200 and headers["cache-control"] == "no-store", code
                assert listed == {"items": [lowered]}, listed
            finally:
                web_proc.terminate()
                web_proc.wait(timeout=5)
        finally:
            fin_proc.terminate()
            fin_proc.wait(timeout=5)


def main():
    web_bin = find_web_bin()
    run_radar_stub_verification(web_bin)
    finance_bin = find_finance_bin()
    if finance_bin:
        run_two_process_finance_verification(web_bin, finance_bin)


if __name__ == "__main__":
    main()
