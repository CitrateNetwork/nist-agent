//! Tripwires for CI gates and supply-chain hygiene that `cargo test`
//! would otherwise never exercise.
//!
//! - The Rule-5 no-unwrap gate (`scripts/ci/check_no_unwraps.py`) must
//!   actually scan this workspace's `crates/*/src` layout in full-scan
//!   mode: a bare `.unwrap()` in a fixture production file is flagged,
//!   and one inside an in-file `#[cfg(test)] mod` is not. Scanning
//!   resumes after the test module (inline or external declaration), so
//!   production code placed after tests is still checked.
//! - The TLA+ workflow fetches a pinned `tla2tools.jar` tag and
//!   checksum-verifies it (never `releases/latest`).
//! - Private-key and token buffers stay on the zeroize path.
//!
//! Fixture trees live under `target/` (never the source tree, never the
//! host), unique per test so parallel runs don't collide.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate lives at crates/<name>")
        .to_path_buf()
}

fn read_repo_file(rel: &str) -> String {
    fs::read_to_string(repo_root().join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

/// Lines that are not YAML/shell comments.
fn effective_lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect()
}

// ── Rule-5 no-unwrap gate ───────────────────────────────────────────

/// Build a minimal agentile-equipped project containing a copy of the
/// gate and its helper, plus one fixture crate with `lib_rs` as its
/// `src/lib.rs`. Returns the fixture root.
fn unwrap_gate_fixture(tag: &str, lib_rs: &str) -> PathBuf {
    let dir = repo_root()
        .join("target")
        .join("tmp-ci-gate-tripwires")
        .join(format!("{tag}-{}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).expect("clear stale fixture");
    }
    fs::create_dir_all(dir.join(".agentile")).expect("mk .agentile");
    fs::create_dir_all(dir.join("scripts/ci")).expect("mk scripts/ci");
    fs::create_dir_all(dir.join("scripts/index")).expect("mk scripts/index");
    fs::create_dir_all(dir.join("crates/demo/src")).expect("mk crate");
    fs::copy(
        repo_root().join("scripts/ci/check_no_unwraps.py"),
        dir.join("scripts/ci/check_no_unwraps.py"),
    )
    .expect("copy gate");
    fs::copy(
        repo_root().join("scripts/index/_common.py"),
        dir.join("scripts/index/_common.py"),
    )
    .expect("copy gate helper");
    fs::write(dir.join("crates/demo/src/lib.rs"), lib_rs).expect("write fixture");
    dir
}

/// Write an extra file into a fixture, creating parent directories.
fn write_fixture_file(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mk fixture dir");
    }
    fs::write(path, body).expect("write fixture file");
}

fn run_unwrap_gate(root: &Path) -> (i32, String) {
    run_unwrap_gate_with(root, &[])
}

fn run_unwrap_gate_with(root: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new("python3")
        .arg(root.join("scripts/ci/check_no_unwraps.py"))
        .args(args)
        .current_dir(root)
        .output()
        .expect("python3 must be runnable (CI + dev hosts ship it)");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code().unwrap_or(-1), log)
}

