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

RAW_STRING = re.compile(r'(?:br|cr|r)(#*)"')
CHAR_LITERAL = re.compile(r"'(?:\\.|[^\\'])'")
IDENT = re.compile(r"(?:r#)?[A-Za-z_][A-Za-z0-9_]*")
DELIMITERS = {"(": ")", "[": "]", "{": "}"}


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


def rust_tokens(text: str):
    """Yield `(kind, value)` tokens while skipping comments and literals."""
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch.isspace():
            i += 1
            continue
        if text.startswith("//", i):
            end = text.find("\n", i)
            i = n if end < 0 else end + 1
            continue
        if text.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth += 1
                    i += 2
                elif text.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        raw = RAW_STRING.match(text, i)
        if raw:
            hashes = raw.group(1)
            start = raw.end()
            end = text.find(f'"{hashes}', start)
            if end < 0:
                yield ("string", text[start:])
                return
            yield ("string", text[start:end])
            i = end + len(hashes) + 1
            continue
        if ch == '"' or (ch in ("b", "c") and i + 1 < n and text[i + 1] == '"'):
            if ch != '"':
                i += 1
            i += 1
            start = i
            while i < n:
                if text[i] == "\\":
                    i += 2
                elif text[i] == '"':
                    yield ("string", text[start:i])
                    i += 1
                    break
                else:
                    i += 1
            continue
        if ch == "'":
            char = CHAR_LITERAL.match(text, i)
            if char:
                i = char.end()
                continue
        ident = IDENT.match(text, i)
        if ident:
            yield ("ident", ident.group(0))
            i = ident.end()
            continue
        yield ("punct", ch)
        i += 1


def module_file_name(name: str) -> str:
    return name[2:] if name.startswith("r#") else name


def skip_delimited(tokens: list[tuple[str, str]], open_index: int) -> int:
    open_punct = tokens[open_index][1]
    close_punct = DELIMITERS[open_punct]
    depth = 1
    index = open_index + 1
    while index < len(tokens) and depth:
        if tokens[index] == ("punct", open_punct):
            depth += 1
        elif tokens[index] == ("punct", close_punct):
            depth -= 1
        index += 1
    return index


def resolves(
    source: Path,
    module: str,
    path_override: str | None,
    inline_dirs: tuple[Path, ...] = (),
) -> bool:
    """Whether `mod module;` in `source` has a file behind it."""
    parent = source.parent
    is_root = source.name in ("mod.rs", "lib.rs", "main.rs")
    module = module_file_name(module)

    if inline_dirs:
        base = inline_dirs[-1]
        if path_override is not None:
            return (base / path_override).exists()
        return any(
            candidate.exists()
            for candidate in (base / f"{module}.rs", base / module / "mod.rs")
        )

    if path_override is not None:
        return (parent / path_override).exists()

    # `foo.rs` beside the declaring file, or `foo/mod.rs`. For a non-mod.rs
    # parent, Rust also looks in a directory named after the parent module.
    candidates = [parent / f"{module}.rs", parent / module / "mod.rs"]
    if not is_root:
        stem = source.stem
        candidates += [
            parent / stem / f"{module}.rs",
            parent / stem / module / "mod.rs",
        ]
    return any(c.exists() for c in candidates)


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


def missing_modules_in_source(source: Path, repo_root: Path) -> list[str]:
    try:
        text = source.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return []

    tokens = list(rust_tokens(text))
    missing: list[str] = []
    inline_modules: list[tuple[Path, int]] = []
    brace_depth = 0
    pending_path: str | None = None
    i = 0
    while i < len(tokens):
        kind, value = tokens[i]

        if (
            kind == "ident"
            and value in ("macro_rules", "macro")
            and i + 1 < len(tokens)
            and tokens[i + 1] == ("punct", "!")
        ):
            j = i + 2
            if value == "macro_rules" and j < len(tokens) and tokens[j][0] == "ident":
                j += 1
            if j < len(tokens) and tokens[j][0] == "punct" and tokens[j][1] in DELIMITERS:
                i = skip_delimited(tokens, j)
            else:
                i = j
            pending_path = None
            continue

        if (
            kind == "ident"
            and i + 2 < len(tokens)
            and tokens[i + 1] == ("punct", "!")
            and tokens[i + 2][0] == "punct"
            and tokens[i + 2][1] in DELIMITERS
        ):
            i = skip_delimited(tokens, i + 2)
            pending_path = None
            continue

        if kind == "punct" and value == "#" and i + 1 < len(tokens) and tokens[i + 1] == (
            "punct",
            "[",
        ):
            bracket_depth = 1
            path_value: str | None = None
            j = i + 2
            while j < len(tokens) and bracket_depth:
                if tokens[j] == ("punct", "["):
                    bracket_depth += 1
                elif tokens[j] == ("punct", "]"):
                    bracket_depth -= 1
                elif (
                    bracket_depth == 1
                    and tokens[j] == ("ident", "path")
                    and j + 2 < len(tokens)
                    and tokens[j + 1] == ("punct", "=")
                    and tokens[j + 2][0] == "string"
                ):
                    path_value = tokens[j + 2][1]
                j += 1
            if path_value is not None:
                pending_path = path_value
            i = j
            continue

        if kind == "ident" and value == "pub":
            i += 1
            if i < len(tokens) and tokens[i] == ("punct", "("):
                visibility_depth = 1
                i += 1
                while i < len(tokens) and visibility_depth:
                    if tokens[i] == ("punct", "("):
                        visibility_depth += 1
                    elif tokens[i] == ("punct", ")"):
                        visibility_depth -= 1
                    i += 1
            continue

        if kind == "ident" and value == "mod" and i + 1 < len(tokens):
            next_kind, name = tokens[i + 1]
            if next_kind == "ident" and i + 2 < len(tokens):
                separator = tokens[i + 2]
                if separator == ("punct", ";"):
                    inline_dirs = tuple(directory for directory, _ in inline_modules)
                    if not resolves(source, name, pending_path, inline_dirs):
                        rel = source.relative_to(repo_root)
                        missing.append(f"{rel}: mod {name}; has no file")
                    pending_path = None
                    i += 3
                    continue
                if separator == ("punct", "{"):
                    parent = source.parent
                    base = (
                        parent
                        if source.name in ("mod.rs", "lib.rs", "main.rs")
                        else parent / source.stem
                    )
                    current = inline_modules[-1][0] if inline_modules else base
                    directory = current / (
                        pending_path
                        if pending_path is not None
                        else module_file_name(name)
                    )
                    brace_depth += 1
                    inline_modules.append((directory, brace_depth))
                    pending_path = None
                    i += 3
                    continue

        if kind == "punct" and value == "{":
            brace_depth += 1
        elif kind == "punct" and value == "}":
            brace_depth -= 1
            while inline_modules and brace_depth < inline_modules[-1][1]:
                inline_modules.pop()
        pending_path = None
        i += 1

    return missing


def main() -> int:
    repo_root = repo_root_from_git()
    missing: list[str] = []

    for source in tracked_rust_files(repo_root):
        missing.extend(missing_modules_in_source(source, repo_root))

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
