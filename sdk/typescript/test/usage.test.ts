import { test, type TestContext } from "node:test";
import assert from "node:assert/strict";
import { JcodeClient, type ApiEvent, type UsagePricingStatus } from "../dist/index.js";
import { startMockHarness } from "./mock-harness.ts";

type UsageEvent = Extract<ApiEvent, { ev: "token_usage" }>;

async function usageClient(t: TestContext, snapshots: object[]) {
  const server = await startMockHarness({
    onRequest(request, send) {
      if (request.req !== "send_message") return;
      send({ v: 1, reply_to: request.id, ev: "ok" });
      send({ v: 1, ev: "message_accepted", session_id: "s1" });
      const base = { v: 1, ev: "token_usage", session_id: "s1", input: 0, output: 1 };
      send({ ...base, input: 10, prompt_tokens: 10, cache_read_input: 4,
        pricing: { status: "metered", nanos: "9" } });
      send({ ...base, ...snapshots[Number(request.content)] });
      send({ v: 1, ev: "turn_done", session_id: "s1" });
    },
  });
  t.after(() => server.close());
  const client = await JcodeClient.connect({ socketPath: server.socketPath });
  t.after(() => client.close());
  return client;
}

test("token_usage and run() replace prompt and pricing without rounding or accumulating", async (t) => {
  const snapshots: Array<{ prompt_tokens?: number; pricing?: UsagePricingStatus }> = [
    { prompt_tokens: 27, pricing: { status: "metered", nanos: "18446744073709551615" } },
    { prompt_tokens: 0, pricing: { status: "metered", nanos: "0" } },
    { pricing: { status: "unpriced" } },
    { pricing: { status: "partial" } },
    {},
  ];
  const client = await usageClient(t, snapshots);
  for (const [index, expected] of snapshots.entries()) {
    const seen: UsageEvent[] = [];
    const turn = await client.run("s1", String(index), {
      onEvent(event) {
        if (event.ev === "token_usage") seen.push(event);
      },
    });
    assert.deepEqual(seen.map((event) => event.pricing), [{ status: "metered", nanos: "9" }, expected.pricing]);
    assert.deepEqual(seen.map((event) => event.prompt_tokens), [10, expected.prompt_tokens]);
    assert.ok(turn.usage);
    assert.deepEqual(turn.usage.pricing, expected.pricing);
    assert.equal(turn.usage.promptTokens, expected.prompt_tokens);
    assert.equal(Object.hasOwn(turn.usage, "pricing"), expected.pricing !== undefined);
    assert.equal(Object.hasOwn(turn.usage, "promptTokens"), expected.prompt_tokens !== undefined);
  }
});

test("a silent final response clears the prior metered usage in run()", async (t) => {
  const partial = { input: 0, output: 0, pricing: { status: "partial" } };
  const client = await usageClient(t, [partial]);
  const { usage } = await client.run("s1", "0");
  assert.deepEqual(usage, { ...partial, cacheReadInput: undefined, effectiveBudget: undefined });
});

test("malformed counters or receipts cannot imply a free response", async (t) => {
  const free = { status: "metered", nanos: "0" };
  const snapshots = [
    { input: undefined, pricing: free },
    { output: "0", pricing: free },
    { prompt_tokens: -1, pricing: free },
    { cache_read_input: false, pricing: free },
    { cache_creation_input: 1.5, pricing: free },
    { cache_write_ttls: { five_minutes: 0 }, pricing: free },
    { pricing: { status: "metered", nanos: Number.MAX_SAFE_INTEGER + 1 } },
    { pricing: { status: "metered", nanos: "18446744073709551616" } },
    { pricing: { status: "metered", nanos: "-1" } },
    { pricing: { status: "metered" } },
  ];
  const client = await usageClient(t, snapshots);
  for (const index of snapshots.keys()) {
    const { usage } = await client.run("s1", String(index));
    assert.deepEqual(usage?.pricing, { status: "partial" });
    assert.equal(usage?.promptTokens, undefined);
    assert.equal(usage?.cacheReadInput, undefined);
    assert.equal(usage?.cacheCreationInput, undefined);
    assert.equal(usage?.cacheWriteTtls, undefined);
  }
});

test("named counters preserve pricing while null optional counts stay unknown", async (t) => {
  const pricing = { status: "metered", nanos: "42" };
  const client = await usageClient(t, [{
    input: undefined, output: undefined, input_tokens: 10, output_tokens: 2,
    prompt_tokens: null, cache_read_input: 4, cache_creation_input: null, cache_write_ttls: null,
    pricing,
  }]);
  const { usage } = await client.run("s1", "0");
  assert.deepEqual(usage, { input: 10, output: 2, cacheReadInput: 4, effectiveBudget: undefined, pricing });
});

test("history returns only recorded, lossless turn estimates and normalized prompts", async (t) => {
  const counts = { input_tokens: 10, output_tokens: 2 };
  const zero = { input_tokens: 0, output_tokens: 0, prompt_tokens: 0, metered_cost_nanos: "0" };
  const exact = { ...counts, prompt_tokens: 14, metered_cost_nanos: "18446744073709551615" };
  const server = await startMockHarness({
    onRequest(request, send) {
      if (request.req !== "get_history") return;
      const rows = [
        undefined, counts, zero, exact,
        { ...counts, prompt_tokens: "0", metered_cost_nanos: Number.MAX_SAFE_INTEGER + 1 },
        { output_tokens: 2, prompt_tokens: 0, metered_cost_nanos: "0" },
      ];
      send({
        v: 1, reply_to: request.id, ev: "history", session_id: "s1",
        messages: rows.map((response_stats) => ({ role: "assistant", content: "answer", response_stats })),
      });
    },
  });
  t.after(() => server.close());
  const client = await JcodeClient.connect({ socketPath: server.socketPath });
  t.after(() => client.close());
  const history = await client.getHistory("s1");
  assert.deepEqual(history.map((row) => row.response_stats), [
    undefined, counts, zero, exact, counts, { output_tokens: 2 },
  ]);
  const nanos = history[3].response_stats?.metered_cost_nanos;
  assert.ok(typeof nanos === "string");
  assert.equal(BigInt(nanos), (1n << 64n) - 1n);
});
