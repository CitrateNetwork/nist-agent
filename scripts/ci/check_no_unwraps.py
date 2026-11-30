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

import functools
import glob
import os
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
# Exclusions apply only OUTSIDE a `src/` directory: crate-level
# integration tests (`tests/`), `benches/` and build output (`target/`),
# plus test-named files there. Inside `src/` every file is compiled as a
# module of the crate, so every file is scanned whatever its name; test
# code under `src/` lives in `#[cfg(test)] mod` items or uses
# `.expect("...")` / the pragma.
RUST_EXCLUDED_DIRS = {"tests", "benches", "target"}
RUST_TEST_FILE_RE = re.compile(r"^(?:test_[^/]+|[^/]+_tests?)\.rs$")


def is_excluded_rust(rel: str) -> bool:
    parts = rel.split("/")
    in_src = "src" in parts
    prefix = parts[: parts.index("src")] if in_src else parts[:-1]
    if any(p in RUST_EXCLUDED_DIRS for p in prefix):
        return True
    return not in_src and bool(RUST_TEST_FILE_RE.match(parts[-1]))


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


def test_module_line(lines: list[str], i: int) -> int | None:
    """If masked line `i` is `#[cfg(test)]` and, after any further
    attribute lines, a `mod <name>` line follows, return that line's index."""
    if lines[i].strip() != "#[cfg(test)]":
        return None
    j = i + 1
    while j < len(lines):
        if _is_single_attribute(lines[j].strip()):
            j += 1
            continue
        return j if RUST_TEST_MOD_RE.match(lines[j]) else None
    return None


def _is_single_attribute(t: str) -> bool:
    """`t` (a masked, stripped line) is exactly one `#[...]` attribute:
    its brackets close at the last character, so no item hides between
    two attributes on the line."""
    if not t.startswith("#["):
        return False
    depth = 0
    for k, ch in enumerate(t):
        if ch == "[":
            depth += 1
        elif ch == "]":
            depth -= 1
            if depth == 0:
                return k == len(t) - 1
    return False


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


def _symlink_component(path: Path) -> bool:
    """True when `path` or any directory between it and the checkout root
    is a symlink (or `path` lies outside the checkout)."""
    root = Path(os.path.abspath(PROJECT_ROOT))
    p = Path(os.path.abspath(path))
    try:
        p.relative_to(root)
    except ValueError:
        return True
    while p != root:
        if p.is_symlink():
            return True
        p = p.parent
    return False


# ── files pulled into the crate ────────────────────────────────────
#
# `#[path = "..."]` (also inside `cfg_attr`), `include!("...")` and plain
# `mod name;` declarations pull other files into the crate, possibly from
# outside the scan roots or under a name the exclusions skip. The gate
# follows them from production code (references inside a `#[cfg(test)]
# mod` are test-only). A `path`/`include!` it cannot resolve to exactly
# one string literal naming an existing file is itself a violation: the
# gate fails closed rather than guess.

RUST_ATTR_OPEN_RE = re.compile(r"#\s*!?\s*\[")
RUST_PATH_KEY_RE = re.compile(r"\bpath\s*=")
RUST_INCLUDE_RE = re.compile(r"\binclude\s*!\s*([(\[{])")
RUST_INLINE_MOD_RE = re.compile(r"\bmod\s+(?:r#)?(\w+)\s*\{")
RUST_MOD_DECL_RE = re.compile(r"\bmod\s+(?:r#)?(\w+)\s*;")
# A `use` that names the `include` macro (e.g. `use std::include as g;`)
# lets it be invoked under another name the scan cannot follow.
RUST_USE_INCLUDE_RE = re.compile(r"\buse\b[^;]*\binclude\b")
# `include` named without being invoked (passed to a macro as an ident,
# re-exported, aliased): the scan cannot follow where it ends up.
RUST_BARE_INCLUDE_RE = re.compile(r"\binclude\b(?!\s*!)")
# An attribute whose key is a macro variable (`#[$k = "..."]`) can become
# `path` at expansion time.
RUST_ATTR_METAVAR_RE = re.compile(r"#\s*!?\s*\[\s*\$")
RUST_VIS_RE = re.compile(r"pub(?:\s*\([^)]*\))?\s*")
# A module declared from a macro variable (`mod $n;`) names a file the
# scan cannot know.
RUST_MOD_METAVAR_RE = re.compile(r"\bmod\s+\$")
# Every `mod` keyword in production code must start `mod <name>;` or
# `mod <name> {`. Anything else (`emit!(pub mod h)`, `emit!(mod, h)`, a
# bare `mod` token handed to a macro) becomes a declaration only after
# expansion, at the call site. `mod` is a keyword, so normal code has no
# other use of it.
RUST_MOD_KEYWORD_RE = re.compile(r"\bmod\b")
RUST_MOD_WELL_FORMED_RE = re.compile(r"mod\s+(?:r#)?\w+\s*[;{]")
RUST_PLAIN_PATH_ATTR_RE = re.compile(r"#\s*\[\s*path\s*=")
RUST_MACRO_RULES_RE = re.compile(r"\bmacro_rules\s*!\s*(?:r#)?\w+\s*([(\[{])")
CLOSER = {"(": ")", "[": "]", "{": "}"}
MOD_RS_NAMES = ("lib.rs", "main.rs", "mod.rs")


