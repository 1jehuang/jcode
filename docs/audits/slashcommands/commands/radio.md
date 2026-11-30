# `/radio`

Claude commands: /radio
Parity: missing

Claude opens Claude FM lo-fi radio in a browser, or prints the stream URL when no browser is available. The documented behavior is an external media convenience, not audio playback inside the CLI.

Jcode has browser/path opening infrastructure, used by [transcript opening](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1538), but no `/radio` handler in the examined registry/dispatcher. Having an opener does not establish the radio endpoint or a supported stream service.

Parity is **missing**. This is optional and low priority. If added, use a documented public URL, show the link when opening fails, and keep it independent of model context and session state.

Acceptance should mock the opener, test no-browser and SSH fallbacks, and confirm that no model request or session mutation occurs. Do not start audio as part of an audit probe. No radio page was opened here.

Confidence is high for the documented contract and bounded absence, limited for current service reachability. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
