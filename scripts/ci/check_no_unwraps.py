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


def _module_dir(path: Path, mod_dirs: dict[Path, Path]) -> Path:
    """Directory a file's child modules live in. `mod_dirs` records it for
    files whose role is known from how they were reached: crate roots and
    `#[path]` targets are mod-rs to rustc (their own directory), and an
    `include!`d file continues the including module. Otherwise: its own
    directory for lib.rs, main.rs, mod.rs and src/bin/*.rs, else
    `<dir>/<stem>`."""
    if path in mod_dirs:
        return mod_dirs[path]
    if path.name in MOD_RS_NAMES or (
        path.parent.name == "bin" and path.parent.parent.name == "src"
    ):
        return path.parent
    return path.parent / path.stem


def _references(
    path: Path,
    text: str,
    code: str,
    spans: list[tuple[int, int]],
    mod_dirs: dict[Path, Path],
) -> list[tuple[int, Path | None, str, Path | None]]:
    """(offset, file or None, problem, module dir) for every file this
    file's production code pulls in. `file` is None when the reference
    cannot be resolved (`problem` says why); `module dir` is where the
    target's own child modules live, when it differs from the default."""
    def in_tests(pos: int) -> bool:
        return any(s <= pos < e for s, e in spans)

    inline = []
    for m in RUST_INLINE_MOD_RE.finditer(code):
        brace = m.end() - 1
        inline.append((brace, _match_bracket(code, brace), m.group(1)))

    def nest(pos: int) -> list[str]:
        return [name for o, c, name in sorted(inline) if o < pos < c]

    def existing(cand: Path) -> Path | None:
        cand = Path(os.path.abspath(cand))
        return cand if (cand.is_file() or cand.is_symlink()) else None

    out: list[tuple[int, Path | None, str, Path | None]] = []
    covered: set[int] = set()  # `mod` keywords that carry a path attribute
    # path = "..." inside attributes
    for am in RUST_ATTR_OPEN_RE.finditer(code):
        a_open = am.end() - 1
        a_close = _match_bracket(code, a_open)
        has_path = False
        for pm in RUST_PATH_KEY_RE.finditer(code, a_open, a_close):
            pos = pm.start()
            if in_tests(pos):
                continue
            has_path = True
            value = _single_literal(text, pm.end(), "],)")
            if value is None:
                out.append((pos, None, "path = is not a single string literal", None))
                continue
            names = nest(pos)
            base = path.parent if not names else _module_dir(path, mod_dirs).joinpath(*names)
            target = existing(base / value)
            out.append(
                (
                    pos,
                    target,
                    "" if target else f"path target {value!r} not found",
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
                covered.add(j)
    # include!(...)
    for im in RUST_INCLUDE_RE.finditer(code):
        pos = im.start()
        if in_tests(pos):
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
                "" if target else f"include! target {value!r} not found",
                _module_dir(path, mod_dirs).joinpath(*nest(pos)),  # continues this module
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
    # mod name;  (default module file locations; a declaration whose file
    # the gate cannot find fails closed, since cargo could not build it
    # either unless the gate's lookup is wrong)
    for dm in RUST_MOD_DECL_RE.finditer(code):
        pos = dm.start()
        if in_tests(pos) or pos in covered:
            continue  # test-only, or resolved through its path attribute
        base = _module_dir(path, mod_dirs).joinpath(*nest(pos))
        name = dm.group(1)
        for cand in (base / f"{name}.rs", base / name / "mod.rs"):
            target = existing(cand)
            if target:
                out.append((pos, target, "", None))
                break
        else:
            out.append((pos, None, f"module file for `mod {name};` not found", None))
    return out


def _toml_target_paths(text: str) -> list[str] | None:
    """`path` values of the [lib] and [[bin]] targets in a Cargo.toml, or
    None when the file does not parse."""
    try:
        import tomllib
    except ImportError:  # Python < 3.11
        return None
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError:
        return None
    out: list[str] = []
    lib = data.get("lib")
    if isinstance(lib, dict) and isinstance(lib.get("path"), str):
        out.append(lib["path"])
    bins = data.get("bin")
    if isinstance(bins, list):
        out.extend(b["path"] for b in bins if isinstance(b, dict) and isinstance(b.get("path"), str))
    return out


CARGO_PATH_RE = re.compile(r"""\bpath\s*=\s*["']([^"']+)["']""")


def cargo_target_roots() -> set[Path]:
    """Source files named by `path` in the [lib] and [[bin]] targets of
    the workspace's Cargo.toml files (crate roots that may sit outside
    src/ under test-looking names). A Cargo.toml that does not parse
    contributes every `path = "..."` .rs value it contains instead."""
    tomls = [PROJECT_ROOT / "Cargo.toml"]
    for d in RUST_PROD_DIRS:
        root = PROJECT_ROOT / d
        if root.is_dir() and not root.is_symlink():
            for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
                dirnames[:] = [n for n in dirnames if n != "target"]
                if "Cargo.toml" in filenames:
                    tomls.append(Path(dirpath) / "Cargo.toml")
    roots: set[Path] = set()
    for toml in tomls:
        if not toml.is_file():
            continue
        text = toml.read_text(encoding="utf-8", errors="replace")
        paths = _toml_target_paths(text)
        if paths is None:
            paths = [v for v in CARGO_PATH_RE.findall(text) if v.endswith(".rs")]
        for v in paths:
            roots.add(Path(os.path.abspath(toml.parent / v)))
    return roots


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
    """
    violations: list[tuple[Path, int, str]] = []
    roots = cargo_target_roots()
    mod_dirs: dict[Path, Path] = {r: r.parent for r in roots}  # crate roots are mod-rs
    queue = [Path(os.path.abspath(f)) for f in files]
    done: set[Path] = set()  # scanned or reported; each file at most once
    # Files pulled in by production code, and Cargo target roots: scanned
    # even under a name or directory the exclusions would otherwise skip.
    forced: set[Path] = set()
    if FULL_SCAN:
        forced |= roots
        queue.extend(sorted(roots))
    while queue:
        path = queue.pop(0)
        if path in done:
            continue
        if _symlink_component(path):
            done.add(path)
            violations.append((path, 0, "symlink or outside the checkout; not read"))
            continue
        rel = Path(os.path.abspath(path)).relative_to(
            Path(os.path.abspath(PROJECT_ROOT))
        ).as_posix()
        if path not in forced and is_excluded_rust(rel):
            continue  # not marked done: a later reference can force it
        done.add(path)
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        comments: list[tuple[int, int]] = []
        code = mask_rust(text, comments)
        spans = test_module_spans(code)
        # Files this production code pulls in are compiled into the crate
        # too (see _references): scan them, and report what cannot be
        # resolved.
        for pos, ref, problem, child_dir in _references(path, text, code, spans, mod_dirs):
            if ref is None:
                i = code.count("\n", 0, pos)
                violations.append(
                    (path, i + 1, f"unresolved file reference ({problem}); fails closed")
                )
                continue
            forced.add(ref)
            if child_dir is not None:
                mod_dirs.setdefault(ref, child_dir)
            if ref not in done:
                queue.append(ref)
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
    for d in RUST_PROD_DIRS:
        root = PROJECT_ROOT / d
        if root.is_symlink():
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
    return sorted(out)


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
