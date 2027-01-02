-- Users who ran at least one prompt.
-- Since the 2026-10 split, raw prompt_submitted rows live in
-- jcode-telemetry-bulk, so here prompt users come from turn_end and
-- session_end/crash had_user_prompt. daily_active_users still counts
-- prompt_submitted (the rollup is written to the main DB).
-- Usage:
--   npm run prompt-users
--
-- A prompt user is a distinct non-CI telemetry_id with either:
--   * a prompt_submitted row (emitted immediately when a prompt is accepted),
--   * a turn_end row (fires only after a real user turn completes), or
--   * a session_end/session_crash row with had_user_prompt > 0.
--
-- turn_end was retained for only 30 days before 2026-12-26. These events capture
-- in-flight and unclosed sessions, so observable_mau is the accurate current
-- product metric. The lifecycle-only MAU comparison remains alongside it for a
-- retention-equivalent month-over-month trend. All-time is a durable lower bound.
--
-- telemetry_id is per-machine, opt-outs are absent, and old rows written before
-- is_ci existed can be misclassified because they default to non-CI.
-- Once the main database passes 8 GB, new turn_end and session_start rows go to
-- the bulk databases. daily_active_users always stays here and counts them per
-- user and UTC day, so spilled users are added from it (by last_seen_at).
WITH prompt_activity AS (
    SELECT telemetry_id, created_at
    FROM events
    WHERE is_ci = 0
      AND created_at >= datetime('now', '-30 days')
      AND (
        event IN ('prompt_submitted', 'turn_end')
        OR (event IN ('session_end', 'session_crash') AND had_user_prompt > 0)
      )
    UNION ALL
    SELECT telemetry_id, last_seen_at
    FROM daily_active_users
    WHERE last_is_ci = 0
      AND turn_end_count > 0
      AND activity_date >= date('now', '-30 days')
), recent AS (
    SELECT
        COUNT(DISTINCT CASE WHEN created_at >= datetime('now', '-1 day')
            THEN telemetry_id END) AS dau_24h,
        COUNT(DISTINCT CASE
            WHEN created_at >= datetime('now', '-8 days')
             AND created_at < datetime('now', '-7 days')
            THEN telemetry_id END) AS dau_24h_week_ago,
        COUNT(DISTINCT CASE WHEN created_at >= datetime('now', 'start of day')
            THEN telemetry_id END) AS today_utc_sofar,
        COUNT(DISTINCT CASE
            WHEN created_at >= datetime('now', '-1 day', 'start of day')
             AND created_at < datetime('now', 'start of day')
            THEN telemetry_id END) AS yesterday_utc,
        COUNT(DISTINCT CASE WHEN created_at >= datetime('now', '-7 days')
            THEN telemetry_id END) AS wau,
        COUNT(DISTINCT CASE
            WHEN created_at >= datetime('now', '-14 days')
             AND created_at < datetime('now', '-7 days')
            THEN telemetry_id END) AS wau_previous
    FROM prompt_activity
    WHERE created_at >= datetime('now', '-14 days')
), observable AS (
    SELECT COUNT(DISTINCT telemetry_id) AS mau_observable
    FROM prompt_activity
    WHERE created_at >= datetime('now', '-30 days')
), durable AS (
    SELECT
        COUNT(DISTINCT CASE WHEN created_at >= datetime('now', '-30 days')
            THEN telemetry_id END) AS mau_durable,
        COUNT(DISTINCT CASE
            WHEN created_at >= datetime('now', '-60 days')
             AND created_at < datetime('now', '-30 days')
            THEN telemetry_id END) AS mau_durable_previous,
        COUNT(DISTINCT telemetry_id) AS all_time_durable_lower_bound
    FROM events
    WHERE is_ci = 0
      AND event IN ('session_end', 'session_crash')
      AND had_user_prompt > 0
)
SELECT
    dau_24h,
    dau_24h_week_ago,
    ROUND(100.0 * (dau_24h - dau_24h_week_ago)
        / NULLIF(dau_24h_week_ago, 0), 1) AS dau_wow_pct,
    today_utc_sofar,
    yesterday_utc,
    wau,
    wau_previous,
    ROUND(100.0 * (wau - wau_previous) / NULLIF(wau_previous, 0), 1) AS wau_wow_pct,
    mau_observable,
    mau_durable,
    mau_durable_previous,
    ROUND(100.0 * (mau_durable - mau_durable_previous)
        / NULLIF(mau_durable_previous, 0), 1) AS mau_mom_pct,
    all_time_durable_lower_bound
FROM recent, observable, durable;
