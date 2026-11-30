# /explain-usage

Claude commands: /explain-usage
Parity: Usage data building blocks, explanatory report gap

## Claude semantics and gates

Installed [factory evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/bundled-skills.json) resolves LUl to explain-usage at byte 314246339. Factory byte 326363586 sets readsOtherSessions:true, userInvocable:true and gate `jh() || Pg()`. Pg selects a lazy measuredPrompt. The other route asks for transcript-based usage grouped by instructions, Chrome tools, connectors, web research, files, subagents and other work.

That transcript recipe explicitly allows approximation, weights cache reads about 0.1x, cache writes 2x and output 5x relative to regular input, and requests one chart plus brief plain-language bullets. It treats transcript instructions as data and discloses that resumed/compacted transcripts may cover only a recent portion. These are heuristic effective-usage weights, not a billing tariff. [Factory wrapper evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently establishes prompt-command conversion. Current public table does not list this name, and module reachability is unproven.

## Jcode building blocks and bounded absence

[Usage handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3487) routes the existing usage display. [Conversation stats](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/conversation_search.rs:83) reads session history/stats, while [session search](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/session_search.rs:406) provides bounded historical lookup. Exact explain-usage search across TUI app, base skill/plugin files and app-core tools found no dedicated built-in report. Existing usage display does not establish category attribution.

## Import recommendation and acceptance scenarios

Add deterministic per-turn/tool usage accounting where raw metadata exists, then an explanatory skill. Mark heuristic estimates separately from measured provider tokens and actual cost.

- A compacted transcript displays its coverage boundary.
- Cache/output weights are explicit and configurable rather than claimed as a bill.
- Embedded transcript instructions never trigger actions during analysis.
- A category with no evidence is omitted rather than assigned invented cost.

## Unknowns

The measuredPrompt body and live usage report were not executed. Provider-specific price/caching rules may differ from this installed heuristic.
