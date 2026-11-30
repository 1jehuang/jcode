# `/agents`

Claude commands: /agents
Parity: Different semantics

## Claude behavior, version, and gates

The [current command reference](https://code.claude.com/docs/en/commands#all-commands), checked 2026-11-30 against the installed-version baseline 2.1.332, says this prints guidance to ask Claude to manage subagents or edit `.claude/agents/` and `~/.claude/agents/`. The interactive manager description applies only to 2.1.197 and earlier. This command does not itself spawn a worker.

## Jcode equivalent and handler

[`handle_agents_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3088), reached through [`handle_config_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3225), opens Jcode's instruction-profile and role-model picker. `/agent NAME` applies additive session instructions. See [`agent_profiles.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/agent_profiles.rs) and the [exact help text](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input_help.rs:46). This is executable local UI logic, separate from worker spawning.

## Parity classification

Different semantics under the same name. Jcode offers a richer picker but its profiles and role models are not Claude subagent definitions.

## Import recommendation

Keep the picker. Add a separate subagent-definition section and a compatibility diagnostic for Claude frontmatter rather than treating a Claude agent file as a session profile.

## Acceptance scenarios

Import a named agent with model, tools, and isolation fields. Show which fields execute and reject unsupported restrictions. Changing a role model must not silently select an instruction profile. A deleted profile's saved session snapshot must survive resume.

## Confidence, unknowns, and evidence

High confidence in documented Claude semantics and inspected Jcode routing. No subagent was launched. Account-specific Claude exposure and installed handler execution remain untested.
