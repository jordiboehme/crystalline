//! The post-quantum release signature: `SHA256SUMS.minisig2`, made by
//! Minisign 2.0.0 with an SLH-DSA-SHA2-128s key (FIPS 205), read and checked
//! here. The format follows `src/minisign.c` and `src/minisign.h` at the
//! 2.0.0 tag:
//!
//! - a public key file is an untrusted comment line, then the base64 of 42
//!   bytes: the algorithm `SL`, the 8 byte key id (little-endian, printed as
//!   16 hex digits) and the 32 byte SLH-DSA public key (its text starts with
//!   `U0`);
//! - a signature file is an untrusted comment line, the base64 of 7866
//!   bytes (`SL`, the key id, the 7856 byte signature) and the line
//!   `trusted comment: <text>`. There is no second (global) signature as in
//!   the Ed25519 format: the one signature covers the trusted comment;
//! - the signed message is `SHA-256(file) || trusted comment`, signed with
//!   pure SLH-DSA and the context string `minisign`.
//!
//! The verify itself is RustCrypto's `slh-dsa` crate, picked over `fips205`
//! because it builds on the sha2 0.11 and hmac 0.13 lines this crate already
//! uses (three small new crates, all RustCrypto: shake, keccak and
//! sponge-cursor), is kept by the RustCrypto signatures team beside the
//! ed25519 and ML-DSA crates, and needs Rust 1.87. `fips205` would have
//! added the older sha2 0.10, sha3 0.10 and rand_core 0.6 lines. Its package
//! ships no test vectors, so the NIST ACVP vectors in this module's tests
//! check it. A verify handles no secret, so side channels do not matter
//! here; correctness does.

use base64::Engine as _;
use sha2::{Digest, Sha256};
use slh_dsa::{Sha2_128s, Signature, VerifyingKey};

use super::verify::{VerifyError, printable};

/// The algorithm tag of an SLH-DSA key or signature.
const ALG_SLH_DSA: &[u8; 2] = b"SL";

/// The length of a key id.
const KEY_ID_BYTES: usize = 8;

/// The length of an SLH-DSA-SHA2-128s public key.
const PUBLIC_KEY_BYTES: usize = 32;

/// The length of an SLH-DSA-SHA2-128s signature.
const SIGNATURE_BYTES: usize = 7856;

/// The context string Minisign signs with (`SLHDSA_CTX`).
const CONTEXT: &[u8] = b"minisign";

/// The prefix of the first line of a key or signature file.
const UNTRUSTED_PREFIX: &str = "untrusted comment: ";

/// The prefix of a signature's third line.
const TRUSTED_PREFIX: &str = "trusted comment: ";

/// The largest signature file read: Minisign's own limits (a 1024 byte
/// untrusted comment, the 10488 base64 characters and an 8192 byte trusted
/// comment) fit well below it.
const MAX_SIGNATURE_FILE_BYTES: usize = 32 * 1024;

/// One trusted SLH-DSA public key.
#[derive(Debug, Clone)]
pub struct PqPublicKey {
    key_id: [u8; KEY_ID_BYTES],
    key: VerifyingKey<Sha2_128s>,
}

impl PqPublicKey {
    /// Reads the full text of a Minisign 2 `.pub` file. `None` when it is
    /// not one: a bare base64 line, another algorithm, a wrong length or
    /// anything after the key line.
    pub fn decode(text: &str) -> Option<PqPublicKey> {
        let mut lines = text.split('\n');
        let comment = line(lines.next()?)?;
        if !comment.starts_with(UNTRUSTED_PREFIX) {
            return None;
        }
        let raw = base64::engine::general_purpose::STANDARD
            .decode(line(lines.next()?)?)
            .ok()?;
        if lines.any(|rest| !rest.is_empty()) {
            return None;
        }
        if raw.len() != 2 + KEY_ID_BYTES + PUBLIC_KEY_BYTES || &raw[..2] != ALG_SLH_DSA {
            return None;
        }
        let key_id = raw[2..2 + KEY_ID_BYTES].try_into().ok()?;
        let key = VerifyingKey::try_from(&raw[2 + KEY_ID_BYTES..]).ok()?;
        Some(PqPublicKey { key_id, key })
    }

