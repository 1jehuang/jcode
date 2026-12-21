import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import worker from "../src/worker.js";

function database(t) {
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  db.exec(readFileSync(new URL("../schema.sql", import.meta.url), "utf8"));
  return db;
}

function d1(db, statements = []) {
  return {
    prepare(sql) {
      const bind = (...args) => {
        const values = args.map((v) => v instanceof ArrayBuffer ? new Uint8Array(v) : v);
        return {
          async run() {
            const { changes } = db.prepare(sql).run(...values);
            statements.push({ sql, values, changes });
            return { meta: { changes, size_after: 9_999_998_976 } };
          },
          async all() {
            statements.push({ sql, values, changes: 0 });
            return { results: db.prepare(sql).all(...values) };
          },
        };
      };
      return { ...bind(), bind };
    },
  };
}

async function ledgerCron(t, db) {
  // Let any pacing delays complete without sleeping or fixing a batch cadence.
  t.mock.method(globalThis, "setTimeout", (fn, _ms, ...args) => queueMicrotask(() => fn(...args)));
  const network = t.mock.method(globalThis, "fetch", async () => assert.fail("unexpected catalog request"));
  const statements = [];
  const main = d1(db, statements);
  const prepare = t.mock.method(main, "prepare");
  const bulk = t.mock.fn(d1(db).prepare);
  const jobs = [];
  await worker.scheduled({ cron: "*/5 * * * *" }, {
    DB: main, DB_BULK: { prepare: bulk },
  }, { waitUntil(promise) { jobs.push(promise); } });
  await Promise.all(jobs);
  assert.equal(network.mock.callCount(), 0, "nightly model pricing must not run");
  assert.equal(bulk.mock.callCount(), 0, "receipt maintenance must not touch the bulk binding");
  for (const { arguments: [sql] } of prepare.mock.calls) {
    assert.match(sql, /\busage_report_ledger\b/i, "do not run nightly or event maintenance on the receipt timer");
  }
  return statements;
}

test("five-minute cron expires only old legacy and v2 receipts without changing rollups or deduplication", async (t) => {
  const db = database(t);
  const env = { DB: d1(db) };
  const occurred_at = new Date().toISOString();
  async function sendPair(label) {
    for (const version of [1, 2]) {
      const path = version === 1 ? "/v1/event" : "/v2/usage";
      const response = await worker.fetch(new Request(`https://example.test${path}`, {
        method: "POST",
        body: JSON.stringify({
          id: "test-install", event: "usage_report", event_id: `${label}-${version}`,
          version: "test", os: "linux", arch: "x64", source: "agent", provider: "test",
          model: "model", requested_model: "alias", input_tokens: 10, output_tokens: 2, total_tokens: 12,
          ...(version === 2 ? { usage_contract_version: 2, occurred_at } : {}),
        }),
      }), env, {});
      assert.equal((await response.json()).durable, true);
    }
  }

  // Age server receipts independently of the usage date. Straddle the cutoff
  // closely enough to catch a seven-day retry window used as the ledger TTL.
  await sendPair("expired");
  db.exec("UPDATE usage_report_ledger SET created_at = unixepoch('now', '-8 days', '-1 minute')");
  await sendPair("almost-expired");
  db.exec(`UPDATE usage_report_ledger SET created_at = unixepoch('now', '-8 days', '+1 minute')
    WHERE created_at > unixepoch('now', '-1 day')`);
  await sendPair("fresh");
  const receipts = () => db.prepare("SELECT * FROM usage_report_ledger ORDER BY created_at, receipt_key").all();
  const rollups = () => ["daily_model_usage", "daily_model_usage_v2", "daily_user_model_usage_v2",
    "daily_model_attribution_v1"].map((table) => db.prepare(`SELECT * FROM ${table} ORDER BY rowid`).all());
  const before = receipts();
  const totals = rollups();
  assert.equal(before.length, 6);
  assert.ok(totals.every((rows) => rows.length > 0));

  await ledgerCron(t, db);
  assert.deepEqual(receipts(), before.slice(2), "preserve all four unexpired receipts byte-for-byte");
  assert.deepEqual(rollups(), totals, "deleting receipts must not undo their usage");
  await sendPair("fresh");
  assert.deepEqual(receipts(), before.slice(2));
  assert.deepEqual(rollups(), totals, "a durable retry must not count twice after GC");
});

