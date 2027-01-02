# Request progress in the terminal

Add this key to `[display]` in `~/.jcode/config.toml` and start a fresh session:

```toml
[display]
request_progress_every = 3
```

The default is `0` (off). A positive integer asks the model for an estimate on
the first eligible tool call and roughly every N calls after that. Use `1` for
every eligible call. This is a prompt instruction, not a timer or a quota. For a
remote session, configure both the daemon (prompt and schemas) and the terminal
(display). The tool list may be cached for a session.

![Terminal status snapshot of a request at approximately 60% while running integration tests](images/request-progress.png)

The live status row shows `~60%` next to the current activity. On narrow
terminals the bar shrinks or disappears first. This is an estimate of work done,
not time remaining. It starts at zero and can go backwards.

- A successful `agentgrep`, `apply_patch`, `bash`, `batch`, `edit`, `read`,
  `todo` or `write` call can carry an integer `progress_pct`. Missing or invalid
  estimates are ignored. A failed call clears the model estimate.
- A successful Todo write, including one inside `batch`, starts tracking the
  plan. Reading an earlier plan does not. Completed items divided by total
  items supply a second estimate, even if the pinned card is hidden. When both
  estimates are available, the row shows their mean. Adding tasks or reopening
  work can lower it. An old pinned plan alone cannot start a new turn at 99%.
- Redirecting a running request resets both estimates in local and remote sessions.
- The indicator is live only. It stops with the turn, including on error or
  interruption. It never goes above 99% or substitutes for an actual result.

No new tool calls or inference requests are scheduled. Off adds no prompt or
schema tokens. On adds one short instruction and one optional integer property
on each eligible tool. Strict providers may require a `null` placeholder even
on calls without an estimate. Providers using their own tools or ignoring the
hint may only show Todo progress. No progress is inferred from elapsed time.