#[test]
fn unwrap_gate_full_scan_flags_prod_unwrap_under_crates() {
    let root = unwrap_gate_fixture(
        "prod",
        "pub fn parse(s: &str) -> u32 {\n    s.parse::<u32>().unwrap()\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "full-scan mode must flag a bare .unwrap() in crates/*/src; got {code}: {log}"
    );
    assert!(
        log.contains("crates/demo/src/lib.rs:2"),
        "violation must cite the file: {log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_ignores_unwrap_inside_in_file_test_module() {
    let root = unwrap_gate_fixture(
        "testmod",
        "pub fn one() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        let v: Option<u32> = Some(super::one());\n        assert_eq!(v.unwrap(), 1);\n    }\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 0,
        "test-module unwraps are not production code; got {code}: {log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

/// Assert the gate flags exactly one violation, at `crates/demo/src/lib.rs:<line>`.
fn assert_flags_only_line(root: &Path, line: usize, why: &str) {
    let (code, log) = run_unwrap_gate(root);
    assert_eq!(code, 1, "{why}; got {code}: {log}");
    assert!(
        log.contains(&format!("crates/demo/src/lib.rs:{line}:")),
        "{why}: violation must cite line {line}: {log}"
    );
    assert!(
        log.contains("=== rust: 1 violations ==="),
        "{why}: only the production unwrap may be flagged: {log}"
    );
}

#[test]
fn unwrap_gate_resumes_after_inline_test_module() {
    // Rust does not require tests last: production code after an inline
    // test module is still production code and must be scanned.
    let root = unwrap_gate_fixture(
        "after-inline",
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert_eq!(Some(1).unwrap(), 1);\n    }\n}\n\npub fn parse(s: &str) -> u32 {\n    s.parse::<u32>().unwrap()\n}\n",
    );
    assert_flags_only_line(
        &root,
        10,
        "a production unwrap after an inline test module must be flagged",
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_resumes_after_external_test_module_declaration() {
    // `#[cfg(test)] mod tests;` declares a module in another file; it has
    // no body here, so nothing after it in this file is test code.
    let root = unwrap_gate_fixture(
        "after-external",
        "#[cfg(test)]\nmod tests;\n\npub fn parse(s: &str) -> u32 {\n    s.parse::<u32>().unwrap()\n}\n",
    );
    assert_flags_only_line(
        &root,
        5,
        "a production unwrap after an external test module declaration must be flagged",
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_test_module_end_ignores_braces_in_strings_and_comments() {
    // An unbalanced `{` inside a string, char or comment in the test
    // module must not keep the gate "inside tests" for the rest of the file.
    let root = unwrap_gate_fixture(
        "braces",
        "#[cfg(test)]\nmod tests {\n    // {\n    /* { */\n    const S: &str = \"{\\\"{\";\n    const R: &str = r#\"{\"#;\n    const C: char = '{';\n    fn f<'a>(x: &'a str) -> &'a str { x }\n    #[test]\n    fn t() {\n        assert_eq!(Some(1).unwrap(), 1);\n    }\n}\n\npub fn parse(s: &str) -> u32 {\n    s.parse::<u32>().unwrap()\n}\n",
    );
    assert_flags_only_line(
        &root,
        16,
        "braces in literals and comments must not extend the test module",
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_scans_code_after_test_module_on_the_same_line() {
    // The test module ends mid-line; the production item that follows on
    // that line is still production code.
    let root = unwrap_gate_fixture(
        "same-line",
        "#[cfg(test)]\nmod tests { fn t() { Some(1).unwrap(); } } pub fn a(s: &str) -> u32 { s.parse::<u32>().unwrap() }\n#[cfg(test)]\nmod more; pub fn b(s: &str) -> u32 { s.parse::<u32>().unwrap() }\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "same-line production unwraps must be flagged; got {code}: {log}"
    );
    assert!(
        log.contains("crates/demo/src/lib.rs:2:") && log.contains("crates/demo/src/lib.rs:4:"),
        "both same-line production unwraps must be cited: {log}"
    );
    assert!(
        log.contains("=== rust: 2 violations ==="),
        "the in-module unwrap must not be flagged: {log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_cfg_test_attribute_does_not_exempt_the_next_line() {
    // `#[cfg(test)]` gates only the item it is attached to; a production
    // item on the same line after it is still production code.
    let root = unwrap_gate_fixture(
        "attr-line",
        "#[cfg(test)]\nconst T: () = (); pub fn a(s: &str) -> u32 { s.parse::<u32>().unwrap() }\n",
    );
    assert_flags_only_line(
        &root,
        2,
        "a #[cfg(test)] attribute must not exempt production code on the next line",
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_pragma_counts_only_in_a_comment() {
    // The `// allow-unwrap:` pragma exempts a line only when it is a real
    // comment; the same text inside a string literal is not a pragma.
    let root = unwrap_gate_fixture(
        "pragma",
        "pub fn a(o: Option<u32>) -> u32 {\n    o.unwrap() // allow-unwrap: caller checked is_some\n}\npub fn b(o: Option<u32>) -> u32 {\n    let _s = \"// allow-unwrap: not a comment\"; o.unwrap()\n}\npub fn c() -> char {\n    let _q = '\\''; let _t = \"'\"; Some('x').unwrap()\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "only the commented pragma may exempt; got {code}: {log}"
    );
    assert!(
        log.contains("crates/demo/src/lib.rs:5:") && log.contains("crates/demo/src/lib.rs:8:"),
        "the string-borne pragma and the line after an escaped char must be flagged: {log}"
    );
    assert!(
        log.contains("=== rust: 2 violations ==="),
        "the commented pragma line must stay exempt: {log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_scans_every_file_under_src_strictly() {
    // The gate does not infer that a whole file is test-only: a decoy
    // `#[cfg(test)] mod x;` in a stray file could otherwise hide a crate
    // root or a production module. Files under src/ are always scanned,
    // whatever their name; test code there uses `.expect()` or the pragma.
    let root = unwrap_gate_fixture(
        "src-strict",
        "mod prod;\n#[cfg(test)]\nmod tests;\nmod attest_report;\nmod latest_block;\nmod benches;\npub fn r(o: Option<u32>) -> u32 {\n    o.unwrap()\n}\n",
    );
    for (rel, body) in [
        ("crates/demo/src/mod.rs", "#[cfg(test)]\nmod lib;\n"),
        ("crates/demo/src.rs", "#[cfg(test)]\nmod src;\n"),
        (
            "crates/demo/src/tests.rs",
            "pub fn t() -> u32 {\n    Some(1).unwrap()\n}\n",
        ),
        (
            "crates/demo/src/prod.rs",
            "pub fn p() -> u32 {\n    Some(2).unwrap()\n}\n",
        ),
        (
            "crates/demo/src/attest_report.rs",
            "pub fn a() -> u32 {\n    Some(3).unwrap()\n}\n",
        ),
        (
            "crates/demo/src/latest_block.rs",
            "pub fn l() -> u32 {\n    Some(4).unwrap()\n}\n",
        ),
        (
            "crates/demo/src/benches/mod.rs",
            "pub fn b() -> u32 {\n    Some(5).unwrap()\n}\n",
        ),
        (
            "crates/demo/src/tests/inner.rs",
            "pub fn i() -> u32 {\n    Some(6).unwrap()\n}\n",
        ),
        (
            "crates/demo/tests/it.rs",
            "#[test]\nfn it() {\n    Some(7).unwrap();\n}\n",
        ),
    ] {
        write_fixture_file(&root, rel, body);
    }
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "every src/ file must be scanned; got {code}: {log}"
    );
    for rel in [
        "crates/demo/src/lib.rs:8:",
        "crates/demo/src/tests.rs:2:",
        "crates/demo/src/prod.rs:2:",
        "crates/demo/src/attest_report.rs:2:",
        "crates/demo/src/latest_block.rs:2:",
        "crates/demo/src/benches/mod.rs:2:",
        "crates/demo/src/tests/inner.rs:2:",
    ] {
        assert!(log.contains(rel), "{rel} must be flagged: {log}");
    }
    assert!(
        !log.contains("crates/demo/tests/it.rs"),
        "the crate-level tests/ dir holds integration tests: {log}"
    );
    // --files mode reaches the same verdict for a single changed file.
    let (code, log) = run_unwrap_gate_with(&root, &["--files", "crates/demo/src/tests.rs"]);
    assert_eq!(code, 1, "--files must scan src/tests.rs; got {code}: {log}");
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_scans_a_module_any_target_declares_for_production() {
    // lib.rs declares `shared` only for tests, but main.rs builds it into
    // the binary: shared.rs is production code.
    let root = unwrap_gate_fixture("lib-and-bin", "#[cfg(test)]\nmod shared;\n");
    write_fixture_file(
        &root,
        "crates/demo/src/main.rs",
        "mod shared;\nfn main() {\n    println!(\"{}\", shared::v());\n}\n",
    );
    write_fixture_file(
        &root,
        "crates/demo/src/shared.rs",
        "pub fn v() -> u32 {\n    \"7\".parse::<u32>().unwrap()\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "a module the binary builds is production; got {code}: {log}"
    );
    assert!(log.contains("crates/demo/src/shared.rs:2:"), "{log}");
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_allows_attributes_between_cfg_test_and_mod() {
    let root = unwrap_gate_fixture(
        "attrs",
        "#[cfg(test)]\n#[allow(clippy::unwrap_used)]\nmod tests {\n    #[test]\n    fn t() {\n        assert_eq!(Some(1).unwrap(), 1);\n    }\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 0,
        "a cfg(test) module with extra attributes is test code; got {code}: {log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_follows_path_and_include_targets_outside_the_scan_roots() {
    // Code pulled in by `#[path]` (also via cfg_attr) or `include!` is
    // compiled into the crate even when it lives outside crates/ or src/.
    let root = unwrap_gate_fixture(
        "path-include",
        "#[path = \"../../../shared/a.rs\"]\npub mod a;\n#[cfg_attr(all(), path = r\"../../../shared/b.rs\")]\npub mod b;\npub mod c {\n    include!(\"../../../shared/c.rs\");\n}\n",
    );
    for (rel, body) in [
        (
            "shared/a.rs",
            "pub fn a(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n",
        ),
        (
            "shared/b.rs",
            "pub fn b(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n",
        ),
        (
            "shared/c.rs",
            "pub fn c(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n",
        ),
    ] {
        write_fixture_file(&root, rel, body);
    }
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "path/include targets must be scanned; got {code}: {log}"
    );
    for rel in ["shared/a.rs:2:", "shared/b.rs:2:", "shared/c.rs:2:"] {
        assert!(log.contains(rel), "{rel} must be flagged: {log}");
    }
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_path_and_include_fail_closed() {
    // Each case pulls crates/demo/tests/h.rs (an excluded integration-test
    // path) into the library. Either the gate resolves the reference and
    // scans h.rs, or it cannot and reports the reference itself: it never
    // passes silently.
    let h = "pub fn h(o: Option<u8>) -> u8 { o.unwrap() }\n";
    let resolved = [
        (
            "comment-path",
            "#[path = /* c */ \"../tests/h.rs\"]\npub mod h;\n",
        ),
        (
            "comment-include",
            "pub mod h {\n    include!(/* c */ \"../tests/h.rs\");\n}\n",
        ),
        (
            "escaped-path",
            "#[path = \"../tests/h\\x2ers\"]\npub mod h;\n",
        ),
        (
            "bracket-include",
            "pub mod h {\n    include![\"../tests/h.rs\"];\n}\n",
        ),
        (
            "nested-path",
            "pub mod a {\n    #[path = \"../../tests/h.rs\"]\n    pub mod h;\n}\n",
        ),
    ];
    for (tag, lib) in resolved {
        let root = unwrap_gate_fixture(tag, lib);
        write_fixture_file(&root, "crates/demo/tests/h.rs", h);
        write_fixture_file(&root, "crates/demo/src/a/keep.rs", "pub fn k() {}\n");
        let (code, log) = run_unwrap_gate(&root);
        assert_eq!(code, 1, "{tag}: h.rs must be scanned; got {code}: {log}");
        assert!(log.contains("crates/demo/tests/h.rs:1:"), "{tag}: {log}");
        fs::remove_dir_all(&root).expect("clean fixture");
    }
    let unresolved = [
        (
            "concat-include",
            "pub mod h {\n    include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/tests/h.rs\"));\n}\n",
            2,
        ),
        (
            "macro-include",
            "macro_rules! inc {\n    ($p:literal) => {\n        include!($p);\n    };\n}\npub mod h {\n    inc!(\"../tests/h.rs\");\n}\n",
            3,
        ),
        ("missing-path", "#[path = \"../tests/nope.rs\"]\npub mod h;\n", 1),
        (
            "include-alias",
            "use std::include as grab;\npub mod h {\n    grab!(\"../tests/h.rs\");\n}\n",
            1,
        ),
        ("missing-mod-file", "pub mod gone;\n", 1),
        (
            "tt-forwarded-mod",
            "macro_rules! emit {\n    ($($t:tt)*) => {\n        $($t)*;\n    };\n}\nemit!(pub mod h);\n",
            6,
        ),
        (
            "split-mod-keyword",
            "macro_rules! emit {\n    ($k:tt, $n:tt) => {\n        pub $k $n;\n    };\n}\nemit!(mod, h);\n",
            6,
        ),
        (
            "macro-body-semicolon-from-call",
            "macro_rules! emit {\n    ($t:tt) => {\n        pub mod h $t\n    };\n}\n",
            3,
        ),
        (
            "macro-wraps-tokens-in-mod",
            "macro_rules! wrap {\n    ($($t:tt)*) => {\n        pub mod h { $($t)* }\n    };\n}\n",
            3,
        ),
        (
            "macro-body-mod",
            "macro_rules! decl {\n    () => {\n        pub mod h;\n    };\n}\n",
            3,
        ),
        (
            "macro-body-path",
            "macro_rules! decl {\n    () => {\n        #[path = \"h.rs\"]\n        pub mod h;\n    };\n}\n",
            3,
        ),
        (
            "include-by-name",
            "macro_rules! call {\n    ($m:ident, $a:literal) => {\n        $m!($a);\n    };\n}\npub mod h {\n    call!(include, \"../tests/h.rs\");\n}\n",
            7,
        ),
        (
            "attr-key-metavar",
            "macro_rules! m {\n    ($k:ident) => {\n        #[$k = \"../tests/h.rs\"]\n        pub mod h;\n    };\n}\nm!(path);\n",
            3,
        ),
        (
            "cfg-attr-concat",
            "#[cfg_attr(all(), path = concat!(\"../tests/\", \"h.rs\"))]\npub mod h;\n",
            1,
        ),
    ];
    for (tag, lib, line) in unresolved {
        let root = unwrap_gate_fixture(tag, lib);
        write_fixture_file(&root, "crates/demo/tests/h.rs", h);
        // A clean decoy where a definition-site guess would look.
        write_fixture_file(&root, "crates/demo/src/h.rs", "pub fn d() {}\n");
        let (code, log) = run_unwrap_gate(&root);
        assert_eq!(
            code, 1,
            "{tag}: an unresolved reference must fail; got {code}: {log}"
        );
        assert!(
            log.contains(&format!("crates/demo/src/lib.rs:{line}:")) && log.contains("unresolved"),
            "{tag}: the reference must be reported at line {line}: {log}"
        );
        fs::remove_dir_all(&root).expect("clean fixture");
    }
    // An ordinary `path` binding is not an attribute and is not reported.
    let root = unwrap_gate_fixture(
        "path-binding",
        "pub fn p() -> &'static str {\n    let path = \"x\";\n    path\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 0,
        "a `let path` binding is not a reference; got {code}: {log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_follows_modules_of_a_path_loaded_file() {
    // rustc treats a file loaded through #[path] like mod.rs: its child
    // modules sit next to it, here in the excluded tests/ directory.
    let root = unwrap_gate_fixture(
        "path-children",
        "#[path = \"../tests/imp.rs\"]\npub mod imp;\n",
    );
    write_fixture_file(&root, "crates/demo/tests/imp.rs", "pub mod h;\n");
    write_fixture_file(
        &root,
        "crates/demo/tests/h.rs",
        "pub fn h(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "children of a #[path] file are production; got {code}: {log}"
    );
    assert!(log.contains("crates/demo/tests/h.rs:2:"), "{log}");
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_module_resolution_is_order_independent() {
    // Each tree hides a production unwrap in a test-named file outside
    // src/ that rustc compiles as a module; a decoy sits where a wrong
    // module-directory guess would look.
    let h = "pub fn f(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n";
    /// (fixture tag, lib.rs, extra files, expected violation prefix)
    type Case<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)], &'a str);
    let cases: [Case; 3] = [
        (
            // imp.rs sorts before src/: its module directory must already
            // be known (mod-rs, via #[path]) when it is scanned.
            "order",
            "#[path = \"../imp.rs\"]\npub mod imp;\n",
            &[
                ("crates/demo/imp.rs", "pub mod h_test;\n"),
                ("crates/demo/imp/h_test.rs", "// decoy\n"),
                ("crates/demo/h_test.rs", h),
            ],
            "crates/demo/h_test.rs:2:",
        ),
        (
            // A cfg_attr path may not apply; the default file still counts.
            "cfg-attr-default",
            "#[path = \"../tests/imp.rs\"]\npub mod imp;\n",
            &[
                (
                    "crates/demo/tests/imp.rs",
                    "#[cfg_attr(any(), path = \"imp.rs\")]\npub mod h;\n",
                ),
                ("crates/demo/tests/h.rs", h),
            ],
            "crates/demo/tests/h.rs:2:",
        ),
        (
            // build.rs is a crate root: its modules sit next to it.
            "build-script",
            "pub fn one() -> u32 {\n    1\n}\n",
            &[
                ("crates/demo/Cargo.toml", "[package]\nname = \"demo\"\n"),
                (
                    "crates/demo/build.rs",
                    "mod gen_test;\nfn main() {\n    let _ = gen_test::f(Some(1));\n}\n",
                ),
                ("crates/demo/build/gen_test.rs", "// decoy\n"),
                ("crates/demo/gen_test.rs", h),
            ],
            "crates/demo/gen_test.rs:2:",
        ),
    ];
    for (tag, lib, files, want) in cases {
        let root = unwrap_gate_fixture(tag, lib);
        for (rel, body) in files {
            write_fixture_file(&root, rel, body);
        }
        let (code, log) = run_unwrap_gate(&root);
        assert_eq!(
            code, 1,
            "{tag}: the hidden module must be scanned; got {code}: {log}"
        );
        assert!(log.contains(want), "{tag}: {want} must be flagged: {log}");
        fs::remove_dir_all(&root).expect("clean fixture");
    }
    // A module declared from a macro variable cannot be followed.
    let root = unwrap_gate_fixture(
        "mod-metavar",
        "macro_rules! m {\n    ($n:ident) => {\n        pub mod $n;\n    };\n}\nm!(h);\n",
    );
    write_fixture_file(&root, "crates/demo/src/h.rs", "pub fn f() {}\n");
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(code, 1, "mod $n must fail closed; got {code}: {log}");
    assert!(
        log.contains("crates/demo/src/lib.rs:3:") && log.contains("unresolved"),
        "{log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_follows_a_long_include_chain() {
    // Each include! link needs another resolution round; the gate must
    // reach the end (or fail closed), never stop silently.
    let root = unwrap_gate_fixture("chain", "#[path = \"../tests/root.rs\"]\npub mod r;\n");
    let links = 80;
    write_fixture_file(
        &root,
        "crates/demo/tests/root.rs",
        &format!("include!(\"../inc/i{:03}.rs\");\n", links - 1),
    );
    for k in 1..links {
        write_fixture_file(
            &root,
            &format!("crates/demo/inc/i{k:03}.rs"),
            &format!("include!(\"i{:03}.rs\");\n", k - 1),
        );
        write_fixture_file(
            &root,
            &format!("crates/demo/inc/i{k:03}/h.rs"),
            "// decoy\n",
        );
    }
    write_fixture_file(&root, "crates/demo/inc/i000.rs", "pub mod h;\n");
    write_fixture_file(
        &root,
        "crates/demo/tests/h.rs",
        "pub fn f(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "the end of the chain must be reached; got {code}: {log}"
    );
    assert!(
        log.contains("crates/demo/tests/h.rs:2:") || log.contains("did not converge"),
        "{log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[cfg(unix)]
#[test]
fn unwrap_gate_does_not_read_a_symlinked_manifest() {
    let root = unwrap_gate_fixture("toml-link", "pub fn one() -> u32 {\n    1\n}\n");
    let outside = root.with_extension("outside.toml");
    fs::write(&outside, "[lib]\npath = \"/etc/hostname.rs\"\n").expect("write outside toml");
    std::os::unix::fs::symlink(&outside, root.join("crates/demo/Cargo.toml")).expect("link");
    for args in [&[][..], &["--files", "crates/demo/src/lib.rs"][..]] {
        let (code, log) = run_unwrap_gate_with(&root, args);
        assert_eq!(
            code, 1,
            "a symlinked manifest must fail closed ({args:?}); got {code}: {log}"
        );
        assert!(
            log.contains("crates/demo/Cargo.toml:0: symlink"),
            "{args:?}: {log}"
        );
        assert!(!log.contains("hostname"), "{args:?}: {log}");
    }
    fs::remove_dir_all(&root).expect("clean fixture");
    fs::remove_file(&outside).expect("clean outside toml");
}

#[test]
fn unwrap_gate_scans_workspace_members_outside_the_scan_folders() {
    let root = unwrap_gate_fixture("ws-member", "pub fn one() -> u32 {\n    1\n}\n");
    write_fixture_file(
        &root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/demo\", \"components/*\"]\n",
    );
    write_fixture_file(
        &root,
        "components/agent/Cargo.toml",
        "[package]\nname = \"agent\"\n",
    );
    write_fixture_file(
        &root,
        "components/agent/src/lib.rs",
        "pub fn f(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "a workspace member must be scanned; got {code}: {log}"
    );
    assert!(log.contains("components/agent/src/lib.rs:2:"), "{log}");
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_member_globs_match_dot_directories_and_recursive_patterns() {
    // cargo's glob matches names starting with `.` and `**` across levels.
    for (members, crate_dir) in [
        ("\"components/*\"", "components/.hidden"),
        ("\"plugins/**/crate\"", "plugins/x/y/crate"),
    ] {
        let root = unwrap_gate_fixture("ws-glob", "pub fn one() -> u32 {\n    1\n}\n");
        write_fixture_file(
            &root,
            "Cargo.toml",
            &format!("[workspace]\nmembers = [\"crates/demo\", {members}]\n"),
        );
        write_fixture_file(
            &root,
            &format!("{crate_dir}/Cargo.toml"),
            "[package]\nname = \"m\"\n",
        );
        write_fixture_file(
            &root,
            &format!("{crate_dir}/src/lib.rs"),
            "pub fn f(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n",
        );
        let (code, log) = run_unwrap_gate(&root);
        assert_eq!(
            code, 1,
            "{members}: member {crate_dir} must be scanned; got {code}: {log}"
        );
        assert!(log.contains(&format!("{crate_dir}/src/lib.rs:2:")), "{log}");
        fs::remove_dir_all(&root).expect("clean fixture");
    }
}

#[test]
fn unwrap_gate_scans_path_dependencies() {
    // cargo builds a path dependency (and makes it a workspace member when
    // it sits inside the workspace) whatever folder it lives in.
    let root = unwrap_gate_fixture("path-dep", "pub fn one() -> u32 {\n    1\n}\n");
    write_fixture_file(
        &root,
        "crates/demo/Cargo.toml",
        "[package]\nname = \"demo\"\n\n[dependencies]\nx = { path = \"../../libs/x\" }\n",
    );
    write_fixture_file(
        &root,
        "libs/x/Cargo.toml",
        "[package]\nname = \"x\"\n\n[build-dependencies]\ny = { path = \"../y\" }\n",
    );
    write_fixture_file(&root, "libs/x/src/lib.rs", "pub fn x() {}\n");
    // A transitive path dependency (here a build-dependency of x).
    write_fixture_file(&root, "libs/y/Cargo.toml", "[package]\nname = \"y\"\n");
    write_fixture_file(
        &root,
        "libs/y/src/lib.rs",
        "pub fn f(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "a path dependency must be scanned; got {code}: {log}"
    );
    assert!(log.contains("libs/y/src/lib.rs:2:"), "{log}");
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_scans_patch_and_replace_overrides_and_test_folder_deps() {
    let bad = "pub fn f(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n";
    for (root_extra, demo_dep, crate_dir) in [
        (
            "[patch.crates-io]\nx = { path = \"libs/x\" }\n",
            "",
            "libs/x",
        ),
        (
            "[patch.\"https://example.invalid/r\"]\nx = { path = \"libs/x\" }\n",
            "",
            "libs/x",
        ),
        (
            "[replace]\n\"x:1.0.0\" = { path = \"libs/x\" }\n",
            "",
            "libs/x",
        ),
        // A path dependency under a tests/ folder with the default crate root.
        (
            "",
            "x = { path = \"../../tests/support\" }\n",
            "tests/support",
        ),
    ] {
        let root = unwrap_gate_fixture("patch", "pub fn one() -> u32 {\n    1\n}\n");
        write_fixture_file(
            &root,
            "Cargo.toml",
            &format!("[workspace]\nmembers = [\"crates/demo\"]\n\n{root_extra}"),
        );
        write_fixture_file(
            &root,
            "crates/demo/Cargo.toml",
            &format!("[package]\nname = \"demo\"\n\n[dependencies]\n{demo_dep}"),
        );
        write_fixture_file(
            &root,
            &format!("{crate_dir}/Cargo.toml"),
            "[package]\nname = \"x\"\n",
        );
        write_fixture_file(&root, &format!("{crate_dir}/src/lib.rs"), bad);
        let (code, log) = run_unwrap_gate(&root);
        assert_eq!(
            code, 1,
            "{root_extra}{demo_dep}: {crate_dir} must be scanned; got {code}: {log}"
        );
        assert!(log.contains(&format!("{crate_dir}/src/lib.rs:2:")), "{log}");
        fs::remove_dir_all(&root).expect("clean fixture");
    }
}

#[test]
fn unwrap_gate_fails_closed_on_cargo_config_path_overrides() {
    for config in [
        "[patch.crates-io]\nx = { path = \"libs/x\" }\n",
        "paths = [\"libs/x\"]\n",
    ] {
        let root = unwrap_gate_fixture("cfg-patch", "pub fn one() -> u32 {\n    1\n}\n");
        write_fixture_file(&root, ".cargo/config.toml", config);
        let (code, log) = run_unwrap_gate(&root);
        assert_eq!(code, 1, "{config}: must fail closed; got {code}: {log}");
        fs::remove_dir_all(&root).expect("clean fixture");
    }
}

#[test]
fn unwrap_gate_fails_closed_on_a_path_dependency_outside_the_checkout() {
    for dep in [
        "x = { path = \"../../../outside\" }",
        "[target.'cfg(unix)'.dependencies]\nx = { path = \"../../../outside\" }",
        "x = { path = \"../../missing\" }",
    ] {
        let root = unwrap_gate_fixture("path-dep-out", "pub fn one() -> u32 {\n    1\n}\n");
        let body = if dep.starts_with('[') {
            format!("[package]\nname = \"demo\"\n\n{dep}\n")
        } else {
            format!("[package]\nname = \"demo\"\n\n[dependencies]\n{dep}\n")
        };
        write_fixture_file(&root, "crates/demo/Cargo.toml", &body);
        let (code, log) = run_unwrap_gate(&root);
        assert_eq!(code, 1, "{dep}: must fail closed; got {code}: {log}");
        fs::remove_dir_all(&root).expect("clean fixture");
    }
}

#[cfg(unix)]
#[test]
fn unwrap_gate_fails_closed_on_a_symlink_before_dotdot_in_a_reference() {
    // rustc follows `link/..` through the link; the gate must not normalise
    // the path into a different (clean) file.
    let root = unwrap_gate_fixture("link-dotdot", "include!(\"../../../ext/link/../h.rs\");\n");
    let elsewhere = root.with_extension("elsewhere");
    fs::create_dir_all(elsewhere.join("inner")).expect("mk elsewhere");
    fs::create_dir_all(root.join("ext")).expect("mk ext");
    // The link sits outside the scan folders, so only the reference sees it.
    std::os::unix::fs::symlink(elsewhere.join("inner"), root.join("ext/link")).expect("dir link");
    write_fixture_file(&root, "ext/h.rs", "pub fn clean() {}\n");
    fs::write(
        elsewhere.join("h.rs"),
        "pub fn f(o: Option<u8>) -> u8 { o.unwrap() }\n",
    )
    .expect("write elsewhere");
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "a reference through a symlink must fail closed; got {code}: {log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
    fs::remove_dir_all(&elsewhere).expect("clean elsewhere");
}

#[test]
fn unwrap_gate_scans_cargo_target_roots_and_their_modules() {
    // Cargo targets can live outside src/ under test-looking names; the
    // target file and the modules it declares are production code.
    let root = unwrap_gate_fixture("cargo-targets", "pub fn one() -> u32 {\n    1\n}\n");
    write_fixture_file(
        &root,
        "crates/demo/Cargo.toml",
        // `t\\u006fol` decodes to `tool` only through a real TOML parser.
        "lib = { path = \"lib.rs\" }\n\n[package]\nname = \"demo\"\n\n[[bin]]  # the tool\nname = \"tool\"\npath = \"tests/t\\u006fol.rs\"\n\n[dependencies]\nfoo = { path = \"../foo\" }\n",
    );
    write_fixture_file(&root, "crates/demo/lib.rs", "pub mod helper_test;\n");
    write_fixture_file(
        &root,
        "crates/demo/helper_test.rs",
        "pub fn h(o: Option<u8>) -> u8 {\n    o.unwrap()\n}\n",
    );
    write_fixture_file(
        &root,
        "crates/demo/tests/tool.rs",
        "fn main() {\n    let o: Option<u8> = None;\n    o.unwrap();\n}\n",
    );
    write_fixture_file(
        &root,
        "crates/demo2/Cargo.toml",
        "bin = [{ name = \"other\", path = \"tests/other.rs\" }]\n\n[package]\nname = \"demo2\"\n",
    );
    write_fixture_file(
        &root,
        "crates/demo2/tests/other.rs",
        "fn main() {\n    let o: Option<u8> = None;\n    o.unwrap();\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 1,
        "cargo target roots must be scanned; got {code}: {log}"
    );
    for rel in [
        "crates/demo2/tests/other.rs:3:",
        "crates/demo/helper_test.rs:2:",
        "crates/demo/tests/tool.rs:3:",
    ] {
        assert!(log.contains(rel), "{rel} must be flagged: {log}");
    }
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_attribute_lines_must_be_a_single_attribute() {
    // A line that starts with `#[` and ends with `]` but carries an item
    // in between is not an attribute line; the module after it is not
    // the one #[cfg(test)] gates.
    let root = unwrap_gate_fixture(
        "attr-trick",
        "#[cfg(test)]\n#[inline] fn decoy() {} #[doc(hidden)]\npub mod inner {\n    pub fn f(o: Option<u32>) -> u32 {\n        o.unwrap()\n    }\n}\n",
    );
    assert_flags_only_line(
        &root,
        5,
        "a decoy item between the attributes must not gate the module",
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[cfg(unix)]
#[test]
fn unwrap_gate_fails_closed_on_symlinks() {
    // A PR-controlled symlink under the scan roots must neither make CI
    // read (and print) a file outside the checkout, nor hide code behind
    // a directory link the walk does not follow, nor redirect a file into
    // an excluded path. Every symlink is a violation, never read.
    let root = unwrap_gate_fixture("symlink", "pub fn one() -> u32 {\n    1\n}\n");
    let outside = root.with_extension("outside.rs");
    fs::write(&outside, "let secret_marker = x.unwrap();\n").expect("write outside file");
    let outside_dir = root.with_extension("outside-dir");
    fs::create_dir_all(&outside_dir).expect("mk outside dir");
    fs::write(outside_dir.join("m.rs"), "pub fn m() { x.unwrap(); }\n").expect("write");
    write_fixture_file(
        &root,
        "crates/demo/tests/helper.rs",
        "pub fn h() { y.unwrap(); }\n",
    );
    let src = root.join("crates/demo/src");
    std::os::unix::fs::symlink(&outside, src.join("linked.rs")).expect("file link");
    std::os::unix::fs::symlink(&outside_dir, src.join("impls")).expect("dir link");
    std::os::unix::fs::symlink(
        root.join("crates/demo/tests/helper.rs"),
        src.join("helper.rs"),
    )
    .expect("in-tree link");
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(code, 1, "symlinks must fail the gate; got {code}: {log}");
    for rel in [
        "crates/demo/src/linked.rs",
        "crates/demo/src/impls",
        "crates/demo/src/helper.rs",
    ] {
        assert!(
            log.contains(&format!("{rel}:0: symlink")),
            "{rel} must be reported as a symlink: {log}"
        );
    }
    assert!(
        !log.contains("secret_marker"),
        "the gate must not print content from outside the checkout: {log}"
    );
    for rel in ["crates/demo/src/linked.rs", "crates/demo/src/helper.rs"] {
        let (code, log) = run_unwrap_gate_with(&root, &["--files", rel]);
        assert_eq!(code, 1, "--files {rel} must fail closed; got {code}: {log}");
        assert!(
            log.contains("symlink") && !log.contains("secret_marker"),
            "{log}"
        );
    }
    fs::remove_dir_all(&root).expect("clean fixture");
    fs::remove_file(&outside).expect("clean outside file");
    fs::remove_dir_all(&outside_dir).expect("clean outside dir");
}

#[test]
fn unwrap_gate_ignores_unwrap_in_docs_comments_and_strings() {
    let root = unwrap_gate_fixture(
        "docs-strings",
        "//! Crate docs: `opt.unwrap()` is shown here only as text.\n/// ```\n/// let v = Some(1).unwrap();\n/// ```\npub fn hint() -> &'static str {\n    // never call .unwrap() here\n    /* nor .unwrap() here */\n    \"use ? instead of .unwrap()\"\n}\n",
    );
    let (code, log) = run_unwrap_gate(&root);
    assert_eq!(
        code, 0,
        ".unwrap() inside docs, comments or literals is not a call; got {code}: {log}"
    );
    fs::remove_dir_all(&root).expect("clean fixture");
}

#[test]
fn unwrap_gate_is_clean_on_this_workspace() {
    let out = Command::new("python3")
        .arg(repo_root().join("scripts/ci/check_no_unwraps.py"))
        .current_dir(repo_root())
        .output()
        .expect("python3 must be runnable");
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "workspace has production unwraps:\n{log}"
    );
}

// ── TLA+ toolchain pin ──────────────────────────────────────────────

#[test]
fn tla_tools_jar_is_tag_pinned_and_checksum_verified() {
    let wf = read_repo_file(".github/workflows/tla-verify.yml");
    let eff = effective_lines(&wf);
    assert!(
        !eff.iter().any(|l| l.contains("releases/latest")),
        "tla2tools.jar must not be fetched from releases/latest"
    );
    let tag_line = eff
        .iter()
        .find(|l| l.trim_start().starts_with("TLA_TOOLS_TAG:"))
        .expect("TLA_TOOLS_TAG must be pinned in env");
    assert!(
        tag_line
            .split(':')
            .nth(1)
            .is_some_and(|v| v.trim().starts_with('v')),
        "TLA_TOOLS_TAG must name a release tag: {tag_line}"
    );
    let sha_line = eff
        .iter()
        .find(|l| l.trim_start().starts_with("TLA_TOOLS_SHA256:"))
        .expect("TLA_TOOLS_SHA256 must be pinned in env");
    let digest = sha_line
        .split(':')
        .nth(1)
        .map(str::trim)
        .unwrap_or_default();
    assert!(
        digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit()),
        "TLA_TOOLS_SHA256 must be a 64-hex digest: {sha_line}"
    );
    assert!(
        eff.iter()
            .any(|l| l.contains("releases/download/${TLA_TOOLS_TAG}/tla2tools.jar")),
        "download URL must use the pinned tag"
    );
    let all: Vec<&str> = wf.lines().collect();
    let step_bounds = |i: usize| {
        let start = (0..=i)
            .rev()
            .find(|&k| all[k].trim_start().starts_with("- "))
            .unwrap_or(0);
        let end = (i + 1..all.len())
            .find(|&k| all[k].trim_start().starts_with("- "))
            .unwrap_or(all.len());
        (start, end)
    };
    // The digest check must run on every path to java, including a cache
    // hit: so it must sit in a step with no `if:` condition, before the
    // first step that runs java.
    let sha_idx = (0..all.len())
        .find(|&i| {
            let l = all[i];
            if l.trim_start().starts_with('#')
                || !(l.contains("${TLA_TOOLS_SHA256}") && l.contains("sha256sum -c"))
            {
                return false;
            }
            let (start, end) = step_bounds(i);
            !all[start..end]
                .iter()
                .any(|s| s.trim_start().starts_with("if:"))
        })
        .expect("the jar must be checked against the pinned digest in an unconditional step");
    let first_java = (0..all.len())
        .find(|&i| {
            let t = all[i].trim_start();
            !t.starts_with('#') && t.contains("java ") && t.contains("-jar")
        })
        .expect("TLC must be run with java -jar");
    assert!(
        sha_idx < first_java,
        "the digest check must run before java executes the jar"
    );
    let sha_line = all[sha_idx];
    assert!(
        !sha_line.contains("||"),
        "a checksum mismatch must fail the step: {sha_line}"
    );
    // The check must sit in a fail-fast shell: `set -euo pipefail` in the
    // same `run:` block, no `set +e` before it, and no continue-on-error.
    let run_idx = (0..sha_idx)
        .rev()
        .find(|&i| all[i].trim_start().starts_with("run:"))
        .expect("checksum line lives in a run block");
    let (step_idx, step_end) = step_bounds(sha_idx);
    let before = &all[run_idx..sha_idx];
    assert!(
        before.iter().any(|l| l.trim() == "set -euo pipefail"),
        "the digest step must run under set -euo pipefail"
    );
    assert!(
        !before.iter().any(|l| l.contains("set +e")),
        "nothing may disable errexit before the checksum check"
    );
    assert!(
        !all[step_idx..step_end]
            .iter()
            .any(|l| l.contains("continue-on-error")),
        "the digest step must not continue on error"
    );
    // The verified file is the one java runs.
    const JAR: &str = "/.local/share/tla2tools.jar";
    assert!(
        sha_line.contains(&format!("${{HOME}}{JAR}\""))
            && sha_line.trim_end().ends_with("| sha256sum -c -"),
        "the checksum must cover the jar at ~{JAR}: {sha_line}"
    );
    let java_lines: Vec<&&str> = eff
        .iter()
        .filter(|l| l.contains("java ") && l.contains("-jar"))
        .collect();
    assert!(!java_lines.is_empty(), "TLC must be run with java -jar");
    for l in java_lines {
        assert!(
            l.contains(JAR),
            "java must run the verified jar at ~{JAR}: {l}"
        );
    }
}

// ── zeroize path for key / token material ───────────────────────────

#[test]
fn key_and_token_material_stays_on_the_zeroize_path() {
    let ws = read_repo_file("Cargo.toml");
    let dalek = ws
        .lines()
        .find(|l| l.trim_start().starts_with("ed25519-dalek"))
        .expect("ed25519-dalek workspace dep");
    assert!(
        dalek.contains("\"zeroize\""),
        "ed25519-dalek must keep its zeroize feature (SigningKey wiped on drop): {dalek}"
    );

    let evm = read_repo_file("crates/nist-agent-chain/src/evm_generic.rs");
    assert!(
        evm_key_path_is_zeroizing(&evm),
        "GenericEvmChainClient::new must decode the key into Zeroizing buffers and sign from them"
    );

    let pairing = read_repo_file("crates/nist-agent-mobile-pairing/src/pairing.rs");
    assert!(
        drop_impl_wipes(&pairing, "PairingToken", "self.0.zeroize();"),
        "PairingToken::drop must zeroize the bearer token unconditionally"
    );
}

/// Source with `//` and `/* */` comments removed, every string
/// literal's contents emptied (`"..."` becomes `""`) and every char
/// literal blanked (`'"'` becomes `' '`), so only executable code
/// remains. Lifetimes (`'a`) are kept as code.
fn code_only(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("//") {
            rest = r.find('\n').map_or("", |i| &r[i..]);
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.find("*/").map_or("", |i| &r[i + 2..]);
        } else if let Some(r) = rest.strip_prefix('\'') {
            // Char literal (`'x'`, `'\''`, `'\u{7b}'`) or a lifetime.
            let mut it = r.char_indices();
            let lit_end = match it.next() {
                Some((_, '\\')) => {
                    let mut end = None;
                    let mut esc = true;
                    for (i, c) in it {
                        if esc {
                            esc = false;
                        } else if c == '\\' {
                            esc = true;
                        } else if c == '\'' {
                            end = Some(i + 1);
                            break;
                        }
                    }
                    end
                }
                Some((_, c)) => r[c.len_utf8()..]
                    .starts_with('\'')
                    .then_some(c.len_utf8() + 1),
                None => None,
            };
            match lit_end {
                Some(end) => {
                    out.push_str("' '");
                    rest = &r[end..];
                }
                None => {
                    out.push('\'');
                    rest = r;
                }
            }
        } else if let Some(r) = rest.strip_prefix('"') {
            let mut chars = r.char_indices();
            let mut close = r.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => {
                        chars.next();
                    }
                    '"' => {
                        close = i + 1;
                        break;
                    }
                    _ => {}
                }
            }
            out.push_str("\"\"");
            rest = &r[close..];
        } else {
            let c = rest.chars().next().unwrap_or_default();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect()
}

/// `needle` occurs in executable code (not in a comment or string).
fn code_contains(src: &str, needle: &str) -> bool {
    squash(&code_only(src)).contains(&squash(needle))
}

/// The `{ ... }` block starting at the first `{` at or after `from`:
/// returns (open, close) byte offsets of its braces.
fn block_at(code: &str, from: usize) -> Option<(usize, usize)> {
    let open = from + code[from..].find('{')?;
    let mut depth = 0usize;
    for (i, ch) in code[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((open, open + i));
                }
            }
            _ => {}
        }
    }
    None
}

/// True when `impl Drop for <ty>` has a `fn drop` whose body contains
/// `stmt` as a top-level statement: in executable code (not a comment,
/// string or char literal), not nested inside a conditional, loop or
/// other inner block, starting a statement (preceded by the body start,
/// `;`, `{` or `}`, so not a closure body, an assignment or the target of
/// an attribute such as `#[cfg(..)]`), and with no `return` or `?`
/// anywhere in the body that could leave before it, so the wipe runs on
/// every drop.
fn drop_impl_wipes(src: &str, ty: &str, stmt: &str) -> bool {
    let code = code_only(src);
    let Some(impl_at) = code.find(&format!("impl Drop for {ty}")) else {
        return false;
    };
    let Some((impl_open, impl_close)) = block_at(&code, impl_at) else {
        return false;
    };
    let Some(fn_at) = code[impl_open..impl_close].find("fn drop") else {
        return false;
    };
    let Some((open, close)) = block_at(&code, impl_open + fn_at) else {
        return false;
    };
    let body = &code[open + 1..close];
    let has_return = body
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|tok| tok == "return");
    if has_return || body.contains('?') {
        return false;
    }
    let mut top = String::new();
    let mut depth = 0usize;
    for ch in body.chars() {
        match ch {
            '{' => {
                if depth == 0 {
                    top.push('{');
                }
                depth += 1;
            }
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    top.push('}');
                }
            }
            _ if depth == 0 => top.push(ch),
            _ => {}
        }
    }
    let top = squash(&top);
    let stmt = squash(stmt);
    top.match_indices(&stmt).any(|(i, _)| {
        top[..i]
            .chars()
            .next_back()
            .map_or(true, |c| matches!(c, ';' | '{' | '}'))
    })
}

/// In the executable body of `impl GenericEvmChainClient { pub fn new(..) }`
/// the decoded key bytes and the fixed-size copy are `Zeroizing`
/// buffers, and the signing key is built from that copy.
fn evm_key_path_is_zeroizing(src: &str) -> bool {
    let code = code_only(src);
    let Some(impl_at) = code.find("impl GenericEvmChainClient {") else {
        return false;
    };
    let Some((impl_open, impl_close)) = block_at(&code, impl_at) else {
        return false;
    };
    let Some(fn_at) = code[impl_open..impl_close].find("pub fn new(") else {
        return false;
    };
    let Some((open, close)) = block_at(&code, impl_open + fn_at) else {
        return false;
    };
    let body = squash(&code[open..close]);
    [
        "letbytes=zeroize::Zeroizing::new(hex::decode(stripped).ok()?);",
        "letmutarr=zeroize::Zeroizing::new([0u8;32]);",
        "arr.copy_from_slice(&bytes);",
        "SigningKey::from_bytes((&*arr).into())",
    ]
    .iter()
    .all(|stmt| body.contains(stmt))
}

#[test]
fn evm_key_check_requires_the_buffers_in_new() {
    let good = "impl GenericEvmChainClient {\n    pub fn new(hex_key: &str) -> Option<Self> {\n        let stripped = hex_key;\n        let bytes = zeroize::Zeroizing::new(hex::decode(stripped).ok()?);\n        let mut arr = zeroize::Zeroizing::new([0u8; 32]);\n        arr.copy_from_slice(&bytes);\n        let k = SigningKey::from_bytes((&*arr).into()).ok()?;\n        None\n    }\n}\n";
    assert!(evm_key_path_is_zeroizing(good));
    let plain = good
        .replace(
            "zeroize::Zeroizing::new(hex::decode(stripped).ok()?)",
            "hex::decode(stripped).ok()?",
        )
        .replace("zeroize::Zeroizing::new([0u8; 32])", "[0u8; 32]");
    let elsewhere = format!(
        "{plain}\nfn unrelated() {{\n    let bytes = zeroize::Zeroizing::new(hex::decode(stripped).ok()?);\n    let mut arr = zeroize::Zeroizing::new([0u8; 32]);\n}}\n"
    );
    assert!(!evm_key_path_is_zeroizing(&plain));
    assert!(!evm_key_path_is_zeroizing(&elsewhere));
    let commented = good.replace(
        "        let mut arr = zeroize::Zeroizing::new([0u8; 32]);",
        "        // let mut arr = zeroize::Zeroizing::new([0u8; 32]);\n        let mut arr = [0u8; 32];",
    );
    assert!(!evm_key_path_is_zeroizing(&commented));
}

#[test]
fn drop_wipe_check_rejects_a_wipe_that_does_not_always_run() {
    let wipe = "self.0.zeroize();";
    let live = "impl Drop for T {\n    fn drop(&mut self) {\n        use zeroize::Zeroize;\n        self.0.zeroize();\n    }\n}\n";
    let line_commented =
        "impl Drop for T {\n    fn drop(&mut self) {\n        // self.0.zeroize();\n    }\n}\n";
    let block_commented =
        "impl Drop for T {\n    fn drop(&mut self) {\n        /* self.0.zeroize(); */\n    }\n}\n";
    let in_string =
        "impl Drop for T {\n    fn drop(&mut self) {\n        let _ = \"self.0.zeroize();\";\n    }\n}\n";
    let conditional = "impl Drop for T {\n    fn drop(&mut self) {\n        if self.1 {\n            self.0.zeroize();\n        }\n    }\n}\n";
    let elsewhere =
        "impl Drop for T {\n    fn drop(&mut self) {}\n}\nfn other(t: &mut T) { self.0.zeroize(); }\n";
    let early_return = "impl Drop for T {\n    fn drop(&mut self) {\n        if self.1 {\n            return;\n        }\n        self.0.zeroize();\n    }\n}\n";
    let closure = "impl Drop for T {\n    fn drop(&mut self) {\n        let _w = || self.0.zeroize();\n    }\n}\n";
    let cfg_off = "impl Drop for T {\n    fn drop(&mut self) {\n        #[cfg(any())]\n        self.0.zeroize();\n    }\n}\n";
    let quote_char = "impl Drop for T {\n    fn drop(&mut self) {\n        let _q = '\"'; let _ = \"self.0.zeroize();\"; let _r = '\"';\n    }\n}\n";
    let early_try = "impl Drop for T {\n    fn drop(&mut self) {\n        let _ = (|| -> Option<()> { None })();\n        self.check()?;\n        self.0.zeroize();\n    }\n}\n";
    assert!(drop_impl_wipes(live, "T", wipe));
    for (name, src) in [
        ("line comment", line_commented),
        ("block comment", block_commented),
        ("string literal", in_string),
        ("conditional", conditional),
        ("outside Drop", elsewhere),
        ("after an early return", early_return),
        ("after a ? early exit", early_try),
        ("inside a closure", closure),
        ("behind a cfg attribute", cfg_off),
        ("in a string after a quote char", quote_char),
    ] {
        assert!(
            !drop_impl_wipes(src, "T", wipe),
            "{name} must not count as a wipe"
        );
    }
    assert!(code_contains(
        "let a = Zeroizing::new([0u8; 32]);",
        "Zeroizing::new([0u8; 32])"
    ));
    assert!(!code_contains(
        "// let a = Zeroizing::new([0u8; 32]);",
        "Zeroizing::new([0u8; 32])"
    ));
    assert!(!code_contains(
        "let s = \"Zeroizing::new([0u8; 32])\";",
        "Zeroizing::new([0u8; 32])"
    ));
}
