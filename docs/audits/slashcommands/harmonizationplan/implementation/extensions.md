# Extension runtime (E2, phase 04): implementation note

Status: bounded in-memory activation runtime with focused tests. It is not runtime qualification and it is not production ready.

## What exists

`crates/jcode-base/src/extension_runtime/`:

- `manifest.rs`: `Candidate::add_plan` turns a `jcode_import_core::staging::ImportPlan` into immutable `ContributionSnapshot`s. A snapshot is bound to the SHA-256 of the exact staged bytes, and that digest is checked again against the plan's own digest. Frontmatter parsing is strict, with no lenient fallback. `SKILL.md` files become skills and `agents/*.md` files become agents. Every other file gets an `Info` diagnostic and stays staged only. Each frontmatter field gets one of three results: enforced (`allowed-tools`, `tools`, `disallowedTools`, `disable-model-invocation`), inert (`name`, `description`, `argument-hint`, `license`, `metadata`, `version`, `color`), or blocking. Unknown fields block activation and keep up to 200 characters of their raw value in the diagnostic. Unsupported fields such as `model`, `hooks`, `permissionMode` and `mcpServers` block the same way. Duplicate names are a blocking `collision`.
- `restriction.rs`: `ToolCeiling` matches tool names exactly. It only narrows: allowlists intersect and denylists union. A patterned or argument-scoped rule such as `Bash(git:*)` or `mcp__x__*` cannot be enforced, so it is a blocking diagnostic and is never ignored.
- `publication.rs`: `ExtensionRuntime` holds an `RwLock<Arc<Generation>>`. `refresh(expected_revision, candidate, trust, host_tools)` publishes all of the candidate or none of it. The refresh fails if there is any blocking diagnostic, an untrusted root, a revision conflict or an invalid `ExtensionSnapshot`. On failure the current generation stays published, and `last_failure()` returns the diagnostics. Revisions increase by one per publication. `Generation::prepare(kind, name, args, caller, available_tools)` returns an inert `InvocationPreparation`, validated against the generation snapshot, together with `exposed_tools`, which is always a subset of `available_tools`. A model caller is refused for `disable-model-invocation`.
- `mod.rs`: `Diagnostic`, `Severity`, the `TrustedRoots` port and `TrustCommit`, which holds explicit canonical directory commits that cover descendants. Staging never checks trust. Activation always does.

Nothing here runs hooks, MCP servers, inline shell or processes.

## Tests

`scripts/dev_cargo.sh test --locked -p jcode-base --lib extension_runtime::` runs 5 tests: concurrent reader generation atomicity over 400 swaps, failed-refresh retention plus revision conflict, the untrusted-directory block, attenuation for a skill and an agent, and an unenforceable restriction blocking activation.

## App-core wiring still needed (policy lane)

1. Session admission: convert `PreparedActivation.ceiling` into `PolicyGrant::new(allowed, denied)` and apply it with `PolicyGrant::attenuate` on the session grant for the invocation's turn or child. The base `exposed_tools` set is the tool catalog to show. The app-core guard must still deny calls outside it. Base matching is exact, so the app-core `mcp` group alias can only make app-core broader. App-core must compute the intersection, not the union.
2. Implement `TrustedRoots` from the policy-owned trusted-directory store, replacing the in-memory `TrustCommit`.
3. Route `/skills` and tool-based skill loading for imported content through `Generation::prepare` instead of `tool/skill.rs` text loading.

## Open

Partial publication of dependency closures, persistent revisions and a restart journal, leases and revocation on disable, mapping between vendor and Jcode tool names (vendor names like `Read` currently expose nothing and produce an `unknown-tool` warning), native `SkillRegistry` sources (because `Skill` has no public constructor, staged skills do not reuse `CapturedSkillPreparation`), legacy commands, MCP prompts and skills, and guidance.
