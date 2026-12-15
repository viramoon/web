-- A normal window spans less than a day. Probe both sides far enough to
-- also cover a skipped or repeated date. Keep the probes on UTC timestamps
-- so a custom plan can fold the CASE and skip the transition query.
SELECT CASE
    WHEN timezone($1, timezone('UTC', utc - interval '48 hours')) <> wall - interval '48 hours'
      OR timezone($1, timezone('UTC', utc + interval '48 hours')) <> wall + interval '48 hours'
    THEN (
        -- Work entirely in the configured PostgreSQL zone. A rollback across midnight
        -- can put us inside yesterday's or tomorrow's repeated hours. Include the
        -- start of yesterday's overnight window too.
        WITH RECURSIVE boundaries AS (
            SELECT day, opening, wall
            FROM (SELECT timezone($1, $2::timestamptz)::date + n AS day
                  FROM generate_series(-2, 1) n) days
            CROSS JOIN LATERAL (VALUES
                (true, day + $3::time),
                (false, (day + CASE WHEN $3 > $4 THEN 1 ELSE 0 END) + $4::time)
            ) endpoints(opening, wall)
        ),
        -- Try the UTC offsets on both sides of a transition. Shift by a calendar
        -- day in local time and undo it by exactly 24 hours in UTC. Round-trip to
        -- reject offsets that do not apply to this particular wall clock reading.
        candidates AS MATERIALIZED (
            SELECT day, opening, wall,
                   timezone($1, wall + n * interval '1 day') - n * interval '24 hours' AS instant
            FROM boundaries CROSS JOIN generate_series(-1, 1) n
        ),
        resolved AS (
            SELECT day, opening, wall, min(instant) AS lo, max(instant) AS hi,
                   CASE WHEN opening THEN min(instant) FILTER (WHERE timezone($1, instant) = wall)
                        ELSE max(instant) FILTER (WHERE timezone($1, instant) = wall) END AS exact
            FROM candidates GROUP BY day, opening, wall
        ),
        -- Only missing local times need a search. The neighboring offsets straddle
        -- the jump. IANA transitions have second precision, including non-hour jumps.
        search AS (
            SELECT day, opening, wall, coalesce(exact, lo) AS lo, coalesce(exact, hi) AS hi
            FROM resolved
            UNION ALL
            SELECT day, opening, wall,
                   CASE WHEN timezone($1, mid) < wall THEN mid ELSE lo END,
                   CASE WHEN timezone($1, mid) < wall THEN hi ELSE mid END
            FROM search
            CROSS JOIN LATERAL (SELECT date_trunc('second', lo + (hi - lo) / 2) AS mid) probe
            WHERE hi - lo > interval '1 second'
        ),
        windows AS (
            SELECT min(hi) FILTER (WHERE opening) AS quiet_start,
                   max(hi) FILTER (WHERE NOT opening) AS quiet_end
            FROM search WHERE hi - lo <= interval '1 second'
            GROUP BY day
        )
        SELECT quiet_end FROM windows WHERE quiet_start <= $2 AND $2 < quiet_end
        ORDER BY quiet_end DESC LIMIT 1
    )
    WHEN $3::time > $4::time AND wall::time >= $3
        THEN timezone($1, wall::date + 1 + $4)
    WHEN wall::time < $4 AND ($3 > $4 OR wall::time >= $3)
        THEN timezone($1, wall::date + $4)
END
FROM (SELECT timezone($1, $2::timestamptz) AS wall, timezone('UTC', $2) AS utc) clock
