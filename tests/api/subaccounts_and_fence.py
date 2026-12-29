#!/usr/bin/env python3
"""End-to-end verification of multi-account/virtual sub-accounts, two-tier risk,
5-bucket attribution, confirmation-gated execution mode, strategy switch,
3-tier stop_new_orders fences, read-before-retry 504 handling, and append-only
PostgreSQL audit trail through the production web executable."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from copy import deepcopy
from decimal import Decimal, localcontext
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import tempfile
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request

from core_http import reserve_port, wait_ready
from http_fixture import local_http, postgres, web_env


DIGEST_PARENT_PAPER = "1" * 64
DIGEST_CHILD_PAPER = "2" * 64
DIGEST_PARENT_LIVE = "3" * 64
DIGEST_STRAT_V1 = "a" * 64
DIGEST_STRAT_V2 = "b" * 64


def make_bound_profile(profile_id, version, digest, max_order, max_gross, max_loss, max_dd="500"):
    return {
        "risk_profile_id": profile_id,
        "version": version,
        "digest": digest,
        "max_order_notional": max_order,
        "max_gross_exposure": max_gross,
        "max_daily_buy_notional": max_gross,
        "max_daily_orders": 20,
        "max_daily_loss": max_loss,
        "max_drawdown_bps": max_dd,
        "max_quote_age_ns": 5_000_000_000,
        "max_signal_age_ns": 60_000_000_000,
        "max_symbol_notional": max_order,
        "max_symbol_weight": "0.5",
        "emergency_disabled": False,
    }


def make_utilization(orders_used=2, buy_used="4500.25", gross="12000.50", max_gross="50000"):
    return {
        "daily_orders_used": orders_used,
        "max_daily_orders": 20,
        "daily_buy_notional_used": buy_used,
        "max_daily_buy_notional": max_gross,
        "gross_exposure": gross,
        "max_gross_exposure": max_gross,
        "current_drawdown_bps": "12.5",
        "max_drawdown_bps": "500",
    }


def make_bucket(name, status, counts, fees=None, pnl=None, reasons=None, events=1, filled=1, shares=10):
    return {
        "venue_bucket": name,
        "counts_toward_realized_pnl": counts,
        "completeness_status": status,
        "unknown_reasons": reasons or [],
        "event_count": events,
        "filled_event_count": filled,
        "total_filled_shares_abs": shares,
        "known_fees": fees,
        "net_realized_pnl": pnl,
        "unrealized_pnl": "0" if counts else None,
    }


class SubaccountFinanceStub(BaseHTTPRequestHandler):
    def respond(self, code, data):
        raw = json.dumps(data).encode("utf-8")
        try:
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def check_no_credential_leak(self):
        for hdr in ("Authorization", "Cookie", "X-CSRF-Token"):
            if hdr in self.headers:
                self.server.leaked_headers.append(hdr)

    def do_GET(self):
        self.check_no_credential_leak()
        parsed = urlsplit(self.path)
        path = parsed.path
        query = parse_qs(parsed.query)
        barrier = self.server.sync_reads
        if barrier and path == "/api/v1/accounts/subaccounts/paper_main":
            with self.server.lock:
                self.server.get_calls.append(self.path)
                detail = deepcopy(self.server.build_detail("paper_main"))
            barrier.wait(timeout=3)
            return self.respond(200, detail)
        with self.server.lock:
            self.server.get_calls.append(self.path)
            if path == "/healthz/ready":
                return self.respond(200, {"status": "ready", "checks": []})
            if path == "/api/v1/market/status":
                return self.respond(200, {
                    "state": "ready",
                    "source": "replay",
                    "updated_at": "2026-12-26T00:00:00Z",
                    "max_age_seconds": 180,
                    "instruments": [{"instrument": "SPY.ARCA", "age_seconds": 1, "stale": False}],
                })
            if path == "/api/v1/accounts":
                return self.respond(200, {
                    "state": "available",
                    "generated_ms": 1766700000000,
                    "accounts": [{
                        "id": "paper_main",
                        "view_id": "a" * 32,
                        "source": "ibkr",
                        "mode": "paper",
                        "account_type": "margin",
                        "currency": "USD",
                        "state": "ready",
                        "as_of_ms": 1766700000000,
                        "equity": "100000.00",
                        "cash": "60000.00",
                        "positions": [],
                        "exposures": [],
                        "issues": [],
                        "differences": [],
                        "history": [{"day": "2025-12-25", "at_ms": 1766700000000, "equity": "100000.00", "gap": False}],
                        "statistics": [],
                        "fills": 0,
                        "flows": 0,
                    }],
                })
            if path == "/api/v1/accounts/subaccounts":
                entities = list(self.server.entities.values())
                if "account" in query:
                    entities = [e for e in entities if e["account_id"] == query["account"][0]]
                if "environment" in query:
                    entities = [e for e in entities if e["environment"] == query["environment"][0]]
                if self.server.overview_override is not None:
                    entities = self.server.overview_override
                return self.respond(200, {
                    "state": "available" if entities else "unconfigured",
                    "generated_ms": 1766700000000,
                    "global_fence": self.server.global_fence,
                    "entities": entities,
                })
            if path.startswith("/api/v1/accounts/subaccounts/"):
                aid = path.rsplit("/", 1)[-1]
                if aid not in self.server.entities:
                    return self.respond(404, {"error": {"code": "unknown_entity_account", "message": "not found"}})
                detail = self.server.build_detail(aid)
                if self.server.corrupt_hypothetical_pnl:
                    detail["attribution"]["signal_hypothetical"]["counts_toward_realized_pnl"] = True
                    detail["attribution"]["signal_hypothetical"]["net_realized_pnl"] = "999.99"
                return self.respond(200, detail)
        self.respond(404, {"error": {"code": "not_found", "message": "not found"}})

    def do_POST(self):
        self.check_no_credential_leak()
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length)) if length else {}
        path = urlsplit(self.path).path

        with self.server.lock:
            self.server.post_calls.append((path, body))
            delay_mode = self.server.next_post_timeout_mode
            self.server.next_post_timeout_mode = None

        if delay_mode == "drop_before_commit":
            time.sleep(0.6)
            return self.respond(200, {})

        with self.server.lock:
            code, payload = self.server.handle_post(path, body)

        if delay_mode == "commit_then_timeout":
            time.sleep(0.6)
        self.respond(code, payload)

    def log_message(self, *_args):
        pass


class StatefulSubaccountEngine(ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), SubaccountFinanceStub)
        self.lock = threading.Lock()
        self.get_calls = []
        self.post_calls = []
        self.leaked_headers = []
        self.corrupt_hypothetical_pnl = False
        self.overview_override = None
        self.sync_reads = None
        self.next_post_timeout_mode = None
        self.global_fence = None
        self.in_flight = {
            "paper_main": [{
                "tracking_id": "ord-paper-1",
                "account_id": "paper_main",
                "sub_account_id": "alpha_sub",
                "symbol": "SPY",
                "side": "buy",
                "quantity": 10,
                "filled_quantity": 4,
                "limit_price": "590.25",
                "reserved_cash": "3541.50",
                "status": "submitted_open",
            }],
            "live_main": [],
        }
        self.entities = {
            "paper_main": {
                "account_id": "paper_main",
                "environment": "paper",
                "currency": "USD",
                "portfolio_mode": "netting",
                "connection": {
                    "venue": "ibkr",
                    "state": "connected",
                    "read_only_market_gateway": True,
                    "preflight_passed": True,
                    "preflight_digest": "e" * 64,
                    "last_heartbeat_ns": 1766700000000000000,
                },
                "verified_capital": "100000.000000000001",
                "allocated_capital": "40000.00",
                "unallocated_cash": "60000.000000000001",
                "entity_cash": "96458.500000000001",
                "reserved_cash": "3541.50",
                "cost_basis": "5902.50",
                "equity": "100120.750000000001",
                "equity_peak": "100250.00",
                "realized_pnl": "85.25",
                "unrealized_pnl": "35.50",
                "fees_paid": "2.40",
                "execution_mode": "disabled",
                "execution_enabled": False,
                "live_authorized": False,
                "live_grant_expires_ns": None,
                "block_reasons": [],
                "risk_profile": make_bound_profile(
                    "parent_paper", 1, DIGEST_PARENT_PAPER, "25000", "80000", "5000"
                ),
                "risk_utilization": make_utilization(),
                "reconciliation": {
                    "clean": True,
                    "invariant_holds": True,
                    "reason": None,
                    "external_quarantined": True,
                    "quarantined_symbols": ["TSLA"],
                    "external_unassigned_cash": "-1250.00",
                    "external_unassigned_cost_basis": "1250.00",
                    "external_unassigned_positions": {"TSLA": "5"},
                },
                "active_fences": [],
                "sub_accounts": [{
                    "sub_account_id": "alpha_sub",
                    "allocated_capital": "40000.00",
                    "available_cash": "30556.00",
                    "reserved_cash": "3541.50",
                    "cost_basis": "5902.50",
                    "equity": "40035.50",
                    "equity_peak": "40100.00",
                    "realized_pnl": "85.25",
                    "unrealized_pnl": "35.50",
                    "fees_paid": "2.40",
                    "execution_mode": "disabled",
                    "execution_enabled": False,
                    "switch_state": "steady",
                    "binding_revision": 1,
                    "strategy_version_ref": None,
                    "strategy_digest": None,
                    "pending_strategy_ref": None,
                    "pending_strategy_digest": None,
                    "legacy_strategy_ref": None,
                    "legacy_positions": {},
                    "risk_profile": None,
                    "risk_utilization": make_utilization(2, "4500.25", "5902.50", "30000"),
                    "latest_signal": {
                        "cycle_id": "cyc-20261226-01",
                        "symbol": "SPY",
                        "signal_ts_ns": 1766700000000000000,
                        "target_shares": 20,
                        "active_held_shares": 10,
                        "delta_shares": 10,
                        "reference_price": "590.25",
                    },
                    "block_reasons": ["execution_disabled"],
                    "positions": [{
                        "symbol": "SPY",
                        "asset": "stock",
                        "currency": "USD",
                        "quantity": "10",
                        "cost_basis": "5902.50",
                        "mark_price": "593.80",
                        "market_value": "5938.00",
                        "unrealized_pnl": "35.50",
                    }],
                }],
            },
            "live_main": {
                "account_id": "live_main",
                "environment": "live",
                "currency": "USD",
                "portfolio_mode": "netting",
                "connection": {
                    "venue": "ibkr",
                    "state": "connected",
                    "read_only_market_gateway": True,
                    "preflight_passed": True,
                    "preflight_digest": "f" * 64,
                    "last_heartbeat_ns": 1766700000000000000,
                },
                "verified_capital": "250000.00",
                "allocated_capital": "0",
                "unallocated_cash": "250000.00",
                "entity_cash": "250000.00",
                "reserved_cash": "0",
                "cost_basis": "0",
                "equity": "250000.00",
                "equity_peak": "250000.00",
                "realized_pnl": "0",
                "unrealized_pnl": "0",
                "fees_paid": "0",
                "execution_mode": "disabled",
                "execution_enabled": False,
                "live_authorized": False,
                "live_grant_expires_ns": None,
                "block_reasons": ["live_grant_missing"],
                "risk_profile": make_bound_profile(
                    "parent_live", 1, DIGEST_PARENT_LIVE, "50000", "150000", "10000"
                ),
                "risk_utilization": make_utilization(0, "0", "0", "150000"),
                "reconciliation": {
                    "clean": True,
                    "invariant_holds": True,
                    "reason": None,
                    "external_quarantined": False,
                    "quarantined_symbols": [],
                    "external_unassigned_cash": "0",
                    "external_unassigned_cost_basis": "0",
                    "external_unassigned_positions": {},
                },
                "active_fences": [],
                "sub_accounts": [],
            },
        }

    def build_detail(self, aid):
        ent = self.entities[aid]
        return {
            "entity": ent,
            "open_orders": [{
                "parent_tracking_id": "pord-1",
                "cycle_id": "cyc-20261226-01",
                "symbol": "SPY",
                "side": "buy",
                "total_quantity": 10,
                "filled_quantity": 4,
                "limit_price": "590.25",
                "status": "partially_filled",
                "broker_order_id": "ib-9001",
                "total_broker_fee": "1.20",
                "children": [{
                    "sub_account_id": "alpha_sub",
                    "child_tracking_id": "ord-paper-1",
                    "requested_quantity": 10,
                    "filled_quantity": 4,
                    "apportioned_fee": "1.20",
                    "priority": 1,
                    "strategy_version_ref": "alpha_trend@v1.0.0",
                }],
                "created_ns": 1766700000000000000,
                "updated_ns": 1766700001000000000,
            }] if aid == "paper_main" else [],
            "active_reservations": list(self.in_flight.get(aid, [])),
            "recent_fills": [{
                "broker_fill_id": "fill-1001",
                "parent_tracking_id": "pord-1",
                "symbol": "SPY",
                "side": "buy",
                "filled_quantity": 4,
                "fill_price": "590.10",
                "broker_fee": "1.20",
                "fee_status": "confirmed",
                "fee_quantum": "0.01",
                "at_ms": 1766700000500,
                "attribution_source": "coordinated",
                "allocations": [{
                    "sub_account_id": "alpha_sub",
                    "child_tracking_id": "ord-paper-1",
                    "filled_shares": 4,
                    "apportioned_fee": "1.20",
                    "received_fee_remainder_units": 0,
                }],
            }] if aid == "paper_main" else [],
            "risk_block_history": [{
                "source": "child_risk_profile",
                "tracking_id": "ord-blocked-1",
                "sub_account_id": "alpha_sub",
                "symbol": "QQQ",
                "side": "buy",
                "quantity": 100,
                "decision": "rejected",
                "reason": "order_notional_exceeds_limit",
                "at_ns": 1766699990000000000,
            }] if aid == "paper_main" else [],
            "attribution": {
                "signal_hypothetical": make_bucket(
                    "signal_hypothetical",
                    "hypothetical_unfilled",
                    False,
                    fees=None,
                    pnl=None,
                    events=5,
                    filled=0,
                    shares=0,
                ),
                "backtest": make_bucket("backtest", "complete", False, fees="12.00", pnl="420.50"),
                "simulation": make_bucket("simulation", "complete", False, fees="4.50", pnl="110.25"),
                "paper": make_bucket("paper", "complete", True, fees="2.40", pnl="85.25"),
                "live": make_bucket(
                    "live",
                    "unknown",
                    False,
                    fees=None,
                    pnl=None,
                    reasons=["broker_commission_receipt_pending"],
                    events=1,
                    filled=1,
                    shares=5,
                ),
            },
        }

    def handle_post(self, path, body):
        if path.endswith("/allocations"):
            aid = path.rsplit("/", 2)[-2]
            if aid not in self.entities:
                return 404, {"error": {"code": "unknown_entity_account", "message": "not found"}}
            ent = self.entities[aid]
            allocs = body["allocations"]
            if body["mode"] == "ratios":
                with localcontext() as context:
                    context.prec = 200
                    quantum = Decimal(body.get("quantum", "0.01"))
                    capital = Decimal(ent["verified_capital"])
                    allocs = {
                        key: format((capital * Decimal(ratio) // quantum) * quantum, "f")
                        for key, ratio in allocs.items()
                    }
            if any(k == "over_sub" for k in allocs):
                return 409, {"error": {"code": "over_allocation", "message": "exceeds verified_capital"}}
            by_id = {s["sub_account_id"]: s for s in ent["sub_accounts"]}
            for sid, amt in allocs.items():
                if sid in by_id:
                    by_id[sid]["allocated_capital"] = amt
                else:
                    sub = {
                        "sub_account_id": sid,
                        "allocated_capital": amt,
                        "available_cash": amt,
                        "reserved_cash": "0",
                        "cost_basis": "0",
                        "equity": amt,
                        "equity_peak": amt,
                        "realized_pnl": "0",
                        "unrealized_pnl": "0",
                        "fees_paid": "0",
                        "execution_mode": "disabled",
                        "execution_enabled": False,
                        "switch_state": "steady",
                        "binding_revision": 1,
                        "strategy_version_ref": None,
                        "strategy_digest": None,
                        "pending_strategy_ref": None,
                        "pending_strategy_digest": None,
                        "legacy_strategy_ref": None,
                        "legacy_positions": {},
                        "risk_profile": None,
                        "risk_utilization": make_utilization(0, "0", "0", amt),
                        "latest_signal": None,
                        "block_reasons": ["execution_disabled"],
                        "positions": [],
                    }
                    ent["sub_accounts"].append(sub)
                    by_id[sid] = sub
            return 200, ent

        if path.endswith("/bindings"):
            aid = path.rsplit("/", 2)[-2]
            ent = self.entities[aid]
            rp = body.get("risk_profile")
            st = body.get("strategy")
            sid = body.get("sub_account_id")
            if rp and rp.get("max_order_notional") == "99999":
                return 409, {"error": {"code": "parent_child_dominance_violation", "message": "dominance"}}
            sub = next((s for s in ent["sub_accounts"] if s["sub_account_id"] == sid), None)
            dig = None
            sref = None
            if rp:
                dig = rp.get("digest") or DIGEST_CHILD_PAPER
                if not body.get("dry_run"):
                    sub["risk_profile"] = make_bound_profile(
                        rp["risk_profile_id"],
                        rp["version"],
                        dig,
                        rp["max_order_notional"],
                        rp["max_gross_exposure"],
                        rp["max_daily_loss"],
                        rp["max_drawdown_bps"],
                    )
            if st:
                sref = f"{st['strategy_id']}@v{st['strategy_version']}"
                if not body.get("dry_run"):
                    if sub["strategy_version_ref"] and (
                        sub["strategy_version_ref"] != sref or sub["strategy_digest"] != st["strategy_digest"]
                    ):
                        return 409, {"error": {"code": "strategy_switch_required", "message": "switch required"}}
                    sub["strategy_version_ref"] = sref
                    sub["strategy_digest"] = st["strategy_digest"]
                    sub["execution_mode"] = "signal_only"
                    sub["execution_enabled"] = False
            return 200, {
                "valid": True,
                "applied": not bool(body.get("dry_run")),
                "target": body["target"],
                "account_id": aid,
                "sub_account_id": sid,
                "risk_profile_digest": dig,
                "strategy_version_ref": sref,
                "dominance_violations": [],
                "state_breaches": [],
            }

        if path.startswith("/api/v1/execution/subaccounts/") and path.endswith("/mode"):
            aid = path.rsplit("/", 2)[-2]
            ent = self.entities[aid]
            mode = body["mode"]
            sid = body.get("sub_account_id")
            fields = ("strategy_version_ref", "strategy_digest", "binding_revision")
            if sid and mode == "execution_enabled":
                child = next(s for s in ent["sub_accounts"] if s["sub_account_id"] == sid)
                if any(body.get(field) != child[field] for field in fields):
                    return 409, {"error": {"code": "confirmation_mismatch", "message": "refresh"}}
            elif any(field in body for field in fields):
                return 400, {"error": {"code": "invalid_subaccount_request", "message": "unexpected identity"}}
            if body.get("live_grant"):
                g = body["live_grant"]
                ent["live_authorized"] = mode == "execution_enabled"
                ent["live_grant_expires_ns"] = g["issued_ns"] + g["ttl_ns"]
            if sid:
                sub = next(s for s in ent["sub_accounts"] if s["sub_account_id"] == sid)
                sub["execution_mode"] = mode
                sub["execution_enabled"] = mode == "execution_enabled"
            else:
                ent["execution_mode"] = mode
                ent["execution_enabled"] = mode == "execution_enabled"
                if mode == "disabled" and ent["environment"] == "live":
                    ent["live_authorized"] = False
            return 200, ent

        if path.startswith("/api/v1/execution/subaccounts/") and path.endswith("/strategy-switch"):
            aid = path.rsplit("/", 2)[-2]
            ent = self.entities[aid]
            sid = body["sub_account_id"]
            sub = next(s for s in ent["sub_accounts"] if s["sub_account_id"] == sid)
            act = body["action"]
            open_res = [r for r in self.in_flight.get(aid, []) if r["sub_account_id"] == sid]
            ns = body["new_strategy"]
            target = f"{ns['strategy_id']}@v{ns['strategy_version']}"
            if body.get("binding_revision") != sub["binding_revision"] or (
                act == "begin" and sub["switch_state"] != "steady"
            ) or (act != "begin" and (
                target != sub["pending_strategy_ref"] or ns["strategy_digest"] != sub["pending_strategy_digest"]
            )):
                return 409, {"error": {"code": "switch_state_changed_read_first", "message": "refresh"}}
            if act == "begin":
                sub["execution_enabled"] = False
                sub["execution_mode"] = "pausing_old_binding"
                sub["switch_state"] = "pausing_old_binding" if open_res else "awaiting_handoff"
                sub["pending_strategy_ref"] = target
                sub["pending_strategy_digest"] = ns["strategy_digest"]
            elif act == "complete":
                if open_res:
                    return 409, {"error": {"code": "in_flight_orders_pending", "message": "orders open"}}
                old_ref = sub["strategy_version_ref"]
                if body["handoff_mode"] == "retain_legacy":
                    sub["legacy_strategy_ref"] = old_ref
                    sub["legacy_positions"] = {p["symbol"]: p["quantity"] for p in sub["positions"]}
                else:
                    sub["legacy_strategy_ref"] = None
                    sub["legacy_positions"] = {}
                sub["strategy_version_ref"] = sub["pending_strategy_ref"]
                sub["strategy_digest"] = sub["pending_strategy_digest"]
            if act in ("complete", "abort"):
                sub["pending_strategy_ref"] = sub["pending_strategy_digest"] = None
                sub["binding_revision"] += 1
                sub["latest_signal"] = None
                sub["switch_state"] = "steady"
                sub["execution_mode"] = "signal_only" if sub["strategy_version_ref"] else "disabled"
                sub["execution_enabled"] = False
            return 200, {
                "account_id": aid,
                "sub_account_id": sid,
                "switch_state": sub["switch_state"],
                "execution_mode": sub["execution_mode"],
                "execution_enabled": sub["execution_enabled"],
                "binding_revision": sub["binding_revision"],
                "active_strategy_ref": sub["strategy_version_ref"],
                "pending_strategy_ref": sub["pending_strategy_ref"],
                "pending_strategy_digest": sub["pending_strategy_digest"],
                "legacy_strategy_ref": sub["legacy_strategy_ref"],
                "legacy_positions": sub["legacy_positions"],
                "in_flight_orders": open_res,
                "residual_positions": {p["symbol"]: p["quantity"] for p in sub["positions"]},
                "daily_orders_used": sub["risk_utilization"]["daily_orders_used"],
                "daily_buy_notional_used": sub["risk_utilization"]["daily_buy_notional_used"],
                "day_start_equity": "40000.00",
                "equity_peak": sub["equity_peak"],
                "handoff_options": ["retain_legacy", "transfer_to_new_binding"],
            }

        if path == "/api/v1/execution/stop-new-orders":
            scope = body["scope"]
            action = body.get("action", "trigger")
            aid = body.get("account_id") or ""
            sid = body.get("sub_account_id") or ""
            fence = {
                "scope": scope,
                "account_id": aid,
                "sub_account_id": sid,
                "active": action == "trigger",
                "allow_close_only": bool(body.get("allow_close_only", False)) and action == "trigger",
                "operator": body["operator"],
                "reason": body["reason"],
                "triggered_at_ns": 1766700005000000000,
            }
            if scope == "global":
                self.global_fence = fence if fence["active"] else None
                in_flight = [r for rows in self.in_flight.values() for r in rows]
                rem = {
                    "paper_main/alpha_sub": {"SPY": "10"},
                }
            elif scope == "entity":
                self.entities[aid]["active_fences"] = [fence] if fence["active"] else []
                in_flight = list(self.in_flight.get(aid, []))
                rem = {"paper_main/alpha_sub": {"SPY": "10"}} if aid == "paper_main" else {}
            else:
                self.entities[aid]["active_fences"] = [fence] if fence["active"] else []
                in_flight = [r for r in self.in_flight.get(aid, []) if r["sub_account_id"] == sid]
                rem = {f"{aid}/{sid}": {"SPY": "10"}} if sid == "alpha_sub" else {}
            return 200, {
                "fence": fence,
                "in_flight_open_orders": in_flight,
                "remaining_positions": rem,
            }

        return 404, {"error": {"code": "not_found", "message": "not found"}}


def call_http(port, path, method="GET", headers=None, payload=None):
    url = f"http://127.0.0.1:{port}{path}"
    raw = json.dumps(payload).encode("utf-8") if isinstance(payload, (dict, list)) else payload
    req_headers = dict(headers or {})
    if raw is not None and "Content-Type" not in req_headers:
        req_headers["Content-Type"] = "application/json"
    req = Request(url, method=method, headers=req_headers, data=raw)
    try:
        resp = local_http.open(req, timeout=8)
    except HTTPError as err:
        resp = err
    with resp:
        text = resp.read().decode("utf-8")
        return resp.status, resp.headers, (json.loads(text) if text else None)


def query_pg(socket_dir, sql):
    psql = shutil.which("psql")
    assert psql, "psql binary must be on PATH"
    res = subprocess.run(
        [psql, "-h", str(socket_dir), "-p", "5432", "-U", "web_test", "-d", "postgres", "-XAt", "-c", sql],
        capture_output=True,
        text=True,
        env={"LC_ALL": "C", "PATH": os.defpath},
    )
    return res.returncode, res.stdout.strip(), res.stderr.strip()


@contextmanager
def booted_web(root, mock, socket_dir, *, enabled=True, profile=None, lab=None):
    static = root / "dist"
    static.mkdir(exist_ok=True)
    (static / "index.html").write_text("<!doctype html>")
    token_file = root / "admin.secret"
    token = secrets.token_urlsafe(32)
    with os.fdopen(os.open(token_file, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w") as f:
        f.write("WEB_ADMIN_TOKEN=" + token + "\n")
    port = reserve_port()
    env = web_env(
        root,
        port,
        mock.server_port,
        static=static,
        socket_dir=socket_dir,
        token_file=token_file,
        profile={
            "security": {"max_requests": 200, "window_ms": 60000},
            "finance": {"request_timeout_ms": 300, "max_retries": 0, "backoff_ms": 10},
            **(profile or {}),
        },
    )
    env["FERTILE_ENABLE_ACCOUNTS"] = "1" if enabled else "0"
    if lab is not None:
        launcher, lab_root = lab
        env.update(WEB_STRATEGY_LAB_PYTHON=str(launcher), FERTILE_LAB_ROOT=str(lab_root))
    binary = os.environ["WEB_BIN"]
    subprocess.run([binary, "migrate"], env=env, check=True)
    with (root / "web.out").open("ab") as log:
        proc = subprocess.Popen([binary, "serve"], env=env, stdout=log, stderr=log)
        try:
            wait_ready(proc, port)
            yield port, token
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
    assert proc.returncode == 0, proc.returncode


def run_suite(root, mock, socket_dir):
    with booted_web(root, mock, socket_dir) as (port, token):
        bearer = {"Authorization": "Bearer " + token}
        host_origin = f"http://127.0.0.1:{port}"

        # The exported contract and the actual request parser agree, including
        # values that parse successfully but exceed available synthetic funds.
        spec = json.loads(subprocess.check_output([os.environ["WEB_BIN"], "export-openapi"]))
        schemas = spec["components"]["schemas"]
        pattern = schemas["PortfolioDecimal"]["pattern"]
        assert pattern == schemas["MoneyText"]["pattern"]
        for idx, (amount, valid) in enumerate([
            ("0", True), ("0.00", True), ("01.0", False),
            ("9" * 48, True), ("9" * 49, False),
            ("1." + "2" * 32, True), ("1." + "2" * 33, False),
        ]):
            assert bool(re.fullmatch(pattern, amount)) == valid
            before = len(mock.post_calls)
            status, _, _ = call_http(
                port, "/api/v1/accounts/subaccounts/paper_main/allocations", method="POST",
                headers={**bearer, "Idempotency-Key": f"decimal-{idx}"},
                payload={"mode": "fixed", "merge": True, "allocations": {"boundary": amount}},
            )
            assert status in ((200, 409) if valid else (400,)), (status, amount)
            assert len(mock.post_calls) == before + int(valid)

        # 1. Existing routes & readiness remain 100% intact
        code, hdrs, body = call_http(port, "/api/v1/accounts", headers=bearer)
        assert code == 200 and body["state"] == "available" and hdrs["Cache-Control"] == "no-store"
        code, hdrs, body = call_http(port, "/api/v1/portfolio?account=paper_main", headers=bearer)
        assert code == 200 and body["state"] == "available" and hdrs["Cache-Control"] == "no-store"

        assert body["snapshot"]["equity_history"][0]["at"] == "2025-12-25T22:00:00Z"

        # 2. Anonymous callers rejected (401) with Cache-Control: no-store across all 7 routes
        for method, path in [
            ("GET", "/api/v1/accounts/subaccounts"),
            ("GET", "/api/v1/accounts/subaccounts/paper_main"),
            ("POST", "/api/v1/accounts/subaccounts/paper_main/allocations"),
            ("POST", "/api/v1/accounts/subaccounts/paper_main/bindings"),
            ("POST", "/api/v1/execution/subaccounts/paper_main/mode"),
            ("POST", "/api/v1/execution/subaccounts/paper_main/strategy-switch"),
            ("POST", "/api/v1/execution/stop-new-orders"),
        ]:
            st, h, _ = call_http(port, path, method=method, payload={} if method == "POST" else None)
            assert st == 401 and h["Cache-Control"] == "no-store", (method, path, st)

        # 3. Session authentication + Origin + X-CSRF-Token enforcement
        st, sess_hdrs, sess_body = call_http(
            port,
            "/api/v1/admin/session",
            method="POST",
            headers={**bearer, "Origin": host_origin},
        )
        assert st == 201
        cookie_pair = sess_hdrs["Set-Cookie"].split(";", 1)[0]
        csrf_val = sess_body["csrf_token"]
        sess_read_headers = {"Cookie": cookie_pair, "Origin": host_origin}
        sess_write_headers = {"Cookie": cookie_pair, "Origin": host_origin, "X-CSRF-Token": csrf_val}

        # Missing Origin or missing/wrong X-CSRF-Token on session write -> 403
        st, _, err = call_http(
            port,
            "/api/v1/execution/stop-new-orders",
            method="POST",
            headers={"Cookie": cookie_pair},
            payload={"scope": "global", "operator": "ops_admin", "reason": "drill"},
        )
        assert st == 403 and err["error"]["code"] == "origin_rejected"

        st, _, err = call_http(
            port,
            "/api/v1/execution/stop-new-orders",
            method="POST",
            headers={"Cookie": cookie_pair, "Origin": host_origin},
            payload={"scope": "global", "operator": "ops_admin", "reason": "drill"},
        )
        assert st == 403 and err["error"]["code"] == "csrf_rejected"

        # 4. Side-by-side Paper + Live overview & 5-bucket attribution / quarantine detail
        st, h, overview = call_http(port, "/api/v1/accounts/subaccounts", headers=sess_read_headers)
        assert st == 200 and h["Cache-Control"] == "no-store"
        assert [e["account_id"] for e in overview["entities"]] == ["paper_main", "live_main"]
        assert overview["entities"][0]["verified_capital"] == "100000.000000000001"
        assert overview["entities"][0]["reconciliation"]["external_quarantined"] is True
        assert overview["entities"][0]["reconciliation"]["external_unassigned_positions"] == {"TSLA": "5"}
        for query in ("account=paper_other", "environment=simulate"):
            st, _, empty = call_http(port, "/api/v1/accounts/subaccounts?" + query, headers=bearer)
            assert st == 200 and empty["state"] == "unconfigured" and empty["entities"] == []
        for query, count in (("account=paper_other", 1), ("environment=simulate", 1), ("", 2)):
            mock.overview_override = [mock.entities["paper_main"]] * count
            st, _, err = call_http(port, "/api/v1/accounts/subaccounts?" + query, headers=bearer)
            assert st == 502 and err["error"]["code"] == "finance_invalid_response"
        mock.overview_override = [
            {**mock.entities["paper_main"], "account_id": f"paper_{i}"} for i in range(33)
        ]
        st, _, all_entities = call_http(port, "/api/v1/accounts/subaccounts", headers=bearer)
        assert st == 200 and len(all_entities["entities"]) == 33, st
        mock.overview_override = None

        st, h, detail = call_http(port, "/api/v1/accounts/subaccounts/paper_main", headers=sess_read_headers)
        assert st == 200 and h["Cache-Control"] == "no-store"
        attr = detail["attribution"]
        assert attr["signal_hypothetical"]["completeness_status"] == "hypothetical_unfilled"
        assert attr["signal_hypothetical"]["counts_toward_realized_pnl"] is False
        assert attr["signal_hypothetical"]["net_realized_pnl"] is None
        assert attr["live"]["completeness_status"] == "unknown"
        assert attr["live"]["net_realized_pnl"] is None
        assert attr["paper"]["net_realized_pnl"] == "85.25"

        # Corrupting hypothetical PnL upstream must be caught by Web gateway (502)
        mock.corrupt_hypothetical_pnl = True
        st, _, err = call_http(port, "/api/v1/accounts/subaccounts/paper_main", headers=bearer)
        assert st == 502 and err["error"]["code"] == "finance_invalid_response"
        mock.corrupt_hypothetical_pnl = False

        # Raw IBKR account numbers & JSON float amounts rejected locally (400) without upstream call
        before_posts = len(mock.post_calls)
        st, _, _ = call_http(port, "/api/v1/accounts/subaccounts/du1234567", headers=bearer)
        assert st == 400
        st, _, _ = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-float-reject"},
            payload={"mode": "fixed", "allocations": {"beta_sub": 15000.5}},
        )
        assert st == 400 and len(mock.post_calls) == before_posts

        # 5. Allocations: exact decimal success, default disabled, over-allocation 409, idempotent replay
        alloc_payload = {"mode": "fixed", "merge": True, "allocations": {"beta_sub": "20000.00"}, "operator": "ops_admin"}
        st, _, ent_after_alloc = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-alloc-1"},
            payload=alloc_payload,
        )
        assert st == 200
        beta = next(s for s in ent_after_alloc["sub_accounts"] if s["sub_account_id"] == "beta_sub")
        assert beta["allocated_capital"] == "20000.00" and beta["execution_enabled"] is False
        assert beta["execution_mode"] == "disabled"

        # Idempotent replay with same key & payload makes zero extra upstream POSTs
        posts_count = len(mock.post_calls)
        st, _, replay_body = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-alloc-1"},
            payload=alloc_payload,
        )
        assert st == 200 and replay_body == ent_after_alloc and len(mock.post_calls) == posts_count

        # Same Idempotency-Key with different payload -> 409 idempotency_key_conflict
        st, _, err = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-alloc-1"},
            payload={"mode": "fixed", "merge": True, "allocations": {"beta_sub": "25000.00"}},
        )
        assert st == 409 and err["error"]["code"] == "idempotency_key_conflict"

        # Rejected reuse is auditable, but does not replace the successful receipt.
        st, _, replay_body = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-alloc-1"},
            payload=alloc_payload,
        )
        assert st == 200 and replay_body == ent_after_alloc and len(mock.post_calls) == posts_count

        # Over-allocation rejection (409 over_allocation)
        st, _, err = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-alloc-over"},
            payload={"mode": "fixed", "merge": True, "allocations": {"over_sub": "999999.00"}},
        )
        assert st == 409 and err["error"]["code"] == "over_allocation"

        # 6. Risk Profile & Strategy Binding (parent-child dominance & default execution_enabled=False)
        bad_child_profile = {
            "risk_profile_id": "child_relaxed",
            "version": 1,
            "max_order_notional": "99999",
            "max_gross_exposure": "30000",
            "max_daily_buy_notional": "30000",
            "max_daily_orders": 10,
            "max_daily_loss": "2000",
            "max_drawdown_bps": "300",
            "max_quote_age_ns": 3_000_000_000,
            "max_signal_age_ns": 30_000_000_000,
            "max_symbol_notional": "15000",
        }
        st, _, err = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/bindings",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-bind-relax"},
            payload={"target": "sub_account", "sub_account_id": "alpha_sub", "risk_profile": bad_child_profile},
        )
        assert st == 409 and err["error"]["code"] == "parent_child_dominance_violation"

        good_child_profile = {
            **bad_child_profile,
            "risk_profile_id": "child_strict",
            "max_order_notional": "10000",
            "digest": DIGEST_CHILD_PAPER,
        }
        st, _, bind_resp = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/bindings",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-bind-alpha"},
            payload={
                "target": "sub_account",
                "sub_account_id": "alpha_sub",
                "risk_profile": good_child_profile,
                "strategy": {
                    "strategy_id": "alpha_trend",
                    "strategy_version": "1.0.0",
                    "strategy_digest": DIGEST_STRAT_V1,
                },
                "operator": "ops_admin",
            },
        )
        assert st == 200 and bind_resp["applied"] is True
        assert bind_resp["strategy_version_ref"] == "alpha_trend@v1.0.0"

        # 7. Execution Mode: missing/mismatched confirmation rejected; Paper + Live temporary grant verified
        st, _, err = call_http(
            port,
            "/api/v1/execution/subaccounts/paper_main/mode",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-mode-noconf"},
            payload={"sub_account_id": "alpha_sub", "mode": "execution_enabled"},
        )
        assert st == 400 and err["error"]["code"] == "confirmation_required"

        # Mismatched capital in confirmation -> 409 confirmation_mismatch without calling Finance POST
        posts_before_mismatch = len(mock.post_calls)
        paper_conf = {
            "environment": "paper",
            "masked_account_id": "paper_main",
            "sub_account_id": "alpha_sub",
            "strategy_version_ref": "alpha_trend@v1.0.0",
            "strategy_digest": DIGEST_STRAT_V1,
            "binding_revision": 1,
            "capital": "40000.00",
            "risk_limits_digest": DIGEST_CHILD_PAPER,
            "max_order_notional": "10000",
            "max_gross_exposure": "30000",
            "max_daily_loss": "2000",
            "max_drawdown_bps": "300",
        }
        st, _, err = call_http(
            port,
            "/api/v1/execution/subaccounts/paper_main/mode",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-mode-badcap"},
            payload={
                "sub_account_id": "alpha_sub",
                "mode": "execution_enabled",
                "confirmation": {**paper_conf, "capital": "99999.00"},
            },
        )
        assert st == 409 and err["error"]["code"] == "confirmation_mismatch"
        assert len(mock.post_calls) == posts_before_mismatch

        # Valid confirmation arms Paper sub-account
        st, _, armed_paper = call_http(
            port,
            "/api/v1/execution/subaccounts/paper_main/mode",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-mode-paper-arm"},
            payload={
                "sub_account_id": "alpha_sub",
                "mode": "execution_enabled",
                "confirmation": paper_conf,
                "operator": "ops_admin",
            },
        )
        assert st == 200
        alpha = next(s for s in armed_paper["sub_accounts"] if s["sub_account_id"] == "alpha_sub")
        assert alpha["execution_enabled"] is True and alpha["execution_mode"] == "execution_enabled"

        assert mock.post_calls[-1][1] == {
            "mode": "execution_enabled", "sub_account_id": "alpha_sub",
            "strategy_version_ref": "alpha_trend@v1.0.0", "strategy_digest": DIGEST_STRAT_V1,
            "binding_revision": 1,
        }

        # An already armed account cannot bypass the confirmation check.
        posts_before_mismatch = len(mock.post_calls)
        st, _, err = call_http(
            port,
            "/api/v1/execution/subaccounts/paper_main/mode",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-mode-already-armed"},
            payload={
                "sub_account_id": "alpha_sub",
                "mode": "execution_enabled",
                "confirmation": {**paper_conf, "capital": "99999.00"},
            },
        )
        assert st == 409 and err["error"]["code"] == "confirmation_mismatch"
        assert len(mock.post_calls) == posts_before_mismatch

        # Live account requires pre-authorized temporary live_grant_ref + matching expires_ns
        live_conf_base = {
            "environment": "live",
            "masked_account_id": "live_main",
            "capital": "250000",
            "risk_limits_digest": DIGEST_PARENT_LIVE,
            "max_order_notional": "50000",
            "max_gross_exposure": "150000",
            "max_daily_loss": "10000",
            "max_drawdown_bps": "500",
        }
        st, _, err = call_http(
            port,
            "/api/v1/execution/subaccounts/live_main/mode",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-live-nogrant"},
            payload={"mode": "execution_enabled", "confirmation": live_conf_base},
        )
        assert st == 403 and err["error"]["code"] == "live_grant_reference_required"

        issued_ns = time.time_ns()
        ttl_ns = 3600 * 1_000_000_000
        st, _, armed_live = call_http(
            port,
            "/api/v1/execution/subaccounts/live_main/mode",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-live-arm"},
            payload={
                "mode": "execution_enabled",
                "live_grant": {"operator": "ops_admin", "issued_ns": issued_ns, "ttl_ns": ttl_ns},
                "confirmation": {
                    **live_conf_base,
                    "live_grant_ref": "grant-live-20261226-01",
                    "expires_ns": issued_ns + ttl_ns,
                },
                "operator": "ops_admin",
            },
        )
        assert st == 200 and armed_live["live_authorized"] is True and armed_live["execution_enabled"] is True

        # A downgrade cannot smuggle in a grant or refresh its issuance.
        before = len(mock.post_calls)
        for downgrade in ("disabled", "signal_only"):
            st, _, denial = call_http(
                port, "/api/v1/execution/subaccounts/live_main/mode", method="POST",
                headers={**sess_write_headers, "Idempotency-Key": "grant-on-" + downgrade},
                payload={"mode": downgrade, "live_grant": {
                    "operator": "ops_admin", "issued_ns": issued_ns, "ttl_ns": ttl_ns,
                }},
            )
            assert st == 400 and denial["error"]["code"] == "live_grant_requires_enable"
        assert len(mock.post_calls) == before

        # Disarming Live needs no confirmation and revokes live_authorized
        st, _, disarmed_live = call_http(
            port,
            "/api/v1/execution/subaccounts/live_main/mode",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-live-disarm"},
            payload={"mode": "disabled", "operator": "ops_admin"},
        )
        assert st == 200 and disarmed_live["execution_enabled"] is False and disarmed_live["live_authorized"] is False

        # 8. Strategy Switch FSM: pause old binding, block while open orders remain, retain_legacy without quota reset
        st, _, sw_begin = call_http(
            port,
            "/api/v1/execution/subaccounts/paper_main/strategy-switch",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-sw-begin"},
            payload={
                "sub_account_id": "alpha_sub",
                "action": "begin",
                "binding_revision": 1,
                "operator": "ops_admin",
                "new_strategy": {
                    "strategy_id": "alpha_trend",
                    "strategy_version": "2.0.0",
                    "strategy_digest": DIGEST_STRAT_V2,
                },
            },
        )
        assert st == 200 and sw_begin["switch_state"] == "pausing_old_binding"
        assert sw_begin["binding_revision"] == 1 and sw_begin["pending_strategy_digest"] == DIGEST_STRAT_V2
        assert mock.post_calls[-1][1]["binding_revision"] == 1
        assert len(sw_begin["in_flight_orders"]) == 1
        assert sw_begin["residual_positions"] == {"SPY": "10"}
        assert sw_begin["daily_orders_used"] == 2 and sw_begin["daily_buy_notional_used"] == "4500.25"

        # Completing while open in-flight orders remain -> 409 in_flight_orders_pending
        st, _, err = call_http(
            port,
            "/api/v1/execution/subaccounts/paper_main/strategy-switch",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-sw-early"},
            payload={
                "sub_account_id": "alpha_sub",
                "action": "complete",
                "binding_revision": 1,
                "new_strategy": {
                    "strategy_id": "alpha_trend", "strategy_version": "2.0.0",
                    "strategy_digest": DIGEST_STRAT_V2,
                },
                "operator": "ops_admin",
                "handoff_mode": "retain_legacy",
            },
        )
        assert st == 409 and err["error"]["code"] == "in_flight_orders_pending"

        # Settle in-flight order, then complete handoff cleanly
        with mock.lock:
            saved_order = mock.in_flight["paper_main"].pop()
        st, _, sw_done = call_http(
            port,
            "/api/v1/execution/subaccounts/paper_main/strategy-switch",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-sw-complete"},
            payload={
                "sub_account_id": "alpha_sub",
                "action": "complete",
                "binding_revision": 1,
                "new_strategy": {
                    "strategy_id": "alpha_trend", "strategy_version": "2.0.0",
                    "strategy_digest": DIGEST_STRAT_V2,
                },
                "operator": "ops_admin",
                "handoff_mode": "retain_legacy",
            },
        )
        assert st == 200 and sw_done["switch_state"] == "steady"
        assert sw_done["binding_revision"] == 2 and sw_done.get("pending_strategy_digest") is None
        assert mock.post_calls[-1][1]["new_strategy"]["strategy_digest"] == DIGEST_STRAT_V2
        assert sw_done["active_strategy_ref"] == "alpha_trend@v2.0.0"
        assert sw_done["legacy_strategy_ref"] == "alpha_trend@v1.0.0"
        assert sw_done["legacy_positions"] == {"SPY": "10"}
        assert sw_done["execution_enabled"] is False and sw_done["daily_orders_used"] == 2

        # Restore open order to verify stop_new_orders != cancel/flatten
        with mock.lock:
            mock.in_flight["paper_main"].append(saved_order)

        # 9. One-click 3-tier stop_new_orders (sub_account, entity, global) returning open orders & remaining positions
        for tier_payload in [
            {"scope": "sub_account", "account_id": "paper_main", "sub_account_id": "alpha_sub", "operator": "ops_admin", "reason": "sub_halt"},
            {"scope": "entity", "account_id": "paper_main", "operator": "ops_admin", "reason": "entity_halt", "allow_close_only": True},
            {"scope": "global", "operator": "ops_admin", "reason": "global_emergency"},
        ]:
            # Omitting Idempotency-Key works seamlessly for emergency one-click stop_new_orders
            st, h, fence_resp = call_http(
                port,
                "/api/v1/execution/stop-new-orders",
                method="POST",
                headers=sess_write_headers,
                payload=tier_payload,
            )
            assert st == 200 and h["Cache-Control"] == "no-store"
            assert fence_resp["fence"]["active"] is True and fence_resp["fence"]["scope"] == tier_payload["scope"]
            assert len(fence_resp["in_flight_open_orders"]) == 1
            assert fence_resp["remaining_positions"] == {"paper_main/alpha_sub": {"SPY": "10"}}

        # 10. Read-before-retry on 504 timeout (both committed-upstream and dropped-upstream cases)
        # Case A: Upstream committed before Web timed out -> 504 hint -> read -> retry reconciles with ZERO duplicate POST
        mock.next_post_timeout_mode = "commit_then_timeout"
        slow_payload = {"mode": "fixed", "merge": True, "allocations": {"gamma_sub": "15000.00"}, "operator": "ops_admin"}
        posts_before_slow = len(mock.post_calls)
        st, _, err = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-slow-committed"},
            payload=slow_payload,
        )
        assert st == 504 and err["error"]["code"] == "finance_timeout"
        assert "/api/v1/accounts/subaccounts/paper_main" in err["error"]["message"]
        assert len(mock.post_calls) == posts_before_slow + 1

        # Wait for the mock server thread's 0.6s sleep to finish committing, read GET, then retry same key
        time.sleep(0.5)
        st, _, read_back = call_http(port, "/api/v1/accounts/subaccounts/paper_main", headers=sess_read_headers)
        assert st == 200 and any(s["sub_account_id"] == "gamma_sub" for s in read_back["entity"]["sub_accounts"])

        st, _, reconciled = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-slow-committed"},
            payload=slow_payload,
        )
        assert st == 200 and any(s["sub_account_id"] == "gamma_sub" for s in reconciled["sub_accounts"])
        # Crucial: Web inspected upstream via GET and reconciled WITHOUT sending a second POST!
        assert len(mock.post_calls) == posts_before_slow + 1

        # Case B: Upstream dropped before commit -> 504 -> retry checks GET first, sees absent, submits once
        mock.next_post_timeout_mode = "drop_before_commit"
        drop_payload = {"mode": "fixed", "merge": True, "allocations": {"delta_sub": "5000.00"}, "operator": "ops_admin"}
        st, _, err = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-slow-dropped"},
            payload=drop_payload,
        )
        assert st == 504 and err["error"]["code"] == "finance_timeout"
        time.sleep(0.5)
        # A malformed read-back must leave the timeout recoverable without writing.
        posts_before_retry = len(mock.post_calls)
        mock.corrupt_hypothetical_pnl = True
        st, _, err = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-slow-dropped"},
            payload=drop_payload,
        )
        assert st == 502 and err["error"]["code"] == "finance_invalid_response"
        assert len(mock.post_calls) == posts_before_retry
        mock.corrupt_hypothetical_pnl = False
        st, _, recovered = call_http(
            port,
            "/api/v1/accounts/subaccounts/paper_main/allocations",
            method="POST",
            headers={**sess_write_headers, "Idempotency-Key": "idem-slow-dropped"},
            payload=drop_payload,
        )
        assert st == 200 and any(s["sub_account_id"] == "delta_sub" for s in recovered["sub_accounts"])

        # Ratio verification must use exact floor-to-quantum, including a
        # result that differs from rounding to the nearest quantum.
        mock.next_post_timeout_mode = "commit_then_timeout"
        ratio_payload = {
            "mode": "ratios", "merge": True, "quantum": "0.03",
            "allocations": {"delta_sub": "0.05000000000000000000000000000001"},
        }
        posts_before_ratio = len(mock.post_calls)
        for expected_status in (504, 200):
            st, _, recovered = call_http(
                port,
                "/api/v1/accounts/subaccounts/paper_main/allocations",
                method="POST",
                headers={**sess_write_headers, "Idempotency-Key": "idem-ratio-committed"},
                payload=ratio_payload,
            )
            assert st == expected_status, (st, recovered)
            if st == 504:
                time.sleep(0.5)
        delta = next(s for s in recovered["sub_accounts"] if s["sub_account_id"] == "delta_sub")
        assert delta["allocated_capital"] == "4999.98"
        assert len(mock.post_calls) == posts_before_ratio + 1

        # Concurrent retries both observe a dropped write. Only one may
        # consume the timeout and issue a new upstream request.
        def retry_allocation():
            return call_http(
                port,
                "/api/v1/accounts/subaccounts/paper_main/allocations",
                method="POST",
                headers={**sess_write_headers, "Idempotency-Key": "idem-double-retry"},
                payload={"mode": "fixed", "merge": True, "allocations": {"delta_sub": "4500.01"}},
            )

        mock.next_post_timeout_mode = "drop_before_commit"
        assert retry_allocation()[0] == 504
        posts_before_concurrent = len(mock.post_calls)
        mock.sync_reads = threading.Barrier(2)
        with ThreadPoolExecutor(max_workers=2) as pool:
            futures = [pool.submit(retry_allocation) for _ in range(2)]
            results = [future.result() for future in futures]
        mock.sync_reads = None
        assert sorted(status for status, _, _ in results) == [200, 409], results
        assert next(body for status, _, body in results if status == 409)["error"]["code"] == "write_in_progress_read_first"
        assert len(mock.post_calls) == posts_before_concurrent + 1
        assert retry_allocation()[0] == 200
        assert len(mock.post_calls) == posts_before_concurrent + 1

        # Observing the requested switch or fence cannot reconstruct its
        # original day-start equity and open-order receipt. Never synthesize it.
        for action_path, payload, code in [
            (
                "/api/v1/execution/stop-new-orders",
                {"scope": "global", "action": "clear", "operator": "ops_admin", "reason": "confirmed"},
                "fence_state_observed_read_first",
            ),
            (
                "/api/v1/execution/subaccounts/paper_main/strategy-switch",
                {
                    "action": "begin", "operator": "ops_admin", "sub_account_id": "alpha_sub",
                    "binding_revision": 2,
                    "new_strategy": {
                        "strategy_id": "alpha_trend", "strategy_version": "3.0.0", "strategy_digest": "c" * 64,
                    },
                },
                "switch_state_changed_read_first",
            ),
        ]:
            mock.next_post_timeout_mode = "commit_then_timeout"
            posts_before_action = len(mock.post_calls)
            for expected in [504, 409]:
                st, _, err = call_http(
                    port, action_path, method="POST",
                    headers={**sess_write_headers, "Idempotency-Key": "idem-" + code}, payload=payload,
                )
                assert st == expected, (st, err)
            assert err["error"]["code"] == code
            assert len(mock.post_calls) == posts_before_action + 1

        # 11. Verify zero credential forwarding & PostgreSQL append-only audit trail
        assert not mock.leaked_headers, f"Web leaked auth headers to Finance: {mock.leaked_headers}"

        rc, phases_out, err_txt = query_pg(
            socket_dir,
            "SELECT phase || ':' || outcome_code FROM app.subaccount_execution_audit "
            "WHERE idempotency_key = 'idem-slow-committed' ORDER BY audit_id ASC",
        )
        assert rc == 0, err_txt
        assert phases_out.splitlines() == [
            "intent:pending",
            "timeout_unknown:finance_timeout_read_before_retry",
            "reconciled:reconciled_after_timeout",
        ], phases_out

        rc, count_out, _ = query_pg(
            socket_dir,
            "SELECT count(*) FROM app.subaccount_execution_audit "
            "WHERE action_kind = 'set_execution_mode' AND phase = 'succeeded' "
            "AND confirmation_metadata->>'live_grant_ref' = 'grant-live-20261226-01'",
        )
        assert rc == 0 and count_out == "1", count_out

        # Verify UPDATE and DELETE are blocked by the append-only database trigger
        rc_upd, _, err_upd = query_pg(
            socket_dir,
            "UPDATE app.subaccount_execution_audit SET outcome_code = 'tampered'",
        )
        assert rc_upd != 0 and "append-only" in err_upd
        rc_del, _, err_del = query_pg(
            socket_dir,
            "DELETE FROM app.subaccount_execution_audit",
        )
        assert rc_del != 0 and "append-only" in err_del

    logs = (root / "web.out").read_bytes()
    assert token.encode("utf-8") not in logs, "admin token leaked into logs"
    print(
        "PASS subaccounts Paper+Live overview/detail, 5-bucket attribution, exact decimal & float rejection, "
        "Origin+CSRF, parent-child risk dominance, confirmation+Live grant, strategy-switch FSM, "
        "3-tier stop_new_orders, 504 read-before-retry reconciliation, and append-only PG audit",
        flush=True,
    )


if __name__ == "__main__":
    with StatefulSubaccountEngine() as mock:
        worker = threading.Thread(target=mock.serve_forever, daemon=True)
        worker.start()
        try:
            with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
                root = Path(tmp)
                with postgres(root) as socket_dir:
                    run_suite(root, mock, socket_dir)
        finally:
            mock.shutdown()
            worker.join()
