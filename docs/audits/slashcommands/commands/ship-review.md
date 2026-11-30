# /ship:review

Claude commands: /ship:review
Parity: Partial local reviewer, alias contract differs

## Claude contract and gates

The current [command reference](https://code.claude.com/docs/en/commands.md) lists `/ship:review` as an alias for `/code-review`. It requests correctness review, not the commit/push/watch sequence of `/ship`. The target command accepts effort, target, fix/comment and findings controls, with ultra selecting cloud review. Alias availability must not be assumed from the existence of ship.

## Installed evidence

At absolute byte 326291858 the 2.1.332 bundled code-review factory includes `ship:review` in a conditional alias array. Adjacent registration supplies `subcommands:{ultra:"ultrareview"}`, target/effort handling, stored explicit effort preferences and context selection between inline and fork. The condition around the alias was not evaluated, so the public alias and packaged alias candidate are established separately from account invocation. [Bundled wrapper and lookup evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently shows alias lookup and factory conversion.

## Jcode implementation and bounded comparison

[Reviewer prompt](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:560) directs a focused correctness/regression review and one result DM. [Review dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:973) launches the local reviewer. Exact `ship:review` search in TUI command dispatch and base skill registry found no built-in alias. A generic one-shot reviewer does not implement Claude's full target/effort/comment/fix grammar.

## Import recommendation and acceptance scenarios

Prefer improving Jcode `/review` target/base reporting over adding a product-branded alias. If compatibility is useful, explicitly route it through the same parser and disclose unsupported flags.

- Invoking the alias never commits or starts a PR watch.
- Every finding identifies the reviewed head and comparison base.
- Unsupported comment/fix flags fail clearly rather than becoming review prose.

## Unknowns

Alias feature condition and full Claude review execution were not exercised. See separate [ultrareview](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/ultrareview.md) and [ship](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/ship.md) contracts.
