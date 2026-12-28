-- Token value dashboard: list-price dollar value of the token flow through jcode.
--
-- Usage:
--   npm run token-value             (wrangler d1 execute ... --file=token-value.sql)
--
-- Requires migration 0023 plus a populated `model_prices` table:
--   npm run migrate:model-prices
--   npm run sync:model-prices
--
-- Accounting notes (these are the parts that are easy to get wrong):
--
-- 1. Source rows are `session_end` only. `turn_end` carries the same token
--    counters but no model label, and session_end's counters are session
--    totals, so summing both would double count.
--
-- 2. OpenAI-compatible prompt tokens include cache reads AND writes. Anthropic
--    and Bedrock report disjoint buckets. The same label can use either
--    convention. A model's price row cannot tell us which transport was used.
--
-- 3. These are list/rack rates. Most jcode users are on subscriptions
--    (Claude Max, ChatGPT Pro, Copilot) or free routes, so read the result as
--    "list-price equivalent value of tokens served", not revenue or COGS.
--
-- 4. Missing rates for used buckets make an entire row unpriced, contributing
--    tokens but no dollars. No missing output/cache rates are guessed. Explicit
--    zero rates are known prices. Refresh mappings and inspect coverage.

-- Legacy session_end estimate only. Never add to authoritative model-usage.sql.
-- Known switches are not priced from the final label. Incomplete sessions
-- are counted separately. Their missing tokens never enter coverage.
WITH sessions AS (
    SELECT
        substr(e.created_at, 1, 10) AS day,
        e.created_at,
        e.model_end AS model,
        e.provider_end AS provider,
        CASE
            WHEN lower(trim(e.provider_end)) IN ('anthropic', 'claude', 'bedrock', 'aws-bedrock', 'aws bedrock', 'claude-api', 'anthropic-api') THEN 0
            WHEN lower(trim(e.provider_end)) LIKE 'openai-compatible:%' THEN 1
            WHEN lower(trim(e.provider_end)) IN (
                'openai-api', 'azure-openai', 'codex', 'chatgpt', 'opencode-go', 'jcode',
                'openai', 'openrouter', 'copilot', 'gemini', 'google', 'antigravity',
                'xai', 'groq', 'cerebras', 'deepseek', 'moonshot', 'zai', 'minimax',
                'mistral', 'ollama', 'openai-compatible'
            ) THEN 1
            -- A price row belongs to a model, not this session's transport.
            ELSE NULL
        END AS cache_inclusive,
        e.input_tokens AS reported_input, e.output_tokens,
        e.cache_read_input_tokens AS cache_read_tokens,
        e.cache_creation_input_tokens AS cache_write_tokens,
        e.total_tokens AS reported_total,
        CASE WHEN e.provider_switches = 0 AND (e.provider_start IS NULL
            OR lower(trim(e.provider_start)) = lower(trim(e.provider_end)))
            THEN 1 ELSE 0 END AS stable_provider,
        CASE WHEN e.model_switches = 0 AND (e.model_start IS NULL OR e.model_start = e.model_end)
            THEN p.price_kind END AS matched_kind,
        p.input_usd_per_mtok, p.output_usd_per_mtok,
        p.cache_read_usd_per_mtok, p.cache_write_usd_per_mtok
    FROM events e
    LEFT JOIN model_prices p ON p.model = e.model_end
    WHERE e.event = 'session_end'
      AND e.created_at >= date('now', '-30 days')
      AND datetime(e.created_at) >= datetime('now', '-30 days')
      AND e.is_ci = 0
), checked AS (
    -- Older totals may include cache twice. Require the field, but never
    -- infer overlap from its value or reconstruct an omitted lifecycle total.
    SELECT *, CASE
        WHEN typeof(reported_input) = 'integer' AND reported_input >= 0
         AND typeof(output_tokens) = 'integer' AND output_tokens >= 0
         AND typeof(cache_read_tokens) = 'integer' AND cache_read_tokens >= 0
         AND typeof(cache_write_tokens) = 'integer' AND cache_write_tokens >= 0
         AND typeof(reported_total) = 'integer'
         AND (reported_total = reported_input + output_tokens + cache_read_tokens + cache_write_tokens
              OR (cache_inclusive = 1 AND reported_total = reported_input + output_tokens))
         AND lower(trim(COALESCE(provider, ''))) <> 'serverless'
        THEN CASE
            WHEN cache_read_tokens = 0 AND cache_write_tokens = 0 THEN reported_input
            WHEN stable_provider = 1 AND cache_inclusive = 0 THEN reported_input
            WHEN stable_provider = 1 AND cache_inclusive = 1
             AND reported_input >= cache_read_tokens + cache_write_tokens
            THEN reported_input - cache_read_tokens - cache_write_tokens
        END
    END AS input_tokens
    FROM sessions
), normalized AS (
    SELECT *, input_tokens + output_tokens + cache_read_tokens + cache_write_tokens AS total_tokens
    FROM checked
), priced AS MATERIALIZED (
    -- Reuse one event scan across all panels and rolling windows.
    -- Only unused buckets can ignore missing rates. Otherwise NULL propagates
    -- through the sum, keeping wholly unknown groups distinct from $0.
    SELECT day, created_at, model, provider, matched_kind,
        input_tokens, CASE WHEN total_tokens IS NOT NULL THEN output_tokens END AS output_tokens,
        CASE WHEN total_tokens IS NOT NULL THEN cache_read_tokens END AS cache_read_tokens,
        CASE WHEN total_tokens IS NOT NULL THEN cache_write_tokens END AS cache_write_tokens,
        total_tokens,
        CASE WHEN stable_provider = 1 AND matched_kind IN ('catalog', 'free') AND total_tokens > 0 THEN (
            CASE WHEN input_tokens = 0 THEN 0 ELSE input_tokens * input_usd_per_mtok END
          + CASE WHEN output_tokens = 0 THEN 0 ELSE output_tokens * output_usd_per_mtok END
          + CASE WHEN cache_read_tokens = 0 THEN 0 ELSE cache_read_tokens * cache_read_usd_per_mtok END
          + CASE WHEN cache_write_tokens = 0 THEN 0 ELSE cache_write_tokens * cache_write_usd_per_mtok END
        ) / 1000000.0 END AS usd
    FROM normalized
), valued AS (
    SELECT *, CASE WHEN usd IS NULL THEN 'unpriced' ELSE matched_kind END AS price_kind
    FROM priced
)

