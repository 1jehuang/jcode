# Server Architecture

See also:

- [`SERVER_SERVICE_SPLIT_PLAN.md`](./plans/SERVER_SERVICE_SPLIT_PLAN.md)
- [`SWARM_ARCHITECTURE.md`](./SWARM_ARCHITECTURE.md)
- [`MULTI_SESSION_CLIENT_ARCHITECTURE.md`](./MULTI_SESSION_CLIENT_ARCHITECTURE.md)

## Overview

Jcode uses a **multi-client server** architecture. Compatible terminals share
a daemon. Each session has its own state. Clients reconnect over a Unix socket
(or Windows named pipe) after disconnects or server reloads.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                              SERVER (🔥 blazing)                              │
│                                                                             │
│  jcode serve                                                                │
│  ├── Unix socket:  /run/user/$UID/jcode.sock                                │
│  ├── Debug socket: /run/user/$UID/jcode-debug.sock                          │
│  ├── Registry:     ~/.jcode/servers.json                                    │
│  ├── Provider (Claude/OpenAI/OpenRouter)                                    │
│  ├── MCP pool (shared across sessions)                                      │
│  └── Sessions:                                                              │
│        ├── 🦊 fox   (active)  → "🔥 blazing 🦊 fox"                         │
│        ├── 🐻 bear  (active)  → "🔥 blazing 🐻 bear"                        │
│        └── 🦉 owl   (idle)    → "🔥 blazing 🦉 owl"                         │
└─────────────────────────────────────────────────────────────────────────────┘
         │              │              │
         ▼              ▼              ▼
    ┌─────────┐   ┌─────────┐   ┌─────────┐
    │ Client 1│   │ Client 2│   │ Client 3│
    │ 🦊 fox  │   │ 🐻 bear │   │ 🦉 owl  │
    └─────────┘   └─────────┘   └─────────┘
```

## Naming

```
SERVER = Adjective/Verb modifier          SESSIONS = Animal nouns
────────────────────────────              ────────────────────────
🔥 blazing   ❄️ frozen   ⚡ swift          🦊 fox    🐻 bear   🦉 owl
🌀 rising    🍂 falling  🌊 rushing        🌙 moon   ⭐ star   🔥 fire
✨ bright    🌑 dark     💫 spinning       🐺 wolf   🦁 lion   🐋 whale

Combined: "🔥 blazing 🦊 fox" = server + session
```

The server gets a random adjective/verb name on startup (e.g., "blazing").
Each session gets an animal noun (e.g., "fox"). Together they form a natural
phrase displayed in the UI: "🔥 blazing 🦊 fox".

The server name persists across reloads via the registry (`~/.jcode/servers.json`).
When the server execs into a new binary on `/reload`, the new process registers
with a fresh name. Stale entries are cleaned up automatically.

## Lifecycle

```
  START                          CONNECT                     RELOAD
  ─────                          ───────                     ──────
  jcode (first run)              jcode (subsequent)          /reload
       │                              │                          │
       ├─▶ No server? Spawn daemon    ├─▶ Server exists?         ├─▶ Server execs into
       ├─▶ Wait for socket            │   Connect directly       │   new binary (same PID)
       ├─▶ Connect as client          │                          ├─▶ All clients disconnect
       └─▶ Create session             └─▶ Create/resume session  └─▶ Clients auto-reconnect
