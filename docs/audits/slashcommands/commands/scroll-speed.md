# `/scroll-speed`

Claude commands: /scroll-speed
Parity: missing

Claude offers interactive mouse-wheel speed adjustment only in fullscreen rendering and excludes the JetBrains IDE terminal. A global terminal preference is a different scope.

Jcode's [navigation implementation](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/navigation.rs:403) works with rendered visual rows, but the examined [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:1) and dispatcher contain no `/scroll-speed` command. This bounded finding does not claim that all scrolling parameters are unconfigurable.

Parity is **missing** at the command level. Add a client-local setting for wheel rows or acceleration with a preview, sensible bounds, and a reset option. Avoid changing remote session settings for a local input preference.

Acceptance should compare slow and fast wheel events, wrapped messages, resize, touchpad bursts, and terminals with different event encodings. Invalid values must not leave the viewport stuck or lose its anchor. No mouse preference was changed here.

Confidence is high for official gates and bounded absence, medium for the full input mechanism. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [mouse-wheel scrolling](https://code.claude.com/docs/en/fullscreen#mouse-wheel-scrolling), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