def _match_bracket(code: str, open_pos: int) -> int:
    """Index of the bracket closing the one at `open_pos` in masked code,
    or len(code) when unbalanced."""
    opener = code[open_pos]
    closer = CLOSER[opener]
    depth = 0
    for k in range(open_pos, len(code)):
        if code[k] == opener:
            depth += 1
        elif code[k] == closer:
            depth -= 1
            if depth == 0:
                return k
    return len(code)


def _skip_trivia(text: str, i: int) -> int:
    """Skip whitespace and (nested) comments in raw text."""
    n = len(text)
    while i < n:
        if text[i].isspace():
            i += 1
        elif text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
        elif text.startswith("/*", i):
            depth, i = 1, i + 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif text.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
        else:
            break
    return i


_SIMPLE_ESCAPES = {"n": "\n", "r": "\r", "t": "\t", "\\": "\\", "0": "\0", "'": "'", '"': '"'}


def _read_str_literal(text: str, i: int) -> tuple[str, int] | None:
    """Decode a Rust string literal (`"..."` with escapes, or raw
    `r#*"..."#*`) starting at raw offset `i`; return (value, end) or None
    when there is no plain string literal there."""
    n = len(text)
    if text.startswith("r", i):
        j = i + 1
        while j < n and text[j] == "#":
            j += 1
        if j >= n or text[j] != '"':
            return None
        close = '"' + "#" * (j - i - 1)
        end = text.find(close, j + 1)
        if end < 0:
            return None
        return text[j + 1:end], end + len(close)
    if i >= n or text[i] != '"':
        return None
    out: list[str] = []
    j = i + 1
    while j < n:
        c = text[j]
        if c == '"':
            return "".join(out), j + 1
        if c != "\\":
            out.append(c)
            j += 1
            continue
        e = text[j + 1:j + 2]
        if e in _SIMPLE_ESCAPES:
            out.append(_SIMPLE_ESCAPES[e])
            j += 2
        elif e == "x" and re.fullmatch(r"[0-7][0-9a-fA-F]", text[j + 2:j + 4]):
            out.append(chr(int(text[j + 2:j + 4], 16)))
            j += 4
        elif e == "u":
            m = re.match(r"\{([0-9a-fA-F_]{1,8})\}", text[j + 2:])
            if not m:
                return None
            out.append(chr(int(m.group(1).replace("_", ""), 16)))
            j += 2 + m.end()
        elif e == "\n":
            j = j + 2
            while j < n and text[j].isspace():
                j += 1
        else:
            return None
    return None


def _single_literal(text: str, i: int, terminators: str) -> str | None:
    """The value when raw text at `i` is exactly one string literal
    (comments and whitespace allowed around it) followed by one of
    `terminators`; otherwise None."""
    i = _skip_trivia(text, i)
    lit = _read_str_literal(text, i)
    if lit is None:
        return None
    value, end = lit
    end = _skip_trivia(text, end)
    if end < len(text) and text[end] in terminators:
        return value
    return None


def default_module_dir(path: Path) -> Path:
    """Where a file's child modules live when nothing else is known: its
    own directory for lib.rs, main.rs, mod.rs, build.rs and src/bin/*.rs,
    else `<dir>/<stem>`. Crate roots, `#[path]` targets (mod-rs to rustc)
    and `include!`d files (which continue the including module) get their
    directory from how they are reached instead; see check_rust."""
    if path.name in MOD_RS_NAMES + ("build.rs",) or (
        path.parent.name == "bin" and path.parent.parent.name == "src"
    ):
        return path.parent
    return path.parent / path.stem


