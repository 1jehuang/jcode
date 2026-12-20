# Disposable lifecycle service canary (Linux, host only)

Run `python3 scripts/lifecycle_service_canary.py` from the checkout with an existing `target/debug/jcode`. It does not build, deploy, use the user's daemon or take an endpoint, account or workspace argument. It runs the agent gateway CLI and two successive exec-worker processes with private temporary storage, `HOME`, `JCODE_HOME`, `TMPDIR`, socket path and an allowlisted environment. Only ephemeral loopback listeners and locally generated fixture secrets are used.

**What is real:** The gateway starts and serves an authenticated status request. Each fresh worker sends its real upgrade request through a local test relay. The relay forwards the gateway's `101` reply. Status must record the expected cumulative registration count, session and workspace. The first worker writes a random marker, then the relay closes the write side, observes EOF, reaps the worker and closes its gateway connection. The second worker reconnects for the same session and reads the nonce. Both worker exits must be clean. The gateway must exit cleanly on SIGINT and its port must no longer accept connections. The temporary tree is discarded.

**What is synthetic:** After forwarding the upgrade, the relay writes one deterministic `call` frame directly to the worker-facing connection. The real workspace tool runs, but the lifecycle probe does not claim a provider or agent chose or routed it. The two generations share a host directory, not a restored volume. Detach means socket EOF and process exit, not a verified gateway offline metric. No graceful idle eviction, VM provisioning, freeze/thaw, cross-host restart, external credential exchange, or production network was tested.

## Measured on December 6, 2026

Single run with existing debug binary SHA-256 `36a70d8668cc79c5ecfebc7a475a02341b1e4d9c3a263bf2b233d2e6f7b8e17f`. Gateway process start through authenticated status: **829.30 ms**. SIGINT through listener closure: **7.40 ms**.

| Worker | Spawn through upgrade/status | Tool and assertions | Detach and exit |
|---|---:|---:|---:|
| Initial, write | 54.80 ms | 7.02 ms | 7.81 ms |
| Reconnect, read | 79.78 ms | 1.94 ms | 7.51 ms |

Separately, the existing compiled `serverless_runtime::tests::gateway_turn_routes_agent_tools_over_reverse_connected_worker` passed (1 test, 0.18 s). That test exercises `/turn` and gateway-routed workspace writes, with a synthetic provider and an in-process worker. Neither measurement demonstrates a deployed lifecycle manager or tests a fresh build of the current checkout.
