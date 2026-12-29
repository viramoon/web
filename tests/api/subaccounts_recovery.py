"""Reproduce lost terminal audit rows, in-flight races and binding receipt recovery."""

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import tempfile
import threading
import time

from http_fixture import postgres
from subaccounts_and_fence import (
    DIGEST_CHILD_PAPER, DIGEST_STRAT_V1, StatefulSubaccountEngine, booted_web,
    call_http, make_bound_profile, query_pg,
)


ACCOUNT = "/api/v1/accounts/subaccounts/paper_main"
ALLOCATIONS = ACCOUNT + "/allocations"
BINDINGS = ACCOUNT + "/bindings"
MODE = "/api/v1/execution/subaccounts/paper_main/mode"


def allocation(amount):
    return {"mode": "fixed", "merge": True, "allocations": {"alpha_sub": amount}}


def exercise(root, mock, socket_dir, *, outer_timeout):
    profile = {"server": {"request_timeout_ms": 250}, "finance": {"request_timeout_ms": 1000}} if outer_timeout else {}
    with booted_web(root, mock, socket_dir, profile=profile) as (port, token):
        bearer = {"Authorization": "Bearer " + token}

        def send(path, key, body, expected=200):
            st, _, answer = call_http(port, path, "POST", {**bearer, "Idempotency-Key": key}, body)
            assert st == expected, (key, st, answer)
            return answer

        def audit(key):
            st, _, page = call_http(port, "/api/v1/accounts/subaccounts/audit", headers=bearer)
            assert st == 200
            return next(item for item in page["items"] if item["idempotency_key"] == key)

        if outer_timeout:
            mock.next_post_timeout_mode = "commit_then_timeout"
            before = len(mock.post_calls)
            body = allocation("39500")
            err = send(ALLOCATIONS, "outer", body, 504)
            assert err["error"]["code"] == "request_timeout"
            time.sleep(0.6)
            assert audit("outer")["outcome_status"] == "intent"
            recovered = send(ALLOCATIONS, "outer", body)
            assert audit("outer")["outcome_status"] == "reconciled"
            assert send(ALLOCATIONS, "outer", body) == recovered
            assert len(mock.post_calls) == before + 1
            mock.next_post_timeout_mode = "drop_before_commit"
            body = allocation("39800")
            send(ALLOCATIONS, "unknown", body, 504)
            time.sleep(0.6)
            assert send(ALLOCATIONS, "unknown", body, 409)["error"]["code"] == "write_outcome_unknown_read_first"
            assert len(mock.post_calls) == before + 2
            return

        binding = {"target": "sub_account", "sub_account_id": "alpha_sub"}
        profile = make_bound_profile("child", 1, DIGEST_CHILD_PAPER, "10000", "30000", "2000", "300")
        strategy = {"strategy_id": "alpha", "strategy_version": "1", "strategy_digest": DIGEST_STRAT_V1}
        for i, changes in enumerate([{"strategy": strategy}, {"risk_profile": profile},
                                      {"strategy": strategy, "risk_profile": profile}]):
            body = {**binding, **changes}
            mock.next_post_timeout_mode = "commit_then_timeout"
            key = f"lost-binding-{i}"
            send(BINDINGS, key, body, 504)
            if i == 0:
                # The original strategy receipt must not acquire a later profile.
                send(BINDINGS, "later", {**binding, "risk_profile": profile})
            normal = send(BINDINGS, f"normal-{i}", body)
            before = len(mock.post_calls)
            recovered = send(BINDINGS, key, body)
            assert recovered == normal, (normal, recovered)
            assert send(BINDINGS, key, body) == normal
            assert audit(key)["outcome_status"] == "reconciled"
            assert len(mock.post_calls) == before

        confirm = {
            "environment": "paper", "masked_account_id": "paper_main", "sub_account_id": "alpha_sub",
            "strategy_digest": DIGEST_STRAT_V1, "binding_revision": 1,
            "strategy_version_ref": "alpha@v1", "capital": "40000", "risk_limits_digest": DIGEST_CHILD_PAPER,
            **{k: profile[k] for k in ("max_order_notional", "max_gross_exposure", "max_daily_loss", "max_drawdown_bps")},
        }
        enable = {"mode": "execution_enabled", "confirmation": confirm, "sub_account_id": "alpha_sub"}
        applied = send(MODE, "enable", enable)
        send(ALLOCATIONS, "raise", allocation("41000"))
        assert send(MODE, "enable", enable, 409)["error"]["code"] == "confirmation_mismatch"
        assert audit("enable")["outcome_status"] == "succeeded"
        send(ALLOCATIONS, "restore", allocation("40000"))
        before = len(mock.post_calls)
        assert send(MODE, "enable", enable) == applied and len(mock.post_calls) == before

        # Interrupt exactly the outcome insert, after the upstream write.
        rc, _, err = query_pg(socket_dir, """
            CREATE FUNCTION app.fail_outcome() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN RAISE EXCEPTION 'synthetic interrupted outcome'; END; $$;
            CREATE TRIGGER fail_outcome BEFORE INSERT ON app.subaccount_execution_audit
            FOR EACH ROW WHEN (NEW.phase='succeeded' AND NEW.idempotency_key='no-result')
            EXECUTE FUNCTION app.fail_outcome()
        """)
        assert rc == 0, err
        before = len(mock.post_calls)
        body = allocation("39000")
        assert send(ALLOCATIONS, "no-result", body, 503)["error"]["code"] == "audit_outcome_unknown"
        assert audit("no-result")["outcome_status"] == "intent"
        assert query_pg(socket_dir, "DROP TRIGGER fail_outcome ON app.subaccount_execution_audit")[0] == 0
        send(ALLOCATIONS, "no-result", body)
        assert len(mock.post_calls) == before + 1
        assert audit("no-result")["outcome_status"] == "reconciled"

        # Hold the original handler while another request sees an active intent.
        mock.next_post_timeout_mode = "commit_then_timeout"
        before = len(mock.post_calls)
        body = allocation("38000")
        with ThreadPoolExecutor(max_workers=1) as worker:
            original = worker.submit(send, ALLOCATIONS, "busy", body, 504)
            deadline = time.monotonic() + 1
            while len(mock.post_calls) == before and time.monotonic() < deadline:
                time.sleep(0.005)
            err = send(ALLOCATIONS, "busy", body, 409)
            assert err["error"]["code"] == "write_in_progress_read_first"
            other_key = send(ALLOCATIONS, "another-busy", allocation("38500"), 409)
            assert other_key["error"]["code"] == "write_in_progress_read_first"
            original.result()
        assert len(mock.post_calls) == before + 1


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, postgres(Path(tmp)) as socket_dir:
        for outer in (False, True):
            root = Path(tmp) / str(outer)
            root.mkdir()
            with StatefulSubaccountEngine() as mock:
                worker = threading.Thread(target=mock.serve_forever, daemon=True)
                worker.start()
                try:
                    exercise(root, mock, socket_dir, outer_timeout=outer)
                finally:
                    mock.shutdown()
                    worker.join()
    print("PASS original confirmation, interrupted audit, timeout recovery and exclusive intent ownership")
