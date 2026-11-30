//! Ed25519 detached-signature wrap for release manifests.
//!
//! The release pipeline (deferred per ADR-011) holds the signing
//! key on an HSM. This module exposes:
//!
//! - `ReleaseSigner` — a soft-key signer used for testing and
//!   for the (deferred) integration-test fixture. The production
//!   path replaces this with the HSM-backed signer; the
//!   `Verifier` side does not change.
//! - `ReleaseVerifier` — what the operator runs at install time.
//!   Pure-Rust, no network, no HSM.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::error::ReleaseError;
use crate::manifest::{ReleaseManifest, SignatureEnvelope};

/// Soft-key signer for tests + fixtures. The production HSM-
/// backed signer implements the same contract from a different
/// path; this is only the verifier-side proof that the contract
/// is implementable.
pub struct ReleaseSigner {
    key: SigningKey,
}

impl ReleaseSigner {
    pub fn new(key: SigningKey) -> Self {
        Self { key }
    }

    /// Build a signed manifest from a pre-signature manifest.
    /// Overwrites the manifest's `signature` envelope with the
    /// produced Ed25519 signature + the signer's public key.
    pub fn sign(&self, mut manifest: ReleaseManifest) -> Result<ReleaseManifest, ReleaseError> {
        manifest.signature = SignatureEnvelope::empty_ed25519();
        manifest.signature.public_key_hex = hex::encode(self.key.verifying_key().to_bytes());
        let payload = manifest.signing_payload()?;
        let sig: Signature = self.key.sign(&payload);
        manifest.signature.signature_hex = hex::encode(sig.to_bytes());
        Ok(manifest)
    }
}

/// Upper bound on the trusted release keys a verifier holds. A
/// rotation needs two (outgoing + incoming); anything larger is a
/// misconfiguration, not a rotation.
pub const MAX_TRUSTED_RELEASE_KEYS: usize = 4;

/// The only signature algorithm a release envelope may name.
pub const RELEASE_SIGNATURE_ALGORITHM: &str = "ed25519";

/// Stable public identifier for a release key: the first 16 hex
/// chars of SHA-256 over the 32 raw public-key bytes. Recorded in
/// `docs/audit/release-keys.toml`.
pub fn release_key_id(key: &VerifyingKey) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(key.to_bytes());
    hex::encode(&digest[..8])
}

/// Verifier the operator's installer runs. Accepts a fully-signed
/// manifest + the set of public keys the operator trusts (one in
/// steady state, two during a key rotation; see
/// `docs/audit/RELEASE_PUBKEY.txt`).
///
/// A manifest verifies iff its envelope names `ed25519`, its
/// embedded public key is byte-equal to one of the trusted keys,
/// and the signature verifies strictly under THAT trusted key.
/// The manifest's key is never used to verify; it only selects
/// which trusted key to try.
#[derive(Debug)]
pub struct ReleaseVerifier {
    trusted: Vec<VerifyingKey>,
}

impl ReleaseVerifier {
    /// Construct from a single known-trusted public key.
    pub fn new(expected_key: VerifyingKey) -> Self {
        Self {
            trusted: vec![expected_key],
        }
    }

    /// Construct from a set of trusted public keys (key rotation).
    /// Refuses an empty set, more than
    /// [`MAX_TRUSTED_RELEASE_KEYS`], duplicates, and weak
    /// (small-order) keys.
    pub fn with_trusted_keys(keys: Vec<VerifyingKey>) -> Result<Self, ReleaseError> {
        if keys.is_empty() {
            return Err(key_set_error("no trusted release key given".into()));
        }
        if keys.len() > MAX_TRUSTED_RELEASE_KEYS {
            return Err(key_set_error(format!(
                "at most {MAX_TRUSTED_RELEASE_KEYS} trusted release keys, got {}",
                keys.len()
            )));
        }
        for (i, k) in keys.iter().enumerate() {
            if k.is_weak() {
                return Err(key_set_error(
                    "weak (small-order) release key refused".into(),
                ));
            }
            if keys[..i].contains(k) {
                return Err(key_set_error(format!(
                    "duplicate trusted release key {}",
                    release_key_id(k)
                )));
            }
        }
        Ok(Self { trusted: keys })
    }