```

### Server Startup

When you run `jcode`, it checks if a server is already running:

1. **Server exists**: connect directly as a client
2. **No server**: spawn `jcode serve` as a detached daemon (with `setsid`),
   wait for the socket, then connect

The server is fully detached from the spawning client via `setsid()`, so killing
any client never affects the server or other clients.

Long-lived deployments can give the daemon a stable client-visible identity with
`jcode serve --server-name <name>` or the `JCODE_SERVER_NAME` environment
variable. The optional `JCODE_SERVER_DISPLAY_NAME` environment variable is also
accepted for service managers that prefer a display-oriented name. CLI input wins
over environment input. Names are normalized to registry-safe lowercase labels,
so `mount-cloud/fabian` displays as `mount-cloud-fabian`.

### Interactive serverless sessions

Ordinary HTTPS serverless launches share a **local relay** for the same
authenticated account and compatible settings. No flag is needed. The TUI can
paint and accept input immediately, but waits for the gateway exchange before
connecting. A cached or renewed grant for the same account can reuse the relay.
The gateway still verifies grants and scopes remote sessions to the tenant.

- The relay uses an opaque `jcode-sl-<digest>.sock` address, separate from
  `jcode.sock`. The account, gateway, Jcode home, provider setup, uploaded
  account slots, tool settings and execution environment must match. Worker
  inference also distinguishes local profile credentials and process-level
  model defaults. The address contains neither credentials nor the account name.
- Each terminal sends its own working directory and model choice to its
  session. The client waits for the session to accept `--model` before sending
  queued input. A rejected pin never falls back to the daemon's default. Each
  session retains its own account routing and execution connection.
- Simultaneous launches and crash recovery use the same socket-scoped spawn
  lock. No terminal owns the daemon. Closing the first one leaves the others
  connected. The relay normally exits after five idle minutes, once clients,
  headless workers, active turns, deliveries and pending session work are gone.
- An offline fallback gets a private local daemon, never the pooled address.
  Explicit `--socket` connections, SSH tunnels, API bridges, mobile relays,
  one-shot `run` and switching a session to local mode keep their own policies.
  Already running private daemons are not migrated or terminated.

On Linux, test concurrent launches, model and directory isolation, queued
input on a rejected route, worker and hosted crash recovery, account
separation, offline fallback and idle cleanup without real credentials or
external network access:

```sh
python3 -I scripts/test_serverless_daemon_pool.py target/selfdev/jcode --wait-idle
```

### Server Shutdown

The server shuts down when:
- **Idle timeout**: no clients connected and no live headless swarm workers for
  5 minutes. The shared-server timeout is fixed at 300 seconds
  (`IDLE_TIMEOUT_SECS` in `crates/jcode-app-core/src/server.rs`), not configurable
  through `[server]`. The monitor checks every 10 seconds, so shutdown can occur
  slightly later than five minutes.
- **Manual**: server process is killed
- **Reload**: server execs into a new binary (same socket path)

Debug-control servers disable the shared-server idle monitor. Temporary servers
use a separate lifecycle policy.

### Headless `run` Sessions and Ephemeral Servers

`jcode run` does not use a server at all: it builds an `Agent` in-process,
sends one message, and exits. `--socket <path>` only selects which socket its
tools dial, so for most runs nothing ever binds that path.

One tool genuinely needs a server: `swarm` talks to the daemon over the socket
because workers are server-hosted headless sessions. For a `run` session that
used to fail outright ("jcode server is not running"), which made swarm
unavailable to headless automation (issue #1748). Instead, the `run` command
registers an on-demand server spawner
(`crate::server_spawn::register_on_demand_server_spawner`), and the first swarm
request that cannot reach a server starts one. On the shared socket that is the
normal long-lived daemon; on a custom `--socket` it is a server owned by the
run:

```
jcode run --socket /tmp/run.sock "spawn a worker that ..."
   │
   ├─▶ agent runs in-process; no server started
   ├─▶ swarm tool dials /tmp/run.sock → not found
   ├─▶ spawn `jcode serve --temporary-server --owner-pid <run pid>`
   │      on /tmp/run.sock, using the *current* executable
   └─▶ retry the request; the server exits within ~10s of the run
