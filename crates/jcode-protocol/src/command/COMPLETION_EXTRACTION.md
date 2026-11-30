# Composer completion extraction map

Implemented 2026-11-30 after native catalog adoption. Completion extraction is integrated into production modules, pending final coordinated validation.

The complete original 1792-line state_ui_input_helpers.rs was read. Removing the neutral registration catalog leaves 1514 lines. The retained file mixes reusable metadata, App-specific completion policy, navigation, onboarding and input undo integration. The neutral registry now lives in protocol command/native/entries.rs and has exact 141-entry audit parity.

The extraction keeps one dispatcher that calls domain completion functions in original order. Each domain function returns Option<Vec<(String, &'static str)>>. Some means the branch claimed the prefix, including an empty list. None means continue to the next domain. This distinction preserves empty model/rewind results and prevents a false fallback. Every branch retains its existing condition, arguments and result order.

| Destination | Existing responsibility | Boundary invariant |
| --- | --- | --- |
| completion_candidates.rs | Fuzzy ranking, built-in/skill candidate cache, provider/model candidates | Built-ins precede skills, cache invalidation stays explicit, literal prefixes outrank fuzzy results |
| completion_arguments_connection.rs | Cloud, usage and reset candidates | Typing or accepting a candidate never creates consent |
| completion_arguments_agents.rs | Model, profiles, role policies, review/judge/subagent candidates | Exact current branch precedence and model-provider routing retained |
| completion_arguments_presentation.rs | Help topics, colors, git, transcript, effort, transport, compaction, cache | Broad compact branch remains before the narrower existing compact-mode branch |
| completion_arguments_accounts.rs | Login/provider catalog and account-specific labels | Called only after SSH gate returns, no laptop labels disclosed under SSH |
| completion_arguments_settings.rs | Memory, improve, refactor, swarm, overnight, subscription and display/config candidates | Branches only return suggestions and retain their original ordering |
| completion_arguments_session.rs | Goals, selfdev, rewind targets | Numeric rewind completion accepts exact valid targets only |
| completion_navigation.rs | Selection, key handling, accepting suggestions, autocomplete and argument-space policy | Undo ownership, active byte span and draft suffix retained |
| completion_autocomplete.rs | Active-span replacement, Tab cycling and reset | Undo ownership, active byte span and draft suffix retained |

The remaining helper is 455 physical lines before canonical header rendering. It retains registration projections, basic input access, module declarations, model/provider candidate builders, memo/auth/picker guards, argument-space policy and onboarding methods. Child modules use scoped App visibility without broadening public APIs. Ranking/cache is 74 lines, navigation 81, autocomplete 119 and six argument domains range from 76 to 158 lines after rustfmt.

Existing checks to rerun include issue_496_input_routing cancel-only palette tests, command_suggestions_cache transitions, rewind numeric and visible-message tests, slash_command_boundaries active-cursor tests and native 141-name parity. Additional fixtures cover cloud candidate no implied --yes, reset candidate no implied confirm and SSH suppression of account labels through the existing isolated subprocess test helper. Run real App tests after root's HTTP client initialization fix. Root owns Cargo scheduling and checkpoint commits.

Rollback is a source move reversal. The extraction changes no persisted data, request protocol or command execution semantics. No command becomes harmonized or typed by being moved. Follow-up domain binding remains required before K3.