    /// Construct from the hex-encoded public key shipped in
    /// operator config. Surfaces a stable error if the hex is
    /// malformed or the key is weak.
    pub fn from_hex(public_key_hex: &str) -> Result<Self, ReleaseError> {
        Self::with_trusted_keys(vec![decode_public_key_hex(public_key_hex)?])
    }

    /// Construct from a comma-separated list of hex public keys,
    /// e.g. `<new>,<old>` during a rotation. Whitespace around
    /// each entry is ignored; an empty entry is refused.
    pub fn from_hex_list(public_keys_hex: &str) -> Result<Self, ReleaseError> {
        let mut keys = Vec::new();
        for entry in public_keys_hex.split(',') {
            keys.push(decode_public_key_hex(entry.trim())?);
        }
        Self::with_trusted_keys(keys)
    }

    /// Public ids of the trusted keys, in configuration order.
    pub fn trusted_key_ids(&self) -> Vec<String> {
        self.trusted.iter().map(release_key_id).collect()
    }

    /// Verify the manifest's detached signature. Returns
    /// `Err(ReleaseSignatureInvalid)` on every failure path —
    /// per `dist-signed-releases.feature` the operator gets one
    /// stable error class regardless of which sub-check failed.
    pub fn verify(&self, manifest: &ReleaseManifest) -> Result<(), ReleaseError> {
        // 0. Algorithm pin. The envelope field is reserved for
        // upgrades; until one lands, anything but exact
        // "ed25519" is refused rather than ignored.
        if manifest.signature.algorithm != RELEASE_SIGNATURE_ALGORITHM {
            return Err(ReleaseError::ReleaseSignatureInvalid);
        }

        // 1. Public-key match. The manifest carries the public
        // key for transparency, but the operator's trust root is
        // their pre-configured key set; if the manifest's key is
        // not byte-equal to one of them, refuse.
        let manifest_pk = self
            .decode_manifest_public_key(manifest)
            .map_err(|_| ReleaseError::ReleaseSignatureInvalid)?;
        let trusted_key = self
            .trusted
            .iter()
            .find(|k| **k == manifest_pk)
            .ok_or(ReleaseError::ReleaseSignatureInvalid)?;

        // 2. Signature decode.
        let sig = self
            .decode_signature(manifest)
            .ok_or(ReleaseError::ReleaseSignatureInvalid)?;

        // 3. Build the signing payload (pre-signature form) and
        // verify strictly under the TRUSTED key.
        let payload = manifest
            .signing_payload()
            .map_err(|_| ReleaseError::ReleaseSignatureInvalid)?;
        trusted_key
            .verify_strict(&payload, &sig)
            .map_err(|_| ReleaseError::ReleaseSignatureInvalid)
    }

    fn decode_manifest_public_key(&self, manifest: &ReleaseManifest) -> Result<VerifyingKey, ()> {
        let bytes = hex::decode(&manifest.signature.public_key_hex).map_err(|_| ())?;
        if bytes.len() != 32 {
            return Err(());
        }
        let mut k = [0u8; 32];
        k.copy_from_slice(&bytes);
        VerifyingKey::from_bytes(&k).map_err(|_| ())
    }

    fn decode_signature(&self, manifest: &ReleaseManifest) -> Option<Signature> {
        let bytes = hex::decode(&manifest.signature.signature_hex).ok()?;
        if bytes.len() != 64 {
            return None;
        }
        let mut s = [0u8; 64];
        s.copy_from_slice(&bytes);
        Some(Signature::from_bytes(&s))
    }
}

