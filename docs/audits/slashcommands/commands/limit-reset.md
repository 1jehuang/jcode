# `/limit-reset`

Claude commands: /limit-reset

Parity: conditional

The installed registry contains a hidden UI object at byte offset **320244835**. Its symbolic name `$8` resolves to `limit-reset`. It is enabled only by `It()&&(Mze()||MOe())`. Depending on `MOe()`, its hint is `[fable|full|5-hour|weekly]`, and its description says either to use an available reset or reset the five-hour window while still counting toward the weekly limit. The underlying panel and entitlement checks were not executed. See [registry evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json).

Jcode has a related provider-aware workflow at [usage_reset.rs](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/usage_reset.rs:11). Bare `/reset` prepares a read-only review for the active provider, with explicit confirm/cancel forms. This is a meaningful spelling collision: Claude's `/reset` aliases `/clear`, while Claude's limit action is `/limit-reset`. The bounded registry/dispatcher search found no Jcode `/limit-reset` alias.

Import suggestion: expose entitlement availability and the target account before consumption. Keep the review and confirmation behavior. Acceptance should cover unavailable entitlement, canceled review, account switching during review, one successful reset and a failed reset without a false success message. This audit consumed no reset. Confidence is high for the declaration and naming collision, partial for server-side Claude behavior.
