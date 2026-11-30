# Installed Claude Code slash-command inventory

Investigated on 2026-11-30. This report describes the installed **2.1.332** artifact, not every command advertised by the current website. Its useful unit is a command object plus its registry route, aliases, gates and handler type. A spelling alone does not establish behavior.

## Target and evidence boundaries

The target is [the installed executable](/Users/siavash/.local/share/claude/versions/2.1.332), a 383,795,280-byte Mach-O arm64 executable. SHA-256 is `5b8214f8f082f3187420b27b4063b9b4f4d9412cd66ea436d6d1966ad582700f`. REA `open_binary` independently returned the same format, architecture and digest. An isolated REA process capture ran `--version`, returned `2.1.332 (Claude Code)` and exited 0. Its evidence ID is `ev_4e9de7367bc028a3c4be8ea123960d75d136d133380d2ca9523aef8de506fd1c`. See E5 below.

The executable ships readable JavaScript alongside Bun bytecode. The main registry source occupies the half-open file-byte interval `[316198905, 322536946)`, bounded by NUL bytes. It is 6,338,041 bytes, SHA-256 `ff1fa08908b4f9a785a836d6ce00668910a7ed6c6eec5291907ee4a97d77c504`. The recovery script searches the binary for `name:"compact"`, then takes the surrounding NUL-bounded source member. It does not execute the bundle.

A second pass searched the **entire binary**, selected every `// @bun @bytecode` marker through its next NUL, and parsed those candidate ranges with the existing Babel parser. It found 3,686 marker candidates spanning 68,897,858 bytes in aggregate. Two candidates at file offsets 127166851 and 127166869 failed to parse as unterminated comments. These are outside the recovered application-source region and are marker-like native-runtime text, not proven missing application modules. The remaining parsed ranges yielded 151 named objects whose literal `type` is `local`, `local-jsx` or `prompt`. That is an AST candidate count, **not 151 runnable commands**. It includes factories, duplicate implementations and an installation-only object. E1 and E2 preserve the exact method and results.

REA's native deep providers were unavailable: Ghidra was not configured, Hopper's executable was missing, and IDA was not configured. No tooling or configuration was installed or changed. A full recovered-source REA analysis exceeded the MCP 30-second request limit and retained no analysis record. A smaller derived registry excerpt did succeed, with parent evidence `ev_8dde6785fdbb6d0cb16e6b566d1c8fc0f43b6fb15d1139341e88b3972e6b37f9` and summary `ev_aa1cec2369006efd3b9f9ede9e4b2ab8c944a7097e0a2cc59c605177aaabaa7b`. It parsed one 4,578-byte file without parse failures but reported 242 semantic unknowns. This confirms inert syntax analysis of the excerpt, not whole-program resolution. E5 retains the summary and its limits.

## Evidence map

These IDs are local audit references except for the explicit REA IDs above. Source excerpts are copyrighted shipped code retained only in focused investigation extracts.

| ID | Durable artifact | What it establishes |
| --- | --- | --- |
| E1 | [extract.cjs](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/extract.cjs), [scan-all.cjs](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/scan-all.cjs) | Reproducible byte boundaries, identity and whole-artifact second pass |
| E2 | [command-objects.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json) | All 151 named command-typed object candidates, byte offsets and declarations |
| E3 | [registry.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json), [registry-members.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json) | Main registry construction, conditional member union, aliases and unresolved expressions |
| E4 | [focused-excerpts.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json), [dispatch.txt](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/dispatch.txt) | Name precedence, enabled/policy checks, menu filtering, bundled factory and actual dispatcher |
| E5 | [rea-observations.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/rea-observations.json) | Actual REA version capture and bounded static analysis, including limitations |
| E6 | [bundled-skills.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/bundled-skills.json), [skills.cjs](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/skills.cjs) | Separate factory-registration candidates, avoiding the object-only inventory blind spot |

`fileOffset` is a byte offset in the exact hashed executable. `sourceOffset` is a JavaScript string offset within its recovered member. Do not add a string offset to a byte offset without UTF-8 conversion. The scripts use `Buffer.byteLength` for that conversion. Source member names such as `/$bunfs/root/chunk-*.js` are virtual packaged paths, not ordinary files on this Mac.

## Registry boundaries and precedence

`dfl()` constructs the built-in command table. `Ine()` memoizes it in the current session's `builtinCommandTable`. This is one registry, not the full command universe. `uXs()` combines skill-directory commands, attached-folder skills, saved workflows, plugin commands, bundled skills, built-in plugin skills and the built-in table. Later passes handle collisions, qualification, availability and enabled state. `sXs()` explicitly loads skill directories and plugin skills separately. See E3.

