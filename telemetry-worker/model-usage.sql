-- Authoritative contract-v2 per-response usage rollup (migration 0031), CI excluded.
-- Pre-v2 daily_model_usage has mixed native cache semantics and is not combined.
-- usage_report normalizes input to UNCACHED/disjoint tokens before ingestion.
-- Never apply model_prices.input_includes_cache_read here: that flag is for
-- legacy session_end counters only. Never add legacy token-value dashboards.
-- Sources agent/compaction/sidecar remain separate, not duplicate session totals.
-- Dollars are list-price equivalents, not revenue, bills or COGS. Any missing
-- rate for a used bucket makes the entire row unpriced. No guessed cache rates.
-- Usage: npm run model-usage
WITH valued AS (
    SELECT u.usage_date, u.source, u.responses,
        u.input_tokens + u.output_tokens + u.cache_read_input_tokens
            + u.cache_creation_input_tokens AS gross_tokens,
        -- Only unused buckets can ignore missing rates. Otherwise NULL
        -- propagates to the whole row. SUM(NULL) is unknown, not free.
        CASE WHEN p.price_kind IN ('catalog', 'free')
          AND u.input_tokens + u.output_tokens + u.cache_read_input_tokens + u.cache_creation_input_tokens > 0 THEN (
            CASE WHEN u.input_tokens = 0 THEN 0 ELSE u.input_tokens * p.input_usd_per_mtok END
          + CASE WHEN u.output_tokens = 0 THEN 0 ELSE u.output_tokens * p.output_usd_per_mtok END
          + CASE WHEN u.cache_read_input_tokens = 0 THEN 0 ELSE u.cache_read_input_tokens * p.cache_read_usd_per_mtok END
          + CASE WHEN u.cache_creation_input_tokens = 0 THEN 0 ELSE u.cache_creation_input_tokens * p.cache_write_usd_per_mtok END
        ) / 1000000.0 END AS usd
    FROM daily_model_usage_v2 u
    LEFT JOIN model_prices p ON p.model = u.model
    WHERE u.is_ci = 0
)
SELECT
    substr(usage_date, 1, 7) AS month,
    source,
    SUM(responses) AS responses,
    SUM(gross_tokens) AS tokens,
    SUM(CASE WHEN usd IS NULL THEN gross_tokens ELSE 0 END) AS unpriced_tokens,
    ROUND(SUM(gross_tokens) / 1e9, 2) AS gross_btok,
    ROUND(SUM(CASE WHEN usd IS NULL THEN gross_tokens ELSE 0 END) / 1e9, 2) AS unpriced_btok,
    ROUND(SUM(usd), 2) AS list_usd
FROM valued
GROUP BY month, source
ORDER BY month DESC, list_usd DESC;
