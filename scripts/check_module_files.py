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
    candidates = [base / f"{module}.rs", base / module / "mod.rs"]
    if not enclosing:
        # A file-scope declaration may also sit beside the declaring file.
        candidates += [parent / f"{module}.rs", parent / module / "mod.rs"]
    else:
        for name in enclosing:
            base = base / name
        candidates += [base / f"{module}.rs", base / module / "mod.rs"]
    return any(c.exists() for c in candidates)


def brace_delta(line: str) -> int:
    """Net `{` minus `}` outside string literals and trailing line comments."""
    delta = 0
    in_string = False
    index = 0
    while index < len(line):
        char = line[index]
        if in_string:
            if char == "\\":
                index += 2
                continue
            if char == '"':
                in_string = False
        elif char == '"':
            in_string = True
        elif char == "/" and line[index + 1 : index + 2] == "/":
            break
        elif char == "{":
            delta += 1
        elif char == "}":
            delta -= 1
        index += 1
    return delta


def inline_scopes(lines: list[str]) -> list[tuple[str, ...]]:
    """Enclosing inline module names for each line, outermost first."""
    scopes: list[tuple[str, ...]] = []
    stack: list[tuple[str, int]] = []
    depth = 0
    for line in lines:
        before = depth
        depth += brace_delta(line)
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
