# `/release-notes`

Claude commands: /release-notes
Parity: different-name, partial

Claude opens a changelog version picker. A selected version or all versions is displayed in the transcript without entering model conversation context.

Jcode's [changelog branch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1780) calls its changelog display helper. This establishes a related `/changelog` route, not a version-picker or model-context exclusion guarantee. The examined registry has no `/release-notes` alias.

Parity is **different-name/partial**. Add the alias and, if useful, version selection over the existing changelog data. Preserve a presentation-only boundary so reading notes does not inflate model context.

Acceptance should select current/older/all versions, handle missing notes, and compare provider-message counts before and after display. Links and narrow-width rendering should remain usable. No runtime notes view was opened here.

Confidence is high for the local branch and documented contract, medium for helper details not exercised. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
