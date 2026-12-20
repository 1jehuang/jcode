import test from "node:test";
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { readFileSync } from "node:fs";
import { buildModelPriceReport, COVERAGE_SQL } from "../scripts/model-price-report.mjs";

test("coverage counts each v2 response once and only prices rows with every used rate", () => {
  const db = new DatabaseSync(":memory:");
  db.exec(readFileSync(new URL("../migrations/0031_usage_report_receipts.sql", import.meta.url), "utf8"));
  db.exec(`INSERT INTO daily_model_usage_v2
    (usage_date, provider, source, model, is_ci, responses, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens) VALUES
    (date('now'), 'openai', 'agent', 'exact', 0, 1, 20, 10, 70, 0),
    (date('now'), 'openai', 'sidecar', 'exact', 0, 1, 20, 10, 60, 10),
    (date('now'), 'openai', 'agent', 'guess', 0, 1, 100, 0, 0, 0),
    (date('now'), 'openai', 'agent', 'exact', 1, 1, 900, 0, 0, 0),
    (date('now','-61 days'), 'openai', 'agent', 'exact', 0, 1, 900, 0, 0, 0)`);
  const report = buildModelPriceReport(db.prepare(COVERAGE_SQL).all("-60 days"), new Map([
    ["exact", { kind: "catalog", input: 2, output: 5, cacheRead: 0 }],
    ["guess", { kind: "family_estimate", input: 1 }],
  ]));
  assert.equal(report.reported_tokens, 300);
  assert.equal(report.unpriced_reported_tokens, 200);
  assert.equal(report.unpriced.length, 2);
  db.close();
});

test("unmatched coverage includes every provider for the same label", () => {
  const report = buildModelPriceReport([
    { model: "Coding", provider: "OpenAI", tokens: 100, responses: 1 },
    { model: "Coding", provider: "OpenRouter", tokens: 300, responses: 2 },
    { model: "known", provider: "Claude", tokens: 600, responses: 3 },
  ], new Map([["known", { kind: "catalog", input: 5 }]]));
  assert.equal(report.matched_token_pct, 60);
  assert.equal(report.unpriced_reported_tokens, 400);
  assert.deepEqual(report.unpriced, [{
    model: "Coding", reported_tokens: 400, responses: 3,
    providers: ["OpenAI", "OpenRouter"],
  }]);
});

test("zero price is matched, missing price stays unknown", () => {
  const report = buildModelPriceReport([
    { model: "free", tokens: 50 }, { model: "missing", tokens: 25 },
    { model: "broken", tokens: 25 },
  ], new Map([
    ["free", { kind: "free", input: 0 }],
    ["missing", { kind: "unpriced", input: null }],
    ["broken", { kind: "catalog", input: null }],
  ]));
  assert.equal(report.matched_token_pct, 50);
  assert.equal(report.unpriced.length, 2);
});

test("empty usage is unknown coverage, not 100 percent", () => {
  const report = buildModelPriceReport([], new Map());
  assert.equal(report.matched_token_pct, null);
  assert.deepEqual(report.unpriced, []);
});

test("unmatched labels are ranked by combined volume and serialize cleanly", () => {
  const report = buildModelPriceReport([
    { model: "small", tokens: 5 }, { model: "large", provider: "Claude", tokens: 10 },
    { model: "large", provider: "Claude", tokens: 10 },
  ], new Map());
  assert.deepEqual(report.unpriced.map((r) => r.model), ["large", "small"]);
  assert.deepEqual(JSON.parse(JSON.stringify(report)), report);
  assert.deepEqual(report.unpriced[0].providers, ["Claude"]);
});

test("invalid counts fail instead of publishing false coverage", () => {
  for (const tokens of [-1, 1.5, NaN, Infinity, "invalid"]) {
    assert.throws(() => buildModelPriceReport([{ model: "bad", tokens }], new Map()));
  }
});
