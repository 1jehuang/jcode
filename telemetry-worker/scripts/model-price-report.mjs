// Group only like-shaped rows: a missing write price shouldn't exclude other
// calls on the same model that never wrote to cache. Contract v2 is disjoint.
export const COVERAGE_SQL = `SELECT model, provider, SUM(responses) AS responses,
  SUM(input_tokens + output_tokens + cache_read_input_tokens + cache_creation_input_tokens) AS tokens,
  (input_tokens > 0) + 2 * (output_tokens > 0) + 4 * (cache_read_input_tokens > 0)
    + 8 * (cache_creation_input_tokens > 0) AS buckets
FROM daily_model_usage_v2
WHERE is_ci = 0 AND usage_date >= date('now', ?)
GROUP BY model, provider, buckets`;

const rates = ["input", "output", "cacheRead", "cacheWrite"];

export function buildModelPriceReport(observed, prices) {
  let reportedTokens = 0;
  let unpricedReportedTokens = 0;
  const missing = new Map();
  for (const row of observed) {
    const tokens = Number(row.tokens ?? 0);
    if (!Number.isSafeInteger(tokens) || tokens < 0) {
      throw new Error(`Invalid reported token count for ${row.model}`);
    }
    reportedTokens += tokens;
    const price = prices.get(row.model);
    if ((price?.kind === "catalog" || price?.kind === "free") &&
        rates.every((key, i) => !((row.buckets ?? 1) & (1 << i)) ||
          (Number.isFinite(price[key]) && price[key] >= 0))) continue;
    unpricedReportedTokens += tokens;
    const item = missing.get(row.model) ?? {
      model: row.model, reported_tokens: 0, responses: 0, providers: new Set(),
    };
    item.reported_tokens += tokens;
    item.responses += Number(row.responses ?? 0);
    if (row.provider != null) item.providers.add(row.provider);
    missing.set(row.model, item);
  }
  return {
    token_basis: "disjoint non-CI usage_report v2 tokens, by used rate bucket",
    reported_tokens: reportedTokens,
    unpriced_reported_tokens: unpricedReportedTokens,
    matched_token_pct: reportedTokens ? 100 * (1 - unpricedReportedTokens / reportedTokens) : null,
    unpriced: [...missing.values()]
      .map((item) => ({ ...item, providers: [...item.providers].sort() }))
      .sort((a, b) => b.reported_tokens - a.reported_tokens || String(a.model).localeCompare(String(b.model))),
  };
}
