//! Round one's adapter is not in this checkout. The file under fixtures is a
//! stand-in so the load path can be replayed.

use hydra_manifest_sign::{
    Artifact, ED25519_SIGNATURE_LEN, Error, PinnedKeys, SigningKeys, ed25519_from_seed, load,
    ml_dsa_from_seed, sign,
};
use std::path::PathBuf;

const ROUND: &str = "round-1";
const BASE: [u8; 32] = [0x11; 32];
const RND: [u8; 32] = [0x22; 32];

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/round-one-adapter.bin")
}

fn adapter() -> Vec<u8> {
    std::fs::read(fixture_path()).unwrap()
}

fn keys_from(ml_seed: [u8; 32], ed_seed: [u8; 32]) -> (SigningKeys, PinnedKeys) {
    let ml = ml_dsa_from_seed(&ml_seed);
    let ed = ed25519_from_seed(&ed_seed);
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

fn sample() -> (Vec<u8>, Vec<u8>, PinnedKeys) {
    let adapter = adapter();
    let report = b"stand-in report\n".to_vec();
    let (signing, pinned) = keys_from([7u8; 32], [9u8; 32]);
    let manifest = sign(
        ROUND,
        &BASE,
        &[
            Artifact {
                path: "round-one-report.txt",
                bytes: &report,
            },
            Artifact {
                path: "round-one-adapter.bin",
                bytes: &adapter,
            },
        ],
        &signing,
        &RND,
    )
    .unwrap();
    (manifest, adapter, pinned)
}

fn artifacts<'a>(adapter: &'a [u8], report: &'a [u8]) -> [Artifact<'a>; 2] {
    [
        Artifact {
            path: "round-one-adapter.bin",
            bytes: adapter,
        },
        Artifact {
            path: "round-one-report.txt",
            bytes: report,
        },
    ]
}

fn flip_after(doc: &str, marker: &str) -> String {
    let index = doc.find(marker).unwrap() + marker.len();
    let mut bytes = doc.as_bytes().to_vec();
    bytes[index] = if bytes[index] == b'1' { b'2' } else { b'1' };
    String::from_utf8(bytes).unwrap()
}

fn drop_ed25519(doc: &str) -> String {
    let marker = "\"ed25519_signature\":\"";
    let hex_start = doc.find(marker).unwrap() + marker.len();
    let hex_end = hex_start + ED25519_SIGNATURE_LEN * 2;
    assert_eq!(&doc[hex_end..hex_end + 2], "\",");
    let mut out = String::from("{");
    out.push_str(&doc[hex_end + 2..]);
    out
}

fn drop_ml_dsa(doc: &str) -> String {
    let marker = ",\"ml_dsa_signature\":\"";
    let index = doc.find(marker).unwrap();
    let mut out = doc[..index].to_owned();
    out.push('}');
    out
}

#[test]
fn the_fixture_adapter_loads() {
    let (manifest, adapter, pinned) = sample();
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let loaded = load(&manifest, ROUND, &pinned, &items).unwrap();
    assert_eq!(loaded.round, ROUND);
    assert_eq!(loaded.base_model_sha256, BASE);
    assert_eq!(loaded.artifacts.len(), 2);
    assert_eq!(loaded.artifacts[0].path, "round-one-adapter.bin");
    assert_eq!(loaded.artifacts[0].bytes, adapter.as_slice());
    assert_eq!(loaded.artifacts[1].path, "round-one-report.txt");
    assert_eq!(loaded.artifacts[1].bytes, report);
    let text = std::str::from_utf8(&manifest).unwrap();
    assert!(text.contains("\"schema\":\"hydra-round-manifest-v1\""));
    assert!(text.contains("\"algorithms\":[\"Ed25519\",\"ML-DSA-65\"]"));
    assert!(!text.contains('\n'));
}

#[test]
fn a_flipped_artifact_byte_is_refused() {
    let (manifest, mut adapter, pinned) = sample();
    adapter[0] ^= 0x01;
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let err = load(&manifest, ROUND, &pinned, &items).unwrap_err();
    assert_eq!(err, Error::ArtifactMismatch);
}

#[test]
fn a_flipped_manifest_byte_is_refused() {
    let (manifest, adapter, pinned) = sample();
    let text = std::str::from_utf8(&manifest).unwrap();
    let flipped = flip_after(text, "\"base_model_sha256\":\"");
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let err = load(flipped.as_bytes(), ROUND, &pinned, &items).unwrap_err();
    assert!(matches!(
        err,
        Error::BadMlDsaSignature | Error::BadEd25519Signature
    ));
}

#[test]
fn a_flipped_ml_dsa_signature_byte_is_refused() {
    let (manifest, adapter, pinned) = sample();
    let text = std::str::from_utf8(&manifest).unwrap();
    let flipped = flip_after(text, "\"ml_dsa_signature\":\"");
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let err = load(flipped.as_bytes(), ROUND, &pinned, &items).unwrap_err();
    assert_eq!(err, Error::BadMlDsaSignature);
}

#[test]
fn a_flipped_ed25519_signature_byte_is_refused() {
    let (manifest, adapter, pinned) = sample();
    let text = std::str::from_utf8(&manifest).unwrap();
    let flipped = flip_after(text, "\"ed25519_signature\":\"");
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let err = load(flipped.as_bytes(), ROUND, &pinned, &items).unwrap_err();
    assert_eq!(err, Error::BadEd25519Signature);
}

#[test]
fn a_wrong_ml_dsa_key_is_refused() {
    let (manifest, adapter, mut pinned) = sample();
    let (_signing, other) = keys_from([8u8; 32], [9u8; 32]);
    pinned.ml_dsa_public = other.ml_dsa_public;
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let err = load(&manifest, ROUND, &pinned, &items).unwrap_err();
    assert_eq!(err, Error::WrongMlDsaKey);
}

#[test]
fn a_wrong_ed25519_key_is_refused() {
    let (manifest, adapter, mut pinned) = sample();
    let (_signing, other) = keys_from([7u8; 32], [4u8; 32]);
    pinned.ed25519_public = other.ed25519_public;
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let err = load(&manifest, ROUND, &pinned, &items).unwrap_err();
    assert_eq!(err, Error::WrongEd25519Key);
}

#[test]
fn a_missing_ml_dsa_signature_is_refused() {
    let (manifest, adapter, pinned) = sample();
    let text = drop_ml_dsa(std::str::from_utf8(&manifest).unwrap());
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let err = load(text.as_bytes(), ROUND, &pinned, &items).unwrap_err();
    assert_eq!(err, Error::MissingMlDsaSignature);
}

#[test]
fn a_missing_ed25519_signature_is_refused() {
    let (manifest, adapter, pinned) = sample();
    let text = drop_ed25519(std::str::from_utf8(&manifest).unwrap());
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let err = load(text.as_bytes(), ROUND, &pinned, &items).unwrap_err();
    assert_eq!(err, Error::MissingEd25519Signature);
}

#[test]
fn an_unexpected_round_is_refused() {
    let (manifest, adapter, pinned) = sample();
    let report = b"stand-in report\n";
    let items = artifacts(&adapter, report);
    let err = load(&manifest, "round-2", &pinned, &items).unwrap_err();
    assert_eq!(err, Error::UnexpectedRound);
}