def _references(
    path: Path,
    text: str,
    code: str,
    spans: list[tuple[int, int]],
    mod_dir: Path,
) -> list[tuple[int, Path | None, str, Path | None]]:
    """(offset, file or None, problem, child module dir) for every file
    this file's production code pulls in, when this file's own child
    modules live in `mod_dir`. `file` is None when the reference cannot be
    resolved (`problem` says why); `child module dir` is where the
    target's child modules live."""
    def in_tests(pos: int) -> bool:
        return any(s <= pos < e for s, e in spans)

    inline = []
    for m in RUST_INLINE_MOD_RE.finditer(code):
        brace = m.end() - 1
        inline.append((brace, _match_bracket(code, brace), m.group(1)))

    def nest(pos: int) -> list[str]:
        return [name for o, c, name in sorted(inline) if o < pos < c]

    # A module reference inside a macro_rules! body is resolved where the
    # macro is invoked, which the scan cannot know: fail closed.
    macro_bodies = [
        (m.end() - 1, _match_bracket(code, m.end() - 1))
        for m in RUST_MACRO_RULES_RE.finditer(code)
    ]

    def in_macro(pos: int) -> bool:
        return any(o < pos < c for o, c in macro_bodies)

    MACRO_PROBLEM = "module reference inside a macro_rules! body (resolved at the call site)"

    # Candidates whose lexical normalisation names a different file than
    # the OS resolves (a symlink followed by `..`: rustc follows the link
    # first, os.path.abspath drops `link/..`).
    diverged: set[Path] = set()

    def existing(cand: Path) -> Path | None:
        lexical = Path(os.path.abspath(cand))
        if os.path.realpath(cand) != os.path.realpath(lexical):
            diverged.add(cand)
            return None
        return lexical if (lexical.is_file() or lexical.is_symlink()) else None

    def missing(cand: Path, what: str) -> str:
        if cand in diverged:
            return f"{what} resolves through a symlink before `..`"
        return f"{what} not found"

    out: list[tuple[int, Path | None, str, Path | None]] = []
    covered: set[int] = set()  # `mod` keywords with a plain #[path]: no default file
    optional: set[int] = set()  # `mod` keywords with a cfg_attr path: default may be absent
    # path = "..." inside attributes
    for am in RUST_ATTR_OPEN_RE.finditer(code):
        a_open = am.end() - 1
        a_close = _match_bracket(code, a_open)
        has_path = False
        plain = bool(RUST_PLAIN_PATH_ATTR_RE.match(code, am.start()))
        for pm in RUST_PATH_KEY_RE.finditer(code, a_open, a_close):
            pos = pm.start()
            if in_tests(pos):
                continue
            has_path = True
            if in_macro(pos):
                out.append((pos, None, MACRO_PROBLEM, None))
                continue
            value = _single_literal(text, pm.end(), "],)")
            if value is None:
                out.append((pos, None, "path = is not a single string literal", None))
                continue
            names = nest(pos)
            base = path.parent if not names else mod_dir.joinpath(*names)
            target = existing(base / value)
            out.append(
                (
                    pos,
                    target,
                    "" if target else missing(base / value, f"path target {value!r}"),
                    target.parent if target else None,  # mod-rs to rustc
                )
            )
        if has_path:
            # The item this attribute run applies to: skip further
            # attributes and a visibility to reach a `mod` keyword.
            j = a_close + 1
            while True:
                while j < len(code) and code[j].isspace():
                    j += 1
                if RUST_ATTR_OPEN_RE.match(code, j):
                    j = _match_bracket(code, RUST_ATTR_OPEN_RE.match(code, j).end() - 1) + 1
                    continue
                vm = RUST_VIS_RE.match(code, j)
                if vm and vm.end() > j:
                    j = vm.end()
                    continue
                break
            if code.startswith("mod", j):
                # Only a plain #[path] replaces the default file; a
                # cfg_attr path may not apply, so the default still counts.
                (covered if plain else optional).add(j)
    # include!(...)
    for im in RUST_INCLUDE_RE.finditer(code):
        pos = im.start()
        if in_tests(pos):
            continue
        if in_macro(pos):
            out.append((pos, None, MACRO_PROBLEM, None))
            continue
        value = _single_literal(text, im.end(), CLOSER[im.group(1)])
        if value is None:
            out.append((pos, None, "include! argument is not a single string literal", None))
            continue
        target = existing(path.parent / value)
        out.append(
            (
                pos,
                target,
                "" if target else missing(path.parent / value, f"include! target {value!r}"),
                mod_dir.joinpath(*nest(pos)),  # continues this module
            )
        )
    for um in RUST_USE_INCLUDE_RE.finditer(code):
        if not in_tests(um.start()):
            out.append((um.start(), None, "use of the include macro under another name", None))
    for bm in RUST_BARE_INCLUDE_RE.finditer(code):
        if not in_tests(bm.start()) and not RUST_USE_INCLUDE_RE.search(
            code[code.rfind(";", 0, bm.start()) + 1 : bm.end()]
        ):
            out.append((bm.start(), None, "include named without being invoked", None))
    for vm in RUST_ATTR_METAVAR_RE.finditer(code):
        if not in_tests(vm.start()):
            out.append((vm.start(), None, "attribute key from a macro variable", None))
    for mm in RUST_MOD_METAVAR_RE.finditer(code):
        if not in_tests(mm.start()):
            out.append((mm.start(), None, "module declared from a macro variable", None))
    for km in RUST_MOD_KEYWORD_RE.finditer(code):
        pos = km.start()
        if in_tests(pos):
            continue
        if in_macro(pos):
            # Inside a macro body only an inline `mod <name> { ... }` with
            # no macro variables in it is safe; anything else may become a
            # file module at the call site, or nest caller tokens (and
            # their `mod x;`) one directory deeper.
            im = RUST_INLINE_MOD_RE.match(code, pos)
            if not im or "$" in code[im.end() - 1 : _match_bracket(code, im.end() - 1) + 1]:
                out.append((pos, None, MACRO_PROBLEM, None))
            continue
        if not RUST_MOD_WELL_FORMED_RE.match(code, pos):
            out.append((pos, None, "`mod` that is not a `mod <name>;` / `mod <name> {` declaration", None))
    # mod name;  (default module file locations; a declaration whose file
    # the gate cannot find fails closed, since cargo could not build it
    # either unless the gate's lookup is wrong)
    for dm in RUST_MOD_DECL_RE.finditer(code):
        pos = dm.start()
        if in_tests(pos):
            continue
        if in_macro(pos):
            out.append((pos, None, MACRO_PROBLEM, None))
            continue
        if pos in covered:
            continue  # resolved through its plain path attribute
        base = mod_dir.joinpath(*nest(pos))
        name = dm.group(1)
        cands = (base / f"{name}.rs", base / name / "mod.rs")
        for cand in cands:
            target = existing(cand)
            if target:
                out.append((pos, target, "", default_module_dir(target)))
                break
        else:
            bent = [c for c in cands if c in diverged]
            if bent:
                out.append((pos, None, missing(bent[0], f"module file for `mod {name};`"), None))
            elif pos not in optional:
                out.append((pos, None, f"module file for `mod {name};` not found", None))
    return out


