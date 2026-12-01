# Extension runtime (E2, phase 04): implementation note

Status: bounded in-memory activation runtime with focused tests. It is not runtime qualification and it is not production ready.

## What exists

`crates/jcode-base/src/extension_runtime/`:

- `manifest.rs`: `Candidate::add_plan` turns a `jcode_import_core::staging::ImportPlan` into immutable `ContributionSnapshot`s. A snapshot is bound to the SHA-256 of the exact staged bytes, and that digest is checked again against the plan's own digest. Frontmatter parsing is strict, with no lenient fallback. `SKILL.md` files become skills and `agents/*.md` files become agents. Every other file gets an `Info` diagnostic and stays staged only. Each frontmatter field gets one of three results: enforced (`allowed-tools`, `tools`, `disallowedTools`, `disable-model-invocation`), inert (`name`, `description`, `argument-hint`, `license`, `metadata`, `version`, `color`), or blocking. Unknown fields block activation and keep up to 200 characters of their raw value in the diagnostic. Unsupported fields such as `model`, `hooks`, `permissionMode` and `mcpServers` block the same way. Duplicate names are a blocking `collision`.
- `manifest.rs` also has `Candidate::add_registry(&SkillRegistry, &StageContext)`. It turns skills the registry has already loaded into `SourceKind::Local` snapshots. It reads nothing from disk. The digest covers the parsed name, description, body, `allowed-tools` and `disable-model-invocation`. The canonical root is the canonicalized skills directory, such as `<workspace>/.claude/skills`. The source is `<skill-dir>/SKILL.md`, so the existing trust gate applies to it. The caller passes one `StageContext` per registry, for example `Scope::User` for global skills and `Scope::Project` for the project overlay. Nothing calls this yet. `/skill` and `SkillRegistry` loading are unchanged.
- `restriction.rs`: `ToolCeiling` matches tool names exactly. It only narrows: allowlists intersect and denylists union. A patterned or argument-scoped rule such as `Bash(git:*)` or `mcp__x__*` cannot be enforced, so it is a blocking diagnostic and is never ignored. Vendor names are mapped to Jcode names with the existing `jcode_provider_core::anthropic::anthropic_map_tool_name_from_oauth` (`Bash`→`bash`, `Read`→`read`, `Write`→`write`, `Edit`→`edit`, `Glob`→`glob`, `Grep`→`grep`, `Agent`→`subagent`, `ScheduleWakeup`→`schedule`, `Skill`→`skill_manage`). Allow and deny lists both use this map. A name the map does not know stays as written, and refresh reports it as an `unknown-tool` warning. That tool is never exposed. `glob`, `grep` and `subagent` are not Jcode tool names today, so they still warn. `WebFetch`, `WebSearch`, `MultiEdit` and `NotebookEdit` are not in the map.
- `publication.rs`: `ExtensionRuntime` holds an `RwLock<Arc<Generation>>`. `refresh(expected_revision, candidate, trust, host_tools)` publishes all of the candidate or none of it. The refresh fails if there is any blocking diagnostic, an untrusted root, a revision conflict or an invalid `ExtensionSnapshot`. On failure the current generation stays published, and `last_failure()` returns the diagnostics. Revisions increase by one per publication. `Generation::prepare(kind, name, args, caller, available_tools)` returns an inert `InvocationPreparation`, validated against the generation snapshot, together with `exposed_tools`, which is always a subset of `available_tools`. A model caller is refused for `disable-model-invocation`.
- `mod.rs`: `Diagnostic`, `Severity`, the `TrustedRoots` port and `TrustCommit`, which holds explicit canonical directory commits that cover descendants. Staging never checks trust. Activation always does.

Nothing here runs hooks, MCP servers, inline shell or processes.

## Tests

`scripts/dev_cargo.sh test --locked -p jcode-base --lib extension_runtime::` runs 7 tests, and all 7 pass: concurrent reader generation atomicity over 400 swaps, failed-refresh retention plus revision conflict, the untrusted-directory block, attenuation for a skill and an agent, an unenforceable restriction blocking activation, vendor names (`Read, Bash, Frobnicate` exposes `bash` and `read` and warns about `Frobnicate`), and native registry skills. The native test loads a project overlay from a temp workspace. It covers the untrusted block, publication, the model-caller refusal, attenuation and `${CLAUDE_SKILL_DIR}` expansion. It then adds a native `Bash(git:*)` skill and checks that the refresh fails and revision 1 stays published. `scripts/dev_cargo.sh test --locked -p jcode-base --lib skill` runs 67 tests, and all 67 pass.

## App-core wiring still needed (policy lane)

1. Session admission: convert `PreparedActivation.ceiling` into `PolicyGrant::new(allowed, denied)` and apply it with `PolicyGrant::attenuate` on the session grant for the invocation's turn or child. The base `exposed_tools` set is the tool catalog to show. The app-core guard must still deny calls outside it. Base matching is exact, so the app-core `mcp` group alias can only make app-core broader. App-core must compute the intersection, not the union.
2. Implement `TrustedRoots` from the policy-owned trusted-directory store, replacing the in-memory `TrustCommit`.
3. Route `/skills` and tool-based skill loading for imported content through `Generation::prepare` instead of `tool/skill.rs` text loading.

## Open

Persistent revisions and a restart journal, leases and revocation on disable, an app-core caller of `NativeRefresh::refresh` (not added), legacy commands, MCP prompts and skills, and guidance. MCP prompts were not built: the repo holds no loaded, in-memory MCP prompt store, only a `prompts` capability flag, and listing prompts needs a live server call. `Skill` still has no public constructor; adding one means editing `skill.rs`, which has no header or ownership record. Staged imported skills still do not reuse `CapturedSkillPreparation`.

### E2 partial publication and native refresh (2026-12-01)

- `publication.rs`: a blocked contribution (for example a native skill with `Bash(git:*)`) blocks only itself and its dependents; diagnostics name each blocked item; the rest publishes. Applied to native and imported items alike.
- `native.rs` (new): `NativeRefresh` builds a generation from `SkillRegistry::shared_snapshot()` through `Candidate::add_registry`, keeps the last good generation on failure, and bumps the revision only when the contribution digest set changes.
- `native_tests.rs` (new): bad native item blocks only itself; bad imported item blocks only itself; last-good survives a failed refresh; unchanged digest set keeps the revision and changed content bumps it. Temp dirs only.
- Test: `scripts/dev_cargo.sh test --locked -p jcode-base --lib extension_runtime` → 11 passed, 0 failed.
- Limits: not wired to any caller; revisions are in-memory only.
