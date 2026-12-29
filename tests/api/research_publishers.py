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


def publish(name, root):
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
