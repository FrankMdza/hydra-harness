//! A signed round manifest.
//!
//! Load returns artifact bytes only after every check passes. The manifest
//! binds the schema, both algorithms, both key ids, the round, the base model
//! digest, and each artifact path, length and SHA-256. ML-DSA-65 and Ed25519
//! sign the same bytes. A manifest with either signature missing or wrong is
//! refused.
//!
//! Those bytes are the canonical manifest JSON, prefixed by
//! `hydra-round-manifest-v1` and a newline. The ML-DSA signature also passes
//! that label as its context string. Ed25519 has no context parameter. The
//! key id is the SHA-256 of the public key. The caller passes the pinned
//! public keys. The manifest does not carry the keys.
//!
//! Key custody is not built in this crate. Each round uses a fresh key pair
//! under a `signer` user on the VM, separate from the `trainer` user. The
//! signer signs only after training exits. The Mac pins the public key before
//! anything is uploaded. A key the training code can reach signs whatever
//! that code produces. A signature proves origin and integrity and not honest
//! training.
//!
//! `fips204` 0.5.0 performs ML-DSA-65. That crate is pre-1.0. It has one
//! crates.io owner and no named audit. Nothing in this crate is FIPS-validated.

use ed25519_dalek::{Signature as EdSignature, Signer, SigningKey, Verifier, VerifyingKey};
use fips204::ml_dsa_65::{KG, PrivateKey, PublicKey};
use fips204::traits::{KeyGen, SerDes, Signer as MlSigner, Verifier as MlVerifier};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Schema bound into every manifest.
pub const SCHEMA: &str = "hydra-round-manifest-v1";

/// Context string passed to ML-DSA. At most 255 bytes, as FIPS 204 requires.
pub const ML_DSA_CONTEXT: &[u8] = b"hydra-round-manifest-v1";

/// Prefix on the signed bytes. The canonical JSON follows a newline.
pub const DOMAIN_PREFIX: &[u8] = b"hydra-round-manifest-v1\n";

/// ML-DSA-65 public key length in bytes.
pub const ML_DSA_PUBLIC_LEN: usize = 1952;

/// ML-DSA-65 secret key length in bytes.
pub const ML_DSA_SECRET_LEN: usize = 4032;

/// ML-DSA-65 signature length in bytes.
pub const ML_DSA_SIGNATURE_LEN: usize = 3309;

/// Ed25519 public key length in bytes.
pub const ED25519_PUBLIC_LEN: usize = 32;

/// Ed25519 secret key length in bytes.
pub const ED25519_SECRET_LEN: usize = 32;

/// Ed25519 signature length in bytes.
pub const ED25519_SIGNATURE_LEN: usize = 64;

const ALGORITHM_ED25519: &str = "Ed25519";
const ALGORITHM_ML_DSA: &str = "ML-DSA-65";

