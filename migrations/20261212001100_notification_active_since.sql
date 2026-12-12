-- A later trigger may reuse the same subject. Keep prior cycles closed.
ALTER TABLE app.notification_incidents ADD COLUMN active_since timestamptz;

UPDATE app.notification_incidents incident
SET active_since = (
    SELECT max(event.observed_at)
    FROM app.alert_events event
    WHERE event.rule_id = incident.rule_id AND event.condition = incident.condition
      AND event.incident_key = incident.incident_key
      AND event.phase = 'triggered' AND event.disposition IN ('pending', 'in_app')
      AND NOT EXISTS (
          SELECT FROM app.notification_outbox delivery
          WHERE delivery.event_id = event.id AND delivery.kind = 'reminder'
      )
)
WHERE incident.active;

-- Match the latest-record semantics of the W5 target-specific silence read.
CREATE FUNCTION app.notification_silenced_until(target_rule uuid, target_alert uuid)
RETURNS timestamptz
LANGUAGE sql STABLE PARALLEL SAFE
RETURN (
    SELECT CASE WHEN ended_at IS NULL AND until_at > statement_timestamp() THEN until_at END
    FROM app.notification_silences
    WHERE rule_id = target_rule OR alert_id = target_alert
    ORDER BY sequence DESC LIMIT 1
);
