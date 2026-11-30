# `/doctor` and `/checkup`

Claude commands: /doctor /checkup
Parity: different-name, partial

Current Claude documentation marks `/doctor [prompt-audit [path]]`, alias `/checkup`, as a bundled skill. It checks installation, settings, extensions, and `CLAUDE.md`, then proposes fixes for confirmation. `prompt-audit` requires 2.1.283. Treating it only as an old native installation diagnostic misses its current prompt-driven workflow.

The installed [doctor-registration excerpt](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json:48), original offset 326361301, confirms bundled `doctor`, alias `checkup`, `readsOtherSessions: true`, workspace and terminal requirements, and gate `!DISABLE_DOCTOR_COMMAND`. It survives the bundled-skill kill switch. This establishes packaging and scope metadata, not that other sessions were read in this audit.

Jcode has [read-only `/auth doctor`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth_account_commands.rs:14), [keymap diagnosis](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:800), and [emergency context `/fix`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3362). These are distinct scopes. No built-in `/doctor` or `/checkup` handler was established in the examined registry and shared dispatch.

Parity is **partial under different names**, with a missing aggregate workflow. Build a read-only diagnostic collector first, then a reviewed repair plan that calls existing repair operations. Keep account, install, prompt, and context checks labeled. Do not alias doctor to `/fix`, which solves another problem.

Acceptance should diagnose a task-owned malformed config, missing optional executable, stale daemon version, auth failure, and prompt conflict. The first phase must not mutate anything. Repair must show exact paths and preserve backups, and cancellation must leave files unchanged. No repair was run for this audit.

Confidence is high for the current documented skill classification and Jcode routes. Installed skill loading/eligibility remains separate from the documentation claim. Sources: [commands](https://code.claude.com/docs/en/commands#check-your-setup-with-doctor), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21283), [troubleshooting](https://code.claude.com/docs/en/troubleshooting).
