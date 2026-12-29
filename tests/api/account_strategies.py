"""Synthetic account-worker receipts through the real Web, Finance and host launcher.

Run with the matching Finance checkout, including its offline SDK fixture. All
authorization, accounts, quotes and fills live only in fresh temporary roots.
"""

import argparse
from datetime import datetime, timedelta, timezone
from decimal import Decimal
import os
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch
from uuid import uuid4

from http_fixture import postgres
from subaccounts_and_fence import booted_web, call_http, query_pg
from subaccounts_finance import isolated_finance, OVERVIEW


LAB = "/api/v1/strategy-lab"
CATALOG = LAB + "/account-strategies"
EXECUTION = "/api/v1/execution/subaccounts/"
SID = "alpha"


def exercise(fixture, port, token, socket_dir):
    from test_accounts_execution import ACCOUNTS, DAY, SECOND, SYMBOL
    from test_strategy_lab import config
    from test_subaccount_coordinator_and_reconcile import _parent_profile, _child_profile

    def send(path, data=None, *, key=None, expected=200):
        headers = {"Authorization": "Bearer " + token}
        if data is not None:
            headers["Idempotency-Key"] = key or uuid4().hex
        status, response, result = call_http(
            port, path, "POST" if data is not None else "GET", headers, data
        )
        assert status == expected, (path, status, result.get("error"))
        assert response["Cache-Control"] == "no-store"
        assert not any(account in str(result) for account in ACCOUNTS.values())
        return result

    def catalog():
        page = send(CATALOG)
        assert page == fixture.dispatch("account-strategies", {})
        return page

    def select(action, digest):
        data = dict(strategy_id="pair", version="1", confirm=True, run_id=digest)
        assert send(f"{LAB}/{action}", data)["run_id"] == digest

    def strategy(digest):
        return dict(strategy_id="pair", strategy_version="1", strategy_digest=digest)

    def confirmation(account):
        entity = send(OVERVIEW + "/" + account)["entity"]
        sub = entity["sub_accounts"][0]
        risk = sub["risk_profile"]
        return {
            "masked_account_id": account, "environment": entity["environment"],
            "sub_account_id": SID, "capital": sub["allocated_capital"],
            "risk_limits_digest": risk["digest"],
            **{k: risk[k] for k in ("max_order_notional", "max_gross_exposure", "max_daily_loss", "max_drawdown_bps")},
            **{k: sub[k] for k in ("strategy_version_ref", "strategy_digest", "binding_revision")},
        }

    def enable(account, conf, **kwargs):
        data = dict(mode="execution_enabled", sub_account_id=SID, confirmation=conf)
        return send(EXECUTION + account + "/mode", data, **kwargs)

    def observe(channel, permit=None):
        receipt = fixture.run_once(channel, permit)
        match = [r for r in catalog()["receipts"] if r["channel"] == channel]
        assert match == [receipt]
        assert receipt["account_id"] == channel + "_desk" and receipt["sub_account_id"] == SID
        return receipt

    def positions(channel):
        entity = send(OVERVIEW + "/" + channel + "_desk")["entity"]
        return entity["sub_accounts"][0]["positions"]

    def assert_equity_holding(channel):
        (holding,) = positions(channel)
        assert (holding["symbol"], holding["quantity_unit"]) == (SYMBOL, "share")
        assert (Decimal(holding["quantity"]), Decimal(holding["multiplier"])) == (20, 1)
        if holding.get("mark_price") is None:
            assert holding.get("mark_amount") is None and holding.get("market_value") is None
        else:
            amount = 20 * Decimal(holding["mark_price"])
            assert Decimal(holding["mark_amount"]) == Decimal(holding["market_value"]) == amount

    visitor, headers, denial = call_http(port, CATALOG)
    assert visitor == 401 and headers["Cache-Control"] == "no-store" and "pair" not in str(denial)
    assert send(OVERVIEW)["entities"] == []
    assert send(LAB + "/execution")["status"] == "unbound"
    a = fixture.run_id
    select("deactivate", a)
    assert catalog() == dict(schema="account-strategies.v1", strategies=[], receipts=[])
    legacy = fixture.lab / "catalog.json"
    hidden = legacy.with_name("offline-catalog")
    legacy.rename(hidden)
    try:
        assert catalog()["strategies"] == []
    finally:
        hidden.rename(legacy)
    def backtest(**options):
        request = dict(strategy_id="pair", version="1", config=config(**options))
        return send(LAB + "/backtest", request)["run_id"]

    a = backtest(mode="neural", percent="0.2", stop_loss="0.1")
    assert a == fixture.run_id
    select("activate", a)
    b = backtest(mode="linear", percent="0.1", stop_loss="0.2")
    assert [s["strategy_digest"] for s in catalog()["strategies"]] == [a]
    select("activate", b)
    choices = catalog()["strategies"]
    assert [s["strategy_digest"] for s in choices] == [a, b] and a != b
    assert all(s["instrument"] == SYMBOL and s["inputs"] == [SYMBOL] for s in choices)

    coordinator = fixture.coordinator
    for channel in ACCOUNTS:
        account = channel + "_desk"
        coordinator.register_entity_account(account, environment=channel, currency="USD", verified_capital="100000")
        coordinator.register_sub_account(account, SID, allocated_capital="10000")
        coordinator.bind_entity_risk_profile(account, _parent_profile("parent-" + channel))
        coordinator.bind_subaccount_risk_profile(account, SID, _child_profile("sub-" + channel, "10000"))
        coordinator.record_preflight_check(account, passed=True, preflight_digest="d" * 64)
        path = OVERVIEW + "/" + account + "/bindings"
        binding = dict(target="sub_account", sub_account_id=SID, strategy=strategy(a))
        unknown = send(path, dict(binding, strategy=strategy("0" * 64)), expected=409)
        assert unknown["error"]["code"] == "strategy_approval_required"
        assert not send(path, dict(binding, dry_run=True))["applied"]
        assert not send(OVERVIEW + "/" + account)["entity"]["sub_accounts"][0].get("strategy_digest")
        assert send(path, binding)["applied"]
        assert confirmation(account)["strategy_digest"] == a
        receipt = observe(channel)
        assert receipt["status"] == "blocked" and receipt["reason"] == "local_quote_unavailable"
        assert receipt["last_order"] is None

    paper, live = "paper_desk", "live_desk"
    first = confirmation(paper)
    assert first["binding_revision"] == 1
    assert enable(live, confirmation(live), expected=403)["error"]["code"] == "live_grant_reference_required"
    for changed in (dict(strategy_digest=b), dict(binding_revision=2), dict(strategy_digest=None),
                    dict(binding_revision=None), dict(masked_account_id=live), dict(sub_account_id="other")):
        assert enable(paper, dict(first, **changed), expected=409)["error"]["code"] == "confirmation_mismatch"
    applied = enable(paper, first, key="paper-arm")
    assert applied["sub_accounts"][0]["execution_enabled"]
    assert enable(paper, first, key="paper-arm") == applied
    status, verified, _ = query_pg(socket_dir, """
        SELECT confirmation_metadata->>'strategy_digest', confirmation_metadata->>'binding_revision'
        FROM app.subaccount_execution_audit WHERE phase='succeeded' AND idempotency_key='paper-arm'
    """)
    assert status == 0 and verified == a + "|1"
    mode = EXECUTION + paper + "/mode"
    disable = dict(sub_account_id=SID, mode="disabled")
    assert not send(mode, disable)["sub_accounts"][0]["execution_enabled"]
    assert observe("paper")["status"] == "disabled"
    assert not fixture.connections

    # The fixture grants both synthetic accounts separately on its own fixed
    # market clock. It substitutes only the broker transport and market inputs.
    permits = {channel: fixture.permit(channel) for channel in ACCOUNTS}
    fixture.now = DAY.opens + SECOND
    fixture.publish()
    for channel in ACCOUNTS:
        fill = observe(channel, permits[channel])
        assert (fill["held"], fill["target"], fill["status"]) == (20, 20, "filled")
        assert fill["strategy_digest"] == a and Decimal(fill["stop_price"]) == Decimal("90")
        order = dict(status="filled", side="buy", requested=20, filled=20, at_ns=str(fixture.now))
        assert fill["last_order"] == order
        held = observe(channel, permits[channel])
        assert held["status"] == "holding" and held["last_order"] == order
        assert_equity_holding(channel)
    assert [m.account for m in fixture.messages] == list(ACCOUNTS.values())
    assert all((m.action, m.tif, m.totalQuantity) == ("BUY", "IOC", "20") for m in fixture.messages)
    assert len({m.orderRef for m in fixture.messages}) == 2
    assert not send(mode, disable)["sub_accounts"][0]["execution_enabled"]
    assert observe("paper", permits["paper"])["status"] == "disabled"
    assert observe("live", permits["live"])["status"] == "holding"

    switch = EXECUTION + paper + "/strategy-switch"
    base = dict(sub_account_id=SID, operator="reviewer", new_strategy=strategy(b), binding_revision=1)
    started = send(switch, dict(base, action="begin"))
    assert started["pending_strategy_ref"] == "pair@v1" and started["pending_strategy_digest"] == b
    pending = send(OVERVIEW + "/" + paper)["entity"]["sub_accounts"][0]
    assert pending["binding_revision"] == 1 and pending["pending_strategy_digest"] == b
    assert pending["pending_strategy_ref"] == "pair@v1" and pending["strategy_digest"] == a
    complete = dict(base, action="complete", handoff_mode="transfer_to_new_binding")
    assert send(switch, dict(complete, new_strategy=strategy(a)), expected=409)["error"]["code"] == "switch_state_changed_read_first"
    missing_target = {k: v for k, v in complete.items() if k != "new_strategy"}
    missing_revision = {k: v for k, v in complete.items() if k != "binding_revision"}
    assert send(switch, missing_target, expected=400)["error"]["code"] == "invalid_subaccount_request"
    # A second session cannot replace a pending run of the same version.
    for stale in (missing_revision, dict(base, action="begin", new_strategy=strategy(a)),
                  dict(base, action="abort", new_strategy=strategy(a)),
                  dict(complete, binding_revision=2)):
        assert send(switch, stale, expected=409)["error"]["code"] == "switch_state_changed_read_first"
    assert send(switch, complete)["execution_mode"] == "signal_only"
    new = confirmation(paper)
    assert new["strategy_digest"] == b and new["binding_revision"] == 2
    assert enable(paper, first, key="paper-arm", expected=409)["error"]["code"] == "confirmation_mismatch"
    for invalid in (dict(new, strategy_digest=a), dict(new, binding_revision=1)):
        assert enable(paper, invalid, expected=409)["error"]["code"] == "confirmation_mismatch"
    observed = observe("paper")
    assert observed["binding_revision"] == 2 and observed["strategy_digest"] == b
    assert observed["status"] == "signal_only" and Decimal(observed["stop_price"]) == Decimal("80")
    assert observed["last_order"] is None
    fixture.run_once("paper", permits["paper"], ok=False)
    fixture.now += SECOND
    fixture.publish(price=89)
    stopped = observe("live", permits["live"])
    assert (stopped["reason"], stopped["held"], stopped["stop_price"]) == ("stop_loss", 0, None)
    assert stopped["last_order"] == dict(
        status="filled", side="sell", requested=20, filled=20, at_ns=str(fixture.now)
    )
    assert len(fixture.messages) == 3 and fixture.messages[-1].account == ACCOUNTS["live"]
    assert positions("live") == []
    assert_equity_holding("paper")
    # Even a newly withdrawn pending target must be safe to abort. Approval
    # withdrawal cannot silently replace the bound digest or block disarming.
    returning = dict(base, new_strategy=strategy(a), binding_revision=2)
    assert send(switch, dict(returning, action="begin"))["pending_strategy_digest"] == a
    select("deactivate", a)
    denied = send(switch, dict(returning, action="complete", handoff_mode="retain_legacy"), expected=409)
    assert denied["error"]["code"] == "strategy_approval_required"
    aborted = send(switch, dict(returning, action="abort"))
    assert aborted["switch_state"] == "steady" and not aborted["execution_enabled"]
    assert aborted["execution_mode"] == "signal_only" and aborted["binding_revision"] == 3
    assert enable(paper, new, expected=409)["error"]["code"] == "confirmation_mismatch"
    new = confirmation(paper)
    assert new["strategy_digest"] == b and new["binding_revision"] == aborted["binding_revision"]
    assert observe("paper")["status"] == "signal_only"
    select("activate", a)
    select("deactivate", b)
    assert [s["strategy_digest"] for s in catalog()["strategies"]] == [a]
    assert observe("paper")["reason"] == "approval_required"
    denied = enable(paper, new, key="withdrawn", expected=409)
    assert denied["error"]["code"] == "strategy_approval_required"
    status, verified, _ = query_pg(socket_dir, """
        SELECT outcome_code, confirmation_metadata->>'strategy_digest'
        FROM app.subaccount_execution_audit WHERE phase='rejected' AND idempotency_key='withdrawn'
    """)
    assert status == 0 and verified == "strategy_approval_required|" + b
    send(mode, disable)
    assert observe("paper")["status"] == "disabled"
    # Returning to the original digest must not revive the revision-1 approval.
    returning["binding_revision"] = 3
    assert send(switch, dict(returning, action="begin"))["pending_strategy_digest"] == a
    restored = send(switch, dict(returning, action="complete", handoff_mode="transfer_to_new_binding"))
    assert restored["binding_revision"] == 4 and restored["execution_mode"] == "signal_only"
    assert confirmation(paper) == dict(first, binding_revision=4)
    assert enable(paper, first, key="paper-arm", expected=409)["error"]["code"] == "confirmation_mismatch"
    assert len(fixture.messages) == 3


