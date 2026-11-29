//! Pins the release-signing keyring during and after a key
//! rotation (`docs/audit/release-keys.toml` +
//! `docs/audit/RELEASE_PUBKEY.txt`).
//!
//! - every key decodes as a strong Ed25519 key and its `key_id`
//!   is `release_key_id(public key)`;
//! - exactly one key is `active`; every other key is `retiring`
//!   with a `retire_by` date, and the suite goes red once today
//!   (UTC) is past any `retire_by`, so the retirement PR cannot be
//!   forgotten (same idea as the EXPIRES dates on advisory
//!   acceptances);
//! - the operator doc names every key with its status, so the
//!   human-readable and machine-readable trust roots cannot drift;
//! - the keyring as a whole is a valid rotation verifier set.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use nist_agent_release::{release_key_id, ReleaseVerifier, RELEASE_SIGNATURE_ALGORITHM};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Keyring {
    key: Vec<KeyEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyEntry {
    key_id: String,
    algorithm: String,
    public_key_hex: String,
    status: String,
    created: String,
    retire_by: Option<String>,
    note: String,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("crates/<name> layout")
        .to_path_buf()
}

fn keyring() -> Keyring {
    let p = repo_root().join("docs/audit/release-keys.toml");
    let s = fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
    toml::from_str(&s).unwrap_or_else(|e| panic!("parse {}: {e}", p.display()))
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

#[test]
fn every_key_is_a_strong_ed25519_key_with_a_matching_id() {
    let ring = keyring();
    assert!(!ring.key.is_empty(), "keyring is empty");
    let mut ids = HashSet::new();
    for k in &ring.key {
        assert_eq!(k.algorithm, RELEASE_SIGNATURE_ALGORITHM, "{}", k.key_id);
        assert_eq!(
            k.public_key_hex,
            k.public_key_hex.to_lowercase(),
            "{}: lowercase hex only",
            k.key_id
        );
        let v = ReleaseVerifier::from_hex(&k.public_key_hex)
            .unwrap_or_else(|e| panic!("{}: {e}", k.key_id));
        assert_eq!(
            v.trusted_key_ids(),
            vec![k.key_id.clone()],
            "key_id mismatch"
        );
        assert!(
            ids.insert(k.key_id.clone()),
            "duplicate key_id {}",
            k.key_id
        );
        assert!(is_iso_date(&k.created), "{}: created", k.key_id);
        assert!(!k.note.trim().is_empty(), "{}: note", k.key_id);
    }
}

#[test]
fn exactly_one_active_key_and_every_other_key_has_a_retire_by_date() {
    let ring = keyring();
    let active: Vec<_> = ring.key.iter().filter(|k| k.status == "active").collect();
    assert_eq!(active.len(), 1, "exactly one active release key");
    assert!(
        active[0].retire_by.is_none(),
        "the active key has no retire_by"
    );
    for k in ring.key.iter().filter(|k| k.status != "active") {
        assert_eq!(k.status, "retiring", "{}: unknown status", k.key_id);
        let date = k
            .retire_by
            .as_deref()
            .unwrap_or_else(|| panic!("{}: retiring key needs retire_by", k.key_id));
        assert!(is_iso_date(date), "{}: retire_by", k.key_id);
    }
}

#[test]
fn keyring_is_a_valid_rotation_trust_set() {
    let ring = keyring();
    let list = ring
        .key
        .iter()
        .map(|k| k.public_key_hex.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let v = ReleaseVerifier::from_hex_list(&list).expect("valid trust set");
    let ids: Vec<String> = ring.key.iter().map(|k| k.key_id.clone()).collect();
    assert_eq!(v.trusted_key_ids(), ids);
}

#[test]
fn operator_doc_names_every_key_with_its_status() {
    let p = repo_root().join("docs/audit/RELEASE_PUBKEY.txt");
    let doc = fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
    for k in &keyring().key {
        assert!(doc.contains(&k.public_key_hex), "doc lacks {}", k.key_id);
        assert!(doc.contains(&k.key_id), "doc lacks id {}", k.key_id);
        let heading = k.status.to_uppercase();
        let section = doc
            .find(&heading)
            .unwrap_or_else(|| panic!("doc lacks a {heading} section"));
        let key_pos = doc.find(&k.public_key_hex).unwrap_or(0);
        assert!(
            key_pos > section,
            "{} is listed before its {heading} section",
            k.key_id
        );
    }
}

#[test]
fn release_key_id_matches_the_documented_definition() {
    // Independent recomputation: SHA-256 over the raw key bytes.
    use sha2::{Digest, Sha256};
    for k in &keyring().key {
        let raw = hex::decode(&k.public_key_hex).expect("hex");
        let id = hex::encode(&Sha256::digest(&raw)[..8]);
        assert_eq!(id, k.key_id);
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&raw);
        let vk = ed25519_dalek::VerifyingKey::from_bytes(&arr).expect("point");
        assert_eq!(release_key_id(&vk), k.key_id);
    }
}

/// Today's UTC date as `YYYY-MM-DD` (civil-from-days, H. Hinnant).
fn today_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs() as i64;
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[test]
fn today_utc_is_an_iso_date() {
    let t = today_utc();
    assert!(is_iso_date(&t), "{t}");
    assert!(t.as_str() >= "2026-11-29", "{t}");
}

#[test]
fn no_retiring_key_outlives_its_retire_by_date() {
    let today = today_utc();
    for k in &keyring().key {
        if let Some(date) = k.retire_by.as_deref() {
            assert!(
                today.as_str() <= date,
                "release key {} passed retire_by {date} (today {today}): \
                 remove it from docs/audit/release-keys.toml and \
                 RELEASE_PUBKEY.txt (rotation PR 2)",
                k.key_id
            );
        }
    }
}