    /// The key id as Minisign prints it: 16 uppercase hex digits.
    pub fn key_id(&self) -> String {
        format!("{:016X}", u64::from_le_bytes(self.key_id))
    }
}

/// A parsed `SHA256SUMS.minisig2`, its signature not yet checked.
#[derive(Debug)]
pub(crate) struct PqSignature {
    key_id: [u8; KEY_ID_BYTES],
    signature: Signature<Sha2_128s>,
    trusted_comment: String,
}

impl PqSignature {
    /// Reads a signature file. Every way it can be malformed is its own
    /// [`VerifyError::PqMalformed`] reason; an Ed25519 signature or an
    /// unknown algorithm is [`VerifyError::PqAlgorithm`].
    pub(crate) fn decode(bytes: &[u8]) -> Result<PqSignature, VerifyError> {
        let malformed = VerifyError::PqMalformed;
        if bytes.len() > MAX_SIGNATURE_FILE_BYTES {
            return Err(malformed("it is larger than any signature"));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| malformed("it is not text"))?;
        let mut lines = text.split('\n');
        let comment = lines
            .next()
            .and_then(line)
            .ok_or(malformed("a line holds a carriage return"))?;
        if !comment.starts_with(UNTRUSTED_PREFIX) {
            return Err(malformed("it does not start with an untrusted comment"));
        }
        let encoded = lines
            .next()
            .filter(|encoded| !encoded.is_empty())
            .ok_or(malformed("the signature line is missing"))?;
        let encoded = line(encoded).ok_or(malformed("a line holds a carriage return"))?;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|_| malformed("the signature line is not base64"))?;
        if raw.len() < 2 {
            return Err(malformed("the signature is truncated"));
        }
        if &raw[..2] != ALG_SLH_DSA {
            return Err(VerifyError::PqAlgorithm {
                found: printable(&String::from_utf8_lossy(&raw[..2])),
            });
        }
        if raw.len() != 2 + KEY_ID_BYTES + SIGNATURE_BYTES {
            return Err(malformed("the signature has the wrong length"));
        }
        let key_id = raw[2..2 + KEY_ID_BYTES]
            .try_into()
            .map_err(|_| malformed("the signature has the wrong length"))?;
        let signature = Signature::try_from(&raw[2 + KEY_ID_BYTES..])
            .map_err(|_| malformed("the signature has the wrong length"))?;
        let trusted = lines
            .next()
            .filter(|trusted| !trusted.is_empty())
            .ok_or(malformed("the trusted comment is missing"))?;
        let trusted = line(trusted).ok_or(malformed("a line holds a carriage return"))?;
        let trusted_comment = trusted
            .strip_prefix(TRUSTED_PREFIX)
            .ok_or(malformed("the third line is not a trusted comment"))?;
        // Minisign's own rule (`is_printable`): a tab, or no control
        // character at all.
        if trusted_comment.chars().any(|c| c != '\t' && c.is_control()) {
            return Err(malformed("the trusted comment is not printable text"));
        }
        // Minisign stops reading after the trusted comment and writes
        // nothing more; anything there is refused, not ignored.
        if lines.any(|rest| !rest.is_empty()) {
            return Err(malformed("there is more after the trusted comment"));
        }
        Ok(PqSignature {
            key_id,
            signature,
            trusted_comment: trusted_comment.to_string(),
        })
    }

    /// The signed trusted comment.
    pub(crate) fn trusted_comment(&self) -> &str {
        &self.trusted_comment
    }

    /// Checks the signature over `file` with any key in `keys`:
    /// [`VerifyError::PqUnknownKey`] when no key has the signature's key
    /// id, [`VerifyError::PqBadSignature`] when one has and none verifies.
    /// Every key is tried, so two keys that share an id cannot hide the one
    /// that verifies.
    pub(crate) fn verify(&self, file: &[u8], keys: &[PqPublicKey]) -> Result<(), VerifyError> {
        let mut message = Sha256::digest(file).to_vec();
        message.extend_from_slice(self.trusted_comment.as_bytes());
        let mut key_matched = false;
        for key in keys.iter().filter(|key| key.key_id == self.key_id) {
            key_matched = true;
            if key
                .key
                .try_verify_with_context(&message, CONTEXT, &self.signature)
                .is_ok()
            {
                return Ok(());
            }
        }
        Err(if key_matched {
            VerifyError::PqBadSignature
        } else {
            VerifyError::PqUnknownKey
        })
    }
}

