ALTER TABLE app.notification_rules DROP CONSTRAINT notification_rules_condition_check;
ALTER TABLE app.notification_rules ADD CONSTRAINT notification_rules_condition_check CHECK (condition IN (
    'source_unavailable', 'disk_critical', 'backup_stale', 'recovery_verification_failed',
    'market_data_delayed', 'book_out_of_sync', 'backfill_failed', 'backtest_failed',
    'backtest_completed', 'backup_succeeded', 'market_anomaly', 'price_breakout',
    'price_breakdown', 'rapid_price_move', 'volume_spike', 'option_premium_spike',
    'gamma_flip_touch', 'call_wall_touch', 'put_wall_touch'
));
