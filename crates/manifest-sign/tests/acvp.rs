//! NIST ACVP ML-DSA-65 known answers, through the public `fips204` API.
//!
//! The files are the key generation group and the external pure signature
//! groups from ACVP-Server commit 975de31eb83d87039ec88934fdc47d8c312b892d.
//! The parent file hashes were checked before the subset was written. The
//! NIST notice sits beside the files.

use fips204::ml_dsa_65::{KG, PrivateKey, PublicKey};
use fips204::traits::{KeyGen, SerDes, Signer, Verifier};
use fips204::{CryptoRng, RngCore};
use serde_json::Value;
use std::path::PathBuf;

struct FixedRnd {
    data: [u8; 32],
    pos: usize,
}

impl FixedRnd {
    fn new(data: [u8; 32]) -> Self {
        Self { data, pos: 0 }
    }
}

impl RngCore for FixedRnd {
    fn next_u32(&mut self) -> u32 {
        let mut bytes = [0u8; 4];
        self.fill_bytes(&mut bytes);
        u32::from_le_bytes(bytes)
    }

    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0u8; 8];
        self.fill_bytes(&mut bytes);
        u64::from_le_bytes(bytes)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        let end = self.pos + dest.len();
        assert!(
            end <= self.data.len(),
            "the signer asked for more than the 32 byte rnd"
        );
        dest.copy_from_slice(&self.data[self.pos..end]);
        self.pos = end;
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), fips204::RngError> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl CryptoRng for FixedRnd {}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/acvp")
        .join(name)
}

fn read_json(name: &str) -> Value {
    let text = std::fs::read_to_string(fixture(name)).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn decode_hex(hex: &str) -> Vec<u8> {
    let bytes = hex.as_bytes();
    assert_eq!(bytes.len() % 2, 0, "odd hex length");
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

fn arr<const N: usize>(hex: &str) -> [u8; N] {
    decode_hex(hex)
        .try_into()
        .unwrap_or_else(|got: Vec<u8>| panic!("len {} wanted {N}", got.len()))
}

fn notice_is_kept() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/acvp");
    let notice = std::fs::read_to_string(dir.join("NIST-LICENSE.txt")).unwrap();
    assert!(notice.contains("keep intact this entire notice"));
    assert!(notice.contains("National Institute of Standards and Technology"));
    let provenance = std::fs::read_to_string(dir.join("PROVENANCE.txt")).unwrap();
    assert!(provenance.contains("975de31eb83d87039ec88934fdc47d8c312b892d"));
    assert!(
        provenance.contains("e67ee6540d40e11506c3c4e3b1f79fc1cefcd49820db99fc61f87cc8ba463baf")
    );
    assert!(
        provenance.contains("72dcaf5f69853ca267ccd16af9cb40949786aca0fcfbf05d1ebeba132b93af22")
    );
    assert!(
        provenance.contains("47cdd6314c7f746d02421ffcba89d4dbc7bb875ac49e07a029fdfc26fba55437")
    );
}

#[test]
fn ml_dsa_65_keygen_matches_acvp() {
    notice_is_kept();
    let doc = read_json("keygen.json");
    let groups = doc["testGroups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(group["tgId"], 2);
    assert_eq!(group["parameterSet"], "ML-DSA-65");
    let tests = group["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 25);
    for case in tests {
        let id = case["tcId"].as_u64().unwrap();
        let (public, secret) = KG::keygen_from_seed(&arr(case["seed"].as_str().unwrap()));
        assert_eq!(
            public.into_bytes().as_slice(),
            decode_hex(case["pk"].as_str().unwrap()).as_slice(),
            "tcId {id} public key"
        );
        assert_eq!(
            secret.into_bytes().as_slice(),
            decode_hex(case["sk"].as_str().unwrap()).as_slice(),
            "tcId {id} secret key"
        );
    }
}

#[test]
fn ml_dsa_65_external_pure_siggen_matches_acvp() {
    let doc = read_json("siggen.json");
    let groups = doc["testGroups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    let mut signed = 0usize;
    for group in groups {
        assert_eq!(group["parameterSet"], "ML-DSA-65");
        assert_eq!(group["signatureInterface"], "external");
        assert_eq!(group["preHash"], "pure");
        assert_eq!(group["externalMu"], false);
        let deterministic = group["deterministic"].as_bool().unwrap();
        let tg = group["tgId"].as_u64().unwrap();
        assert!(tg == 3 && deterministic || tg == 15 && !deterministic);
        for case in group["tests"].as_array().unwrap() {
            let id = case["tcId"].as_u64().unwrap();
            assert_eq!(case["hashAlg"], "none");
            let secret = PrivateKey::try_from_bytes(arr(case["sk"].as_str().unwrap())).unwrap();
            let rnd = match case.get("rnd") {
                Some(value) => arr(value.as_str().unwrap()),
                None => [0u8; 32],
            };
            let mut rng = FixedRnd::new(rnd);
            let message = decode_hex(case["message"].as_str().unwrap());
            let context = decode_hex(case["context"].as_str().unwrap());
            let signature = secret
                .try_sign_with_rng(&mut rng, &message, &context)
                .unwrap_or_else(|err| panic!("tcId {id} sign: {err}"));
            assert_eq!(
                signature.as_slice(),
                decode_hex(case["signature"].as_str().unwrap()).as_slice(),
                "tcId {id} signature"
            );
            signed += 1;
        }
    }
    assert_eq!(signed, 30);
}

#[test]
fn ml_dsa_65_external_pure_sigver_matches_acvp() {
    let doc = read_json("sigver.json");
    let groups = doc["testGroups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(group["tgId"], 3);
    assert_eq!(group["parameterSet"], "ML-DSA-65");
    assert_eq!(group["signatureInterface"], "external");
    assert_eq!(group["preHash"], "pure");
    assert_eq!(group["externalMu"], false);
    let mut accepted = 0usize;
    let mut rejected = 0usize;
    for case in group["tests"].as_array().unwrap() {
        let id = case["tcId"].as_u64().unwrap();
        assert_eq!(case["hashAlg"], "none");
        let public = PublicKey::try_from_bytes(arr(case["pk"].as_str().unwrap())).unwrap();
        let message = decode_hex(case["message"].as_str().unwrap());
        let context = decode_hex(case["context"].as_str().unwrap());
        let want = case["testPassed"].as_bool().unwrap();
        let signature: [u8; 3309] = arr(case["signature"].as_str().unwrap());
        let got = public.verify(&message, &signature, &context);
        assert_eq!(got, want, "tcId {id}");
        if got {
            accepted += 1;
        } else {
            rejected += 1;
        }
    }
    assert_eq!(accepted + rejected, 15);
    assert!(accepted > 0);
    assert!(rejected > 0);
}
