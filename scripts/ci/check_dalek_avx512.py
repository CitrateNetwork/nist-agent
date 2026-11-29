#!/usr/bin/env python3
"""Keep the RUSTSEC-2026-0620 ignore honest (curve25519-dalek < 5.1.0).

The advisory is a scalar multiplication bug in curve25519-dalek's AVX-512
(IFMA) backend, fixed in 5.1.0. deny.toml and .cargo/audit.toml ignore it
(EXPIRES 2027-01-31), and this check fails CI when the reason for that ignore
stops being true:

1. lockfiles (Cargo.lock and scripts/release/Cargo.lock): a curve25519-dalek
   row below 5.1.0 that is not on the 4.x line (5.0.x selects the AVX-512
   backend from target features alone: bump it, never accept it); or no 4.x
   row in any of them (the acceptance is stale: delete the ignores and this
   check);
2. toolchain: a rust-toolchain channel, a workflow `toolchain:` /
   `RUSTUP_TOOLCHAIN`, or a Dockerfile `RUST_VERSION` / `--default-toolchain`
   that is not `stable` or a numbered stable release, or any tracked build
   file that names a nightly or beta toolchain (`+nightly`,
   `rust-toolchain@nightly`, `channel = "nightly"`, ...);
3. flags: a tracked workflow, Dockerfile, .cargo/config, rust-toolchain file,
   Cargo.toml, build.rs or scripts/ file (tests, fixtures and this script
   aside) that sets RUSTC_BOOTSTRAP, forces `--cfg nightly` (in RUSTFLAGS,
   CARGO_BUILD_RUSTFLAGS, CARGO_ENCODED_RUSTFLAGS with its 0x1f separator, or
   a `rustflags` array, also split across lines), sets
   `curve25519_dalek_backend` to simd / avx512 / unstable_avx512, names
   `avx512ifma` / `avx512vl`, or sets `target-cpu=native`;
4. fail closed: `git ls-files` fails, or its list is blind (Cargo.lock or
   .github/workflows/ci.yml not in it);
5. today is after EXPIRES (decide again; do not renew by reflex).

Why those: in 4.1.3 every AVX-512 code path is behind cfg(nightly), which
its build.rs sets only when rustc reports the nightly channel. On a stable
compiler, `--cfg nightly` alone fails (the crate's #![feature] lines are
refused), but together with RUSTC_BOOTSTRAP=1 it builds with the AVX-512
code compiled in (verified on stable 1.98.1 for citrate-core #1045). So a
stable toolchain is not enough on its own: the check also refuses
RUSTC_BOOTSTRAP and a forced nightly cfg. The fix, 5.1.0, needs
ed25519-dalek 3, which the pinned citrate-agent-core and citrate-chain revs
have not taken.

Same rules as citrate-core scripts/check-dalek-avx512.py, adapted to this
repo's layout (two lockfiles, the `stable` channel in rust-toolchain.toml),
plus rustup channel switches, rustc wrappers, the one-line rust-toolchain
form and escaped-quote / uppercase-escape spellings. It is pattern-based, not
a sandbox: a name or separator assembled at run time from variables is out of
its reach, so review still applies to build-file changes.

Usage: check_dalek_avx512.py [--root .] [--self-test]
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tomllib
from datetime import date, timedelta
from pathlib import Path

ADVISORY = "RUSTSEC-2026-0620"
EXPIRES = date(2027, 1, 31)
FIXED = (5, 1, 0)
ALLOWED_LINE = 4

SELF = "scripts/ci/check_dalek_avx512.py"
LOCKFILES = ("Cargo.lock", "scripts/release/Cargo.lock")
MUST_SEE = ("Cargo.lock", ".github/workflows/ci.yml")

# `--cfg` then `nightly`, separated by spaces or newlines, `=`, a quoted
# array comma (also across lines), or CARGO_ENCODED_RUSTFLAGS' 0x1f (raw, or
# written as an escape).
CFG_NIGHTLY = re.compile(
    r"""--cfg(?:\s+|=|\\?["']\s*,\s*\\?["']|\x1f|\\x1[fF]|\\u001[fF]|\\037)\s*\\?["']?nightly\b"""
)
REFUSED = [
    ("RUSTC_BOOTSTRAP", re.compile(r"RUSTC_BOOTSTRAP", re.IGNORECASE)),
    ("a rustc wrapper or replacement rustc", re.compile(
        r"""(?:RUSTC_WRAPPER|RUSTC_WORKSPACE_WRAPPER|rustc-wrapper|rustc-workspace-wrapper)\s*[:=]\s*["']?(?!sccache\b)[^\s"']"""
        r"""|^\s*rustc\s*=|(?-i:(?:^\s*|\bexport\s+|\benv\s+)RUSTC\s*[:=]\s*["']?[^\s"'])""", re.IGNORECASE)),
    ("curve25519_dalek_backend = simd/avx512", re.compile(
        r"""curve25519_dalek_backend\s*=\s*\\?["']?(?:simd|avx512|unstable_avx512)\b""")),
    ("an AVX-512 target feature", re.compile(r"avx512(?:ifma|vl)", re.IGNORECASE)),
    ("target-cpu=native", re.compile(r"""target-cpu\s*=\s*["']?native""")),
    ("a nightly or beta toolchain", re.compile(
        r"""\+(?:nightly|beta)\b|rust-toolchain@(?:nightly|beta)|toolchain:\s*["']?(?:nightly|beta)"""
        r"""|RUSTUP_TOOLCHAIN\s*[:=]\s*["']?(?:nightly|beta)|channel\s*=\s*["'](?:nightly|beta)"""
        r"""|default-toolchain[\s=]+["']?(?:nightly|beta)|RUST_VERSION\s*=\s*["']?(?:nightly|beta)"""
        r"""|rustup\s+(?:run|override\s+set|default|toolchain\s+install|install)\s+(?:-\S*\s+(?:(?!["']?(?:nightly|beta))[^\s-]\S*\s+)?)*["']?(?:nightly|beta)""")),
]
STABLE = re.compile(r"^(?:stable|1\.\d+(?:\.\d+)?)$")
WORKFLOW_TOOLCHAIN = re.compile(r"""^\s*(?:toolchain|RUSTUP_TOOLCHAIN)\s*:\s*["']?([^"'\s#]+)""")
TOOLCHAIN_CHANNEL = re.compile(r"""^\s*channel\s*=\s*["']([^"']+)["']""")
DOCKER_TOOLCHAIN = re.compile(r"""(?:RUST_VERSION\s*=|--default-toolchain[\s=]+)\s*["']?([^"'\s\\]+)""")


