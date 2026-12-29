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


def tracked_cargo_manifests(repo_root: Path) -> list[Path]:
    """Every tracked Cargo.toml, so declared target paths can be honoured.

    Returns an empty list outside a git work tree so the gate still runs in a
    plain directory; crate-root detection then falls back to its layout rules.
    """
    try:
        out = subprocess.run(
            ["git", "ls-files", "-z"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return []
    return [
        repo_root / name
        for name in out.split("\0")
        if name == "Cargo.toml" or name.endswith("/Cargo.toml")
    ]


TARGET_HEADER = re.compile(r"^\s*\[\[\s*(?:bin|test|example|bench)\s*\]\]")
SECTION_HEADER = re.compile(r"^\s*\[")
MANIFEST_PATH = re.compile(r'^\s*path\s*=\s*"([^"]+)"')


def declared_target_roots(repo_root: Path) -> set[Path]:
    """Targets whose source file Cargo.toml names explicitly.

    `[[bin]] path = "tools/cli.rs"` makes that file a crate root even though it
    sits nowhere near `src/bin/`, and a crate root's `mod x;` children live
    beside it rather than in a directory named after it.
    """
    roots: set[Path] = set()
    for manifest in tracked_cargo_manifests(repo_root):
        try:
            text = manifest.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        declared = False
        for line in text.splitlines():
            if SECTION_HEADER.match(line):
                declared = bool(TARGET_HEADER.match(line))
                continue
            if not declared:
                continue
            match = MANIFEST_PATH.match(line)
            if match:
                roots.add(manifest.parent / match.group(1))
    return roots


def is_crate_root(source: Path, declared: set[Path]) -> bool:
    """Whether `source` is a crate root rather than a module file.

    Rust resolves `mod x;` in a crate root to `x.rs` beside the root, and in a
    module file to `stem/x.rs`. `main.rs`, `lib.rs` and `mod.rs` are always
    roots; a file directly in a package's `tests/`, `examples/`, `benches/` or
    `bin/` directory is one too, as is anything Cargo.toml declares. Those
    directories nested deeper inside a crate are ordinary module directories.
    """
    if source in declared:
        return True
    if source.name in ("mod.rs", "lib.rs", "main.rs"):
        return True
    container = source.parent
    # `src/bin` is Cargo's auto-discovered binary directory. Any other `bin` is
    # an ordinary module directory, so a file like `src/tools/bin/helper.rs`
    # keeps the stem and its children live in `helper/`.
    if container.name == "bin" and container.parent.name == "src":
        return (container.parent.parent / "Cargo.toml").is_file()
    if container.name in ("tests", "examples", "benches"):
        return (container.parent / "Cargo.toml").is_file()
    return False


def resolves(
    source: Path,
    module: str,
    path_override: str | None,
    enclosing: tuple[tuple[str, str | None], ...] = (),
    declared: set[Path] = frozenset(),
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

    base = parent if is_crate_root(source, declared) else parent / source.stem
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
        self.masked = ""

    def feed(self, line: str) -> int:
        delta = 0
        kept: list[str] = []
        masked: list[str] = [" "] * len(line)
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
            masked[index] = char
            if char == "{":
                delta += 1
            elif char == "}":
                delta -= 1
            index += 1
        self.stripped = "".join(kept)
        self.masked = "".join(masked)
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


def mask_literals_and_comments(lines: list[str]) -> list[str]:
    """Same length as `lines`, with literal and comment characters blanked.

    Unlike `strip_literals_and_comments` the columns line up with the raw text,
    so a match found here has the same index it would have on the raw line. The
    scanner still keeps `#[path]` inside a comment or string out of reach.
    """
    scanner = BraceScanner()
    masked: list[str] = []
    for line in lines:
        scanner.feed(line)
        masked.append(scanner.masked)
    return masked


def blank_attributes(text: str) -> str:
    """`text` with every `#[...]` attribute replaced by spaces, nesting aware."""
    out = list(text)
    index = 0
    while index < len(text) - 1:
        if text[index] == "#" and text[index + 1] == "[":
            depth = 0
            cursor = index + 1
            while cursor < len(text):
                if text[cursor] == "[":
                    depth += 1
                elif text[cursor] == "]":
                    depth -= 1
                    if depth == 0:
                        break
                cursor += 1
            for blank in range(index, min(cursor + 1, len(text))):
                out[blank] = " "
            index = cursor + 1
            continue
        index += 1
    return "".join(out)


def armed_overrides(
    raw_lines: list[str], masked_lines: list[str]
) -> list[dict[int, str]]:
    """Which `#[path]` value belongs to which `mod` item, per line.

    `masked_lines` is `mask_literals_and_comments` output, column-aligned with
    the raw text but with string, char-literal and comment characters blanked.
    An attribute is taken from the raw line only where the mask still shows a
    `#` at that column, so a `#[path]` inside a comment or string arms nothing.

    Each entry maps the char index of an inline module's `{`, or of a `mod x;`
    declaration, to the path override that item carries. An attribute arms the
    next item only, so `#[path = "sub"] mod empty {} #[path = "a"] mod tests {`
    gives each block its own path while a single attribute above
    `mod empty {} mod tests {` reaches `empty` alone.
    """
    per_line: list[dict[int, str]] = []
    pending: str | None = None
    for raw, line in zip(raw_lines, masked_lines):
        overrides: dict[int, str] = {}
        attrs = [
            match
            for match in PATH_ATTR.finditer(raw)
            if match.start() < len(line) and line[match.start()] == "#"
        ]
        items: list[tuple[int, int, int | None]] = [
            (match.start(), match.end(), match.end() - 1)
            for match in MOD_OPEN.finditer(line)
        ]
        trimmed = line.strip()
        if MOD_DECL.match(trimmed) or MOD_OPEN_DELAYED.fullmatch(trimmed):
            items.append(
                (len(line) - len(line.lstrip()), len(line.rstrip()), None)
            )
        items.sort()
        index = 0
        for start, _end, brace in items:
            while index < len(attrs) and attrs[index].end() <= start:
                pending = attrs[index].group(1)
                index += 1
            if pending is not None:
                overrides[start if brace is None else brace] = pending
                pending = None
        while index < len(attrs):
            pending = attrs[index].group(1)
            index += 1
        # Any other code on the line stops a pending attribute from reaching a
        # later item, but another attribute does not: `#[path = "sub"]` above
        # `#[cfg(test)]` above `mod tests {` still describes `tests`.
        leftover = line
        for match in attrs:
            leftover = (
                leftover[: match.start()]
                + " " * (match.end() - match.start())
                + leftover[match.end() :]
            )
        for start, end, _brace in items:
            leftover = leftover[:start] + " " * (end - start) + leftover[end:]
        if blank_attributes(leftover).strip():
            pending = None
        per_line.append(overrides)
    return per_line


def inline_scopes(
    aligned_lines: list[str], overrides: list[dict[int, str]] | None = None
) -> list[tuple[tuple[str, str | None], ...]]:
    """Enclosing inline modules for each line, outermost first.

    Takes `mask_literals_and_comments` output: literal and comment characters
    are blanked but columns match the raw text, which is what lets the override
    keys computed there line up with the braces scanned here. Each entry keeps
    the module name and the `#[path]` override it was opened with, since an
    inline module with a path attribute puts its children under that path.
    """
    if overrides is None:
        overrides = [{} for _ in aligned_lines]
    scopes: list[tuple[tuple[str, str | None], ...]] = []
    stack: list[tuple[str, int, str | None]] = []
    depth = 0
    pending: tuple[str, str | None] | None = None
    for line, armed in zip(aligned_lines, overrides):
        # The scope of a `mod` runs until depth falls back to its value just
        # before that mod's own `{`, so a same-line `impl F { } mod tests {`
        # opens at depth 0 and `mod a { mod b {` nests correctly. The stack is
        # updated at each brace rather than once per line: a sibling that opens
        # and closes earlier on the line has already been popped by the time the
        # next `mod` opens, so `mod empty {} mod tests {` records `tests` alone.
        openers: dict[int, tuple[str, str | None]] = {
            match.end() - 1: (match.group(1), armed.get(match.end() - 1))
            for match in MOD_OPEN.finditer(line)
        }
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
            pending = (
                delayed.group(1),
                armed.get(len(line) - len(line.lstrip())),
            )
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
    declared_roots = declared_target_roots(repo_root)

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
        masked = mask_literals_and_comments(lines)
        overrides = armed_overrides(lines, masked)
        scopes = inline_scopes(masked, overrides)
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
            if not resolves(source, module, pending_path, enclosing, declared_roots):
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