def _toml_target_paths(text: str) -> list[str] | None:
    """`path` values of the [lib] and [[bin]] targets (and package.build)
    in a Cargo.toml, or None when the file does not parse."""
    try:
        import tomllib
    except ImportError:  # Python < 3.11
        return None
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError:
        return None
    out: list[str] = []
    package = data.get("package")
    if isinstance(package, dict) and isinstance(package.get("build"), str):
        out.append(package["build"])
    lib = data.get("lib")
    if isinstance(lib, dict) and isinstance(lib.get("path"), str):
        out.append(lib["path"])
    bins = data.get("bin")
    if isinstance(bins, list):
        out.extend(b["path"] for b in bins if isinstance(b, dict) and isinstance(b.get("path"), str))
    return out


CARGO_PATH_RE = re.compile(r"""\bpath\s*=\s*["']([^"']+)["']""")


def workspace_members() -> tuple[list[Path], list[str]]:
    """Member directories named by the root Cargo.toml's
    `[workspace] members` (globs expanded, `exclude` applied), plus
    problems that make the member list unknowable. A member can live
    outside the scan folders (e.g. `components/*`); cargo builds it all
    the same. A member that is a symlink or lies outside the checkout is
    returned as is, so the scan reports it without reading it."""
    manifest = PROJECT_ROOT / "Cargo.toml"
    if _symlink_component(manifest) or not manifest.is_file():
        return [], []  # a symlinked root manifest is reported by cargo_target_roots
    text = manifest.read_text(encoding="utf-8", errors="replace")
    try:
        import tomllib
    except ImportError:  # Python < 3.11
        if "workspace" in text:
            return [], ["workspace members unreadable (no tomllib); fails closed"]
        return [], []
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError:
        if "workspace" in text:
            return [], ["root Cargo.toml does not parse; workspace members unknown; fails closed"]
        return [], []
    ws = data.get("workspace")
    if not isinstance(ws, dict):
        return [], []
    members = ws.get("members", [])
    excludes = ws.get("exclude", [])
    if not isinstance(members, list) or not all(isinstance(m, str) for m in members):
        return [], ["workspace.members is not a list of strings; fails closed"]
    if not isinstance(excludes, list):
        excludes = []
    root = Path(os.path.abspath(PROJECT_ROOT))
    excluded = {
        Path(os.path.abspath(root / e)) for e in excludes if isinstance(e, str)
    }
    out: list[Path] = []
    problems: list[str] = []
    for pattern in members:
        if glob.has_magic(pattern):
            # cargo's glob matches dot-directories and `**` across levels;
            # Python's needs both asked for (include_hidden is 3.11+).
            try:
                found = glob.glob(str(root / pattern), recursive=True, include_hidden=True)
            except TypeError:
                problems.append(f"workspace member glob {pattern!r} needs Python 3.11+; fails closed")
                continue
            matches = [Path(m) for m in sorted(found)]
        else:
            matches = [root / pattern]
        for m in matches:
            unnormalised = m
            m = Path(os.path.abspath(m))
            if m in excluded:
                continue
            if os.path.realpath(unnormalised) != os.path.realpath(m):
                problems.append(
                    f"workspace member {pattern!r} resolves through a symlink before `..`; fails closed"
                )
                continue
            if _symlink_component(m) or m.is_dir():
                out.append(m)
            elif not glob.has_magic(pattern):
                problems.append(f"workspace member {pattern!r} not found; fails closed")
    return out, problems


