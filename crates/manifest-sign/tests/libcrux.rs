//! `libcrux-ml-dsa` verifies signatures from `fips204`. It is a test
//! dependency only.

use fips204::ml_dsa_65::PrivateKey;
use fips204::traits::{SerDes, Signer};
use hydra_manifest_sign::{ML_DSA_CONTEXT, ml_dsa_from_seed};
use libcrux_ml_dsa::ml_dsa_65::{self, MLDSA65Signature, MLDSA65VerificationKey};

fn verify(public: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
    let public: [u8; 1952] = public.try_into().unwrap();
    let signature: [u8; 3309] = signature.try_into().unwrap();
    ml_dsa_65::verify(
        &MLDSA65VerificationKey::new(public),
        message,
        context,
        &MLDSA65Signature::new(signature),
    )
    .is_ok()
}

#[test]
fn libcrux_verifies_a_fips204_signature_and_refuses_a_flipped_byte() {
    let keys = ml_dsa_from_seed(&[3u8; 32]);
    let secret = PrivateKey::try_from_bytes(keys.secret_key).unwrap();
    let message = b"hydra-round-manifest-v1\ncross-check";
    let signature = secret
        .try_sign_with_seed(&[5u8; 32], message, ML_DSA_CONTEXT)
        .unwrap();
    assert!(verify(
        &keys.public_key,
        message,
        ML_DSA_CONTEXT,
        &signature
    ));
    let mut flipped = *message;
    flipped[0] ^= 0x01;
    assert!(!verify(
        &keys.public_key,
        &flipped,
        ML_DSA_CONTEXT,
        &signature
    ));
}

#[test]
fn libcrux_agrees_with_one_accepted_and_one_rejected_acvp_case() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/acvp/sigver.json");
    let text = std::fs::read_to_string(path).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    let cases = doc["testGroups"][0]["tests"].as_array().unwrap();
    let mut saw_accept = false;
    let mut saw_reject = false;
    for case in cases {
        let want = case["testPassed"].as_bool().unwrap();
        if want && saw_accept || !want && saw_reject {
            continue;
        }
        let public = decode_hex(case["pk"].as_str().unwrap());
        let message = decode_hex(case["message"].as_str().unwrap());
        let context = decode_hex(case["context"].as_str().unwrap());
        let signature = decode_hex(case["signature"].as_str().unwrap());
        assert_eq!(
            verify(&public, &message, &context, &signature),
            want,
            "tcId {}",
            case["tcId"]
        );
        if want {
            saw_accept = true;
        } else {
            saw_reject = true;
        }
        if saw_accept && saw_reject {
            break;
        }
    }
    assert!(saw_accept);
    assert!(saw_reject);
}

fn decode_hex(hex: &str) -> Vec<u8> {
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut index = 0;
    while index < bytes.len() {
        out.push((hex_val(bytes[index]) << 4) | hex_val(bytes[index + 1]));
        index += 2;
    }
    out
}

fn hex_val(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => panic!("not hex"),
    }
}
