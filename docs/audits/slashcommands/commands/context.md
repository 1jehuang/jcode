# `/context`

Claude commands: /context
Parity: partial

Claude's `/context [all]` shows a colored context-usage grid, optimization suggestions, tool and memory costs, and capacity warnings. Fullscreen rendering collapses per-item detail unless `all` is supplied. The public 2.1.332 changelog specifically records a shorter fullscreen output and a legend that names its unit once.

Jcode's [context handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1914) constructs a diagnostic snapshot. It reads active session ownership, provider/model/effort/service tier, local or remote token totals, compaction summary type, observed/effective/estimated token statistics, todos, queued work, terminal and side-panel state. This is substantial functionality, but it is not Claude's visual allocation chart or optimization engine. The branch matches bare `/context`, not `/context all`.

Parity is **partial**. Keep the existing snapshot as a detailed diagnostic view. Add a concise context budget view and `all` expansion, deriving category costs from the actual materialized request. Label estimates and provider-observed counts separately. Recommendations should identify actionable contributors instead of claiming that persisted history equals active model context.

Acceptance should compare the displayed categories with a captured isolated provider request containing a system prompt, memory, tools, a summary, and recent messages. Totals should not double-count cached or compacted content. Check a narrow terminal, unknown remote totals, over-capacity input, and unsupported compaction. No runtime chart or accounting check was run for this report.

Confidence is high for source-visible fields and current documentation, medium for a quantitative parity assessment until request composition is measured. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [context window](https://code.claude.com/docs/en/context-window), [2.1.332 changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