/// Why a manifest was refused or could not be signed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The round id is empty.
    EmptyRound,
    /// The round id has a character the canonical form does not allow.
    BadRound,
    /// The manifest lists no artifacts.
    NoArtifacts,
    /// An artifact path is repeated.
    DuplicatePath,
    /// An artifact path is not a relative path inside the round.
    UnsafePath,
    /// The manifest bytes are not the canonical form.
    BadManifest,
    /// The Ed25519 signature field is absent.
    MissingEd25519Signature,
    /// The ML-DSA signature field is absent.
    MissingMlDsaSignature,
    /// The Ed25519 key id does not match the pinned key.
    WrongEd25519Key,
    /// The ML-DSA key id does not match the pinned key.
    WrongMlDsaKey,
    /// The Ed25519 signature does not verify.
    BadEd25519Signature,
    /// The ML-DSA signature does not verify.
    BadMlDsaSignature,
    /// The manifest round does not match the expected round.
    UnexpectedRound,
    /// An artifact is missing, extra, or its length or SHA-256 differs.
    ArtifactMismatch,
    /// ML-DSA signing failed. The text is the reason from `fips204`.
    SignFailed(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::EmptyRound => f.write_str("The round id is empty."),
            Error::BadRound => f.write_str("The round id is not allowed in the manifest."),
            Error::NoArtifacts => f.write_str("The manifest lists no artifacts."),
            Error::DuplicatePath => f.write_str("An artifact path is repeated."),
            Error::UnsafePath => {
                f.write_str("An artifact path is not a relative path inside the round.")
            }
            Error::BadManifest => f.write_str("The manifest is not canonical."),
            Error::MissingEd25519Signature => f.write_str("The Ed25519 signature is missing."),
            Error::MissingMlDsaSignature => f.write_str("The ML-DSA signature is missing."),
            Error::WrongEd25519Key => {
                f.write_str("The Ed25519 key id does not match the pinned key.")
            }
            Error::WrongMlDsaKey => f.write_str("The ML-DSA key id does not match the pinned key."),
            Error::BadEd25519Signature => f.write_str("The Ed25519 signature does not verify."),
            Error::BadMlDsaSignature => f.write_str("The ML-DSA signature does not verify."),
            Error::UnexpectedRound => {
                f.write_str("The manifest round does not match the expected round.")
            }
            Error::ArtifactMismatch => {
                f.write_str("An artifact length or SHA-256 does not match the manifest.")
            }
            Error::SignFailed(reason) => write!(f, "ML-DSA signing failed: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

/// One artifact the manifest names.
#[derive(Clone, Copy)]
pub struct Artifact<'a> {
    /// Relative path inside the round.
    pub path: &'a str,
    /// Bytes that path names.
    pub bytes: &'a [u8],
}

/// Public keys the Mac pinned before the upload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinnedKeys {
    /// ML-DSA-65 public key.
    pub ml_dsa_public: [u8; ML_DSA_PUBLIC_LEN],
    /// Ed25519 public key.
    pub ed25519_public: [u8; ED25519_PUBLIC_LEN],
}

/// Secret keys for one round. Debug output does not print them.
pub struct SigningKeys {
    /// ML-DSA-65 secret key.
    pub ml_dsa_secret: [u8; ML_DSA_SECRET_LEN],
    /// Ed25519 secret key.
    pub ed25519_secret: [u8; ED25519_SECRET_LEN],
}

impl std::fmt::Debug for SigningKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SigningKeys")
    }
}

/// An ML-DSA-65 key pair. Debug output does not print the secret key.
pub struct MlDsaKeypair {
    /// Public key.
    pub public_key: [u8; ML_DSA_PUBLIC_LEN],
    /// Secret key.
    pub secret_key: [u8; ML_DSA_SECRET_LEN],
}

impl std::fmt::Debug for MlDsaKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MlDsaKeypair")
    }
}

/// An Ed25519 key pair. Debug output does not print the secret key.
pub struct Ed25519Keypair {
    /// Public key.
    pub public_key: [u8; ED25519_PUBLIC_LEN],
    /// Secret key, the 32 byte seed.
    pub secret_key: [u8; ED25519_SECRET_LEN],
}

impl std::fmt::Debug for Ed25519Keypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ed25519Keypair")
    }
}

/// Artifact bytes returned only after the manifest checks pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedArtifact<'a> {
    /// Path from the caller that matched the manifest.
    pub path: &'a str,
    /// Bytes from the caller that matched the manifest hash and length.
    pub bytes: &'a [u8],
}

/// What load returns once both signatures and every artifact check pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Loaded<'a> {
    /// Round id from the manifest.
    pub round: String,
    /// Base model SHA-256 bound into the manifest.
    pub base_model_sha256: [u8; 32],
    /// Artifacts in manifest order.
    pub artifacts: Vec<VerifiedArtifact<'a>>,
}

/// ML-DSA-65 key pair from a 32 byte seed.
pub fn ml_dsa_from_seed(seed: &[u8; 32]) -> MlDsaKeypair {
    let (public, secret) = KG::keygen_from_seed(seed);
    MlDsaKeypair {
        public_key: public.into_bytes(),
        secret_key: secret.into_bytes(),
    }
}

/// Ed25519 key pair from a 32 byte seed.
pub fn ed25519_from_seed(seed: &[u8; ED25519_SECRET_LEN]) -> Ed25519Keypair {
    let signing = SigningKey::from_bytes(seed);
    Ed25519Keypair {
        public_key: signing.verifying_key().to_bytes(),
        secret_key: *seed,
    }
}