`V3()` collects built-in names and aliases plus another reserved-name table, `L1()`. `Gce()` further includes bundled skill names/aliases and `kWs()` reserved spellings. `Ogo()` and `VFt()` reserve names from all gate branches, not merely currently visible commands. A spelling can therefore remain reserved even when its command is unavailable. Synced account skills have additional collision logic and can lose their bare spelling while keeping a qualified name. E3 and E4 establish this separation.

Lookup `Us(n,r)` first scans for an exact canonical `name`. Only if none exists does it scan `userFacingName` and `aliases`. It also considers a prompt's `directoryListingName` only when that match is unambiguous. `TCr()` builds the corresponding map by filling canonical names before aliases. Therefore a skill named `usage` can override that exact spelling while `/cost` still resolves to the built-in usage object. This agrees with the official [skill collision rules](https://code.claude.com/docs/en/skills#resolve-skills-that-share-a-name). E4.

`nl()` checks the policy gate before `isEnabled`. `Tie()` checks session exclusions and account availability such as `claude-ai`, `console` and `console-profile`. The visible list is another transformation: `EVt()` deduplicates by canonical name and applies `gCr()`, which removes `userInvocable:false`, host rows and disabled skill overrides, with hidden handling depending on presentation mode. `LIi()` performs additional hidden and resolution checks for bridge listings. A first menu is neither an exhaustive registry nor proof that hidden commands cannot dispatch. E3 and E4.

## Handler types and actual dispatch

The shipped `Fo()` dispatcher starts by resolving the command and rechecking enabled policy and skill overrides. It rejects direct user invocation when `userInvocable` is false. The behavior then depends on type. The retained dispatch excerpt begins at file offset 345755700. E4.

| Type | Actual path | Important consequences |
| --- | --- | --- |
| `local` | Loads the handler and invokes `.call(args, context, typedName)` | Usually returns local text with `shouldQuery:false`. Results can instead be `skip`, `compact` or `query`. A local command can deliberately start a model query, so the label alone does not guarantee no model work. |
| `local-jsx` | Rejects a noninteractive session, otherwise resolves `load` or `resolveCommandDialog`, calls the panel callback and optionally hosts the returned panel | `immediate` controls panel timing. Dismissal, display-only results, errors and missing panel hosts have explicit paths. Many declarations omit `load` because the presentation layer supplies the dialog. |
| `prompt` | Handles stacked arguments, hooks, prompt context and inline versus fork execution; prompt loading calls `getPromptForCommand` | Prompt skills are model instructions, sometimes with dynamic shell context, tool grants, hooks, models, supporting files or agent execution. They should not be imported as fixed local actions. |

`supportsNonInteractive`, `thinClientDispatch`, `requires`, `disableModelInvocation`, `disableBridgeInvocation` and `userInvocable` describe different boundaries. `hcn()` refuses `local-jsx`, permits prompts unless bridge invocation is disabled, and uses an explicit local-command set plus plugin checks for bridge support. `X2t()` can substitute a same-named local implementation for a UI command. `TCt()` further requires human origin for plugin local commands. E3.

## Installed built-in member union

E3 mechanically expands `dfl()` without executing it. The result contains **140 member rows and 112 distinct canonical spellings** across both branches of feature groups, generated fallback objects and UI/noninteractive variants. These are bounded static union counts. They are not the enabled set for this account, terminal or server, and exclude separately registered bundled skills and user extensions.

Every row in the following table is drawn from that expansion. Multiple types or repeated rows mean separate objects. Exact declarations, predicates, import mappings and file-byte offsets are in `registry-members.json`. Symbolic predicates are preserved rather than guessed. The remaining unresolved expansion expressions refer only to fields of `$Ft` and `Fq`, both explicitly `null` in this build, so their branches contribute no installed members.

