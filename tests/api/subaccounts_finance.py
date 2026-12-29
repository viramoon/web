"""Offline compatibility check with the actual Finance and Web executables."""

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
        assert send(DETAIL)["entity"]["sub_accounts"][0]["pending_strategy_ref"] == started["pending_strategy_ref"]
        aborted = send(switch, "abort", {**base, "action": "abort"})
        assert aborted["switch_state"] == "steady" and not aborted.get("pending_strategy_ref")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, postgres(Path(tmp)) as socket_dir:
        for web_on in (False, True):
            for finance_on in (False, True):
                root = Path(tmp) / f"{web_on}-{finance_on}"
                root.mkdir(mode=0o700)
                exercise(root, socket_dir, web_on, finance_on)
    print("PASS isolated subaccount overview, attribution and Paper confirmation")