/// One line of a key or signature file with Minisign's `trim`: a final
/// `\r` dropped (the `\n` is already gone), `None` when another `\r` is
/// left in it.
fn line(text: &str) -> Option<&str> {
    let text = text.strip_suffix('\r').unwrap_or(text);
    (!text.contains('\r')).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUMS: &[u8] = include_bytes!("../../tests/fixtures/update/v0.0.0-SHA256SUMS");
    const PUB: &str = include_str!("../../tests/fixtures/update/pq-test.pub");
    const OTHER_PUB: &str = include_str!("../../tests/fixtures/update/pq-test-other.pub");
    const SIG: &str =
        include_str!("../../tests/fixtures/update/v0.0.0-SHA256SUMS.pq-test-key.minisig2");

    fn key(text: &str) -> PqPublicKey {
        PqPublicKey::decode(text).expect("a minisign2 public key")
    }

    #[test]
    fn a_signature_made_by_minisign_2_verifies() {
        let signature = PqSignature::decode(SIG.as_bytes()).expect("it parses");
        assert_eq!(signature.trusted_comment(), "tag:v0.0.0");
        assert_eq!(signature.verify(SUMS, &[key(PUB)]), Ok(()));
    }

    #[test]
    fn the_test_keys_read_with_the_ids_minisign_printed() {
        // `minisign -G -W` (2.0.0) printed these ids for the two key pairs.
        assert_eq!(key(PUB).key_id(), "EA868028B5FA158B");
        assert_eq!(key(OTHER_PUB).key_id(), "25AEEE6954550643");
    }

    #[test]
    fn a_public_key_that_is_not_a_minisign2_key_does_not_decode() {
        let bare = PUB.lines().nth(1).unwrap();
        let ed25519 = include_str!("../../tests/fixtures/update/test.pub");
        let mut short = PUB.to_string();
        short.truncate(PUB.trim_end().len() - 4);
        for text in [
            "",
            bare,
            ed25519,
            &short,
            &format!("{PUB}more\n"),
            &PUB.replacen("untrusted comment: ", "comment: ", 1),
            &PUB.replacen("U0", "WE", 1),
        ] {
            assert!(PqPublicKey::decode(text).is_none(), "{text:?}");
        }
        // CRLF line ends are what Minisign accepts too.
        assert!(PqPublicKey::decode(&PUB.replace('\n', "\r\n")).is_some());
    }

    #[test]
    fn nist_acvp_vectors_check_the_slh_dsa_crate() {
        // FIPS 205 sigVer, SLH-DSA-SHA2-128s, external interface, pure, with
        // a context: the mode Minisign 2 signs in. Valid signatures verify;
        // a changed R, FORS or hypertree part, a changed message and a
        // signature one byte too short or too long do not.
        let text = include_str!("../../tests/fixtures/update/acvp-slh-dsa-sha2-128s-sigver.json");
        let vectors: serde_json::Value = serde_json::from_str(text).unwrap();
        let tests = vectors["tests"].as_array().unwrap();
        assert!(tests.len() >= 8);
        let (mut passed, mut failed) = (0, 0);
        for test in tests {
            let id = &test["tcId"];
            let hex = |field: &str| from_hex(test[field].as_str().unwrap());
            let key = VerifyingKey::<Sha2_128s>::try_from(&hex("pk")[..]).unwrap();
            let verified = Signature::<Sha2_128s>::try_from(&hex("signature")[..])
                .ok()
                .is_some_and(|signature| {
                    key.try_verify_with_context(&hex("message"), &hex("context"), &signature)
                        .is_ok()
                });
            assert_eq!(
                verified,
                test["testPassed"].as_bool().unwrap(),
                "tcId {id}: {}",
                test["reason"]
            );
            if verified {
                passed += 1;
            } else {
                failed += 1;
            }
        }
        assert!(
            passed >= 2 && failed >= 6,
            "{passed} valid, {failed} invalid"
        );
    }

    fn from_hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }
}
