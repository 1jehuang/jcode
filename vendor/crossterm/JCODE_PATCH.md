# Jcode's crossterm 0.29.0 patch

This directory contains the MIT-licensed crossterm 0.29.0 crate sources from
crates.io. The upstream license is in `LICENSE`. Only library sources are
vendored, so example targets and their unused async-std/futures-timer development
dependencies are omitted from the normalized upstream manifest.

## Why this patch exists

Upstream's Unix readers pass `more = false` to the parser after a short TTY
read. If the last byte is ESC, that immediately becomes an Escape key event.
A subsequent read containing `[<65;36;56M` or `[105;1:3u` then becomes ordinary
text instead of a mouse or kitty keyboard report. In Jcode, the false Escape
can clear the current draft before the remaining bytes are inserted.

Do not fix this by deleting suspicious text from drafts. That loses legitimate
input and cannot undo the Escape shortcut, nor preserve the original mouse or
keyboard event.

## Local changes

- `src/event/source/unix/parser.rs` shares the original byte buffering between
  the mio and use-dev-tty readers. A trailing ESC is held for at most 50 ms
  while awaiting continuation bytes. Complete sequences retain upstream
  decoding, including modifiers, mouse coordinates, key release, and paste.
- Both Unix readers clamp their readiness wait to the pending Escape deadline.
  `poll(Duration::ZERO)` stays nonblocking. Genuine Escape is emitted once
  after the ambiguity window, without requiring another key to wake the reader.
- Short reads return to readiness polling instead of performing a potentially
  blocking second read while a lone Escape is pending.
- Windows input decoding is unchanged.
- Unit tests cover every split point in the reported sequences, ordinary
  navigation/Alt input, standalone Escape, long drafts, and bytewise paste.
  Fresh-process PTY tests exercise actual synchronous and asynchronous readers.

An isolated Escape followed by another byte within 50 ms is inherently
ambiguous in legacy terminal encoding. This is the standard bounded Escape
tradeoff, not a delay applied to ordinary typing or complete reports. Slow
links that separate ESC from its continuation by more than 50 ms remain outside
this recovery window.

## Verification

```sh
cargo test -p crossterm --features event-stream --lib --test fragmented_input
cargo test -p crossterm --features event-stream,use-dev-tty --lib --test fragmented_input
cargo check -p jcode-tui --locked
```

CI runs both regression commands on Linux and macOS. The workspace patch applies
to all crossterm consumers, including ratatui and Jcode's synchronous burst drain.
Remove this fork when an upstream release provides equivalent byte-boundary
handling and passes these regression tests.
