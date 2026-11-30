# `/help`

Claude commands: /help
Parity: partial

Claude shows help and available commands. The menu can include built-ins, bundled skills, user skills, plugin entries, and MCP prompts. Platform, plan, environment, and intentionally hidden commands affect visibility. A static command table therefore cannot establish what one user sees.

Jcode's [help handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:772) opens its help overlay for `/help`, `/?`, and `/commands`. `/help <topic>` and `/? <topic>` resolve command-specific text or report an unknown topic. Its [registry-aware dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:216) also supports sequences and safe token boundaries, unlike Claude's documented start-of-message built-in recognition rule.

Parity is **partial**. Improve help by deriving availability and aliases from the same registry/dispatch capability data. Mark SSH, provider, and runtime limitations. Preserve topic help and expose name collisions in migration notes rather than hiding them behind similar descriptions.

Acceptance should open help while idle and streaming, query each alias, request a missing topic, and compare listed commands with routable commands in local and remote modes. Paths and prose containing slashes must not trigger unintended commands. No full runtime registry traversal was performed here.

Confidence is high for local help behavior and documented visibility rules. Sources: [commands and menu matching](https://code.claude.com/docs/en/commands#how-the-command-menu-matches-what-you-type), [interactive commands](https://code.claude.com/docs/en/interactive-mode#commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