-- Panel 1: daily totals for the last 30 days.
SELECT
    'daily' AS panel,
    day AS bucket,
    ROUND(SUM(usd), 2) AS usd_value,
    SUM(total_tokens) AS tokens,
    SUM(input_tokens) AS input_tokens,
    SUM(cache_read_tokens) AS cache_read_tokens,
    SUM(cache_write_tokens) AS cache_write_tokens,
    SUM(output_tokens) AS output_tokens,
    SUM(CASE WHEN usd IS NULL THEN total_tokens ELSE 0 END)
        AS unpriced_tokens,
    COUNT(*) - COUNT(total_tokens) AS incomplete_sessions,
    CASE WHEN COUNT(*) = COUNT(total_tokens) THEN ROUND(
        100.0 * SUM(CASE WHEN usd IS NOT NULL THEN total_tokens ELSE 0 END)
            / NULLIF(SUM(total_tokens), 0),
        1
    ) END AS priced_token_pct
FROM valued
GROUP BY day

UNION ALL

-- Panel 2: per-model value over the last 7 days, biggest spenders first.
-- Rolling 168 hours on created_at, matching panel 3's run rate. A
-- `day >= date('now','-7 days')` filter would span 8 calendar days (both the
-- -7 boundary day and today) and inflate the total by a day.
SELECT
    'model_7d' AS panel,
    COALESCE(model, '?') || ' (' || COALESCE(provider, '?') || ', ' || price_kind || ')'
        AS bucket,
    ROUND(SUM(usd), 2) AS usd_value,
    SUM(total_tokens) AS tokens,
    SUM(input_tokens) AS input_tokens,
    SUM(cache_read_tokens) AS cache_read_tokens,
    SUM(cache_write_tokens) AS cache_write_tokens,
    SUM(output_tokens) AS output_tokens,
    SUM(CASE WHEN usd IS NULL THEN total_tokens ELSE 0 END)
        AS unpriced_tokens,
    COUNT(*) - COUNT(total_tokens) AS incomplete_sessions,
    NULL AS priced_token_pct
