#!/usr/bin/env python3
"""Fail when a `mod` declaration has no corresponding file.

`221159294` broke `master` exactly this way: it declared `mod frame_meter;` and
`mod scroll_profile;` in `jcode-tui/src/main.rs` without committing either
file, leaving a tree that could not be formatted or built.

The underlying cause recurs. `c9ccb4f01` and `96a4a91ed` came from the same
habit of assembling a commit by copying files out of a worktree, which picks up
some files and not their siblings. Those two landed a *reference* without its
definition rather than a `mod` without its file, so this check would not have
caught them; only the compiler can. But the `mod`-without-file variant is the
one that breaks rustfmt too, which makes every other gate in the Format job
unreachable, so it is worth catching in under a second.

Existing gates catch it only slowly or confusingly:

- `cargo fmt --all -- --check` fails, but with `Error writing files: failed to
  resolve mod`, which reads like a formatting problem rather than a missing file.
- `cargo check` reports E0583, but only after a full dependency build.

This runs in a few seconds over the source tree with no compiler, so it can
also serve as a pre-commit/pre-push check.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

# `mod foo;` only. A `mod foo { ... }` block is inline and needs no file, and
# `#[path = "..."]` overrides resolution, so both are handled by the caller
# below rather than by this pattern.
MOD_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;")
# Not line-anchored: `#[cfg(test)] mod tests {` and `impl F { } mod tests {`
# are legal shapes, so the match may sit after an attribute or other code.
MOD_OPEN = re.compile(
    r"(?<![A-Za-z0-9_])(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{"
)
# `mod tests` with the `{` on a following line.
MOD_OPEN_DELAYED = re.compile(
    r"(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)$"
)
PATH_ATTR = re.compile(r'#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]')
# An attribute may be written `# [path = ".."]`; the guard only rejects lines
# whose stripped form is not an attribute at all, such as a `#[path]` sitting
# inside a comment or a string.
ATTRIBUTE_START = re.compile(r"^\s*#\s*\[")


def tracked_rust_files(repo_root: Path) -> list[Path]:
    """Every tracked .rs file, so untracked scratch files never fail the gate."""
    out = subprocess.run(
        ["git", "ls-files", "-z", "*.rs"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    return [repo_root / name for name in out.split("\0") if name]


def resolves(
    source: Path,
    module: str,
    path_override: str | None,
    enclosing: tuple[tuple[str, str | None], ...] = (),
) -> bool:
    """Whether `mod module;` in `source` has a file behind it.

    `enclosing` names the inline `mod x { ... }` blocks whose bodies contain
    this declaration, outermost first, each paired with its `#[path]` override
    when it carries one. Rust puts those names on the module path, so
    `mod rotation;` inside `mod tests { }` in `exec_worker.rs` resolves to
    `exec_worker/tests/rotation.rs`, not `rotation.rs` beside the file. An
    inline `mod` with `#[path = "sub"]` replaces its own name in that path, and
    the outermost one replaces the stem directory too, so `#[path = "sub"]` in
    `foo.rs` puts children in `sub/` beside it rather than in `foo/sub/`.
    """
    parent = source.parent
    if path_override is not None:
        return (parent / path_override).exists()

    base = parent
    if source.name not in ("mod.rs", "lib.rs", "main.rs"):
        base = parent / source.stem
    if enclosing:
        for depth, (name, override) in enumerate(enclosing):
            if override is not None:
                base = (parent if depth == 0 else base) / override
            else:
                base = base / name
        candidates = [base / f"{module}.rs", base / module / "mod.rs"]
    else:
        # A file-scope declaration may also sit beside the declaring file.
        candidates = [
            base / f"{module}.rs",
            base / module / "mod.rs",
            parent / f"{module}.rs",
            parent / module / "mod.rs",
        ]
    return any(c.exists() for c in candidates)


def char_literal_end(line: str, start: int) -> int:
    """Index just past a char literal at `start`, or -1 for a lifetime."""
    index = start + 1
    if line[index : index + 1] == "\\":
        index += 1
        if line[index : index + 1] == "u" and line[index + 1 : index + 2] == "{":
            close = line.find("}", index)
            index = close + 1 if close != -1 else len(line)
        elif line[index : index + 1] == "x":
            index += 3
        else:
            index += 1
        return index + 1 if line[index : index + 1] == "'" else len(line)
    if index + 1 < len(line) and line[index + 1] == "'":
        return index + 2
    return -1


class BraceScanner:
    """Counts `{` and `}` across a Rust file, ignoring literals and comments.

    `feed` also leaves the line's non-literal, non-comment text in
    `self.stripped`, so callers can match declarations without a second
    state machine.
    """

    def __init__(self) -> None:
        self.block_comment = 0
        self.in_string = False
        self.raw_hashes: int | None = None
        self.stripped = ""

    def feed(self, line: str) -> int:
        delta = 0
        kept: list[str] = []
        index = 0
        length = len(line)
        while index < length:
            if self.block_comment:
                if line.startswith("/*", index):
                    self.block_comment += 1
                    index += 2
                elif line.startswith("*/", index):
                    self.block_comment -= 1
                    index += 2
                else:
                    index += 1
                continue
            if self.raw_hashes is not None:
                if line.startswith('"' + "#" * self.raw_hashes, index):
                    index += self.raw_hashes + 1
                    self.raw_hashes = None
                else:
                    index += 1
                continue
            if self.in_string:
                if line[index] == "\\":
                    index += 2
                else:
                    if line[index] == '"':
                        self.in_string = False
                    index += 1
                continue
            char = line[index]
            if line.startswith("//", index):
                break
            if line.startswith("/*", index):
                self.block_comment += 1
                index += 2
                continue
            if char == '"':
                self.in_string = True
                index += 1
                continue
            if char == "b" and line[index + 1 : index + 2] == '"':
                # A plain byte string follows the same escape rules as `"`.
                self.in_string = True
                index += 2
                continue
            if char in ("r", "b"):
                probe = index + 1
                if char == "b" and line[probe : probe + 1] == "r":
                    probe += 1
                hashes = 0
                while line[probe + hashes : probe + hashes + 1] == "#":
                    hashes += 1
                if line[probe + hashes : probe + hashes + 1] == '"':
                    # Only `r".."`, `r#".."#`, `br".."` and `br#".."#` are raw.
                    self.raw_hashes = hashes
                    index = probe + hashes + 1
                    continue
            if char == "'":
                end = char_literal_end(line, index)
                index = end if end != -1 else index + 1
                continue
            kept.append(char)
            if char == "{":
                delta += 1
            elif char == "}":
                delta -= 1
            index += 1
        self.stripped = "".join(kept)
        return delta


def strip_literals_and_comments(lines: list[str]) -> list[str]:
    """Copy of `lines` without string, char-literal, and comment content.

    `MOD_DECL` then cannot see a `mod x;` that only exists inside a multi-line
    block comment or string, and brace counting needs no separate pass.
    """
    scanner = BraceScanner()
    stripped: list[str] = []
    for line in lines:
        scanner.feed(line)
        stripped.append(scanner.stripped)
    return stripped


def armed_path_overrides(lines: list[str], stripped_lines: list[str]) -> list[str | None]:
    """The `#[path]` value in force on each line, or None.

    The attribute sits on the `mod` item, which may be on the next line, and it
    stops applying once any other code line is reached.
    """
    armed: list[str | None] = []
    pending: str | None = None
    for line, bare in zip(lines, stripped_lines):
        attr = PATH_ATTR.search(line) if ATTRIBUTE_START.match(bare) else None
        if attr:
            pending = attr.group(1)
            same_line = (
                MOD_DECL.match(bare)
                or MOD_OPEN.search(bare)
                or MOD_OPEN_DELAYED.fullmatch(bare.strip())
            )
            armed.append(pending if same_line else None)
            if same_line:
                pending = None
            continue
        other = line.strip()
        if other and not other.startswith(("#", "//", "/*", "*")):
            armed.append(pending)
            pending = None
        else:
            armed.append(None)
    return armed


def inline_scopes(
    stripped_lines: list[str], armed_paths: list[str | None] | None = None
) -> list[tuple[tuple[str, str | None], ...]]:
    """Enclosing inline modules for each line, outermost first.

    Takes `strip_literals_and_comments` output; scanning each line twice
    doubles the gate's cost over a 3000-file tree for no benefit. Each entry
    keeps the module name and the `#[path]` override it was opened with, since
    an inline module with a path attribute puts its children under that path.
    """
    if armed_paths is None:
        armed_paths = [None] * len(stripped_lines)
    scopes: list[tuple[tuple[str, str | None], ...]] = []
    stack: list[tuple[str, int, str | None]] = []
    depth = 0
    pending: tuple[str, str | None] | None = None
    for line, armed in zip(stripped_lines, armed_paths):
        # The scope of a `mod` runs until depth falls back to its value just
        # before that mod's own `{`, so a same-line `impl F { } mod tests {`
        # opens at depth 0 and `mod a { mod b {` nests correctly. The stack is
        # updated at each brace rather than once per line: a sibling that opens
        # and closes earlier on the line has already been popped by the time the
        # next `mod` opens, so `mod empty {} mod tests {` records `tests` alone.
        # The attribute belongs to one item. When two `mod` blocks open on the
        # same line, only the first carries the override: `#[path = "sub"]`
        # above `mod empty {} mod tests {` describes `empty`, not `tests`.
        openers: dict[int, tuple[str, str | None]] = {}
        for position, match in enumerate(MOD_OPEN.finditer(line)):
            openers[match.end() - 1] = (match.group(1), armed if position == 0 else None)
        bare = line.strip()
        # A `mod x;` resolves in the scope that encloses its own position. On a
        # line like `mod child; mod tests {` the `tests` block opens after the
        # declaration, so taking the end-of-line scope would look for
        # `tests/child.rs` and miss a real `child.rs` beside the file.
        decl_at = len(line) - len(line.lstrip()) if MOD_DECL.match(bare) else None
        line_scope: tuple[tuple[str, str | None], ...] | None = None
        if pending is not None:
            if bare.startswith("{"):
                openers.setdefault(line.index("{"), pending)
                pending = None
            elif bare:
                pending = None
        for index, char in enumerate(line):
            if index == decl_at and line_scope is None:
                line_scope = tuple((name, override) for name, _, override in stack)
            if char == "{":
                depth += 1
                if index in openers:
                    name, override = openers[index]
                    stack.append((name, depth - 1, override))
            elif char == "}":
                depth -= 1
                while stack and depth <= stack[-1][1]:
                    stack.pop()
        delayed = MOD_OPEN_DELAYED.fullmatch(bare)
        if delayed:
            pending = (delayed.group(1), armed)
        if line_scope is None:
            line_scope = tuple((name, override) for name, _, override in stack)
        scopes.append(line_scope)
    return scopes


def repo_root_from_git() -> Path:
    """Resolve the repo from git rather than from this file's location, so the
    script works when copied elsewhere (e.g. into a hook directory)."""
    out = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    return Path(out)


def main() -> int:
    repo_root = repo_root_from_git()
    missing: list[str] = []

    for source in tracked_rust_files(repo_root):
        try:
            raw_text = source.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        lines = raw_text.splitlines()

        pending_path: str | None = None
        if "mod" not in raw_text:
            # Most files declare no modules; skip them before the costly pass.
            continue
        stripped = strip_literals_and_comments(lines)
        armed = armed_path_overrides(lines, stripped)
        scopes = inline_scopes(stripped, armed)
        for line, bare, enclosing in zip(lines, stripped, scopes):
            # The string content must come from the raw line, but a `#[path]`
            # inside a comment or string has an empty or non-attribute stripped
            # form and must not arm `pending_path`.
            attr = (
                PATH_ATTR.search(line)
                if ATTRIBUTE_START.match(bare)
                else None
            )
            if attr:
                pending_path = attr.group(1)
                continue

            decl = MOD_DECL.match(bare)
            if not decl:
                # Any other non-blank, non-attribute line ends the attribute's
                # scope, so a `#[path]` cannot leak onto an unrelated `mod`.
                other = line.strip()
                if other and not other.startswith(("#", "//", "/*", "*")):
                    pending_path = None
                continue

            module = decl.group(1)
            if not resolves(source, module, pending_path, enclosing):
                rel = source.relative_to(repo_root)
                missing.append(f"{rel}: mod {module}; has no file")
            pending_path = None

    if missing:
        print("Module declarations without files:")
        for entry in sorted(missing):
            print(f"  - {entry}")
        print(
            "\nThis tree cannot be formatted or compiled. The usual cause is a "
            "commit that\npicked up a file declaring the module but not the "
            "module's own file."
        )
        return 1

    print("Module declarations OK: every `mod x;` resolves to a file")
    return 0


if __name__ == "__main__":
    sys.exit(main())
