-- Legacy session_end list-price-equivalent estimate, not authoritative usage.
-- Usage: npm run token-value:daily
-- Requires migration 0023 and npm run sync:model-prices.
-- Never add this series to model-usage.sql response rollups. Known switches
-- cannot be priced from the final label. Incomplete sessions are counted.
-- CI excluded. Cache-subset correction applies to legacy counters only.
-- Unknown used rates mark the entire row unpriced, never guessed or free.
WITH sessions AS (
    SELECT substr(e.created_at, 1, 10) AS day, e.telemetry_id, e.provider_end AS provider,
        -- A label can use different transports. See token-value.sql.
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
      AND e.created_at >= date('now', '-60 days')
      AND datetime(e.created_at) >= datetime('now', '-60 days')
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
), valued AS MATERIALIZED (
    -- Compute the transport correction once, not once per coverage aggregate.
    SELECT day, telemetry_id,
        total_tokens,
        CASE WHEN stable_provider = 1 AND matched_kind IN ('catalog', 'free') AND total_tokens > 0 THEN (
            CASE WHEN input_tokens = 0 THEN 0 ELSE input_tokens * input_usd_per_mtok END
          + CASE WHEN output_tokens = 0 THEN 0 ELSE output_tokens * output_usd_per_mtok END
          + CASE WHEN cache_read_tokens = 0 THEN 0 ELSE cache_read_tokens * cache_read_usd_per_mtok END
          + CASE WHEN cache_write_tokens = 0 THEN 0 ELSE cache_write_tokens * cache_write_usd_per_mtok END
        ) / 1000000.0 END AS usd
    FROM normalized
)
SELECT day,
    ROUND(SUM(usd), 2) AS usd,
    SUM(total_tokens) AS tokens,
    COUNT(*) AS sessions,
    COUNT(*) - COUNT(total_tokens) AS incomplete_sessions,
    COUNT(DISTINCT telemetry_id) AS users,
    SUM(CASE WHEN usd IS NULL THEN total_tokens ELSE 0 END) AS unpriced_tokens,
    CASE WHEN COUNT(*) = COUNT(total_tokens) THEN
        ROUND(100.0 * SUM(CASE WHEN usd IS NOT NULL THEN total_tokens ELSE 0 END)
            / NULLIF(SUM(total_tokens), 0), 1) END AS priced_pct
FROM valued
GROUP BY day
ORDER BY day;
