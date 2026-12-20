import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { currentModelUsage } from "../scripts/current-model-usage.mjs";

// Exercise the same minimum-catalog check as production without networking.
function catalog(url) {
  assert.equal(url, "https://models.dev/api.json");
  const models = Object.fromEntries(Array.from({ length: 100 }, (_, i) =>
    [`synthetic-${i}`, { cost: { input: 1 } }]));
  models.partial = { cost: { input: 2, output: 5, cache_read: 0.25 } };
  models.zero = { cost: { cache_write: 0 } };
  models["future-model-1"] = { cost: { input: 4 } };
  return Response.json({ openai: { models } });
}

test("current rates use one indexed v2 aggregate, never stored prices, CI or raw events", async t => {
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  db.exec(readFileSync(new URL("../migrations/0031_usage_report_receipts.sql", import.meta.url), "utf8"));
  db.exec(`CREATE TABLE model_prices (model TEXT, input_usd_per_mtok REAL);
    INSERT INTO model_prices VALUES ('partial', 9999);
    INSERT INTO daily_model_usage_v2 (usage_date, source, provider, model, build_channel, is_ci,
      responses, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens)
    VALUES
      (date('now'), 'agent', 'openai', 'partial', 'stable', 0, 2, 10000000, 10000000, 10000000, 0),
      (date('now'), 'agent', 'openai', 'partial', 'beta',   0, 3, 20000000, 10000000, 20000000, 0),
      (date('now'), 'agent', 'openai', 'partial', 'dev',    0, 1, 10000000, 10000000, 10000000, 10000000),
      (date('now'), 'agent', 'other',  'partial', 'stable', 0, 1, 10000000, 10000000, 10000000, 0),
      (date('now'), 'sidecar', 'test', 'future-model-2', '', 0, 1, 1000000, 0, 0, 0),
      (date('now'), 'sidecar', 'test', 'free', '', 0, 1, 0, 0, 0, 0),
      (date('now'), 'compaction', 'test', 'zero', '', 0, 1, 0, 0, 0, 1000000),
      (date('now', 'start of month', '-1 month'), 'agent', 'openai', 'gpt-6.3-astra', '', 0, 1, 1000000, 0, 0, 0),
      (date('now', 'start of month', '-1 month', '-1 day'), 'agent', 'test', 'old', '', 0, 99, 123, 0, 0, 0),
      (date('now', '+1 day'), 'agent', 'test', 'tomorrow', '', 0, 99, 123, 0, 0, 0),
      (date('now'), 'agent', 'test', 'ci', '', 1, 99, 123, 0, 0, 0);
    PRAGMA query_only = ON;`);
  const { month, previous } = db.prepare(`SELECT strftime('%Y-%m','now') AS month,
    strftime('%Y-%m','now','start of month','-1 month') AS previous`).get();

  let reads = 0;
  const results = await currentModelUsage(sql => {
    reads++;
    assert.match(sql, /^SELECT /);
    assert.doesNotMatch(sql, /model_prices|events|ledger|telemetry_id|session_id|build_channel|;/i);
    const plan = db.prepare(`EXPLAIN QUERY PLAN ${sql}`).all();
    assert.ok(plan.some(r => /SEARCH u USING INDEX idx_daily_model_usage_v2_date/.test(r.detail)));
    const rows = db.prepare(sql).all();
    assert.equal(rows.length, 7, "only the two matching provider and shape rows merge");
    return rows;
  }, catalog);

  assert.equal(reads, 1);
  // Fresh input is already disjoint. Only the 40M-token row that actually
  // wrote to cache is unpriced. The other agent rows are worth $240 at list.
  assert.deepEqual(results.map(row => ({ ...row })), [
    { month, source: "agent", responses: 7, tokens: 150000000, unpriced_tokens: 40000000,
      gross_btok: 0.15, unpriced_btok: 0.04, list_usd: 240 },
    { month, source: "compaction", responses: 1, tokens: 1000000, unpriced_tokens: 0,
      gross_btok: 0, unpriced_btok: 0, list_usd: 0 },
    { month, source: "sidecar", responses: 2, tokens: 1000000, unpriced_tokens: 1000000,
      gross_btok: 0, unpriced_btok: 0, list_usd: null },
    { month: previous, source: "agent", responses: 1, tokens: 1000000, unpriced_tokens: 0,
      gross_btok: 0, unpriced_btok: 0, list_usd: 8 },
  ]);
});

test("bad catalog fails before any D1 read instead of using stale rates", async () => {
  await assert.rejects(currentModelUsage(assert.fail, () => new Response(null, { status: 503 })), /503/);
  await assert.rejects(currentModelUsage(assert.fail, () => Response.json({})), /catalog too small/);
});

test("empty usage is valid but clipped, failed or unsafe aggregates are not", async () => {
  assert.deepEqual(await currentModelUsage(() => [], catalog), []);
  await assert.rejects(currentModelUsage(() => { throw new Error("read failed"); }, catalog), /read failed/);
  await assert.rejects(currentModelUsage(() => [{ group_count: 2 }], catalog), /Incomplete v2 usage/);
  await assert.rejects(currentModelUsage(() => [{ group_count: 1, responses: 1,
    input_tokens: 2 ** 53, output_tokens: 0, cache_read_input_tokens: 0,
    cache_creation_input_tokens: 0 }], catalog), /Invalid v2/);
});
