-- With READ COMMITTED, independent policy and reservation statements can see
-- different arrivals. Use one snapshot for deferrals, the leader and its members.
-- The caller serializes senders and rule edits, and rechecks the SMTP route on
-- an empty result before deciding whether to commit any provisional updates.
WITH smtp AS ({smtp_route}),
due AS MATERIALIZED (
    SELECT job.id, job.rule_id, job.priority,
           job.kind IN ('reminder', 'recovery') AS follows_alert,
           CASE WHEN job.kind <> 'test' AND (job.priority = 'normal' OR NOT $7)
                THEN $6::timestamptz END AS quiet_until,
           CASE WHEN job.kind IN ('alert', 'reminder') AND job.attempts = 0
                THEN coalesce(rule.cooldown_seconds, $8) END AS cooldown
    FROM app.notification_outbox job
    LEFT JOIN app.notification_rules rule ON rule.id = job.rule_id
    WHERE job.status = 'pending' AND job.available_at <= $1
      AND CASE WHEN job.integration_test_id IS NULL THEN $3
               ELSE $4 AND job.id IS DISTINCT FROM $5 END
),
-- The attempt and last attempt number are committed together. Read the time
-- index once, including retries and the rules represented by each digest.
recent AS MATERIALIZED (
    SELECT attempt.outbox_id AS id, attempt.started_at,
           (SELECT job.rule_id FROM app.notification_outbox job
            WHERE job.id = attempt.outbox_id AND job.attempts = attempt.attempt) AS rule_id
    FROM app.notification_attempts attempt
    WHERE attempt.started_at > $1 - (SELECT max(cooldown) FROM due WHERE quiet_until IS NULL)
                                   * interval '1 second'
),
history AS (
    SELECT rule_id, max(started_at) AS started_at FROM (
        SELECT rule_id, started_at FROM recent WHERE rule_id IS NOT NULL
        UNION ALL
        SELECT member.rule_id, recent.started_at FROM recent
        JOIN app.notification_outbox member ON member.summary_id = recent.id
        WHERE recent.rule_id IS NOT NULL
    ) AS sends GROUP BY rule_id
),
-- All reservations count, including tests, timeouts and interrupted attempts.
caps AS (
    SELECT policy.priority, boundary.started_at + interval '1 hour' AS rate_until
    FROM (VALUES ('normal', $9::bigint), ('urgent', $10::bigint)) AS policy(priority, cap)
    CROSS JOIN LATERAL (
        SELECT attempt.started_at
        FROM app.notification_attempts attempt
        JOIN app.notification_outbox job ON job.id = attempt.outbox_id
        WHERE job.priority = policy.priority AND attempt.started_at > $1 - interval '1 hour'
        ORDER BY attempt.started_at DESC OFFSET policy.cap - 1 LIMIT 1
    ) boundary
),
deadlines AS (
    SELECT due.id, due.follows_alert, due.quiet_until,
           history.started_at + due.cooldown * interval '1 second' AS cool_until,
           caps.rate_until
    FROM due LEFT JOIN history USING (rule_id) LEFT JOIN caps USING (priority)
),
-- Record one reason per pass, in quiet-hours / cooldown / hourly-cap order.
decisions AS MATERIALIZED (
    SELECT id, follows_alert, CASE WHEN quiet_until IS NOT NULL THEN 'quiet_hours'
                    WHEN cool_until > $1 THEN 'cooldown'
                    WHEN rate_until IS NOT NULL THEN 'rate_limit' END AS reason,
           coalesce(quiet_until, CASE WHEN cool_until > $1 THEN cool_until END, rate_until) AS until
    FROM deadlines
),
deferred AS (
    UPDATE app.notification_outbox job
    SET available_at = decisions.until, updated_at = $1, defer_reason = decisions.reason
    FROM decisions
    WHERE decisions.id = job.id AND decisions.reason IS NOT NULL AND job.status = 'pending'
    RETURNING job.id, job.defer_reason, job.available_at
),
audit AS (
    INSERT INTO app.notification_deferrals (outbox_id, reason, deferred_at, available_at)
    SELECT id, defer_reason, $1, available_at FROM deferred
),
-- Reminders and recoveries wait for earlier alerts, including a retired
-- summary awaiting replacement. Order by the rule on the delivery and the
-- subject and condition on the event. The two rule references are
-- independent foreign keys.
open_alerts AS MATERIALIZED (
    SELECT prior.rule_id, previous.incident_key, previous.condition,
           min(previous.sequence) AS first_sequence
    FROM app.notification_outbox prior
    JOIN app.alert_events previous ON previous.id = prior.event_id
    LEFT JOIN app.notification_outbox summary ON summary.id = prior.summary_id
    WHERE EXISTS (SELECT FROM decisions WHERE follows_alert AND reason IS NULL)
      AND prior.kind = 'alert'
      -- Reuse the partial outbox indexes. A member follows its summary's
      -- status, so keep every row with a summary reference for the check.
      AND (prior.status IN ('pending', 'sending', 'suppressed') OR prior.summary_id IS NOT NULL)
      AND (coalesce(summary.status, prior.status) IN ('pending', 'sending') OR (
          (prior.status = 'suppressed' OR (prior.status = 'summarized' AND summary.status = 'suppressed'))
          AND prior.suppression_reason IS NULL AND NOT EXISTS (
              SELECT FROM app.notification_outbox retry WHERE retry.replaces_id = prior.id
          )
      ))
    GROUP BY prior.rule_id, previous.incident_key, previous.condition
),
leader AS (
    SELECT job.id, job.kind, event.condition, job.priority, job.attempts,
           job.digest_count, job.integration_test_id,
           (job.defer_reason IS NOT NULL OR
               app.notification_silence_overlaps(job.rule_id, job.event_id, job.created_at, $1)
           ) AS was_deferred,
           candidate.settings->>'profile' AS candidate_profile, job.smtp_snapshot_id AS snapshot_id
    FROM decisions
    JOIN app.notification_outbox job ON job.id = decisions.id
    CROSS JOIN smtp
    LEFT JOIN app.alert_events event ON event.id = job.event_id
    LEFT JOIN app.integration_tests test ON test.id = job.integration_test_id
    LEFT JOIN app.integration_versions candidate
      ON candidate.integration_id = test.integration_id AND candidate.version = test.config_version
    LEFT JOIN open_alerts earlier ON earlier.rule_id = job.rule_id
      AND earlier.incident_key = event.incident_key AND earlier.condition = event.condition
    WHERE decisions.reason IS NULL AND job.status = 'pending'
      AND NOT app.notification_silence_overlaps(job.rule_id, job.event_id, $1, $1)
      AND smtp.active_snapshot IS NOT DISTINCT FROM $2 AND smtp.delivery_enabled = $3
      AND (job.integration_test_id IS NULL OR test.status = 'pending')
      AND (NOT decisions.follows_alert OR earlier.first_sequence IS NULL
           OR event.sequence <= earlier.first_sequence)
    ORDER BY job.priority DESC, job.available_at, job.created_at, job.id
    LIMIT 1 FOR UPDATE OF job SKIP LOCKED
),
-- A retry retains exactly the membership of the original Message-ID.
members AS (
    SELECT member.id, leader.id AS summary_id
    FROM leader
    CROSS JOIN LATERAL (
        SELECT job.id
        FROM decisions JOIN app.notification_outbox job ON job.id = decisions.id
        WHERE decisions.reason IS NULL AND job.priority = leader.priority AND job.id <> leader.id
          AND job.status = 'pending' AND job.attempts = 0 AND job.kind = 'alert'
          AND NOT app.notification_silence_overlaps(job.rule_id, job.event_id, $1, $1)
          AND (job.defer_reason IS NOT NULL OR
              app.notification_silence_overlaps(job.rule_id, job.event_id, job.created_at, $1))
        ORDER BY job.available_at, job.created_at, job.id
        LIMIT 99 FOR UPDATE OF job SKIP LOCKED
    ) member
    WHERE leader.kind = 'alert' AND leader.attempts = 0 AND leader.was_deferred
),
summarized AS (
    UPDATE app.notification_outbox job
    SET status = 'summarized', summary_id = members.summary_id, updated_at = $1
    FROM members WHERE job.id = members.id
    RETURNING job.id
)
SELECT leader.*,
       coalesce(leader.digest_count,
                CASE WHEN leader.attempts = 0 THEN 1 + (SELECT count(*) FROM summarized)
                     ELSE 1 + (SELECT count(*) FROM app.notification_outbox WHERE summary_id = leader.id)
                END) AS member_count
FROM leader