fn key_set_error(reason: String) -> ReleaseError {
    ReleaseError::HexDecode {
        field: "release.public_key_hex".into(),
        reason,
    }
}

fn decode_public_key_hex(public_key_hex: &str) -> Result<VerifyingKey, ReleaseError> {
    let trimmed = public_key_hex.strip_prefix("0x").unwrap_or(public_key_hex);
    let bytes = hex::decode(trimmed).map_err(|e| key_set_error(e.to_string()))?;
    if bytes.len() != 32 {
        return Err(key_set_error(format!(
            "expected 32 bytes, got {}",
            bytes.len()
        )));
    }
    let mut k = [0u8; 32];
    k.copy_from_slice(&bytes);
    VerifyingKey::from_bytes(&k).map_err(|e| key_set_error(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{ArtifactEntry, ArtifactKind, ReleaseManifest, SignatureEnvelope};

    fn fixture_signer() -> SigningKey {
        // Deterministic test key — fixture only.
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn pre_sig_manifest() -> ReleaseManifest {
        ReleaseManifest {
            version: "0.1.0".into(),
            git_rev: "deadbeef".into(),
            artifacts: vec![ArtifactEntry {
                kind: ArtifactKind::Daemon,
                path: "bin/citrate-agent".into(),
                sha256: format!("0x{}", "a".repeat(64)),
            }],
            signature: SignatureEnvelope::empty_ed25519(),
        }
    }

    #[test]
    fn signer_produces_a_manifest_the_verifier_accepts() {
        let signer = ReleaseSigner::new(fixture_signer());
        let signed = signer.sign(pre_sig_manifest()).expect("sign");
        let verifier = ReleaseVerifier::new(fixture_signer().verifying_key());
        verifier.verify(&signed).expect("verify");
    }

    #[test]
    fn verifier_refuses_when_signature_is_garbage() {
        let signer = ReleaseSigner::new(fixture_signer());
        let mut signed = signer.sign(pre_sig_manifest()).unwrap();
        signed.signature.signature_hex = "ff".repeat(64);
        let verifier = ReleaseVerifier::new(fixture_signer().verifying_key());
        let err = verifier.verify(&signed).unwrap_err();
        assert_eq!(err, ReleaseError::ReleaseSignatureInvalid);
    }

    #[test]
    fn verifier_refuses_when_artifact_list_tampered() {
        // The artifact list is part of the signing payload;
        // tampering with it must invalidate the signature.
        let signer = ReleaseSigner::new(fixture_signer());
        let mut signed = signer.sign(pre_sig_manifest()).unwrap();
        signed.artifacts.push(ArtifactEntry {
            kind: ArtifactKind::Other,
            path: "evil.so".into(),
            sha256: format!("0x{}", "e".repeat(64)),
        });
        let verifier = ReleaseVerifier::new(fixture_signer().verifying_key());
        assert_eq!(
            verifier.verify(&signed).unwrap_err(),
            ReleaseError::ReleaseSignatureInvalid
        );
    }

    #[test]
    fn verifier_refuses_when_signer_is_unknown() {
        let signer = ReleaseSigner::new(fixture_signer());
        let signed = signer.sign(pre_sig_manifest()).unwrap();
        // Verifier configured with a different public key.
        let other = SigningKey::from_bytes(&[9u8; 32]);
        let verifier = ReleaseVerifier::new(other.verifying_key());
        assert_eq!(
            verifier.verify(&signed).unwrap_err(),
            ReleaseError::ReleaseSignatureInvalid
        );
    }

    #[test]
    fn from_hex_constructs_a_verifier_with_matching_behavior() {
        let signer = ReleaseSigner::new(fixture_signer());
        let signed = signer.sign(pre_sig_manifest()).unwrap();
        let pk_hex = hex::encode(fixture_signer().verifying_key().to_bytes());
        let v = ReleaseVerifier::from_hex(&pk_hex).expect("decode");
        v.verify(&signed).expect("verify");
    }

    #[test]
    fn from_hex_rejects_malformed_input() {
        let err = ReleaseVerifier::from_hex("not-hex").unwrap_err();
        match err {
            ReleaseError::HexDecode { field, .. } => {
                assert_eq!(field, "release.public_key_hex");
            }
            other => panic!("expected HexDecode, got {other:?}"),
        }
    }

    // ---- Key rotation (dual-accept) adversarial tests ----
    //
    // A rotation verifier trusts {new, old}. Pinned contract:
    //   1. a manifest signed by either trusted key verifies;
    //   2. key confusion: the manifest naming trusted key A but
    //      signed by any other key B is refused, even if B is
    //      also trusted;
    //   3. downgrade: any algorithm string but exact "ed25519",
    //      and the unsigned envelope, are refused;
    //   4. the trust set is bounded, duplicate-free and has no
    //      weak (small-order) keys.

    fn new_signer() -> SigningKey {
        SigningKey::from_bytes(&[21u8; 32])
    }

    fn rotation_verifier() -> ReleaseVerifier {
        ReleaseVerifier::with_trusted_keys(vec![
            new_signer().verifying_key(),
            fixture_signer().verifying_key(),
        ])
        .expect("two distinct keys")
    }

    #[test]
    fn rotation_set_accepts_either_trusted_key_in_any_order() {
        let by_old = ReleaseSigner::new(fixture_signer())
            .sign(pre_sig_manifest())
            .unwrap();
        let by_new = ReleaseSigner::new(new_signer())
            .sign(pre_sig_manifest())
            .unwrap();
        rotation_verifier()
            .verify(&by_old)
            .expect("old key verifies");
        rotation_verifier()
            .verify(&by_new)
            .expect("new key verifies");
        let reversed = ReleaseVerifier::with_trusted_keys(vec![
            fixture_signer().verifying_key(),
            new_signer().verifying_key(),
        ])
        .unwrap();
        reversed.verify(&by_old).expect("order independent");
        reversed.verify(&by_new).expect("order independent");
    }

    #[test]
    fn rotation_set_refuses_an_untrusted_third_key() {
        let third = SigningKey::from_bytes(&[33u8; 32]);
        let signed = ReleaseSigner::new(third).sign(pre_sig_manifest()).unwrap();
        assert_eq!(
            rotation_verifier().verify(&signed).unwrap_err(),
            ReleaseError::ReleaseSignatureInvalid
        );
    }

    #[test]
    fn key_confusion_named_key_must_be_the_signing_key() {
        // Signed by the (trusted) new key, but the envelope names
        // the (trusted) old key: refused. The signature is checked
        // under the NAMED key only.
        let mut signed = ReleaseSigner::new(new_signer())
            .sign(pre_sig_manifest())
            .unwrap();
        signed.signature.public_key_hex = hex::encode(fixture_signer().verifying_key().to_bytes());
        assert_eq!(
            rotation_verifier().verify(&signed).unwrap_err(),
            ReleaseError::ReleaseSignatureInvalid
        );

        // Signed by an untrusted key while naming a trusted one.
        let attacker = SigningKey::from_bytes(&[44u8; 32]);
        let mut forged = ReleaseSigner::new(attacker)
            .sign(pre_sig_manifest())
            .unwrap();
        forged.signature.public_key_hex = hex::encode(new_signer().verifying_key().to_bytes());
        assert_eq!(
            rotation_verifier().verify(&forged).unwrap_err(),
            ReleaseError::ReleaseSignatureInvalid
        );
    }

    #[test]
    fn algorithm_downgrade_is_refused() {
        for alg in ["", "none", "ED25519", "ed25519ph", "ed25519 ", "ecdsa-p256"] {
            let mut signed = ReleaseSigner::new(new_signer())
                .sign(pre_sig_manifest())
                .unwrap();
            signed.signature.algorithm = alg.to_string();
            assert_eq!(
                rotation_verifier().verify(&signed).unwrap_err(),
                ReleaseError::ReleaseSignatureInvalid,
                "algorithm {alg:?} must be refused"
            );
        }
    }

    #[test]
    fn unsigned_envelope_is_refused_by_rotation_set() {
        let mut m = pre_sig_manifest();
        assert_eq!(
            rotation_verifier().verify(&m).unwrap_err(),
            ReleaseError::ReleaseSignatureInvalid
        );
        // Zero signature but a trusted key named: still refused.
        m.signature.public_key_hex = hex::encode(new_signer().verifying_key().to_bytes());
        assert_eq!(
            rotation_verifier().verify(&m).unwrap_err(),
            ReleaseError::ReleaseSignatureInvalid
        );
    }

    #[test]
    fn trusted_key_set_is_bounded_unique_and_strong() {
        assert!(ReleaseVerifier::with_trusted_keys(vec![]).is_err());
        let dup = fixture_signer().verifying_key();
        assert!(ReleaseVerifier::with_trusted_keys(vec![dup, dup]).is_err());
        let many: Vec<VerifyingKey> = (1u8..=(MAX_TRUSTED_RELEASE_KEYS as u8 + 1))
            .map(|b| SigningKey::from_bytes(&[b; 32]).verifying_key())
            .collect();
        assert!(
            ReleaseVerifier::with_trusted_keys(many[..MAX_TRUSTED_RELEASE_KEYS].to_vec()).is_ok()
        );
        assert!(ReleaseVerifier::with_trusted_keys(many).is_err());
        // The identity point is a valid encoding but small-order.
        let mut identity = [0u8; 32];
        identity[0] = 1;
        let weak = VerifyingKey::from_bytes(&identity).expect("identity decodes");
        assert!(ReleaseVerifier::with_trusted_keys(vec![weak]).is_err());
        assert!(ReleaseVerifier::from_hex(&hex::encode(identity)).is_err());
    }

    #[test]
    fn from_hex_list_parses_a_rotation_pair() {
        let new_hex = hex::encode(new_signer().verifying_key().to_bytes());
        let old_hex = hex::encode(fixture_signer().verifying_key().to_bytes());
        let v = ReleaseVerifier::from_hex_list(&format!("0x{new_hex}, {old_hex}")).unwrap();
        assert_eq!(
            v.trusted_key_ids(),
            vec![
                release_key_id(&new_signer().verifying_key()),
                release_key_id(&fixture_signer().verifying_key()),
            ]
        );
        let by_old = ReleaseSigner::new(fixture_signer())
            .sign(pre_sig_manifest())
            .unwrap();
        v.verify(&by_old).expect("old key accepted from list");
        // A single key is a valid list.
        assert!(ReleaseVerifier::from_hex_list(&new_hex).is_ok());
        // Empty entries are refused, not skipped.
        assert!(ReleaseVerifier::from_hex_list("").is_err());
        assert!(ReleaseVerifier::from_hex_list(&format!("{new_hex},")).is_err());
        assert!(ReleaseVerifier::from_hex_list(&format!("{new_hex},,{old_hex}")).is_err());
        // from_hex stays single-key.
        assert!(ReleaseVerifier::from_hex(&format!("{new_hex},{old_hex}")).is_err());
    }

    #[test]
    fn release_key_id_is_sha256_prefix_of_raw_key() {
        // Pinned against the v0.1.0-rc soft key in
        // docs/audit/release-keys.toml.
        let old = ReleaseVerifier::from_hex(
            "ac6ac3e45e88befb7e1b600a68baa7b75a1289bba4bec092807fcebafd090fd7",
        )
        .unwrap();
        assert_eq!(old.trusted_key_ids(), vec!["668c979a17c76109".to_string()]);
    }
}