DEP_TABLES = ("dependencies", "build-dependencies")


def _dep_paths(data: dict, is_root: bool = False) -> list[str]:
    """`path` values of the production dependency tables of a parsed
    Cargo.toml: [dependencies], [build-dependencies], their
    [target.<cfg>.*] forms and [workspace.dependencies], plus, for the
    root manifest (the only one cargo honours them in), [patch.<source>]
    and [replace]. Dev-dependencies only build tests, so they are not
    production code."""
    tables: list = [data.get(t) for t in DEP_TABLES]
    if is_root:
        patch = data.get("patch")
        if isinstance(patch, dict):
            tables += list(patch.values())
        tables.append(data.get("replace"))
    target = data.get("target")
    if isinstance(target, dict):
        for spec in target.values():
            if isinstance(spec, dict):
                tables += [spec.get(t) for t in DEP_TABLES]
    ws = data.get("workspace")
    if isinstance(ws, dict):
        tables.append(ws.get("dependencies"))
    out = []
    for table in tables:
        if not isinstance(table, dict):
            continue
        for dep in table.values():
            if isinstance(dep, dict) and isinstance(dep.get("path"), str):
                out.append(dep["path"])
    return out


def path_dependencies(seeds: list[Path]) -> tuple[list[Path], list[str]]:
    """Crate directories reached through `path` dependencies from the
    manifests in `seeds`, transitively. cargo builds them (and makes one
    inside the workspace a member) wherever they live. A dependency that
    is missing, has no Cargo.toml, is a symlink or lies outside the
    checkout is a problem: the gate fails closed on it."""
    try:
        import tomllib
    except ImportError:  # Python < 3.11
        return [], ["path dependencies unreadable (no tomllib); fails closed"]
    root = Path(os.path.abspath(PROJECT_ROOT))
    seen: set[Path] = set()
    found: list[Path] = []
    problems: list[str] = []
    queue = [Path(os.path.abspath(m)) for m in seeds]
    while queue:
        manifest = queue.pop(0)
        if manifest in seen:
            continue
        seen.add(manifest)
        if _symlink_component(manifest) or not manifest.is_file():
            continue  # reported where the manifest itself is walked
        try:
            data = tomllib.loads(manifest.read_text(encoding="utf-8", errors="replace"))
        except tomllib.TOMLDecodeError:
            continue  # cargo_target_roots falls back for unparseable manifests
        rel_manifest = os.path.relpath(manifest, root)
        for value in _dep_paths(data, is_root=manifest == root / "Cargo.toml"):
            raw = manifest.parent / value
            dep = Path(os.path.abspath(raw))
            where = f"{rel_manifest}: path dependency {value!r}"
            if os.path.realpath(raw) != os.path.realpath(dep):
                problems.append(f"{where} resolves through a symlink before `..`; fails closed")
            elif _symlink_component(dep):
                problems.append(f"{where} is a symlink or outside the checkout; fails closed")
            elif not (dep / "Cargo.toml").is_file():
                problems.append(f"{where} has no Cargo.toml; fails closed")
            else:
                if dep not in found:
                    found.append(dep)
                queue.append(dep / "Cargo.toml")
    return found, problems