| Canonical spelling | Types | Aliases |
| --- | --- | --- |
| `__remote-workflow` | local | None |
| `access` | local-jsx | None |
| `add-dir` | local-jsx, local | None |
| `advisor` | local-jsx, local | None |
| `agents` | local | None |
| `artifacts` | local-jsx | None |
| `auto-mode-setup` | local-jsx, local | None |
| `autocompact` | local-jsx, local | None |
| `autofix-pr` | local-jsx, local | None |
| `background` | local-jsx | `bg` |
| `branch` | local-jsx | None |
| `brief` | local-jsx | None |
| `btw` | local-jsx | None |
| `bug` | local-jsx | `share` |
| `cd` | local-jsx | None |
| `chrome` | local-jsx | None |
| `clear` | local | `reset`, `new` |
| `cloud-plugins` | local-jsx | None |
| `color` | local-jsx, local | None |
| `compact` | local | None |
| `config` | local-jsx, local | `settings` |
| `context` | local-jsx, local | None |
| `copy` | local-jsx | None |
| `daemon` | local-jsx | None |
| `design-consent` | local | None |
| `design-login` | local-jsx | None |
| `design-revoke` | local | None |
| `desktop` | local-jsx | `app` |
| `diff` | local-jsx | None |
| `effort` | local-jsx, local | None |
| `exit` | local-jsx | `quit` |
| `export` | local-jsx | None |
| `extra-usage` | local-jsx, local | None |
| `fast` | local-jsx, local | None |
| `feedback` | local-jsx | None |
| `focus` | local-jsx, local | None |
| `fork` | local-jsx | None |
| `goal` | local-jsx, local | None |
| `heapdump` | local | None |
| `help` | local-jsx | None |
| `hooks` | local-jsx | None |
| `ide` | local-jsx | None |
| `import` | local-jsx, local | None |
| `init` | prompt | None |
| `insights` | prompt | None |
| `install-github-app` | local-jsx | None |
| `install-slack-app` | local | None |
| `keybindings` | local | None |
| `limit-reset` | local-jsx | None |
| `list-agents` | local | `peers` |
| `login` | local-jsx | None |
| `logout` | local-jsx | None |
| `low-priority` | local | None |
| `mcp` | local-jsx, local | None |
| `memory` | local-jsx | None |
| `mobile` | local-jsx | `ios`, `android` |
| `model` | local-jsx, local | None |
| `output-style` | local-jsx, local | None |
| `passes` | local-jsx | None |
| `pause-memory` | local | `memory-pause`, `toggle-memory` |
| `permissions` | local-jsx | `allowed-tools` |
| `plan` | local-jsx | None |
| `plugin` | local-jsx | `plugins`, `marketplace` |
| `powerup` | local-jsx | None |
| `privacy-settings` | local-jsx | None |
| `pro-trial-expired` | local-jsx | None |
| `project` | local | None |
| `radio` | local | None |
| `rate-limit-options` | local-jsx | None |
| `recap` | local | None |
| `release-notes` | local-jsx | None |
| `reload-plugins` | local | None |
| `reload-skills` | local | None |
| `remote-control` | local-jsx, local | `rc` |
| `remote-env` | local-jsx | None |
| `rename` | local-jsx, local | `name` |
| `restart` | local | `update` |
| `resume` | local-jsx | `continue` |
| `rewind` | local | `checkpoint`, `undo` |
| `sandbox` | local-jsx | None |
| `schedule` | local | `routines` |
| `scroll-speed` | local-jsx | None |
| `security-review` | prompt | None |
| `send-to-project` | local | None |
| `session` | local-jsx | `remote` |
| `setup-bedrock` | local-jsx | None |
| `setup-vertex` | local-jsx | None |
| `skill-doctor` | local-jsx, local | None |
| `skills` | local-jsx | None |
| `status` | local-jsx | None |
| `statusline` | prompt | None |
| `stickers` | local | None |
| `stop` | local-jsx, local | None |
| `subtask` | local-jsx | None |
| `tasks` | local-jsx | `bashes` |
| `team-onboarding` | prompt | None |
| `teleport` | local-jsx, local | `tp` |
| `terminal-setup` | local-jsx | None |
| `theme` | local-jsx | None |
| `tui` | local-jsx | None |
| `ultraplan` | local-jsx, local | None |
| `ultrareview` | local-jsx, local | None |
| `upgrade` | local-jsx | None |
| `usage` | local-jsx, local | `cost`, `stats` |
| `usage-credits` | local-jsx, local | None |
| `use-case` | local-jsx | None |
| `vim` | local-jsx | None |
| `voice` | local | None |
| `web-setup` | local-jsx | None |
| `wellbeing` | local-jsx | `breaks`, `break-reminder`, `downtime` |
| `workflow-launch-exec` | local | None |
| `workflows` | local-jsx | None |

## Hidden, conditional and internal candidates

The table above includes these easy-to-miss cases. Evidence is E2-E4 unless stated otherwise.

