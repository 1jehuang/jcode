# artifact-design bundled guidance

Claude commands: /artifact-design
Parity: Model guidance candidate, not ordinary slash menu support

## Claude semantics and evidence scope

Installed 2.1.332 [bundled factory evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/bundled-skills.json) resolves `$q` to artifact-design through an explicit literal at byte 314246081. Factory byte 326211363 sets `userInvocable:false`, isEnabled:ps and a lazy prompt combining type guidance with generated design guidance. Adjacent installed text says to load it before writing any artifact, including Markdown. This is model-facing guidance, not evidence of an ordinary user slash command or menu item. The metadata above indexes the resolved name for the audit only.

The observed ps body is `Vq() && !nd()`. Imported helper meanings and actual session outcome remain unresolved. [Wrapper/menu excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show userInvocable:false is hidden from the normal menu. The current public command table does not list this name. Static factory discovery also leaves module reachability unproven.

## Jcode building blocks and bounded absence

[Skill load](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131) handles model-disabled and user-only policy independently. [Panel execution](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/panel.rs:55) validates local Markdown/PDF panel lifecycle. Exact artifact-design search over TUI app, base skill/plugin registries and app-core tools found no built-in counterpart. These bodies support local guidance, not Claude publication/template runtime.

## Import recommendation and acceptance scenarios

Add original model-facing design guidance only where a supported output renderer needs it. Keep output constraints tied to the renderer and avoid promising account templates.

- Guidance loads before generated content uses viewer-specific APIs.
- Hidden guidance does not appear as an ordinary user menu command.
- Unsupported publication produces a local deliverable with an accurate label.

## Unknowns

Full generated design prompt, runtime flag values, module reachability and publication were not exercised. See [artifact capability comparison](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/artifact-capabilities.md).