def below_fixed(v: str) -> bool:
    """True for a version below FIXED; a prerelease of FIXED counts as below."""
    core, _, pre = v.partition("-")
    t = tuple(int(p) for p in core.split("+")[0].split(".")[:3])
    return t < FIXED or (t == FIXED and bool(pre))


def major(v: str) -> int:
    return int(v.split(".")[0])


def check_locks(locks: dict[str, dict | None], today: date) -> list[str]:
    """The lockfile failures (empty list = pass)."""
    errors = []
    if today > EXPIRES:
        errors.append(f"the {ADVISORY} ignore expired on {EXPIRES}: decide again")
    any_old = False
    for name, lock in locks.items():
        if lock is None:
            errors.append(f"{name}: missing or unparseable; cannot check {ADVISORY}")
            continue
        versions = [p.get("version", "") for p in lock.get("package", [])
                    if p.get("name") == "curve25519-dalek"]
        old = set()
        for v in versions:
            try:
                if below_fixed(v):
                    old.add(v)
            except ValueError:
                errors.append(f"{name}: curve25519-dalek has an unreadable version {v!r} ({ADVISORY})")
        for v in sorted(old):
            any_old = True
            if major(v) != ALLOWED_LINE:
                errors.append(
                    f"{name}: curve25519-dalek {v}: only the {ALLOWED_LINE}.x line is covered by "
                    f"the {ADVISORY} ignore; move it to {'.'.join(map(str, FIXED))} or later"
                )
    if not any_old and not any(lock is None for lock in locks.values()):
        errors.append(
            f"no curve25519-dalek below {'.'.join(map(str, FIXED))} in {', '.join(locks)}: "
            f"the {ADVISORY} ignore is stale, remove it and this check"
        )
    return errors


def scanned(path: str) -> bool:
    """The build configuration this check reads: never tests, fixtures or this script."""
    p = Path(path)
    name = p.name
    if path == SELF or "fixtures" in p.parts:
        return False
    if re.search(r"(?:^test_.*|_tests?)\.(?:py|rs|sh)$", name):
        return False
    if path.startswith((".github/", "scripts/")) or name.endswith(".sh"):
        return True
    if name in ("Cargo.toml", "build.rs", "rust-toolchain", "rust-toolchain.toml", "Makefile",
                "justfile", "Justfile") or name.startswith("Dockerfile"):
        return True
    return p.parent.name == ".cargo" and name in ("config", "config.toml")