| Spelling | Verified boundary |
| --- | --- |
| `pause-memory`, aliases `memory-pause`, `toggle-memory` | Registered local object with `isEnabled:()=>!1`. Its presence is not proof that users can run it. |
| `wellbeing`, aliases `breaks`, `break-reminder`, `downtime` | Registered UI object, explicitly disabled. |
| `version` | Both UI/local declarations explicitly disabled, and placed in `YEd()` rather than the active `dfl()` table. It is excluded from the member union above. |
| `agents` | Registered hidden local object with noninteractive support. |
| `heapdump` | Registered hidden local command. This audit did not execute it or create a heap dump. |
| `__remote-workflow`, `workflow-launch-exec` | Hidden local commands, noninteractive support and `disableModelInvocation:true`. Their declarations load dedicated workflow chunks. This establishes routing, not authorization to execute arbitrary workflows. |
| `design-consent`, `design-revoke` | Hidden local commands gated by `$J()`. |
| `extra-usage` | Hidden UI and local variants. Both depend on `GN()` and select on `ge()`. |
| `low-priority`, `limit-reset`, `pro-trial-expired` | Hidden limit-related objects. Symbolic names `ZQe` and `$8` resolve to `low-priority` and `limit-reset`, not to placeholders or `/reset`. |
| `cloud-plugins` | UI object gated by `dFo()` and `CLAUDE_CODE_DISABLE_PLUGIN_FORWARDING`, with no workspace requirement. |
| `access` | UI command gated by `tengu_gentle_sky` and the session predicate `!wt()`. |
| `project` | Local object gated by `C5i()` and a feature flag, with noninteractive support. |
| `session`, alias `remote` | UI object gated by `Fn()` and hidden unless `RH("fanout")`. |
| `use-case` | UI object with `claude-ai` availability, workspace/Ink requirements and additional predicates. |
| `brief` | Imported UI object enabled by `i().enable_slash_command`; the handler can still reject an ineligible account. |
| `daemon` | Imported UI object included only when the `daemon` group opens through `PEe()`. |
| `install` | A command-shaped object recovered from the installer chunk, but no membership in `dfl()` was established. Excluded from the registry union. |

`Ego()` chooses group members. `fleetFork` selects `fork` plus `subtask` versus the other `fork` implementation. `fleetBackground` adds `background` and `stop`. `skillDoctor` adds its UI and local variants. `logout` has its own account gate. `offeredByRunner` is empty in this build because its source variable is null. E3.

The `jmo` array creates hidden local fallback/upsell objects for `ultraplan`, `ultrareview`, `teleport`/`tp`, `remote-control`/`rc`, `schedule`/`routines` and `autofix-pr`. Some spellings also have real UI objects or bundled skills. A returned upsell message must not be mistaken for the real feature's implementation. `Oro()` generates hidden `vim` and UI `output-style` commands that direct users to configuration. E4.

`fork` and `branch` are distinct objects and handlers. `usage` has aliases `cost` and `stats`. `clear` owns `reset` and `new`. `restart` owns `update`; its description can select a newer or older version and preserve the session, so it is not simply a generic process restart. `bug` owns `share`; `permissions` owns `allowed-tools`; `plugin` owns `plugins` and `marketplace`; `rewind` owns `checkpoint` and `undo`. E2 and E3.

## Bundled skills are a second shipped registry

The object-only scan misses definitions passed to `Ac()`. The exact factory is exported by `/$bunfs/root/chunk-r8dgqc0k.js`. It constructs a `prompt` with `source:"bundled"` and `loadedFrom:"bundled"`, preserves aliases, supports dynamic extra aliases and registers the result in `bundledSkills`. `dD()` applies the bundled kill switch while retaining explicit survivors. `xKe()` exposes all registered bundled skills for reservation. E4.

E6 separately scans calls imported from that exact module, avoiding unrelated functions also minified as `Ac`. It records 32 factory-call candidates. Some use dynamic names or run inside loops, and startup reachability was not proven for every call. This is not a claim of exactly 32 runtime skills.

Recovered definitions include `batch`, `claude-in-chrome`, `code-review` with `review` and conditional `ship:review`, `commit`, `dataviz`, `debug`, `design`, `design-sync`, `doctor` with `checkup`, `explain-usage`, `fewer-permission-prompts`, `keybindings-help`, `pr`, `simplify`, `update-config`, `verify`, `run-skill-generator`, `schedule` with `routines`, `send-to-project`, `workflow-authoring`, `run`, `setup-claude` with `setup-cowork`, and `loop` with `proactive`. Internal/model-only candidates include `artifact-design` and `cowork-plugin`; artifact capabilities and diagramming also register through this path. The raw registration and any unresolved symbolic name are retained in E6, not promoted to a literal command spelling.

