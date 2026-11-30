# `/recap`

Claude commands: /recap
Parity: missing

Claude generates a one-line session summary on demand. Its interactive guide also describes an automatic recap after time away. This is a quick orientation feature, separate from compaction that changes active context.

Jcode has [catchup session selection](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1282), but no `/recap` handler in the examined registry/dispatcher. Catchup identifies other sessions needing attention, so it is not established as a one-line summary of this session.

Parity is **missing**, with a related attention workflow. Add a transient recap action with clear model-call cost and caching. It should not compact, rewrite, or rename the session as a side effect.

Acceptance should summarize an empty, short, long, and resumed session, invalidate a cached recap after new work, and preserve the full transcript and active provider context. Failed generation must leave the session usable. No recap request was sent here.

Confidence is high for the documented distinction and bounded absence. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [session recap](https://code.claude.com/docs/en/interactive-mode#session-recap), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