def cancellations(fixture, port, token, _socket_dir):
    from test_accounts_execution import ACCOUNTS, DAY, SECOND

    for channel in ACCOUNTS:
        fixture.entity(channel)
    permits = {channel: fixture.permit(channel) for channel in ACCOUNTS}
    fixture.now = DAY.opens + SECOND
    fixture.publish()
    for channel, shares, outcome in (("paper", 7, "partially_filled_cancelled"), ("live", 0, "cancelled")):
        fixture.partial = Decimal(shares)
        order = dict(status=outcome, side="buy", requested=20, filled=shares, at_ns=str(fixture.now))
        for tick in range(2):
            row = fixture.run_once(channel, permits[channel])
            if tick == 0:
                assert row["status"] == outcome and row["held"] == shares
            status, headers, results = call_http(port, CATALOG, headers={"Authorization": "Bearer " + token})
            assert status == 200 and headers["Cache-Control"] == "no-store"
            assert not any(number in str(results) for number in ACCOUNTS.values())
            assert [r for r in results["receipts"] if r["channel"] == channel] == [row]
            assert row["last_order"] == order
    assert [m.account for m in fixture.messages] == list(ACCOUNTS.values())


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--finance", type=Path, required=True)
    parser.add_argument("--launcher", type=Path, required=True)
    args = parser.parse_args()
    finance = args.finance.resolve(strict=True)
    launcher = args.launcher.resolve(strict=True)
    sys.path[:0] = [str(finance / "python"), str(finance / "tests")]
    import test_accounts_execution as sdk

    # The launcher records approvals in a separate process. Use the next
    # synthetic session so every order signal is newer than the HTTP selection.
    today = datetime.now(timezone.utc).date()
    sessions = sdk.sessions(today - timedelta(days=100), today + timedelta(days=10))
    end = next(i + 1 for i, day in enumerate(sessions) if day.day > today)
    calendar = sessions[:end]
    binaries = {k: os.environ[k] for k in ("WEB_BIN", "FINANCE_BIN", "PATH")}
    with (
        patch.object(sdk, "CALENDAR", calendar),
        patch.object(sdk, "DAY", calendar[-1]),
        tempfile.TemporaryDirectory() as tmp,
        postgres(Path(tmp)) as socket_dir,
    ):
        for check in (exercise, cancellations):
            root = Path(tmp) / check.__name__
            root.mkdir(mode=0o700)
            fixture = sdk.AccountWorker()
            try:
                fixture.setUp()
                assert fixture.native.called is False and fixture.root != finance
                with (
                    patch.dict(os.environ, binaries),
                    isolated_finance(root, True, fixture_data=fixture.root) as upstream,
                    booted_web(root, upstream, socket_dir, lab=(launcher, fixture.lab)) as (port, token),
                ):
                    check(fixture, port, token, socket_dir)
                logs = (root / "web.out").read_text()
                assert token not in logs and fixture.run_id not in logs and str(fixture.lab) not in logs
            finally:
                fixture.doCleanups()
    print("PASS isolated account choices, Web confirmations, Paper/Live worker, exact handoff, stop, withdrawal and IOC outcomes")


if __name__ == "__main__":
    main()