def cargo_target_roots() -> tuple[set[Path], list[Path]]:
    """Source files named by `path` in the [lib] and [[bin]] targets of
    the workspace's Cargo.toml files (crate roots that may sit outside
    src/ under test-looking names). A Cargo.toml that does not parse
    contributes every `path = "..."` .rs value it contains instead. A
    manifest that is a symlink or lies outside the checkout is never read;
    it is returned in the second list so the caller can report it."""
    tomls = [PROJECT_ROOT / "Cargo.toml"]
    for root in scan_roots():
        if root.is_dir() and not _symlink_component(root):
            for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
                dirnames[:] = [n for n in dirnames if n != "target"]
                if "Cargo.toml" in filenames:
                    tomls.append(Path(dirpath) / "Cargo.toml")
    tomls = list(dict.fromkeys(Path(os.path.abspath(t)) for t in tomls))
    roots: set[Path] = set()
    rejected: list[Path] = []
    for toml in tomls:
        if _symlink_component(toml):
            if toml.is_symlink() or toml.exists():
                rejected.append(Path(os.path.abspath(toml)))
            continue
        if not toml.is_file():
            continue
        text = toml.read_text(encoding="utf-8", errors="replace")
        paths = _toml_target_paths(text)
        if paths is None:
            paths = [v for v in CARGO_PATH_RE.findall(text) if v.endswith(".rs")]
        for v in paths:
            roots.add(Path(os.path.abspath(toml.parent / v)))
        build = toml.parent / "build.rs"
        if build.is_file():
            roots.add(Path(os.path.abspath(build)))
    for crate_dir in forced_crate_dirs():
        if not _symlink_component(crate_dir):
            roots.update(default_targets(crate_dir))
    return roots, rejected


# Set by main(): a full scan also queues the Cargo target roots.
FULL_SCAN = True