def _line_of(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


def check_text(path: str, text: str) -> list[str]:
    """The refused build settings and non-stable toolchains in one file."""
    errors = []
    why = f"can compile the curve25519-dalek 4.x AVX-512 backend ({ADVISORY})"
    for m in CFG_NIGHTLY.finditer(text):
        errors.append(f"{path}:{_line_of(text, m.start())}: --cfg nightly {why}")
    if Path(path).name == "rust-toolchain" and "[toolchain]" not in text:
        # The legacy one-line form: the whole file is the channel name.
        for n, line in enumerate(text.splitlines(), 1):
            if line.strip() and not STABLE.match(line.strip()):
                errors.append(f"{path}:{n}: Rust toolchain '{line.strip()}' is not stable ({ADVISORY})")
    for n, line in enumerate(text.splitlines(), 1):
        for what, rx in REFUSED:
            if rx.search(line):
                errors.append(f"{path}:{n}: {what} {why}")
        checks = []
        if path.startswith(".github/workflows/"):
            checks.append(WORKFLOW_TOOLCHAIN)
        if Path(path).name.startswith("rust-toolchain"):
            checks.append(TOOLCHAIN_CHANNEL)
        if Path(path).name.startswith("Dockerfile"):
            checks.append(DOCKER_TOOLCHAIN)
        for rx in checks:
            m = rx.search(line) if rx is DOCKER_TOOLCHAIN else rx.match(line)
            if m and not STABLE.match(m.group(1)) and not m.group(1).startswith("${RUST_VERSION"):
                errors.append(f"{path}:{n}: Rust toolchain '{m.group(1)}' is not stable ({ADVISORY})")
    return errors


def tracked(root: Path) -> list[str] | None:
    """The tracked files, or None when git cannot list them (the check then fails closed)."""
    r = subprocess.run(["git", "-c", f"safe.directory={root.resolve()}", "ls-files", "-z"],
                       cwd=root, capture_output=True)
    if r.returncode != 0:
        return None
    return [f for f in r.stdout.decode().split("\0") if f]


def check_tree(root: Path, files: list[str] | None) -> list[str]:
    if files is None:
        return [f"git ls-files failed in {root}: the build files cannot be checked ({ADVISORY})"]
    missing = [f for f in MUST_SEE if f not in files]
    if missing:
        return [f"git ls-files in {root} does not list {', '.join(missing)}: the list is blind ({ADVISORY})"]
    errors = []
    for path in sorted(f for f in files if scanned(f)):
        target = root / path
        if target.is_symlink():
            errors.append(f"{path}: a symlinked build file cannot be checked ({ADVISORY})")
            continue
        try:
            text = target.read_text(encoding="utf-8")
        except FileNotFoundError:
            continue
        except UnicodeDecodeError:
            errors.append(f"{path}: not UTF-8; cannot be checked ({ADVISORY})")
            continue
        errors += check_text(path, text)
    return errors


def load_locks(root: Path) -> dict[str, dict | None]:
    out: dict[str, dict | None] = {}
    for name in LOCKFILES:
        try:
            with open(root / name, "rb") as f:
                out[name] = tomllib.load(f)
        except (OSError, tomllib.TOMLDecodeError):
            out[name] = None
    return out


def _lock(*pkgs: tuple[str, str]) -> dict:
    return {"package": [{"name": n, "version": v} for n, v in pkgs]}


def self_test() -> None:
    # Dates derive from EXPIRES, so renewing the window can never leave the
    # expiry case testing a day that is no longer past it.
    ok_day = EXPIRES - timedelta(days=30)
    old = _lock(("curve25519-dalek", "4.1.3"), ("ed25519-dalek", "2.2.0"))
    fixed = _lock(("curve25519-dalek", "5.1.0"), ("ed25519-dalek", "3.0.0"))
    five_oh = _lock(("curve25519-dalek", "5.0.0"))
    lock_cases = [
        ("4.x in both", {"a": old, "b": old}, ok_day, 0),
        ("last day of the window", {"a": old, "b": old}, EXPIRES, 0),
        ("expired", {"a": old, "b": old}, EXPIRES + timedelta(days=1), 1),
        ("5.0.0 is never accepted", {"a": old, "b": five_oh}, ok_day, 1),
        ("4.x beside 5.1.0", {"a": old, "b": fixed}, ok_day, 0),
        ("stale: only 5.1.0", {"a": fixed, "b": fixed}, ok_day, 1),
        ("stale: none at all", {"a": _lock(("serde", "1.0.0")), "b": fixed}, ok_day, 1),
        ("unreadable lockfile", {"a": old, "b": None}, ok_day, 1),
        ("5.1.0 prerelease is not fixed", {"a": old, "b": _lock(("curve25519-dalek", "5.1.0-pre.1"))}, ok_day, 1),
        ("unreadable version", {"a": old, "b": _lock(("curve25519-dalek", "x"))}, ok_day, 1),
    ]
    wf = ".github/workflows/x.yml"
    text_cases = [
        ("floating stable action", wf, "          toolchain: stable\n", 0),
        ("numbered toolchain", wf, '          toolchain: "1.99.1"\n', 0),
        ("stable toolchain file", "rust-toolchain.toml", '[toolchain]\nchannel = "stable"\n', 0),
        ("serial backend", ".cargo/config.toml",
         "[build]\nrustflags = ['--cfg', 'curve25519_dalek_backend=\"serial\"']\n", 0),
        ("crt-static flag", wf, "  RUSTFLAGS: -Ctarget-feature=+crt-static\n", 0),
        ("dockerfile default stable", "Dockerfile.builder",
         "ARG RUST_VERSION=stable\nRUN rustup-init -y --default-toolchain ${RUST_VERSION}\n", 0),
        ("cfg nightly unrelated word", "scripts/x.sh", "echo nightly build at 02:00\n", 0),
        ("bootstrap override", wf, "        env:\n          RUSTC_BOOTSTRAP: 1\n", 1),
        ("bootstrap in a script", "scripts/build.sh", "RUSTC_BOOTSTRAP=1 cargo build\n", 1),
        ("cfg nightly", "scripts/build.sh", 'RUSTFLAGS="--cfg nightly" cargo build\n', 1),
        ("cfg=nightly", "scripts/build.sh", "RUSTFLAGS=--cfg=nightly cargo build\n", 1),
        ("CARGO_BUILD_RUSTFLAGS", wf, "  CARGO_BUILD_RUSTFLAGS: --cfg nightly\n", 1),
        ("CARGO_ENCODED_RUSTFLAGS escape", "scripts/build.sh",
         "export CARGO_ENCODED_RUSTFLAGS=$'--cfg\\x1fnightly'\n", 1),
        ("CARGO_ENCODED_RUSTFLAGS raw", "scripts/build.sh",
         "CARGO_ENCODED_RUSTFLAGS='--cfg\x1fnightly'\n", 1),
        ("cfg nightly in config", "crates/x/.cargo/config.toml", '[build]\nrustflags = ["--cfg", "nightly"]\n', 1),
        ("cfg nightly split across lines", ".cargo/config.toml",
         '[build]\nrustflags = [\n  "--cfg",\n  "nightly",\n]\n', 1),
        ("backend simd", "scripts/build.sh", 'RUSTFLAGS=\'--cfg curve25519_dalek_backend="simd"\' cargo build\n', 1),
        ("backend avx512", "Dockerfile", 'ENV RUSTFLAGS=--cfg=curve25519_dalek_backend=\\"avx512\\"\n', 1),
        ("backend unstable_avx512", "scripts/b.sh", "--cfg curve25519_dalek_backend=unstable_avx512\n", 1),
        ("avx512 features", wf, "  RUSTFLAGS: -Ctarget-feature=+avx512ifma,+avx512vl\n", 1),
        ("avx512vl in build.rs", "crates/x/build.rs", 'println!("cargo:rustc-env=X=+avx512vl");\n', 1),
        ("native cpu", "scripts/build.sh", "export RUSTFLAGS='-C target-cpu=native'\n", 1),
        ("cargo +nightly", "scripts/build.sh", "cargo +nightly build\n", 1),
        ("nightly toolchain action", wf, "      - uses: dtolnay/rust-toolchain@nightly\n", 1),
        ("nightly toolchain input", wf, "          toolchain: nightly\n", 2),
        ("matrix toolchain", wf, "          toolchain: ${{ matrix.rust }}\n", 1),
        ("toolchain file nightly", "rust-toolchain.toml", '[toolchain]\nchannel = "nightly-2026-11-01"\n', 2),
        ("dockerfile nightly default", "Dockerfile.builder", "ARG RUST_VERSION=nightly\n", 2),
        ("dockerfile nightly install", "Dockerfile.builder",
         "RUN rustup-init -y --default-toolchain nightly\n", 2),
        ("cargo +beta", "Dockerfile.node", "RUN cargo +beta build\n", 1),
        ("RUSTUP_TOOLCHAIN nightly", wf, "      RUSTUP_TOOLCHAIN: nightly-2026-11-01\n", 2),
        ("rustup override", wf, "        run: rustup override set nightly\n", 1),
        ("rustup run", "scripts/b.sh", "rustup run nightly cargo build\n", 1),
        ("rustup default beta", "scripts/b.sh", "rustup default beta\n", 1),
        ("one-line toolchain file", "rust-toolchain", "nightly-2026-11-01\n", 1),
        ("one-line stable toolchain file", "rust-toolchain", "stable\n", 0),
        ("escaped-quote cfg", "Dockerfile", 'ENV RUSTFLAGS=--cfg=\\"nightly\\"\n', 1),
        ("uppercase 0x1F escape", "scripts/b.sh", "CARGO_ENCODED_RUSTFLAGS=$'--cfg\\x1Fnightly'\n", 1),
        ("lowercase bootstrap", "scripts/b.sh", "set rustc_bootstrap=1\n", 1),
        ("rustc wrapper", ".cargo/config.toml", '[build]\nrustc-wrapper = "/tmp/w"\n', 1),
        ("RUSTC_WRAPPER env", wf, "  RUSTC_WRAPPER: ./wrap.sh\n", 1),
        ("replacement rustc", ".cargo/config.toml", '[build]\nrustc = "/tmp/rustc"\n', 1),
        ("sccache wrapper", wf, "  RUSTC_WRAPPER: sccache\n", 0),
        ("rustup override with a flag first", wf, "        run: rustup override set --path . nightly\n", 1),
        ("RUSTC env", wf, "  RUSTC: /tmp/rustc\n", 1),
        ("export RUSTC", "scripts/b.sh", "export RUSTC=/tmp/rustc\n", 1),
        ("rustc version echo", "scripts/b.sh", 'echo "rustc: $(rustc -V)"\n', 0),
        ("step name mentions rustc", wf, "      - name: Print rustc: version\n", 0),
    ]
    scan_cases = [
        (".github/workflows/ci.yml", True), ("scripts/release/build.sh", True), (SELF, False),
        ("crates/x/Cargo.toml", True), (".cargo/config.toml", True), ("crates/x/.cargo/config", True),
        ("rust-toolchain.toml", True), ("crates/x/build.rs", True), ("Dockerfile.builder", True),
        ("crates/x/src/lib.rs", False), ("crates/x/tests/t.rs", False), ("scripts/fixtures/x.sh", False),
        (".cargo/audit.toml", False), ("deny.toml", False), ("crates/x/tests/Cargo.toml", True),
        ("bootstrap.sh", True), (".github/actions/a/action.yml", True), ("Makefile", True),
    ]
    tree_cases = [("git failed", None, 1), ("blind list", ["README.md"], 1)]
    bad = []
    for name, locks, day, want in lock_cases:
        got = len(check_locks(locks, day))
        if got != want:
            bad.append(f"lock {name}: expected {want} failure(s), got {got}")
    for name, path, text, want in text_cases:
        got = len(check_text(path, text))
        if got != want:
            bad.append(f"text {name}: expected {want} failure(s), got {got}: {check_text(path, text)}")
    for path, want in scan_cases:
        if scanned(path) != want:
            bad.append(f"scanned({path}) should be {want}")
    for name, files, want in tree_cases:
        got = len(check_tree(Path("."), files))
        if got != want:
            bad.append(f"tree {name}: expected {want} failure(s), got {got}")
    if bad:
        print("self-test FAILED:", *bad, sep="\n  ")
        sys.exit(1)
    print(f"self-test: {len(lock_cases) + len(text_cases) + len(scan_cases) + len(tree_cases)} cases pass")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default=".")
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()
    if args.self_test:
        self_test()
        return
    root = Path(args.root)
    errors = check_locks(load_locks(root), date.today()) + check_tree(root, tracked(root))
    if errors:
        print(f"{ADVISORY} ignore check failed:", *errors, sep="\n  ")
        sys.exit(1)
    print(
        f"{ADVISORY}: curve25519-dalek < 5.1.0 only on the 4.x line, no build setting "
        f"compiles its AVX-512 backend; ignore expires {EXPIRES}"
    )


if __name__ == "__main__":
    main()
