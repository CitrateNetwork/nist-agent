#!/usr/bin/env python3
"""Rule 5 enforcer: zero `.unwrap()` calls in production Rust code.

Default behavior (Rust):
  - Searches for `.unwrap()` calls under `src/` and `core/` directories
    project-wide (excluding `tests/`, `**/test_*.rs`, `**/*_test.rs`,
    `target/`).
  - Distinguishes `.unwrap()` from `.unwrap_or(...)`, `.unwrap_or_else(...)`,
    `.unwrap_or_default()` — only the bare form is a violation.
  - Matches on source with comments and literals blanked, and skips
    exactly the span of each `#[cfg(test)] mod` item (inline body or
    external `mod name;`); everything after it is scanned.

Adapter friendly:
  - The list of language adapters is read from `.agentile/coverage/
    baseline.json` under `unwraps.adapters` (a list of language names),
    or defaults to `["rust"]`.
  - Each adapter is a function below; non-default languages can be added
    by extending `ADAPTERS`.

Exit codes:
  0 — no violations
  1 — violations found; lists file:line for each
  2 — usage error

Flags:
  --files <path>...   Only check these files (used by tripwires.yml to
                      scope checks to changed files in a PR).

For the skeleton, this script is intentionally regex-based rather than
AST-based. AST checks are stronger but require a compiled language
toolchain in CI; regex catches the common cases and runs on any
substrate. The Semgrep rule `no-unwrap-in-prod.yaml` ships alongside
this script for projects that want AST-grade enforcement.
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "index"))
from _common import find_project_root  # type: ignore  # noqa: E402

PROJECT_ROOT = find_project_root()

# Catches `.unwrap()` but NOT `.unwrap_or(...)`, `.unwrap_or_default()`,
# `.unwrap_or_else(...)`, `.unwrap_err()`. The trailing `(` and absence
# of `_` after `unwrap` is what distinguishes the bare form.
RUST_UNWRAP_RE = re.compile(r"\.unwrap\s*\(")

# `crates` covers this repo's Cargo-workspace layout (`crates/*/src`); the
# others are kept for single-crate layouts.
RUST_PROD_DIRS = ["crates", "src", "core", "node", "wallet", "cli", "faucet"]
RUST_EXCLUDE_PATTERNS = [
    re.compile(r"(?:^|/)tests/"),
    re.compile(r"(?:^|/)target/"),
    re.compile(r"(?:^|/)benches/"),
    re.compile(r"test_[^/]+\.rs$"),
    re.compile(r"_test\.rs$"),
    re.compile(r"_tests\.rs$"),
]


def is_excluded_rust(rel: str) -> bool:
    return any(p.search(rel) for p in RUST_EXCLUDE_PATTERNS)


ALLOW_PRAGMA = "// allow-unwrap:"


def has_allow_pragma(
    text: str, line_start: int, line_end: int, comments: list[tuple[int, int]]
) -> bool:
    """Explicit pragma for a justified exception: a `// allow-unwrap: <reason>`
    line comment on the same line. It counts only when it is a real comment
    (from `mask_rust`'s comment spans), never the same text inside a string
    literal. The reason is required but not parsed here; code review
    enforces.

    There is deliberately no "`#[cfg(test)]` on the line above" exemption:
    that attribute gates only the item it is attached to, so a line-based
    exemption would also cover production code after that item. Test code
    lives in `#[cfg(test)] mod` items (excluded by span), in `tests/`, or
    carries this pragma.
    """
    return any(
        line_start <= cs < line_end and text.startswith(ALLOW_PRAGMA, cs)
        for cs, _ in comments
    )


def _is_ident_char(c: str) -> bool:
    return c.isalnum() or c == "_"


def _starts_raw_prefix(text: str, i: int) -> bool:
    """True when the `r` at `i` begins a raw-string prefix (`r`, `br`,
    `cr`) rather than ending an identifier such as `bar`."""
    k = i - 1
    if k >= 0 and text[k] in "bc":
        k -= 1
    return k < 0 or not _is_ident_char(text[k])


def mask_rust(text: str, comments: list[tuple[int, int]] | None = None) -> str:
    """Return `text` with comments, string literals and char literals
    replaced by spaces, keeping every newline (so line numbers and the
    line count are unchanged). Only code tokens such as braces, `mod`
    and attributes survive, which is what test-module detection needs.

    Handles `//` and nested `/* */` comments, `"..."` (with escapes,
    multi-line), raw strings `r"..."` / `r#"..."#` (and `b`/`c`
    prefixes, which are identifier characters before the quote), char
    literals (`'{'`, `'\\''`, `'\\u{7b}'`) versus lifetimes (`'a`).

    When `comments` is given, the half-open span of every comment is
    appended to it.
    """
    out = list(text)
    n = len(text)
    i = 0

    def blank(a: int, b: int) -> None:
        for k in range(a, min(b, n)):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if c == "/" and nxt == "/":
            j = text.find("\n", i)
            j = n if j == -1 else j
            if comments is not None:
                comments.append((i, j))
            blank(i, j)
            i = j
        elif c == "/" and nxt == "*":
            depth, j = 1, i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            if comments is not None:
                comments.append((i, j))
            blank(i, j)
            i = j
        elif c == "r" and nxt in ('"', "#") and _starts_raw_prefix(text, i):
            j = i + 1
            hashes = 0
            while j < n and text[j] == "#":
                hashes, j = hashes + 1, j + 1
            if j < n and text[j] == '"':
                close = '"' + "#" * hashes
                end = text.find(close, j + 1)
                end = n if end == -1 else end + len(close)
                blank(i, end)
                i = end
            else:
                i += 1  # `r#ident` raw identifier, or plain `r`
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            blank(i, j + 1)
            i = j + 1
        elif c == "'":
            if nxt == "\\":
                j = i + 1  # at the backslash: skip each escape pair
                while j < n and text[j] != "'" and text[j] != "\n":
                    j += 2 if text[j] == "\\" else 1
                blank(i, j + 1)
                i = j + 1
            elif i + 2 < n and text[i + 2] == "'" and nxt != "\n":
                blank(i, i + 3)
                i += 3
            else:
                i += 1  # lifetime or label
        else:
            i += 1
    return "".join(out)


# A test module is `#[cfg(test)]` on its own line, optionally followed by
# more attribute lines, then `mod <name>`: either an inline
# `mod <name> { ... }` or an external `mod <name>;` declaration.
RUST_TEST_MOD_RE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)")
RUST_EXTERNAL_MOD_RE = re.compile(
    r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;"
)
RUST_PATH_ATTR_RE = re.compile(r"#\[\s*path\b")


def test_module_line(lines: list[str], i: int) -> int | None:
    """If masked line `i` is `#[cfg(test)]` and, after any further
    attribute lines, a `mod <name>` line follows, return that line's index."""
    if lines[i].strip() != "#[cfg(test)]":
        return None
    j = i + 1
    while j < len(lines):
        t = lines[j].strip()
        if t.startswith("#[") and t.endswith("]"):
            j += 1
            continue
        return j if RUST_TEST_MOD_RE.match(lines[j]) else None
    return None


def test_module_spans(code: str) -> list[tuple[int, int]]:
    """Half-open character spans of `code` covered by `#[cfg(test)] mod`
    items: from the attribute through the matching `}` of an inline
    module, or through the `;` of an external declaration.

    Only the module itself is excluded. Anything after the closing
    delimiter, including the rest of that line, is production code and
    is scanned. `code` must be masked (`mask_rust`) so braces and
    semicolons in literals and comments are not counted.
    """
    spans: list[tuple[int, int]] = []
    lines = code.split("\n")
    offsets = [0]
    for ln in lines:
        offsets.append(offsets[-1] + len(ln) + 1)
    i = 0
    while i < len(lines):
        k = test_module_line(lines, i)
        if k is None:
            i += 1
            continue
        start = offsets[i]
        m = RUST_TEST_MOD_RE.match(lines[k])
        assert m is not None
        j = offsets[k] + m.end()
        end = len(code)  # an unclosed module runs to end of file
        depth = 0
        while j < len(code):
            ch = code[j]
            if depth == 0 and ch == ";":
                end = j + 1  # external `mod name;`
                break
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    end = j + 1
                    break
            j += 1
        spans.append((start, end))
        # Resume on the line holding the closing delimiter so a test
        # module starting right after it is still recognised.
        i = max(k + 1, code.count("\n", 0, end))
    return spans


def _inside_checkout(path: Path) -> bool:
    try:
        path.resolve().relative_to(PROJECT_ROOT.resolve())
    except (OSError, ValueError):
        return False
    return True


def _masked_source(path: Path, cache: dict[Path, str | None]) -> str | None:
    """Masked text of a Rust file inside the checkout, or None."""
    if path not in cache:
        text = None
        if path.is_file() and _inside_checkout(path):
            try:
                text = mask_rust(path.read_text(encoding="utf-8", errors="replace"))
            except OSError:
                text = None
        cache[path] = text
    return cache[path]


def _top_level_external_mods(code: str) -> dict[str, list[bool]]:
    """`mod <name>;` declarations at brace depth 0 of a masked file,
    mapped to whether each one is `#[cfg(test)]`-gated."""
    spans = test_module_spans(code)
    depth_at = []
    depth = 0
    for ch in code:
        depth_at.append(depth)
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
    out: dict[str, list[bool]] = {}
    for m in RUST_EXTERNAL_MOD_RE.finditer(code):
        pos = m.start(1)
        if depth_at[pos] != 0:
            continue
        gated = any(s <= pos < e for s, e in spans)
        out.setdefault(m.group(1), []).append(gated)
    return out


def path_attr_targets(files: list[Path]) -> set[Path]:
    """Files named by a `#[path = "..."]` attribute in any scanned file.
    They are always treated as production (never excluded as a test
    module file), since the attribute can reuse a test file in a
    production module."""
    targets: set[Path] = set()
    for f in files:
        if not _inside_checkout(f):
            continue
        try:
            text = f.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        code = mask_rust(text)
        for m in RUST_PATH_ATTR_RE.finditer(code):
            # The masked code blanks the string literal, so read the value
            # from the raw text at the same offsets: `= "<path>"`.
            v = re.match(r'\s*=\s*"([^"]*)"', text[m.end():])
            if v:
                targets.add((f.parent / v.group(1)).resolve())
    return targets


def is_test_module_file(
    path: Path,
    cache: dict[Path, str | None],
    path_targets: set[Path],
    depth: int = 0,
) -> bool:
    """True when `path` is the file of a module that exists only in the
    test build. Every candidate parent (lib.rs, main.rs, mod.rs, <dir>.rs)
    that declares `mod <name>;` must agree: each of its top-level
    declarations is `#[cfg(test)]`-gated, or the parent is itself a test
    module file. One production declaration anywhere (for example a
    binary's main.rs next to a test-only declaration in lib.rs) makes the
    file production. Files reused through `#[path]` are never test-only.
    Anything not recognised is scanned.
    """
    if depth > 32 or path.resolve() in path_targets:
        return False
    if path.name == "mod.rs":
        name, base = path.parent.name, path.parent.parent
    else:
        name, base = path.stem, path.parent
    parents = [base / "lib.rs", base / "main.rs", base / "mod.rs", base.parent / (base.name + ".rs")]
    declared = False
    for parent in parents:
        if parent == path:
            continue
        code = _masked_source(parent, cache)
        if code is None:
            continue
        decls = _top_level_external_mods(code).get(name)
        if not decls:
            continue
        declared = True
        if all(decls):
            continue
        if is_test_module_file(parent, cache, path_targets, depth + 1):
            continue
        return False  # a production declaration builds this file
    return declared


def check_rust(files: list[Path]) -> list[tuple[Path, int, str]]:
    """Flag `.unwrap()` calls in production code.

    Matching runs on the masked source, so `.unwrap()` that appears only
    in comments, doc comments or string literals is not a call and is
    not flagged; diagnostics quote the original line. A file that
    resolves outside the checkout (a symlink) is reported without being
    read, so CI never prints content from outside the tree.
    """
    violations: list[tuple[Path, int, str]] = []
    cache: dict[Path, str | None] = {}
    # `#[path]` users anywhere in the tree count, also in --files mode
    # where the referencing file may not be among the changed files.
    path_targets = path_attr_targets(sorted(set(files) | set(collect_rust_files([]))))
    for path in files:
        rel = str(path.relative_to(PROJECT_ROOT))
        if is_excluded_rust(rel):
            continue
        if not _inside_checkout(path):
            violations.append(
                (path, 0, "symlink resolves outside the checkout; not scanned")
            )
            continue
        if is_test_module_file(path, cache, path_targets):
            continue
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        comments: list[tuple[int, int]] = []
        code = mask_rust(text, comments)
        # Split on "\n" only: mask_rust keeps exactly the "\n" characters
        # (and every other character's position), so raw and masked lines
        # line up. str.splitlines would also split on form feeds or U+2028
        # inside literals, which masking blanks.
        lines = text.split("\n")
        line_starts = [0]
        for ln in lines:
            line_starts.append(line_starts[-1] + len(ln) + 1)
        spans = test_module_spans(code)
        for m in RUST_UNWRAP_RE.finditer(code):
            pos = m.start()
            if any(s <= pos < e for s, e in spans):
                continue
            i = code.count("\n", 0, pos)
            if has_allow_pragma(text, line_starts[i], line_starts[i + 1], comments):
                continue
            violations.append((path, i + 1, lines[i].strip()))
    return violations


def collect_rust_files(explicit_files: list[str]) -> list[Path]:
    if explicit_files:
        return [
            (Path(f).resolve() if Path(f).is_absolute() else (PROJECT_ROOT / f).resolve())
            for f in explicit_files
            if f.endswith(".rs")
        ]
    out: list[Path] = []
    for d in RUST_PROD_DIRS:
        root = PROJECT_ROOT / d
        if not root.exists():
            continue
        out.extend(root.rglob("*.rs"))
    return out


ADAPTERS = {
    "rust": (collect_rust_files, check_rust),
}


def main() -> int:
    args = sys.argv[1:]
    explicit_files: list[str] = []
    languages = ["rust"]

    i = 0
    while i < len(args):
        a = args[i]
        if a in ("-h", "--help"):
            print(__doc__)
            return 0
        if a == "--files":
            explicit_files = args[i + 1:]
            break
        if a == "--lang":
            languages = args[i + 1].split(",")
            i += 2
            continue
        i += 1

    total_violations = 0
    for lang in languages:
        if lang not in ADAPTERS:
            print(f"WARN: no adapter for language '{lang}'; skipping", file=sys.stderr)
            continue
        collect, check = ADAPTERS[lang]
        files = collect(explicit_files)
        violations = check(files)
        if violations:
            print(f"=== {lang}: {len(violations)} violations ===")
            for path, lineno, line in violations:
                print(f"  {path.relative_to(PROJECT_ROOT)}:{lineno}: {line}")
            total_violations += len(violations)

    if total_violations == 0:
        print("OK: no `.unwrap()` calls in production code.")
        return 0
    print()
    print(f"BLOCKER: {total_violations} `.unwrap()` calls in production code.")
    print("Use `?`, `.expect(\"reason\")`, or `match` instead.")
    print("If a specific call is justified, add `// allow-unwrap: <reason>`")
    print("on the same line and document in the WP.")
    return 1


if __name__ == "__main__":
    sys.exit(main())