def check_rust(files: list[Path]) -> list[tuple[Path, int, str]]:
    """Flag `.unwrap()` calls in production code.

    Matching runs on the masked source, so `.unwrap()` that appears only
    in comments, doc comments or string literals is not a call and is
    not flagged; diagnostics quote the original line. Any symlink under
    the scan roots (file or directory, wherever it points) is reported as
    a violation without being read: CI never prints content from outside
    the tree, and no code hides behind a link the walk does not follow.

    Two passes. The first computes, by worklist, the set of module
    directories each reachable file is compiled with (a file reached
    through `#[path]` is mod-rs; one reached twice can have two), so the
    result does not depend on the order files are met; if that does not
    settle within a bounded budget the gate fails closed.
    The second walks again with those directories, following references,
    reporting unresolved ones and scanning each file once.
    """
    roots, rejected_manifests = cargo_target_roots()
    _members, member_problems = workspace_members()
    member_problems = member_problems + scan_roots_problems()
    root_dirs = {r: {r.parent} for r in roots}  # crate roots are mod-rs
    initial = [Path(os.path.abspath(f)) for f in files]
    if FULL_SCAN:
        initial += sorted(roots)
    cache: dict[Path, tuple[str, str, list[tuple[int, int]], list] | None] = {}

    def load(path: Path):
        if path not in cache:
            try:
                text = path.read_text(encoding="utf-8", errors="replace")
            except OSError:
                cache[path] = None
            else:
                comments: list[tuple[int, int]] = []
                code = mask_rust(text, comments)
                cache[path] = (text, code, comments, test_module_spans(code))
        return cache[path]

    def scannable(path: Path, forced: set[Path]) -> bool:
        rel = Path(os.path.abspath(path)).relative_to(
            Path(os.path.abspath(PROJECT_ROOT))
        ).as_posix()
        return path in forced or not is_excluded_rust(rel)

    def walk(dirs: dict[Path, set[Path]], visit_ref, visit_file) -> None:
        forced: set[Path] = set(roots) if FULL_SCAN else set()
        done: set[Path] = set()
        queue = list(initial)
        while queue:
            path = queue.pop(0)
            if path in done:
                continue
            if _symlink_component(path):
                done.add(path)
                visit_file(path, None)
                continue
            if not scannable(path, forced):
                continue  # not marked done: a later reference can force it
            done.add(path)
            parsed = load(path)
            if parsed is None:
                continue
            text, code, _comments, spans = parsed
            for d in sorted(dirs.get(path) or {default_module_dir(path)}):
                for ref in _references(path, text, code, spans, d):
                    target = visit_ref(path, code, ref)
                    if target is not None:
                        forced.add(target)
                        if target not in done:
                            queue.append(target)
            visit_file(path, parsed)

    # Pass 1: the module directories each file is compiled with, by
    # worklist: a file is (re)processed only for directories not seen yet.
    # A bounded budget turns runaway growth (e.g. a self-include inside an
    # inline module, which rustc also rejects) into a reported failure.
    dirs: dict[Path, set[Path]] = {k: set(v) for k, v in root_dirs.items()}
    processed: dict[Path, set[Path]] = {}
    forced1: set[Path] = set(roots) if FULL_SCAN else set()
    pending = list(initial)
    budget = 100_000
    converged = True
    while pending and converged:
        path = pending.pop(0)
        if _symlink_component(path) or not scannable(path, forced1):
            continue
        parsed = load(path)
        if parsed is None:
            continue
        text, code, _comments, spans = parsed
        current = dirs.get(path) or {default_module_dir(path)}
        if len(current) > 64:
            converged = False
            break
        for d in sorted(current - processed.setdefault(path, set())):
            processed[path].add(d)
            budget -= 1
            if budget < 0:
                converged = False
                break
            for _pos, target, _problem, child_dir in _references(path, text, code, spans, d):
                if target is None:
                    continue
                newly_forced = target not in forced1
                forced1.add(target)
                known = dirs.setdefault(target, set())
                if child_dir is not None and child_dir not in known:
                    known.add(child_dir)
                    pending.append(target)
                elif newly_forced or target not in processed:
                    pending.append(target)

    # Pass 2: report and scan.
    violations: list[tuple[Path, int, str]] = []
    seen_problems: set[tuple[Path, int, str]] = set()
    for manifest in rejected_manifests:
        violations.append((manifest, 0, "symlink or outside the checkout; not read"))
    for problem in member_problems:
        violations.append((PROJECT_ROOT / "Cargo.toml", 0, problem))
    if not converged:
        violations.append(
            (PROJECT_ROOT, 0, "module resolution did not converge (runaway include/path chain); fails closed")
        )

    def report(path, code, ref):
        pos, target, problem, _child = ref
        if target is None:
            key = (path, code.count("\n", 0, pos) + 1, problem)
            if key not in seen_problems:
                seen_problems.add(key)
                violations.append(
                    (path, key[1], f"unresolved file reference ({problem}); fails closed")
                )
        return target

    def scan(path, parsed):
        if parsed is None:
            violations.append((path, 0, "symlink or outside the checkout; not read"))
            return
        text, code, comments, spans = parsed
        # Split on "\n" only: mask_rust keeps exactly the "\n" characters
        # (and every other character's position), so raw and masked lines
        # line up. str.splitlines would also split on form feeds or U+2028
        # inside literals, which masking blanks.
        lines = text.split("\n")
        line_starts = [0]
        for ln in lines:
            line_starts.append(line_starts[-1] + len(ln) + 1)
        for m in RUST_UNWRAP_RE.finditer(code):
            pos = m.start()
            if any(s <= pos < e for s, e in spans):
                continue
            i = code.count("\n", 0, pos)
            if has_allow_pragma(text, line_starts[i], line_starts[i + 1], comments):
                continue
            violations.append((path, i + 1, lines[i].strip()))

    walk(dirs, report, scan)
    return violations


