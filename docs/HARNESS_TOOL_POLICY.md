# Restricting tools at session creation

On a fresh bridge connection, check `hello_ok.capabilities` for `session_tool_policy` before sending a restricted `create_session`. Older bridges may ignore unknown request fields. The Rust and TypeScript SDKs perform this check automatically.

```json
{"id":2,"req":"create_session","read_only":true,"tool_allowlist":["read"]}
```

`read_only` permits the built-in `read` and `agentgrep` tools. `tool_allowlist` accepts exact canonical registry names. When both are present, the intersection applies. `[]` disables all tool calls. Omitting both preserves existing behavior. The ceiling is applied before the first turn and survives reconnect, resume, fork and transfer. `configure_tools` cannot widen it or substitute a client callback for a trusted tool. Providers that execute tools internally cannot run restricted turns.

This is a tool invocation policy, not a filesystem sandbox. Reads can access files available to the daemon; session transcripts and normal runtime metadata are still written. Explicitly allowing `bash`, delegation or similar tools grants their full capabilities. Use OS isolation if the working directory or child processes are untrusted.
