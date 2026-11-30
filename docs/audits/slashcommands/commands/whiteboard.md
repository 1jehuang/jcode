# /whiteboard

Claude commands: /whiteboard
Parity: Service gap with diagram rendering building blocks

## Claude contract and gates

The current [command reference](https://code.claude.com/docs/en/commands.md) describes `/whiteboard [brief]` as creating a Claude Whiteboards artifact. Requires v2.1.323+, artifact availability and the account Whiteboards template. Organization template disablement hides the command.

## Installed evidence

The supplied 2.1.332 artifact has `name:DUl,typeTitle:"Whiteboard"` at absolute byte 326115264. It explicitly warns Whiteboard is beta and may not be available to the account. The surrounding `r` factory registers a user-invocable bundled prompt with model invocation disabled, policy `allow_cobalt_plinth`, and template eligibility through `p(t)`. `Hns` discovers account-offered templates before creating a NEW artifact. The separate [bundled wrapper evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) establishes how this factory becomes a command. Static presence does not prove template access.

## Jcode implementation and bounded comparison

[Markdown Mermaid routing](/Users/siavash/Projects/jcode/crates/jcode-tui-markdown/src/lib.rs:176) checks rendering and native image protocol availability. [Panel execution](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/panel.rs:55) manages Markdown/PDF pages. These support diagrams but do not establish an editable hosted whiteboard. Exact whiteboard/slash searches in TUI command files and base skill registry found no dedicated built-in. User skills and external integrations are outside this bounded absence.

## Import recommendation and acceptance scenarios

Start with editable local diagram source and export, preserving node identity across revisions. A hosted shared canvas needs storage, conflict handling and access control.

- Diagram source remains editable after reopening a session.
- A diagram renders in both themes with readable labels.
- No template access produces an explicit local alternative without a hosted success claim.

## Unknowns

No live whiteboard was created. Collaboration, account ACLs, actual template schema and server persistence remain unverified. Artifact identity is recorded in the [shared map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).
