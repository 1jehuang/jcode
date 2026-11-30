# `/heapdump`

Claude commands: /heapdump
Parity: platform-specific

Claude's hidden command writes a JavaScript heap snapshot and a separate memory breakdown to Desktop, or home on Linux without Desktop. The official reference explicitly says the heap snapshot contains conversation and credentials and recommends attaching only the diagnostics JSON. Hidden means typed in full, not absent from the shipped CLI.

Installed [command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), original offset 320225959, confirm `isHidden: true`, noninteractive support, and policy gate `allow_heap_dump`. Its callback calls `performHeapDump` and reports success/failure. Policy approval and capture were not exercised.

Jcode is a Rust application. Its [context diagnostics](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1914) report runtime/session state, but the examined registry/dispatcher has no JavaScript heap-dump equivalent. Copying this command literally would not diagnose the same runtime.

Parity is **platform-specific**. Import the support outcome as a redacted Rust process-memory and build/daemon diagnostic report. Keep raw memory capture separate and explicitly chosen. A report should identify which process and binary it measured.

Acceptance should generate a bounded report from a task-owned process, validate its schema, and scan fixture secrets and transcript text for leaks. Failure to obtain an OS metric should be reported as unknown. No process memory or user data was dumped here.

Confidence is high for the runtime mismatch and documented output sensitivity, not for every existing debug facility. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [memory troubleshooting](https://code.claude.com/docs/en/troubleshooting#high-cpu-or-memory-usage), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
