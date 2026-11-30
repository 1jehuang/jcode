# /slides

Claude commands: /slides
Parity: Service gap with local output building blocks

## Claude contract and gates

Current [commands reference](https://code.claude.com/docs/en/commands.md) describes `/slides [brief]` as a new Claude Slides artifact. Requires v2.1.265+, artifact availability and an account Slides template. Missing eligibility hides the command. Anthropic API is supported subject to artifact requirements. Bedrock, Google Agent Platform, Foundry and Claude Platform on AWS lack this artifact route.

## Installed evidence

Artifact 2.1.332, SHA-256 `5b8214f8f082f3187420b27b4063b9b4f4d9412cd66ea436d6d1966ad582700f`, has descriptor `name:FMr,intent:"slides",typeTitle:"Slides",policyKey:"allow_cobalt_plinth_juniper"` at absolute byte 326110937. The shared `Hns` prompt discovers an account-offered template, asks if multiple match, creates a new artifact and follows the instructions returned by creation. If none is offered, it says so and offers another route only as appropriate. This is account discovery, not a bundled PPTX generator. The factory wrapper and policy filters are independently retained in [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json).

## Jcode implementation and bounded comparison

[Panel execution](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/panel.rs:55) manages session-owned Markdown/PDF views. [Skill loading](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131) can provide presentation-writing guidance. Searches for slides and the exact slash name across `crates/jcode-tui/src/tui/app/commands*.rs` and `crates/jcode-base/src/skill.rs` found no dedicated shipped controller. The panel body and registry/dispatch boundary do not establish cloud template publication. User-installed skills remain outside that negative result.

## Import recommendation and acceptance scenarios

Add an original presentation skill with a local HTML/PDF export path. Treat hosted templates, ACLs and collaborative editing as a separate service. Do not claim PPTX export unless a tested exporter provides it.

- With no hosted template, produce a clearly labeled local deliverable.
- A presentation brief preserves citations, speaker notes and slide ordering in export.
- Template discovery returning several matches requires a selection before creation.

## Unknowns

Account template eligibility, successful publication, rendering fidelity and export formats were not exercised. Current docs and installed descriptor agree on intent, while actual account availability remains unknown. See [shared identity and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).