/// Sign one round.
///
/// `ml_dsa_rnd` is the 32 byte value ML-DSA mixes into the signature. The
/// same artifacts, round and rnd produce the same manifest.
pub fn sign(
    round: &str,
    base_model_sha256: &[u8; 32],
    artifacts: &[Artifact<'_>],
    keys: &SigningKeys,
    ml_dsa_rnd: &[u8; 32],
) -> Result<Vec<u8>, Error> {
    check_round(round)?;
    if artifacts.is_empty() {
        return Err(Error::NoArtifacts);
    }
    let mut ordered: Vec<&Artifact<'_>> = artifacts.iter().collect();
    ordered.sort_by(|left, right| left.path.cmp(right.path));
    for pair in ordered.windows(2) {
        if pair[0].path == pair[1].path {
            return Err(Error::DuplicatePath);
        }
    }
    let mut rows = Vec::with_capacity(ordered.len());
    for artifact in ordered {
        check_path(artifact.path)?;
        let length = u64::try_from(artifact.bytes.len()).map_err(|_| Error::ArtifactMismatch)?;
        rows.push(ArtifactBody {
            length,
            path: artifact.path.to_owned(),
            sha256: hex_lower(&Sha256::digest(artifact.bytes)),
        });
    }
    let ml_secret = PrivateKey::try_from_bytes(keys.ml_dsa_secret)
        .map_err(|_| Error::SignFailed("the ML-DSA secret key is not a valid key"))?;
    let ml_public = key_id(&ml_secret.get_public_key().into_bytes());
    let ed_secret = SigningKey::from_bytes(&keys.ed25519_secret);
    let ed_public = key_id(&ed_secret.verifying_key().to_bytes());
    let body = ManifestBody {
        algorithms: vec![ALGORITHM_ED25519.to_owned(), ALGORITHM_ML_DSA.to_owned()],
        artifacts: rows,
        base_model_sha256: hex_lower(base_model_sha256),
        ed25519_key_id: ed_public,
        ml_dsa_key_id: ml_public,
        round: round.to_owned(),
        schema: SCHEMA.to_owned(),
    };
    let canonical = encode(&body);
    let message = signed_bytes(&canonical);
    let ml_sig = ml_secret
        .try_sign_with_seed(ml_dsa_rnd, &message, ML_DSA_CONTEXT)
        .map_err(Error::SignFailed)?;
    let ed_sig = ed_secret.sign(&message);
    let text = envelope(
        &canonical,
        &hex_lower(&ed_sig.to_bytes()),
        &hex_lower(&ml_sig),
    );
    Ok(text.into_bytes())
}

/// Check a manifest and return artifact bytes only when every check passes.
///
/// `expected_round` must equal the round in the manifest. `pinned` holds the
/// public keys stored before the upload. `artifacts` must be exactly the
/// files the manifest names.
pub fn load<'a>(
    manifest: &[u8],
    expected_round: &str,
    pinned: &PinnedKeys,
    artifacts: &'a [Artifact<'a>],
) -> Result<Loaded<'a>, Error> {
    let text = std::str::from_utf8(manifest).map_err(|_| Error::BadManifest)?;
    let parts = split_envelope(text)?;
    let body = canonical_body(parts.canonical)?;
    if body.ml_dsa_key_id != key_id(&pinned.ml_dsa_public) {
        return Err(Error::WrongMlDsaKey);
    }
    if body.ed25519_key_id != key_id(&pinned.ed25519_public) {
        return Err(Error::WrongEd25519Key);
    }
    let message = signed_bytes(parts.canonical);
    let ml_pk =
        PublicKey::try_from_bytes(pinned.ml_dsa_public).map_err(|_| Error::WrongMlDsaKey)?;
    if !ml_pk.verify(&message, &parts.ml_dsa, ML_DSA_CONTEXT) {
        return Err(Error::BadMlDsaSignature);
    }
    let ed_pk =
        VerifyingKey::from_bytes(&pinned.ed25519_public).map_err(|_| Error::WrongEd25519Key)?;
    let ed_sig = EdSignature::from_slice(&parts.ed25519).map_err(|_| Error::BadEd25519Signature)?;
    ed_pk
        .verify(&message, &ed_sig)
        .map_err(|_| Error::BadEd25519Signature)?;
    if body.round != expected_round {
        return Err(Error::UnexpectedRound);
    }
    if artifacts.len() != body.artifacts.len() {
        return Err(Error::ArtifactMismatch);
    }
    let mut loaded = Vec::with_capacity(body.artifacts.len());
    for row in &body.artifacts {
        let supplied = artifacts
            .iter()
            .find(|item| item.path == row.path)
            .ok_or(Error::ArtifactMismatch)?;
        let length = u64::try_from(supplied.bytes.len()).map_err(|_| Error::ArtifactMismatch)?;
        if length != row.length || hex_lower(&Sha256::digest(supplied.bytes)) != row.sha256 {
            return Err(Error::ArtifactMismatch);
        }
        loaded.push(VerifiedArtifact {
            path: supplied.path,
            bytes: supplied.bytes,
        });
    }
    Ok(Loaded {
        round: body.round,
        base_model_sha256: decode_array(&body.base_model_sha256).map_err(|_| Error::BadManifest)?,
        artifacts: loaded,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestBody {
    algorithms: Vec<String>,
    artifacts: Vec<ArtifactBody>,
    base_model_sha256: String,
    ed25519_key_id: String,
    ml_dsa_key_id: String,
    round: String,
    schema: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactBody {
    length: u64,
    path: String,
    sha256: String,
}

struct Parts<'a> {
    ed25519: [u8; ED25519_SIGNATURE_LEN],
    canonical: &'a str,
    ml_dsa: [u8; ML_DSA_SIGNATURE_LEN],
}

fn signed_bytes(canonical: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(DOMAIN_PREFIX.len() + canonical.len());
    out.extend_from_slice(DOMAIN_PREFIX);
    out.extend_from_slice(canonical.as_bytes());
    out
}

fn canonical_body(slice: &str) -> Result<ManifestBody, Error> {
    let parsed: ManifestBody = serde_json::from_str(slice).map_err(|_| Error::BadManifest)?;
    if encode(&parsed) != slice {
        return Err(Error::BadManifest);
    }
    validate(&parsed)?;
    Ok(parsed)
}

fn validate(body: &ManifestBody) -> Result<(), Error> {
    if body.schema != SCHEMA || !algorithms_ok(&body.algorithms) {
        return Err(Error::BadManifest);
    }
    if !is_lower_hex(&body.base_model_sha256, 64)
        || !is_lower_hex(&body.ed25519_key_id, 64)
        || !is_lower_hex(&body.ml_dsa_key_id, 64)
    {
        return Err(Error::BadManifest);
    }
    check_round(&body.round)?;
    if body.artifacts.is_empty() {
        return Err(Error::NoArtifacts);
    }
    let mut previous: Option<&str> = None;
    for row in &body.artifacts {
        check_path(&row.path)?;
        if !is_lower_hex(&row.sha256, 64) {
            return Err(Error::BadManifest);
        }
        if let Some(seen) = previous {
            if row.path == seen {
                return Err(Error::DuplicatePath);
            }
            if row.path.as_str() < seen {
                return Err(Error::BadManifest);
            }
        }
        previous = Some(&row.path);
    }
    Ok(())
}

fn algorithms_ok(values: &[String]) -> bool {
    values.len() == 2 && values[0] == ALGORITHM_ED25519 && values[1] == ALGORITHM_ML_DSA
}

fn encode(body: &ManifestBody) -> String {
    let mut artifacts = String::new();
    for (index, row) in body.artifacts.iter().enumerate() {
        if index > 0 {
            artifacts.push(',');
        }
        artifacts.push_str("{\"length\":");
        artifacts.push_str(&row.length.to_string());
        artifacts.push_str(",\"path\":");
        push_json_string(&mut artifacts, &row.path);
        artifacts.push_str(",\"sha256\":\"");
        artifacts.push_str(&row.sha256);
        artifacts.push_str("\"}");
    }
    let mut out = String::new();
    out.push_str("{\"algorithms\":[\"");
    out.push_str(ALGORITHM_ED25519);
    out.push_str("\",\"");
    out.push_str(ALGORITHM_ML_DSA);
    out.push_str("\"],\"artifacts\":[");
    out.push_str(&artifacts);
    out.push_str("],\"base_model_sha256\":\"");
    out.push_str(&body.base_model_sha256);
    out.push_str("\",\"ed25519_key_id\":\"");
    out.push_str(&body.ed25519_key_id);
    out.push_str("\",\"ml_dsa_key_id\":\"");
    out.push_str(&body.ml_dsa_key_id);
    out.push_str("\",\"round\":");
    push_json_string(&mut out, &body.round);
    out.push_str(",\"schema\":\"");
    out.push_str(SCHEMA);
    out.push_str("\"}");
    out
}

/// Legal manifest strings have no controls, quotes or backslashes, so the
/// surrounding quotes are the whole JSON string encoding.
fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    out.push_str(value);
    out.push('"');
}

fn envelope(canonical: &str, ed_hex: &str, ml_hex: &str) -> String {
    let mut out = String::with_capacity(canonical.len() + ed_hex.len() + ml_hex.len() + 80);
    out.push_str("{\"ed25519_signature\":\"");
    out.push_str(ed_hex);
    out.push_str("\",\"manifest\":");
    out.push_str(canonical);
    out.push_str(",\"ml_dsa_signature\":\"");
    out.push_str(ml_hex);
    out.push_str("\"}");
    out
}

fn split_envelope(text: &str) -> Result<Parts<'_>, Error> {
    if !text.contains("\"ed25519_signature\"") {
        return Err(Error::MissingEd25519Signature);
    }
    if !text.contains("\"ml_dsa_signature\"") {
        return Err(Error::MissingMlDsaSignature);
    }
    let rest = text
        .strip_prefix("{\"ed25519_signature\":\"")
        .ok_or(Error::BadManifest)?;
    let (ed_hex, rest) =
        take_hex(rest, ED25519_SIGNATURE_LEN * 2).ok_or(Error::BadEd25519Signature)?;
    let rest = rest
        .strip_prefix("\",\"manifest\":")
        .ok_or(Error::BadManifest)?;
    let (canonical, rest) = take_object(rest).ok_or(Error::BadManifest)?;
    let rest = rest
        .strip_prefix(",\"ml_dsa_signature\":\"")
        .ok_or(Error::BadManifest)?;
    let (ml_hex, rest) =
        take_hex(rest, ML_DSA_SIGNATURE_LEN * 2).ok_or(Error::BadMlDsaSignature)?;
    if rest != "\"}" {
        return Err(Error::BadManifest);
    }
    Ok(Parts {
        ed25519: decode_array(ed_hex).map_err(|_| Error::BadEd25519Signature)?,
        canonical,
        ml_dsa: decode_array(ml_hex).map_err(|_| Error::BadMlDsaSignature)?,
    })
}

