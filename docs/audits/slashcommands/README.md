# Claude Code and Jcode slash-command audit

Investigated on 2026-11-30 by five subagents, with coordinator reconciliation. The goal is to make Jcode commands more familiar to Claude Code users while preserving useful Jcode capabilities. Start with the [coverage matrix](/Users/siavash/Projects/jcode/docs/audits/slashcommands/07-coverage-matrix.md) for a command lookup, then the [import backlog](/Users/siavash/Projects/jcode/docs/audits/slashcommands/08-import-backlog.md) for implementation order.

The audit contains 149 individual comparison files under [commands](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands). They describe Claude behavior and gates, Jcode equivalents, naming conflicts, proposed imports, acceptance scenarios and evidence limits. Inseparable aliases share a file. Hidden, disabled, removed and model-facing entries are labeled rather than presented as ordinary available commands.

## Read the counts carefully

| Inventory | Observed boundary | Count |
| --- | --- | ---: |
| Claude public reference | Captured table rows, including aliases and removed entries | 127 rows, 126 distinct leading names |
| Claude installed built-in table | Static union across variants and feature-group branches | 140 member rows, 112 canonical names, 142 spellings including aliases |
| Claude embedded object scan | Named command-typed AST candidates, including factories and rejected membership candidates | 151 candidate objects |
| Claude bundled factory scan | Separately collected registration calls | 32 candidates, 27 literal or resolved names |
| Jcode TUI registry | Registered spellings, including aliases | 141 entries, 124 non-hidden |
| Exact shared spelling | Public Claude leading names intersecting Jcode registered spellings | 33 |

These counts measure different things. They are not feature counts or the live command menu for an account. The validator confirms that the individual files cover every public leading name, all 142 spellings in the extracted installed built-in union, and all 27 literal or resolved bundled-factory names. Remaining symbolic factories, reserved-name tables and account-specific enablement are documented unknowns.

The exact targets are installed Claude Code `2.1.332`, executable SHA-256 `5b8214f8f082f3187420b27b4063b9b4f4d9412cd66ea436d6d1966ad582700f`, and Jcode source `005fcbb160098c6c929e553810ba73f4b38e1b34`, installed `v1.1.1282-dev`. Subsequent commits in this task change audit documentation and collectors only.

## Findings that should guide imports

The highest-priority work is command meaning and routing. Claude's `/reset` means a fresh conversation. Jcode's `/reset` reviews provider usage resets and requires confirmation to spend one. Claude's `/continue` aliases resume, while Jcode's connected command continues interrupted live sessions. `/color`, `/diff`, `/memory`, `/agents`, `/keybindings`, `/stats`, `/fast` and `/restart` also have material differences. A blanket alias importer would create surprising behavior.

Jcode already has useful building blocks for reviews, worker tasks, MCP management, scheduling, remote sessions, context recovery and plugins. Their client and argument contracts matter. Connected TUI MCP management already works, while the in-process fallback is more limited. ACP directly handles only model/models/effort and registered skills. A TUI command appearing in help does not make it available to an ACP host.

The execution parsers also differ. Jcode intentionally dispatches registered built-ins embedded in prose and can sequence them. Claude documents execution only at the message start, while allowing embedded completion and leading skill stacking. The audit treats completion, execution and stacking as separate behaviors.

Some similarities require deeper implementation. Jcode's `/plan` sends instructions requesting a plan card and no edits. Claude's planning mode has a documented permission boundary. Focused compaction, context budget views, range summarization, durable background workflows and extension compatibility need backend contracts beyond matching command names. Hosted artifact/design services and vendor commercial flows require separate product decisions.

## Reports

| Report | Use it for |
| --- | --- |
| [Installed Claude inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md) | Binary identity, extraction, registration, dispatch types, aliases, gates, excluded candidates and unknowns |
| [Jcode inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/02-jcode-inventory.md) | Full registered spelling table, handler evidence, help/dispatch reconciliation and TUI/remote/SSH/ACP routes |
| [Session and configuration map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/03-session-and-configuration-map.md) | Conversation, context, settings, accounts and display differences |
| [Workflow and extensibility map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/04-workflow-and-extensibility-map.md) | Permissions, planning, tasks, plugins, hooks, MCP, skills and integrations |
| [Bundled workflows and artifacts map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md) | Prompt recipes, local controllers, cloud services and artifact infrastructure |
| [Resolution and clients](/Users/siavash/Projects/jcode/docs/audits/slashcommands/06-resolution-and-client-behavior.md) | Parsing, duplicate names, busy-state handling and client boundaries |
| [Coverage matrix](/Users/siavash/Projects/jcode/docs/audits/slashcommands/07-coverage-matrix.md) | Every public entry and additional installed spelling linked to its individual report |
| [Import backlog](/Users/siavash/Projects/jcode/docs/audits/slashcommands/08-import-backlog.md) | Prioritized changes, reusable mechanisms and acceptance boundaries |
| [Jcode capabilities to reuse](/Users/siavash/Projects/jcode/docs/audits/slashcommands/09-jcode-capabilities-to-reuse.md) | Reverse mapping and existing Jcode features to preserve |

## Evidence and validation

The investigation used the [reverse-engineer-anything skill](/Users/siavash/.agents/skills/reverse-engineer-anything/SKILL.md), actual REA artifact/process/static analysis tools, inert JavaScript extraction and AST inspection, normal Rust source inspection, existing source tests, current official documentation and the public changelog. A second whole-binary pass expanded beyond the first recovered JavaScript member, finding commands in separate chunks and bundled factories. Later reconciliation corrected plugin aliases, removed-command stubs, the continuation collision and connected MCP capabilities.

REA deep native providers were unavailable, and full recovered-source graph analysis timed out. Focused REA syntax analysis succeeded with explicit unresolved names. Harmless `--version` captures establish runtime identity. They do not establish slash-handler execution or account eligibility. The installed inventory records the Evidence IDs, extraction boundaries, parse failures and remaining unknowns. Large extracted vendor source was removed after retaining focused evidence.

Run these checks from the repository root:

```sh
node docs/audits/slashcommands/evidence/validate-audit.mjs
node docs/audits/slashcommands/evidence/validate-audit.mjs --write-matrix
python3 docs/audits/slashcommands/jcode-evidence/inventory.py --json
```

The [validator](/Users/siavash/Projects/jcode/docs/audits/slashcommands/evidence/validate-audit.mjs) checks coverage metadata, absolute local link destinations and source line ranges. It does not validate the semantic correctness of every citation, external URLs or runtime parity. `/history` is deliberately retained as a comparison concept and produces an informational warning. The [public catalog collector](/Users/siavash/Projects/jcode/docs/audits/slashcommands/evidence/collect-public-catalog.mjs) records retrieval time, byte count and SHA-256 in [the captured metadata](/Users/siavash/Projects/jcode/docs/audits/slashcommands/evidence/claude-public-catalog.json). Regenerating it fetches the current documentation and can change the comparison scope.

Proposed acceptance scenarios are not reported as passed tests. Account changes, cloud launches, publishing, feedback submission, paid actions and destructive commands were not exercised. All task-owned workers and analysis processes were stopped, the native REA target was closed, and disposable task scratch was removed. Retained evidence files are audit deliverables.
