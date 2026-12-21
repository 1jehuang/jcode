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

This runs in well under a second over the source tree with no compiler, so it
can also serve as a pre-commit/pre-push check.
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
MOD_OPEN = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{")
PATH_ATTR = re.compile(r'#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]')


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
    enclosing: tuple[str, ...] = (),
) -> bool:
    """Whether `mod module;` in `source` has a file behind it.

    `enclosing` names the inline `mod x { ... }` blocks whose bodies contain
    this declaration, outermost first. Rust puts those names on the module path,
    so `mod rotation;` inside `mod tests { }` in `exec_worker.rs` resolves to
    `exec_worker/tests/rotation.rs`, not `rotation.rs` beside the file.
    """
    parent = source.parent
    if path_override is not None:
        return (parent / path_override).exists()

    base = parent
    if source.name not in ("mod.rs", "lib.rs", "main.rs"):
        base = parent / source.stem
    if enclosing:
        for name in enclosing:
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
    """Counts `{` and `}` across a Rust file, ignoring literals and comments."""

    def __init__(self) -> None:
        self.block_comment = 0
        self.in_string = False
        self.raw_hashes: int | None = None

    def feed(self, line: str) -> int:
        delta = 0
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
            if char == "{":
                delta += 1
            elif char == "}":
                delta -= 1
            index += 1
        return delta


def inline_scopes(lines: list[str]) -> list[tuple[str, ...]]:
    """Enclosing inline module names for each line, outermost first."""
    scopes: list[tuple[str, ...]] = []
    stack: list[tuple[str, int]] = []
    scanner = BraceScanner()
    depth = 0
    for line in lines:
        before = depth
        depth += scanner.feed(line)
        opened = MOD_OPEN.match(line)
        if opened and depth > before:
            stack.append((opened.group(1), before))
        while stack and depth <= stack[-1][1]:
            stack.pop()
        scopes.append(tuple(name for name, _ in stack))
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
            lines = source.read_text(encoding="utf-8").splitlines()
        except (OSError, UnicodeDecodeError):
            continue

        pending_path: str | None = None
        scopes = inline_scopes(lines)
        for line, enclosing in zip(lines, scopes):
            attr = PATH_ATTR.search(line)
            if attr:
                pending_path = attr.group(1)
                continue

            decl = MOD_DECL.match(line)
            if not decl:
                # Any other non-blank, non-attribute line ends the attribute's
                # scope, so a `#[path]` cannot leak onto an unrelated `mod`.
                stripped = line.strip()
                if stripped and not stripped.startswith(("#", "//", "/*", "*")):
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
