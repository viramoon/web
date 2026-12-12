-- REST retains its creation cursor. SSE orders all changes, including updates
-- to old events, by a transactional counter instead of an identity sequence.
ALTER TABLE app.alert_events ADD COLUMN change_sequence bigint;

CREATE TABLE app.alert_change_clock (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    value bigint NOT NULL CHECK (value >= 0)
);
INSERT INTO app.alert_change_clock (value)
SELECT COALESCE(max(sequence), 0) FROM app.alert_events;

CREATE FUNCTION app.stamp_alert_change() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    stamp bigint;
BEGIN
    IF TG_OP = 'UPDATE' AND NEW IS NOT DISTINCT FROM OLD THEN
        RETURN NULL;
    END IF;
    UPDATE app.alert_change_clock SET value = value + 1
        WHERE singleton RETURNING value INTO STRICT stamp;
    UPDATE app.alert_events SET change_sequence = stamp WHERE id = NEW.id;
    RETURN NULL;
END;
$$;

-- Acquire the clock last. Recovery and interrupted sends can take outbox
-- locks on opposite sides of the alert insert. At commit we already own the
-- modified alert row. The stamp-only update cannot fire this trigger again.
CREATE CONSTRAINT TRIGGER stamp_alert_change
    AFTER INSERT OR UPDATE OF condition, phase, severity, disposition, observed_at,
        acknowledged_at, duplicate_count, last_duplicate_at ON app.alert_events
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION app.stamp_alert_change();

-- Existing rows retain their ordering without a rewrite. During an insert the
-- creation cursor can equal an earlier change stamp until the trigger runs.
CREATE INDEX alert_events_change_sequence
    ON app.alert_events (COALESCE(change_sequence, sequence));
