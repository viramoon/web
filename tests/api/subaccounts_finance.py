"""Offline compatibility check with the actual Finance and Web executables."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import os
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace

from core_http import reserve_port, wait_ready
from http_fixture import postgres
from subaccounts_and_fence import booted_web, call_http, make_bound_profile


OVERVIEW = "/api/v1/accounts/subaccounts"
DETAIL = OVERVIEW + "/paper_main"
EXECUTION = "/api/v1/execution/subaccounts/paper_main"


@contextmanager
def isolated_finance(root, enabled, *, fixture_data=None):
    data, registry = fixture_data or root / "data", root / "registry"
    if fixture_data is None:
        data.mkdir(mode=0o700)
    registry.mkdir(mode=0o700)
    upstream = reserve_port()
    with subprocess.Popen(
        [os.environ["FINANCE_BIN"], "serve-isolated", data, registry, str(upstream)],
        env={"FERTILE_ENABLE_ACCOUNTS": "1" if enabled else "0"},
        stdout=subprocess.DEVNULL,
    ) as proc:
        try:
            wait_ready(proc, upstream)
            yield SimpleNamespace(server_port=upstream)
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()


def exercise(root, socket_dir, web_on, finance_on):
    with isolated_finance(root, finance_on) as upstream, booted_web(
        root, upstream, socket_dir, enabled=web_on
    ) as (port, token):
        bearer = {"Authorization": "Bearer " + token}

        def send(path, key=None, payload=None, expected=200):
            headers = bearer if key is None else {**bearer, "Idempotency-Key": key}
            code, _, body = call_http(port, path, "POST" if key else "GET", headers, payload)
            assert code == expected, (path, code, body)
            return body

        empty = send(OVERVIEW)
        assert empty["entities"] == []
        if not (web_on and finance_on):
            assert empty["state"] == "disconnected"
            send(DETAIL, expected=404)
            return
        assert empty["state"] == "unconfigured"
        code, _, _ = call_http(upstream.server_port, OVERVIEW + "/entities", "POST", payload={
            "account_id": "paper_main", "environment": "paper",
            "currency": "USD", "verified_capital": "100000",
        })
        assert code == 200
        for query in ("account=paper_other", "environment=live", "environment=simulate"):
            page = send(OVERVIEW + "?" + query)
            assert page["state"] == "unconfigured" and page["entities"] == []
        assert len(send(OVERVIEW + "?environment=paper")["entities"]) == 1
        send(DETAIL + "/allocations", "grant", {
            "mode": "fixed", "allocations": {"alpha_sub": "40000"},
        })
        parent = make_bound_profile("paper_parent", 1, None, "20000", "80000", "5000")
        child = make_bound_profile("paper_child", 1, None, "10000", "30000", "2000")
        for profile in (parent, child):
            del profile["digest"]
        send(DETAIL + "/bindings", "parent", {"target": "entity", "risk_profile": parent})
        detail = send(DETAIL)
        signal = detail["attribution"]["signal_hypothetical"]
        assert signal["completeness_status"] == "hypothetical_unfilled"
        assert not signal["counts_toward_realized_pnl"] and signal.get("net_realized_pnl") is None
        for length, expected in [(76, 200), (77, 200), (80, 400)]:
            preview = send(DETAIL + "/bindings", f"preview-{length}", {
                "target": "sub_account", "sub_account_id": "alpha_sub", "dry_run": True,
                "strategy": {"strategy_id": "z" * length, "strategy_version": "1", "strategy_digest": "a" * 64},
            }, expected=expected)
            if expected == 200:
                assert preview["strategy_version_ref"] == "z" * length + "@v1" and not preview["applied"]
        bind = send(DETAIL + "/bindings", "child", {
            "target": "sub_account", "sub_account_id": "alpha_sub", "risk_profile": child,
            "strategy": {"strategy_id": "z" * 77, "strategy_version": "1", "strategy_digest": "a" * 64},
        })
        assert bind["strategy_version_ref"] == "z" * 77 + "@v1"
        assert send(OVERVIEW)["entities"][0]["sub_accounts"][0]["strategy_version_ref"] == bind["strategy_version_ref"]
        confirm = {
            "environment": "paper", "masked_account_id": "paper_main", "sub_account_id": "alpha_sub",
            "strategy_digest": "a" * 64, "binding_revision": 1,
            "strategy_version_ref": bind["strategy_version_ref"], "capital": "40000",
            "risk_limits_digest": bind["risk_profile_digest"],
            **{k: child[k] for k in ("max_order_notional", "max_gross_exposure", "max_daily_loss", "max_drawdown_bps")},
        }
        mode = send(EXECUTION + "/mode", "confirm", {
            "sub_account_id": "alpha_sub", "mode": "execution_enabled", "confirmation": confirm,
        })
        assert mode["sub_accounts"][0]["execution_mode"] == "execution_enabled"
        switch = EXECUTION + "/strategy-switch"
        target = {"strategy_id": "y" * 79, "strategy_version": "2" * 32, "strategy_digest": "b" * 64}
        base = {"operator": "test", "sub_account_id": "alpha_sub", "binding_revision": 1, "new_strategy": target}
        started = send(switch, "long-switch", {**base, "action": "begin"})
        assert len(started["pending_strategy_ref"]) == 113
        pending = send(DETAIL)["entity"]["sub_accounts"][0]
        assert pending["pending_strategy_ref"] == started["pending_strategy_ref"]
        assert pending["pending_strategy_digest"] == started["pending_strategy_digest"] == "b" * 64
        aborted = send(switch, "abort", {**base, "action": "abort"})
        assert aborted["switch_state"] == "steady" and not aborted.get("pending_strategy_ref")
        assert aborted["binding_revision"] == 2 and aborted["execution_mode"] == "signal_only"
        stale = send(EXECUTION + "/mode", "confirm", {
            "sub_account_id": "alpha_sub", "mode": "execution_enabled", "confirmation": confirm,
        }, expected=409)
        assert stale["error"]["code"] == "confirmation_mismatch"

        # Reopen a handoff begun outside this Web instance. Only the ledger
        # knows the pending digest. An earlier audit must not authorize it.
        external = {**base, "binding_revision": 2, "new_strategy": {**target, "strategy_digest": "c" * 64}}
        status, _, result = call_http(upstream.server_port, switch, "POST", payload={**external, "action": "begin"})
        assert status == 200 and result["pending_strategy_digest"] == "c" * 64
        complete = {**external, "action": "complete", "handoff_mode": "transfer_to_new_binding"}
        stale = send(switch, "wrong-run", {**complete, "new_strategy": target}, expected=409)
        assert stale["error"]["code"] == "switch_state_changed_read_first"
        assert send(switch, "external", complete)["binding_revision"] == 3
        current = send(DETAIL)["entity"]["sub_accounts"][0]
        assert current["strategy_digest"] == "c" * 64 and current.get("latest_signal") is None
        assert not current["execution_enabled"]

        # Concurrent requests must not replace a pending same-version target.
        def begin(digest):
            request = {**base, "action": "begin", "binding_revision": 3,
                       "new_strategy": {**target, "strategy_digest": digest * 64}}
            status, _, reply = call_http(port, switch, "POST",
                                         {**bearer, "Idempotency-Key": "concurrent-" + digest}, request)
            return status, reply, request

        with ThreadPoolExecutor(max_workers=2) as pool:
            outcomes = list(pool.map(begin, ("d", "e")))
        (ok, receipt, winner), (conflict, refusal, _) = sorted(outcomes, key=lambda result: result[0])
        assert ok == 200 and conflict == 409 and refusal["error"]["code"] == "switch_state_changed_read_first"
        assert receipt["pending_strategy_digest"] == winner["new_strategy"]["strategy_digest"]
        assert send(switch, "cancel-winner", {**winner, "action": "abort"})["binding_revision"] == 4


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, postgres(Path(tmp)) as socket_dir:
        for web_on in (False, True):
            for finance_on in (False, True):
                root = Path(tmp) / f"{web_on}-{finance_on}"
                root.mkdir(mode=0o700)
                exercise(root, socket_dir, web_on, finance_on)
    print("PASS isolated subaccount overview, attribution and Paper confirmation")
