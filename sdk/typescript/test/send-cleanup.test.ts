import { test, mock } from "node:test";
import assert from "node:assert/strict";
import { JcodeClient } from "../dist/index.js";
import { startMockHarness, type MockOptions } from "./mock-harness.ts";

/** Make the next transport write fail the way a broken pipe does. */
function breakWrites(client: JcodeClient): void {
  (client as any).transport.write = () => {
    throw new Error("EPIPE");
  };
}

async function withClient(
  body: (client: JcodeClient, server: Awaited<ReturnType<typeof startMockHarness>>) => Promise<void>,
  onRequest?: MockOptions["onRequest"],
): Promise<void> {
  const server = await startMockHarness({ onRequest });
  const client = await JcodeClient.connect({ socketPath: server.socketPath });
  try {
    await body(client, server);
  } finally {
    client.close();
    await server.close();
  }
}

function listenerCounts(client: JcodeClient): { event: number; close: number } {
  return { event: client.listenerCount("event"), close: client.listenerCount("close") };
}

test("run() releases its event stream when sendMessage fails", async () => {
  await withClient(async (client) => {
    const before = listenerCounts(client);
    breakWrites(client);
    await assert.rejects(client.run("s1", "hi"), /EPIPE/);
    assert.deepEqual(listenerCounts(client), before);
  });
});

for (const [name, send] of [
  ["sendMessage()", (c: JcodeClient) => c.sendMessage("s1", "hi")],
  ["sendMessageWithReminder()", (c: JcodeClient) => c.sendMessageWithReminder("s1", "hi", [], "remember")],
] as const) {
  test(`${name} releases its accept waiter and timer when the write fails`, async () => {
    await withClient(async (client) => {
      const before = listenerCounts(client);
      const timers: unknown[] = [];
      const cleared: unknown[] = [];
      const realSet = globalThis.setTimeout;
      const realClear = globalThis.clearTimeout;
      mock.method(globalThis, "setTimeout", (...args: Parameters<typeof setTimeout>) => {
        const timer = realSet(...args);
        timers.push(timer);
        return timer;
      });
      mock.method(globalThis, "clearTimeout", (timer: Parameters<typeof clearTimeout>[0]) => {
        cleared.push(timer);
        return realClear(timer);
      });
      try {
        breakWrites(client);
        await assert.rejects(send(client), /EPIPE/);
      } finally {
        mock.restoreAll();
      }
      assert.deepEqual(listenerCounts(client), before);
      assert.ok(timers.length > 0, "an accept timer was armed");
      for (const timer of timers) assert.ok(cleared.includes(timer), "accept timer was cleared");
    });
  });
}

test("run() still completes a normal turn and leaves no listeners behind", async () => {
  await withClient(
    async (client) => {
      const before = listenerCounts(client);
      const turn = await client.run("s1", "hi");
      assert.equal(turn.text, "ok");
      assert.deepEqual(listenerCounts(client), before);
    },
    (request, send) => {
      if (request.req !== "send_message") return;
      send({ v: 1, ev: "message_accepted", session_id: "s1" });
      send({ v: 1, ev: "text_delta", session_id: "s1", text: "ok" });
      send({ v: 1, ev: "turn_done", session_id: "s1" });
    },
  );
});

test("sendMessage() resolves on message_accepted and leaves no listeners behind", async () => {
  await withClient(
    async (client) => {
      const before = listenerCounts(client);
      await client.sendMessage("s1", "hi");
      assert.deepEqual(listenerCounts(client), before);
    },
    (request, send) => {
      if (request.req === "send_message") send({ v: 1, ev: "message_accepted", session_id: "s1" });
    },
  );
});
