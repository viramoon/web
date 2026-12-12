-- The sender polls even when the queue is idle. Bound replacement discovery
-- to suppressed leaders, including those with eligible members from other rules.
CREATE INDEX notification_outbox_suppressed ON app.notification_outbox (id)
    WHERE status = 'suppressed';