```

Properties worth knowing:

- **Lazy.** Runs that never use `swarm` pay nothing; `jcode run` startup is
  unchanged.
- **Socket-directed.** Only a custom `--socket` gets the owned, temporary
  server. Without `--socket` the run bootstraps the ordinary shared daemon:
  an ephemeral server on the shared path would squat the socket every later
  client uses and then vanish when the run exits.
- **Owned.** The temporary lifecycle monitor shuts the server down once
  `--owner-pid` is gone, so a one-shot run leaves no daemon behind: socket,
  debug socket, daemon lock, build-hash sidecar and metadata file are all
  removed. Workers live only as long as the run that spawned them; a `run`
  that spawns workers and exits without awaiting them loses them by design.
- **Current binary.** The owned path spawns `std::env::current_exe()`, not the
  shared-server update candidate, so a `--socket`-isolated check of a locally
  built binary is served by that binary (see AGENTS.md, "Verifying a change at
  runtime").
- **Only for `run`.** Interactive and client launches register no on-demand
  spawner: they already bootstrap a daemon through their own startup path, and
  a spawn triggered from deep inside a tool would race that logic.

### Session Ownership Markers (`active_pids`)

`~/.jcode/active_pids/<session_id>` contains the PID of the process that owns the
session. In server mode this is the daemon PID, so multiple sessions can share
the same PID. Despite the directory name, “active” means process ownership, not
that a terminal window is open, a client is connected, or a model is generating.
A daemon-held session can remain registered after its client disconnects.

Markers are removed when sessions are closed or removed. They can be left behind
after a process exits, so a marker alone does not prove its owner is alive.
`active_session_ids()` lists marker names without checking PID liveness, whereas
`session_presence()` filters out dead owners. These markers support lifecycle
and crash recovery, not window tracking. Separate `streaming_pids` markers track
model-response generation.

### Remote Client Working Directory

By default, a client sends its current working directory to the server when it
subscribes, and the server uses that as the session working directory. Socket
forwarding wrappers for remote daemons can keep the client and server paths
separate with `--remote-working-dir`:

```bash
jcode --socket /tmp/jcode.sock -C /local/checkout --remote-working-dir /remote/checkout
```

`-C` must exist on the client. `--remote-working-dir` must be an absolute path
that exists on the server.

### Client Reconnection

Clients have a built-in reconnect loop. When the connection drops (server
reload, network issue, etc.):

1. Client shows "Connection lost - reconnecting..."
2. Retries with exponential backoff (1s, 2s, 4s... up to 30s)
3. On reconnect, resumes the same session (session state persists on disk)
4. If server was reloaded, client may also re-exec itself if a newer
   client binary is available

### Hot Reload (`/reload`)

1. Client sends `Request::Reload` to server
2. Server sends `Reloading` event to the requesting client
3. Server calls `exec()` into the new binary with `serve` args
4. New server process starts on the same socket
5. All clients auto-reconnect
6. The initiating client also re-execs if its binary is outdated

## Socket Paths

```
/run/user/$UID/
├── jcode.sock              # Main communication socket
├── jcode-debug.sock        # Debug/testing socket
└── jcode-daemon.lock       # "one daemon on jcode.sock" flock
```

A `--socket`/`JCODE_SOCKET` override gets its own sibling lock
(`<socket>.daemon.lock`), so an isolated server can bind its socket while the
shared daemon keeps running. One daemon per *socket*, not per runtime dir:
the spawn lock has always been socket-scoped, and the daemon lock now matches.

## Self-Dev Mode

When running `jcode` inside the jcode repository:

1. Auto-detects the repo and enables self-dev mode
2. Connects to the shared server for the selected runtime and configuration
3. Marks that session as canary/self-dev via subscribe metadata
4. Enables selfdev prompt/tooling only for that session
5. `/reload` still hot-reloads the shared server and clients reconnect

## Key Behaviors

| Scenario | Behavior |
|----------|----------|
| First `jcode` run | Spawns server daemon, connects |
| Subsequent `jcode` | Connects to existing server |
| Kill a client | Server + other clients unaffected |
| `/reload` | Server execs new binary, clients reconnect |
| All clients close | Shared-server idle timeout after 5 min without live headless swarm workers (unless debug control is enabled) |
| Resume session | `jcode --resume fox` reconnects to existing session |
| `jcode run` | Agent runs in-process; no server unless a tool needs one |
| `jcode run` + `swarm` | Bootstraps the shared daemon, or a run-owned temporary server when `--socket` is custom |