def collect_rust_files(explicit_files: list[str]) -> list[Path]:
    """Rust files to check. Explicit paths are taken as given (never
    resolved through symlinks). A full scan walks the scan roots without
    following links and also returns every symlink it meets (to a file or
    a directory) so `check_rust` can fail closed on it."""
    if explicit_files:
        return [
            Path(os.path.abspath(PROJECT_ROOT / f))
            for f in explicit_files
            if f.endswith(".rs")
        ]
    out: list[Path] = []
    for root in scan_roots():
        if _symlink_component(root):
            if root.is_symlink() or root.exists():
                out.append(root)
            continue
        if not root.is_dir():
            continue
        for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
            base = Path(dirpath)
            for name in list(dirnames):
                if (base / name).is_symlink():
                    out.append(base / name)
            dirnames[:] = [n for n in dirnames if not (base / n).is_symlink()]
            for name in filenames:
                f = base / name
                if f.is_symlink() or name.endswith(".rs"):
                    out.append(f)
    return sorted(set(out))


def _manifests_under(dirs: list[Path]) -> list[Path]:
    out = []
    for d in dirs:
        if d.is_dir() and not _symlink_component(d):
            for dirpath, dirnames, filenames in os.walk(d, followlinks=False):
                dirnames[:] = [n for n in dirnames if n != "target"]
                if "Cargo.toml" in filenames:
                    out.append(Path(dirpath) / "Cargo.toml")
    return out


def _cargo_config_problems(dirs: list[Path]) -> list[str]:
    """cargo also reads [patch] and `paths` overrides from .cargo/config
    files, which can pull in crates the gate does not follow: fail closed
    on either (and on a config that does not parse)."""
    try:
        import tomllib
    except ImportError:  # Python < 3.11
        return []
    root = Path(os.path.abspath(PROJECT_ROOT))
    problems = []
    seen: set[Path] = set()
    for d in [root] + dirs:
        for name in ("config", "config.toml"):
            cfg = Path(os.path.abspath(d / ".cargo" / name))
            if cfg in seen or not (cfg.is_file() or cfg.is_symlink()):
                continue
            seen.add(cfg)
            rel = os.path.relpath(cfg, root)
            if _symlink_component(cfg):
                problems.append(f"{rel} is a symlink or outside the checkout; fails closed")
                continue
            try:
                data = tomllib.loads(cfg.read_text(encoding="utf-8", errors="replace"))
            except tomllib.TOMLDecodeError:
                problems.append(f"{rel} does not parse; cannot rule out path overrides; fails closed")
                continue
            for key in ("patch", "paths"):
                if key in data:
                    problems.append(f"{rel} sets `{key}` (a crate source override); fails closed")
    return problems


def default_targets(crate_dir: Path) -> list[Path]:
    """cargo's default target files of a crate directory."""
    out = [crate_dir / "src" / "lib.rs", crate_dir / "src" / "main.rs", crate_dir / "build.rs"]
    bins = crate_dir / "src" / "bin"
    if bins.is_dir() and not bins.is_symlink():
        out += sorted(bins.glob("*.rs"))
    return [Path(os.path.abspath(p)) for p in out if p.is_file()]


@functools.cache
def _crate_dirs() -> tuple[list[Path], list[str]]:
    """Scan folders, workspace members and path dependencies, with the
    problems that make any of them unknowable."""
    root = Path(os.path.abspath(PROJECT_ROOT))
    folders = [root / d for d in RUST_PROD_DIRS]
    members, _member_problems = workspace_members()
    seeds = [root / "Cargo.toml"] + _manifests_under(folders + members)
    deps, dep_problems = path_dependencies(seeds)
    return folders + members + deps, dep_problems + _cargo_config_problems(members + deps)


def forced_crate_dirs() -> list[Path]:
    """Workspace members and path dependencies: their default targets
    are crate roots even under a folder the exclusions skip (tests/)."""
    dirs, _ = _crate_dirs()
    return dirs[len(RUST_PROD_DIRS):]  # _crate_dirs lists the scan folders first


def scan_roots_problems() -> list[str]:
    return _crate_dirs()[1]


def scan_roots() -> list[Path]:
    """Directories a full scan walks: the scan folders plus every
    workspace member and path dependency that does not already sit
    inside one of them."""
    root = Path(os.path.abspath(PROJECT_ROOT))
    folders = [root / d for d in RUST_PROD_DIRS]
    dirs, _problems = _crate_dirs()
    extra = [
        m
        for m in dirs[len(folders):]
        if not any(m == f or f in m.parents for f in folders)
    ]
    return folders + sorted(set(extra))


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
            global FULL_SCAN
            FULL_SCAN = False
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
                print(f"  {Path(os.path.relpath(path, PROJECT_ROOT)).as_posix()}:{lineno}: {line}")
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
