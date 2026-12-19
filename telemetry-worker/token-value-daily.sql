-- Legacy session_end list-price-equivalent estimate, not authoritative usage.
-- Usage: npm run token-value:daily
-- Requires migration 0023 and npm run sync:model-prices.
-- Never add this series to model-usage.sql response rollups. Session totals
-- use the final model label, so mixed-model sessions are only estimates.
-- CI excluded. Cache-subset correction applies to legacy counters only.
-- Unknown used rates mark the entire row unpriced, never guessed or free.
WITH sessions AS (
    SELECT substr(e.created_at, 1, 10) AS day, e.telemetry_id,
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
            ELSE p.input_includes_cache_read
        END AS cache_inclusive,
        COALESCE(e.input_tokens, 0) AS reported_input,
        COALESCE(e.cache_read_input_tokens, 0) AS cache_read_tokens,
        COALESCE(e.cache_creation_input_tokens, 0) AS cache_write_tokens,
        COALESCE(e.output_tokens, 0) AS output_tokens,
        p.price_kind AS matched_kind, p.input_usd_per_mtok, p.output_usd_per_mtok,
        p.cache_read_usd_per_mtok, p.cache_write_usd_per_mtok
    FROM events e
    LEFT JOIN model_prices p ON p.model = e.model_end
    WHERE e.event = 'session_end'
      AND e.created_at >= date('now', '-60 days')
      AND datetime(e.created_at) >= datetime('now', '-60 days')
      AND e.is_ci = 0
), normalized AS (
    SELECT *, CASE WHEN cache_inclusive = 1
        THEN MAX(reported_input - cache_read_tokens - cache_write_tokens, 0)
        ELSE reported_input END AS input_tokens
    FROM sessions
), valued AS MATERIALIZED (
    -- Compute the transport correction once, not once per coverage aggregate.
    SELECT day, telemetry_id,
        input_tokens + output_tokens + cache_read_tokens + cache_write_tokens AS total_tokens,
        CASE WHEN matched_kind IN ('catalog', 'free')
          AND reported_input + output_tokens + cache_read_tokens + cache_write_tokens > 0 THEN (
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
    COUNT(DISTINCT telemetry_id) AS users,
    SUM(CASE WHEN usd IS NULL THEN total_tokens ELSE 0 END) AS unpriced_tokens,
    ROUND(100.0 * SUM(CASE WHEN usd IS NOT NULL THEN total_tokens ELSE 0 END)
        / NULLIF(SUM(total_tokens), 0), 1) AS priced_pct
FROM valued
GROUP BY day
ORDER BY day;
