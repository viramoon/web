"""Test publishers only. The parent creates a fresh private empty root."""
from pathlib import Path
import os
import sys


def attribution(root):
    from time import time_ns
    from test_accounts_ledger import PLAN, checkpoint, AT, DAY, store
    from fertile_finance.runtime.subaccount_coordinator import SubAccountCoordinator, default_subaccounts_db_path

    now = time_ns() // 10**6
    start = now - 1500 * DAY
    with store.writer(root) as db:
        store.configure(db, [PLAN], 60)
        store.commit(db, PLAN, checkpoint(start - AT), root, now)
        db.executemany(
            "INSERT INTO valuations VALUES(?,?,?,?,?)",
            ((PLAN.name, start // DAY + n, start + n * DAY, str(1000 + n), None) for n in range(1, 1499)),
        )
        db.commit()
        summary = store.commit(db, PLAN, checkpoint(start + 1499 * DAY - AT, "2499"), root, now)
        assert len(summary["history"]) == 1500 and summary["history"][-1]["twr_return_pct"] == "149.9"

    with SubAccountCoordinator(default_subaccounts_db_path(root), reset_execution_on_startup=False) as ledger:
        ledger.register_entity_account("history", environment="simulate", currency="USD", verified_capital="100000")

        def record(child, number, late=False):
            ledger.record_backtest_or_simulation_attribution(
                "history", venue_bucket="simulation", sub_account_id=child,
                strategy_version_ref="alpha@v1", symbol="SYN.XNYS", event_ref="extra" if late else f"{child}.{number}",
                at_ns=(1546300800 + number * 86400) * 10**9 + int(late), filled_shares=1, fill_price="1",
                fee="0." + "0" * 31 + ("2" if late else "1"), realized_pnl="0.01" if late else "0.09",
                quote_known=True,
            )
        for day in range(1501):
            for child in ("alpha", "beta"):
                record(child, day)
        record("alpha", 1, late=True)


def ledger(root):
    # Keep unabridged observations and approvals outside the HTTP read root.
    from dataclasses import replace
    import json
    import subprocess
    from fertile_finance.core.research_errors import ResearchError
    from fertile_finance.core.research_plan import MAX_PART, digest, encode
    from fertile_finance.domain.factor_read import SNAPSHOT_PATH
    from fertile_finance.runtime.research.factor_store import DurableFactorCatalog, EMPTY, _freeze
    from fertile_finance.runtime.research.storage import Local
    from test_factor_approval_horizon import sample
    from test_factor_horizons import report
    from test_factor_store_dense import State, advance, approval, definition

    audit = Local(root.parent / "audit").root
    store = DurableFactorCatalog(audit)
    head = EMPTY
    versions = []
    for revision, horizon in enumerate((37, 1, 2, 2**31, 2**32 - 1)):
        version = f"1.0.{revision}"
        versions.append(version)
        head = store.register(replace(definition(), version=version), approval_horizon=horizon,
                              expected=head, reviewer="research")

    large = report()
    head = advance(store, head, State.OUT_OF_SAMPLE_VALIDATION, large)
    raw = encode(_freeze(large))
    key = digest(raw)
    manifest = json.loads((audit / f"evaluation-{key}.json").read_bytes())
    assert manifest["size"] == len(raw) > MAX_PART and len(manifest["parts"]) >= 2
    del raw
    for part in manifest["parts"]:
        path = audit / f"evaluation-part-{part}.bin"
        assert path.stat().st_size <= MAX_PART and digest(path.read_bytes()) == part
    # The long train and validation windows have no bearing on held-out pairs.
    try:
        advance(store, head, State.OBSERVE_ONLY, large)
    except ResearchError:
        pass
    else:
        raise AssertionError("a two-session window cannot establish a 37-session result")
    evidence = sample(length=38)
    head = advance(store, head, State.OBSERVE_ONLY, evidence)
    head = advance(store, head, State.BACKTEST_SELECTABLE, evidence)

    grant = approval(root.parent / "approval", head)
    doc = json.loads(grant.read_bytes())
    doc["items"] = [dict(doc["items"][0], version=version) for version in versions]
    grant.write_bytes(encode(doc))
    # Replay from durable parts in a fresh interpreter with no live catalog.
    receipt = json.loads(subprocess.check_output(
        [sys.executable, "-B", "-S", "-m", "fertile_finance.runtime.research.distributed", "factors",
         "--root", audit, "--data-root", root, "--approval", grant], timeout=120,
    ))
    index = (root / SNAPSHOT_PATH).read_bytes()
    assert receipt["head"] == head and receipt["snapshot"] == digest(index)
    assert {row["evaluation_id"] for row in json.loads(index)["evaluations"]} == {
        key, digest(encode(_freeze(evidence))),
    }
    assert not list(root.rglob("evaluation-part-*.bin"))
    print("Verified private report bytes", manifest["size"], "parts", len(manifest["parts"]), flush=True)


def publish(name, root):
    if name == "ledger":
        return ledger(root)
    if name == "attribution":
        return attribution(root)
    if name == "horizons":
        from test_factor_horizons import publish
    elif name == "sections":
        from test_factor_views import publish
    elif name == "drive":
        from test_ingest_plan_views import publish_drive_page as publish
    elif name == "dispatch":
        from time import time
        from unittest.mock import patch
        from test_research_dispatch_views import dispatch_example

        # Keep the generated publication and the simulated lease on one clock tick.
        now = int(time())
        with patch("time.time", return_value=now):
            dispatch_example(root, now=now)
        return
    elif name == "dense":
        from test_research_study_reviews import dense as publish
    elif name == "reviews":
        from test_research_study_reviews import sdk_run, sdk_approval
        sdk_approval(root, sdk_run(root), reviewed=True)
        return
    elif name == "chain":
        from test_research_study_reviews import sdk_chain as publish
    else:
        raise ValueError(name)
    publish(root)


if __name__ == "__main__":
    folder = Path(sys.argv[2]).resolve(strict=True)
    assert folder == Path.cwd() / "workspace"
    assert str(folder) == os.environ["FERTILE_RESEARCH_ROOT"] == os.environ["FERTILE_DATA_ROOT"]
    assert not any(folder.iterdir())
    publish(sys.argv[1], folder)