FROM valued
WHERE datetime(created_at) >= datetime('now', '-7 days')
GROUP BY model, provider, price_kind

UNION ALL

-- Panel 3: headline rollups. run_rate_usd_per_day is the 7-day mean, which is
-- the number to quote; single days swing a lot with CI-adjacent bursts.
--
-- The 7-day windows filter on `created_at >= datetime('now','-7 days')`, a
-- rolling 168 hours, so dividing the total by 7 gives a true per-day mean. The
-- calendar-day form (`day >= date('now','-7 days')`) covers 8 partial days and
-- overstates the run rate.
--
-- projected_usd_per_month is 30x that mean and assumes flat usage, not a
-- forecast or a guaranteed floor.
SELECT
    'summary' AS panel,
    label AS bucket,
    usd_value,
    tokens,
    NULL AS input_tokens,
    NULL AS cache_read_tokens,
    NULL AS cache_write_tokens,
    NULL AS output_tokens,
    unpriced_tokens,
    incomplete_sessions,
    CASE WHEN incomplete_sessions = 0 THEN priced_token_pct END AS priced_token_pct
FROM (
    SELECT
        'last_24h' AS label,
        ROUND(SUM(usd), 2) AS usd_value,
        SUM(total_tokens) AS tokens,
        SUM(CASE WHEN usd IS NULL THEN total_tokens ELSE 0 END)
            AS unpriced_tokens,
        COUNT(*) - COUNT(total_tokens) AS incomplete_sessions,
        ROUND(
            100.0 * SUM(CASE WHEN usd IS NOT NULL THEN total_tokens ELSE 0 END)
                / NULLIF(SUM(total_tokens), 0),
            1
        ) AS priced_token_pct
    FROM valued
    -- Rolling 24 hours, not `date('now','-1 days')`, which spans two partial
    -- calendar days and roughly doubles the figure.
    WHERE datetime(created_at) >= datetime('now', '-24 hours')
    UNION ALL
    SELECT
        'run_rate_usd_per_day_7d',
        ROUND(SUM(usd) / 7.0, 2),
        SUM(total_tokens) / 7.0,
        SUM(CASE WHEN usd IS NULL THEN total_tokens ELSE 0 END) / 7.0,
        COUNT(*) - COUNT(total_tokens),
        ROUND(
            100.0 * SUM(CASE WHEN usd IS NOT NULL THEN total_tokens ELSE 0 END)
                / NULLIF(SUM(total_tokens), 0),
            1
        )
    FROM valued
    WHERE datetime(created_at) >= datetime('now', '-7 days')
    UNION ALL
    SELECT
        'projected_usd_per_month_from_7d',
        ROUND(SUM(usd) / 7.0 * 30.0, 2),
        SUM(total_tokens) / 7.0 * 30,
        NULL,
        COUNT(*) - COUNT(total_tokens),
        NULL
    FROM valued
    WHERE datetime(created_at) >= datetime('now', '-7 days')
    UNION ALL
    SELECT
        'last_30d_total',
        ROUND(SUM(usd), 2),
        SUM(total_tokens),
        SUM(CASE WHEN usd IS NULL THEN total_tokens ELSE 0 END),
        COUNT(*) - COUNT(total_tokens),
        ROUND(
            100.0 * SUM(CASE WHEN usd IS NOT NULL THEN total_tokens ELSE 0 END)
                / NULLIF(SUM(total_tokens), 0),
            1
        )
    FROM valued
)

ORDER BY panel, usd_value DESC;
