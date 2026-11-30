# `/feedback`

Claude commands: /feedback
Parity: partial

Claude opens a consent-based reporting dialog. With an argument it starts a new report. With no argument, sessions supporting Claude-drafted feedback open a drafts queue where the user can inspect, edit, send, or discard drafts. Sending rules match `/bug`: first-party authenticated reports go to Anthropic, other cases produce a local archive. The 2.1.332 changelog changes terminal draft dialogs to default to Not now and separates report-only from report-with-transcript choices.

Jcode's [feedback handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3509) requires text, calls telemetry `record_feedback`, and says it recorded feedback. [Telemetry implementation](/Users/siavash/Projects/jcode/crates/jcode-telemetry-core/src/lib.rs:806) returns immediately when telemetry is disabled, requires an ID, sanitizes text, and builds an event. The command's success message does not establish delivery, and there is no draft/attachment consent dialog on this path.

Parity is **partial**. Add a reviewable report draft, explicit attachment selection, and truthful states for queued, locally saved, disabled, and sent feedback. Keep submission separate from draft creation. A useful first fix is avoiding an unconditional recorded-success message when telemetry intentionally drops the request.

Acceptance should test no-argument draft behavior, telemetry disabled, sanitized-empty text, consent cancellation, transcript exclusion, local archive fallback, and send failure. Use a fake sink. This audit sent no feedback.

Confidence is high for source-visible behavior and documented consent flow, not network delivery. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [feedback tool behavior](https://code.claude.com/docs/en/tools-reference#sendfeedback-tool-behavior), [2.1.332 feedback defaults](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