test("backlogged receipt expiry uses the time index and avoids a single 10k-row delete", async (t) => {
  const db = database(t);
  db.exec(`WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < 10000)
    INSERT INTO usage_report_ledger (receipt_key, created_at, usage_date, source, provider, model,
      build_channel, is_ci, responses, input_tokens, output_tokens, cache_read_input_tokens,
      cache_creation_input_tokens, total_tokens)
    SELECT CAST(printf('%032d', n) AS BLOB), unixepoch('now', '-9 days'), date('now', '-9 days'),
      'agent', 'test', 'model', '', 0, 1, 10, 2, 0, 0, 12 FROM seq`);

  const statements = await ledgerCron(t, db);
  const remaining = db.prepare("SELECT count(*) AS n FROM usage_report_ledger").get().n;
  assert.ok(remaining < 10_000, "a scheduled pass must make progress");
  assert.ok(statements.every(({ changes }) => changes < 10_000), "bound each write, not just the pass");
  const indexed = statements.some(({ sql, values }) => db.prepare(`EXPLAIN QUERY PLAN ${sql}`).all(...values)
    .some(({ detail }) => /SEARCH .*idx_usage_report_ledger_created/.test(detail)));
  assert.ok(indexed, "expiry should seek the created_at index, not scan receipt history");
});

test("receipt expiry smooths the ten-second resource window without overlapping late ticks", async (t) => {
  const scheduledTime = Date.now();
  let now;
  t.mock.method(Date, "now", () => now);
  t.mock.method(globalThis, "setTimeout", (fn, ms) => { now += ms; queueMicrotask(fn); });
  const run = async (overloads, late = 0) => {
    now = scheduledTime + late;
    const calls = [];
    const db = { prepare: () => ({ bind: (limit) => ({
      async run() {
        calls.push({ at: now - scheduledTime, limit });
        if (overloads-- > 0) throw new Error("D1 DB is overloaded. [code: 7429]");
        return { meta: { changes: limit } };
      },
    }) }) };
    const jobs = [];
    await worker.scheduled({ cron: "*/5 * * * *", scheduledTime }, { DB: db }, { waitUntil(p) { jobs.push(p); } });
    const [outcome] = await Promise.allSettled(jobs);
    return { calls, status: outcome.status };
  };
  const { calls, status } = await run(0);
  assert.equal(status, "fulfilled");
  for (const { at } of calls) {
    const window = calls.filter((c) => c.at >= at && c.at < at + 10_000);
    assert.ok(window.reduce((n, c) => n + c.limit, 0) <= 1500, "leave headroom for inserts");
  }
  assert.ok(calls.at(-1).at >= 250_000, "do not leave the last minute without receipt expiry");
  assert.ok(calls.at(-1).at < 280_000);
  assert.ok(calls.length <= 160, "bound D1 queries even if timers fire early");
  const recovered = await run(1);
  assert.equal(recovered.status, "fulfilled");
  assert.equal(recovered.calls[1].at, 11_000);
  assert.ok(recovered.calls.at(-1).at < 280_000);
  const blocked = await run(2);
  assert.equal(blocked.status, "rejected");
  assert.deepEqual(blocked.calls.map((c) => c.at), [0, 11_000]);
  assert.deepEqual((await run(0, 300_000)).calls, [], "skip a stale tick entirely");
  assert.equal((await run(1, 275_000)).calls.length, 1, "no late retry after cooldown");
});