fn take_hex(text: &str, chars: usize) -> Option<(&str, &str)> {
    let (hex, rest) = text.split_at_checked(chars)?;
    if hex.bytes().all(|byte| hex_val(byte).is_some()) {
        Some((hex, rest))
    } else {
        None
    }
}

fn take_object(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (index, &byte) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
                continue;
            }
            if byte == b'\\' {
                escaped = true;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&text[..=index], &text[index + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn check_round(round: &str) -> Result<(), Error> {
    if round.is_empty() {
        return Err(Error::EmptyRound);
    }
    if !text_ok(round) {
        return Err(Error::BadRound);
    }
    Ok(())
}

fn check_path(path: &str) -> Result<(), Error> {
    if !text_ok(path) || path.starts_with('/') {
        return Err(Error::UnsafePath);
    }
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(Error::UnsafePath);
        }
    }
    Ok(())
}

fn text_ok(value: &str) -> bool {
    !value.is_empty()
        && value.chars().all(|c| {
            let code = c as u32;
            code >= 0x20 && code != 0x7f && c != '"' && c != '\\'
        })
}

fn key_id(public_key: &[u8]) -> String {
    hex_lower(&Sha256::digest(public_key))
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn is_lower_hex(value: &str, chars: usize) -> bool {
    value.len() == chars && value.bytes().all(|byte| hex_val(byte).is_some())
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn decode_array<const N: usize>(hex: &str) -> Result<[u8; N], ()> {
    if hex.len() != N * 2 {
        return Err(());
    }
    let mut out = [0u8; N];
    let bytes = hex.as_bytes();
    for index in 0..N {
        let hi = hex_val(bytes[index * 2]).ok_or(())?;
        let lo = hex_val(bytes[index * 2 + 1]).ok_or(())?;
        out[index] = (hi << 4) | lo;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> (SigningKeys, PinnedKeys) {
        let ml = ml_dsa_from_seed(&[7u8; 32]);
        let ed = ed25519_from_seed(&[9u8; 32]);
        (
            SigningKeys {
                ml_dsa_secret: ml.secret_key,
                ed25519_secret: ed.secret_key,
            },
            PinnedKeys {
                ml_dsa_public: ml.public_key,
                ed25519_public: ed.public_key,
            },
        )
    }

    fn crafted(path: &str, extra: bool) -> Vec<u8> {
        let mut artifacts = vec![ArtifactBody {
            length: 0,
            path: path.to_owned(),
            sha256: "ab".repeat(32),
        }];
        if extra {
            artifacts.push(ArtifactBody {
                length: 0,
                path: path.to_owned(),
                sha256: "ab".repeat(32),
            });
        }
        let body = ManifestBody {
            algorithms: vec![ALGORITHM_ED25519.to_owned(), ALGORITHM_ML_DSA.to_owned()],
            artifacts,
            base_model_sha256: "11".repeat(32),
            ed25519_key_id: "22".repeat(32),
            ml_dsa_key_id: "33".repeat(32),
            round: "round-1".to_owned(),
            schema: SCHEMA.to_owned(),
        };
        let canonical = encode(&body);
        envelope(
            &canonical,
            &"00".repeat(ED25519_SIGNATURE_LEN),
            &"00".repeat(ML_DSA_SIGNATURE_LEN),
        )
        .into_bytes()
    }

    #[test]
    fn the_domain_prefix_is_the_context_plus_a_newline() {
        assert!(DOMAIN_PREFIX.starts_with(ML_DSA_CONTEXT));
        assert_eq!(DOMAIN_PREFIX.len(), ML_DSA_CONTEXT.len() + 1);
        assert_eq!(*DOMAIN_PREFIX.last().unwrap(), b'\n');
        assert!(ML_DSA_CONTEXT.len() <= 255);
    }

    #[test]
    fn sign_refuses_an_unsafe_path_and_load_does_too() {
        let (signing, pinned) = keys();
        let err = sign(
            "round-1",
            &[0x11; 32],
            &[Artifact {
                path: "../adapter.bin",
                bytes: b"x",
            }],
            &signing,
            &[1u8; 32],
        )
        .unwrap_err();
        assert_eq!(err, Error::UnsafePath);
        let err = load(
            crafted("../adapter.bin", false).as_slice(),
            "round-1",
            &pinned,
            &[],
        )
        .unwrap_err();
        assert_eq!(err, Error::UnsafePath);
    }

    #[test]
    fn sign_refuses_a_repeated_path_and_load_does_too() {
        let (signing, pinned) = keys();
        let err = sign(
            "round-1",
            &[0x11; 32],
            &[
                Artifact {
                    path: "adapter.bin",
                    bytes: b"a",
                },
                Artifact {
                    path: "adapter.bin",
                    bytes: b"b",
                },
            ],
            &signing,
            &[1u8; 32],
        )
        .unwrap_err();
        assert_eq!(err, Error::DuplicatePath);
        let err = load(
            crafted("adapter.bin", true).as_slice(),
            "round-1",
            &pinned,
            &[],
        )
        .unwrap_err();
        assert_eq!(err, Error::DuplicatePath);
    }

    #[test]
    fn the_context_and_the_domain_prefix_are_checked() {
        let (signing, pinned) = keys();
        let signed = sign(
            "round-1",
            &[0x11; 32],
            &[Artifact {
                path: "adapter.bin",
                bytes: b"x",
            }],
            &signing,
            &[1u8; 32],
        )
        .unwrap();
        let text = std::str::from_utf8(&signed).unwrap();
        let parts = split_envelope(text).unwrap();
        let message = signed_bytes(parts.canonical);
        let pk = PublicKey::try_from_bytes(pinned.ml_dsa_public).unwrap();
        assert!(pk.verify(&message, &parts.ml_dsa, ML_DSA_CONTEXT));
        assert!(!pk.verify(&message, &parts.ml_dsa, b""));
        assert!(!pk.verify(
            &message[DOMAIN_PREFIX.len()..],
            &parts.ml_dsa,
            ML_DSA_CONTEXT
        ));
        let vk = VerifyingKey::from_bytes(&pinned.ed25519_public).unwrap();
        let ed = EdSignature::from_slice(&parts.ed25519).unwrap();
        assert!(vk.verify(&message, &ed).is_ok());
        assert!(vk.verify(&message[DOMAIN_PREFIX.len()..], &ed).is_err());
    }
}
