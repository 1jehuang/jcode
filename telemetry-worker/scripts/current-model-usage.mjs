// Read-only alternative to refreshing D1's model_prices. Only this fixed SELECT
// goes to D1. The catalog, price rows and valuation query stay local.
import { readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import {
  CATALOG_URL, UPSERT_PRICE_SQL, buildPriceIndex, resolvePriceRows, upsertParams,
} from "../src/model-pricing.js";

// Group like-shaped v2 rows only: a missing write rate must not disqualify
// input-only usage of the same model. COUNT checks for clipped result sets.
const USAGE_SQL = `SELECT substr(usage_date, 1, 7) AS month, source, provider, model,
  SUM(responses) AS responses,
  SUM(input_tokens) AS input_tokens, SUM(output_tokens) AS output_tokens,
  SUM(cache_read_input_tokens) AS cache_read_input_tokens,
  SUM(cache_creation_input_tokens) AS cache_creation_input_tokens,
  COUNT(*) OVER () AS group_count
FROM daily_model_usage_v2 AS u INDEXED BY idx_daily_model_usage_v2_date
WHERE is_ci = 0 AND usage_date BETWEEN date('now', 'start of month', '-1 month') AND date('now')
GROUP BY month, source, provider, model,
  u.input_tokens > 0, u.output_tokens > 0,
  u.cache_read_input_tokens > 0, u.cache_creation_input_tokens > 0
LIMIT 50000`;

export async function currentModelUsage(queryRows, fetchImpl = fetch) {
  const response = await fetchImpl(CATALOG_URL, { signal: AbortSignal.timeout(30_000) });
  if (!response.ok) throw new Error(`models.dev returned ${response.status}`);
  const index = buildPriceIndex(await response.json());
  if (index.size < 100) throw new Error(`models.dev catalog too small (${index.size} ids)`);

  const rows = queryRows(USAGE_SQL);
  if (rows.length && rows[0].group_count !== rows.length) {
    throw new Error(`Incomplete v2 usage: received ${rows.length} of ${rows[0].group_count} groups`);
  }

  const db = new DatabaseSync(":memory:");
  try {
    // This local projection is monthly, not daily. The dashboard only uses
    // substr(usage_date, 1, 7), so no artificial dates or channels are needed.
    db.exec(`PRAGMA temp_store = MEMORY;
      CREATE TABLE daily_model_usage_v2 (
        usage_date TEXT, source TEXT, model TEXT, is_ci INTEGER,
        responses INTEGER, input_tokens INTEGER, output_tokens INTEGER,
        cache_read_input_tokens INTEGER, cache_creation_input_tokens INTEGER
      )`);
    const insert = db.prepare("INSERT INTO daily_model_usage_v2 VALUES (?, ?, ?, 0, ?, ?, ?, ?, ?)");
    for (const row of rows) {
      const counts = [row.responses, row.input_tokens, row.output_tokens,
        row.cache_read_input_tokens, row.cache_creation_input_tokens];
      if (!counts.every(n => Number.isSafeInteger(n) && n >= 0)) {
        throw new Error("Invalid v2 response or token count");
      }
      insert.run(row.month, row.source, row.model, ...counts);
    }

    db.exec(readFileSync(new URL("../migrations/0023_model_prices.sql", import.meta.url), "utf8"));
    const insertPrice = db.prepare(UPSERT_PRICE_SQL);
    for (const price of resolvePriceRows(rows, index).values()) {
      insertPrice.run(...upsertParams(price));
    }
    return db.prepare(readFileSync(new URL("../model-usage.sql", import.meta.url), "utf8")).all();
  } finally {
    db.close();
  }
}