`doctor` is a particularly important import distinction. It is a prompt skill, reads other sessions, survives the bundled kill switch, requires a workspace and is gated by `DISABLE_DOCTOR_COMMAND`. Its `prompt-audit` path delegates to the bundled `claude-api` skill when available. The terminal `claude doctor` diagnostic is a separate CLI entry point. E4 and the official [skills documentation](https://code.claude.com/docs/en/skills#check-your-setup-with-doctor).

## Official documentation cross-check

The old [slash-commands URL](https://code.claude.com/docs/en/slash-commands) now serves the skills documentation. It explicitly directs readers to the [commands reference](https://code.claude.com/docs/en/commands) for built-ins and bundled skills. It also states that custom commands have merged into skills while `.claude/commands/` continues to work. This matches the recovered distinction between fixed command objects, bundled prompt registration and external skill loaders.

The current website is a rolling catalog. Its presence or absence is not evidence that this exact native artifact enables a command. In particular, hidden fallbacks, internal names, explicit false gates, account features and dynamic plugins do not reduce to the public table. Use the separately captured public catalog in this audit alongside E2/E3, not as a replacement for them.

## What Jcode should preserve when importing behavior

Import the command's contract, not just its spelling. The artifact demonstrates canonical-name precedence over aliases, separate menu and dispatch predicates, reserved names from unavailable commands, same-name UI/headless implementations, and a prompt registry that can load user, plugin, synced and workflow content. A single static list with a hidden flag will lose these distinctions. E3 and E4.

The most consequential compatibility traps are `/reset` versus limit-reset behavior, `/cost` as a usage alias, `/fork` versus `/branch`, a hidden upsell versus a functioning remote feature, and `/doctor` as model-guided work rather than fixed diagnostics. Those need explicit product decisions before copying names.

## Unknowns and completion limits

- The audit proves source declarations and registry construction, not the live enabled set for this user's account. It did not change settings, accept onboarding, authenticate, invoke paid model work or exercise mutating commands.
- Native decompilation was unavailable. Bun bytecode-to-source equivalence and every native dispatch boundary remain unverified. Readable source and controlled version execution are separate evidence classes.
- Dynamic registration, generated names, server-delivered skills, plugins, workflows and future feature-flag values prevent a universal finite command count. The 112-name count applies only to the specified `dfl()` union.
- The full-source REA graph timed out. The successful focused REA graph has unresolved external names and is not a whole-program proof.
- Not every lazy handler was inspected in depth. Per-command audit pages should use the retained declaration/import route to trace their specific handler before claiming side effects or error behavior.
- `L1()`, `kWs()` and all built-in-plugin registrations were not exhaustively resolved here. Their participation in reserved names is proven, but their full spelling inventory remains an explicit gap.
- The second pass improved coverage by finding external chunks, factories and symbolic names. It still does not justify treating every matching string or object as registered. `install` and disabled `version` are concrete counterexamples.

## Reproduction

Use the existing local Node and Babel parser. The collection scripts use `REA_AUDIT_BABEL_PARSER` when supplied, otherwise `@babel/parser` through normal Node resolution. For this investigation the existing parser was `/Users/siavash/.npm/_npx/ad9a3fdbcad992c6/node_modules/@babel/parser`. Export that path only if it still exists, or point the variable at another existing compatible parser. No installation is required by these scripts. All generated inputs below can be recreated from the exact artifact. Run in a task-owned scratch directory and keep only the focused outputs, not the recovered multi-megabyte source.

```sh
node docs/audits/slashcommands/claude-artifact-evidence/extract.cjs /Users/siavash/.local/share/claude/versions/2.1.332 "$JCODE_SCRATCH_DIR/claude-2.1.332.js"
node docs/audits/slashcommands/claude-artifact-evidence/inventory.cjs "$JCODE_SCRATCH_DIR/claude-2.1.332.js" > "$JCODE_SCRATCH_DIR/claude-inventory.json"
node docs/audits/slashcommands/claude-artifact-evidence/scan-all.cjs /Users/siavash/.local/share/claude/versions/2.1.332 > "$JCODE_SCRATCH_DIR/claude-all.json"
node docs/audits/slashcommands/claude-artifact-evidence/preserve.cjs "$JCODE_SCRATCH_DIR/claude-all.json" "$JCODE_SCRATCH_DIR/claude-inventory.json"
node docs/audits/slashcommands/claude-artifact-evidence/registry-members.cjs "$JCODE_SCRATCH_DIR/claude-2.1.332.js"
node docs/audits/slashcommands/claude-artifact-evidence/skills.cjs /Users/siavash/.local/share/claude/versions/2.1.332 > "$JCODE_SCRATCH_DIR/claude-skills.json"
node docs/audits/slashcommands/claude-artifact-evidence/render.cjs "$JCODE_SCRATCH_DIR/claude-skills.json"
```
