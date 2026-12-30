//! Verification of a downloaded release asset, fail closed: the asset digest
//! GitHub lists (when its API answered), the two signatures over
//! `SHA256SUMS` (the Ed25519 minisign signature `SHA256SUMS.minisig` and,
//! when the release carries it, the post-quantum SLH-DSA signature
//! `SHA256SUMS.minisig2`), whose trusted comments must name the tag being
//! installed so an old valid signature cannot install an old release, and
//! the asset's line in that signed `SHA256SUMS`. Every refusal is a
//! [`VerifyError`] that names the check.
//!
//! The line check exists only on [`SignedSums`], which only
//! [`verify_signatures`] makes, so no caller can read a line from a
//! `SHA256SUMS` it did not verify, or from other bytes than it verified,
//! or skip the second signature a release carries. The download is hashed
//! once, into a [`Sha256Digest`], for both checks.

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::minisig2::{PqPublicKey, PqSignature};

/// Why a downloaded release was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    /// The download's sha256 differs from the digest GitHub lists for the
    /// asset, or that digest is not a `sha256:<hex>` value.
    #[error("the download does not match the sha256 digest GitHub lists for the asset")]
    DigestMismatch,
    /// `SHA256SUMS` has no line for the exact asset file name.
    #[error("SHA256SUMS has no line for the downloaded asset")]
    SumMissing,
    /// The asset's line in `SHA256SUMS` names a different sha256.
    #[error("the download does not match its line in SHA256SUMS")]
    SumMismatch,
    /// `SHA256SUMS` names the asset on more than one line, identical or not.
    #[error("SHA256SUMS names the downloaded asset on more than one line")]
    SumDuplicate,
    /// The signed `SHA256SUMS` is not UTF-8 text.
    #[error("SHA256SUMS is not text")]
    SumsNotText,
    /// The signature over `SHA256SUMS` is malformed or does not verify.
    #[error("the signature over SHA256SUMS is not valid")]
    BadSignature,
    /// The signature was made by a key this build does not trust.
    #[error("SHA256SUMS is signed by a key this build does not trust")]
    UnknownKey,
    /// A trusted public key does not parse, or there is none.
    #[error("no usable public key: a trusted key does not parse or none is set")]
    NoUsableKey,
    /// The signature is valid but was made for another release.
    #[error("the signature over SHA256SUMS is for {signed:?}, not for tag {wanted}")]
    WrongTag {
        /// The signed trusted comment, cut to printable ASCII.
        signed: String,
        /// The tag being installed.
        wanted: String,
    },
    /// `SHA256SUMS.minisig2` is not a Minisign 2 signature file.
    #[error("SHA256SUMS.minisig2 is malformed: {0}")]
    PqMalformed(&'static str),
    /// `SHA256SUMS.minisig2` holds a signature of another algorithm than
    /// SLH-DSA (an Ed25519 one, or one this build does not know).
    #[error("SHA256SUMS.minisig2 is not an SLH-DSA signature (algorithm {found:?})")]
    PqAlgorithm {
        /// The two algorithm bytes, cut to printable ASCII.
        found: String,
    },
    /// The post-quantum signature does not verify.
    #[error("the post-quantum signature over SHA256SUMS is not valid")]
    PqBadSignature,
    /// The post-quantum signature was made by a key this build does not
    /// trust.
    #[error("SHA256SUMS.minisig2 is signed by a key this build does not trust")]
    PqUnknownKey,
    /// The post-quantum signature is valid but was made for another
    /// release.
    #[error("the post-quantum signature over SHA256SUMS is for {signed:?}, not for tag {wanted}")]
    PqWrongTag {
        /// The signed trusted comment, cut to printable ASCII.
        signed: String,
        /// The tag being installed.
        wanted: String,
    },
    /// The release carries no `SHA256SUMS.minisig2`, and the post-quantum
    /// signature is required ([`PqRequirement::Required`]).
    #[error("the release has no post-quantum signature SHA256SUMS.minisig2")]
    PqMissing,
}

/// Whether a release must carry the post-quantum signature
/// `SHA256SUMS.minisig2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqRequirement {
    /// Checked when the release carries it; a release without it verifies
    /// on the Ed25519 signature alone (every release before 0.38.0).
    IfPresent,
    /// The release must carry it, and it must verify.
    Required,
}

/// What the updater requires of a release: the one switch that makes the
/// post-quantum signature mandatory. 0.38.0 is the first release that
/// carries `SHA256SUMS.minisig2`, so this build still accepts a release
/// without it ([`PqRequirement::IfPresent`]). A later release sets
/// [`PqRequirement::Required`] here and nothing else changes with it; since
/// an update only ever goes to the newest release, which carries the file
/// from 0.38.0 on, the release after 0.38.0 can do so. Until then an attacker
/// who can hide the file from a download (which takes breaking TLS to
/// GitHub, see `crystalline_service::update`) faces the Ed25519 signature
/// alone. The release job (`update verify-sums --minisig2`) already requires
/// both for every release it makes.
pub const PQ_REQUIREMENT: PqRequirement = PqRequirement::IfPresent;

/// Which checks ran on a download, so the output can say so.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Checks {
    /// The asset digest from the GitHub API.
    pub digest: bool,
    /// The asset's line in `SHA256SUMS`.
    pub sums: bool,
    /// The minisign signature over `SHA256SUMS`, with its tag.
    pub signature: bool,
    /// The post-quantum signature over `SHA256SUMS`
    /// (`SHA256SUMS.minisig2`), with its tag, when the release carries it.
    pub pq_signature: bool,
    /// The macOS code signature requirement.
    pub codesign: bool,
    /// The new binary's `--version` output.
    pub version: bool,
}

/// The sha256 of a download, computed once and handed to every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sha256Digest(String);

impl Sha256Digest {
    /// The sha256 of `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        Self(sha256_hex(bytes))
    }

    /// The digest written as 64 hex digits, in either case; `None` for
    /// anything else.
    pub fn from_hex(hex: &str) -> Option<Self> {
        is_sha256_hex(hex).then(|| Self(hex.to_ascii_lowercase()))
    }

    /// The digest as lowercase hex.
    pub fn hex(&self) -> &str {
        &self.0
    }
}

/// `SHA256SUMS` whose signature verified for the wanted tag. Only
/// [`verify_signatures`] makes one, from the very bytes it verified.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "check the asset's line with `SignedSums::line`"]
pub struct SignedSums<'a> {
    text: &'a str,
    post_quantum: bool,
}

impl SignedSums<'_> {
    /// Whether the post-quantum signature was there and verified too.
    pub fn post_quantum(&self) -> bool {
        self.post_quantum
    }

    /// Checks the download against its line in these sums: the line (in
    /// sha256sum format: 64 hex digits, a space, then a space or `*`, then
    /// the file name) whose file name equals `asset` exactly. A second line
    /// naming `asset` is refused, even with the same digest.
    pub fn line(&self, asset: &str, download: &Sha256Digest) -> Result<(), VerifyError> {
        verify_sums_line(self.text, asset, download)
    }
}

/// Checks the download against the digest GitHub lists for the asset,
/// `sha256:<hex>`. Anything else in `api_digest` is a mismatch.
pub fn verify_digest(download: &Sha256Digest, api_digest: &str) -> Result<(), VerifyError> {
    match api_digest.strip_prefix("sha256:") {
        Some(hex) if is_sha256_hex(hex) && hex.eq_ignore_ascii_case(download.hex()) => Ok(()),
        _ => Err(VerifyError::DigestMismatch),
    }
}

/// The line check behind [`SignedSums::line`], on text not yet known to be
/// signed; private so only signed text reaches it outside the tests.
fn verify_sums_line(sums: &str, asset: &str, download: &Sha256Digest) -> Result<(), VerifyError> {
    let mut listed = None;
    for line in sums.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some((hex, name)) = sums_line(line) else {
            continue;
        };
        if name != asset {
            continue;
        }
        if listed.replace(hex).is_some() {
            return Err(VerifyError::SumDuplicate);
        }
    }
    match listed {
        None => Err(VerifyError::SumMissing),
        Some(hex) if hex.eq_ignore_ascii_case(download.hex()) => Ok(()),
        Some(_) => Err(VerifyError::SumMismatch),
    }
}

/// One `SHA256SUMS` line split into its hex digest and file name, or `None`
/// when it is not in sha256sum form.
fn sums_line(line: &str) -> Option<(&str, &str)> {
    let hex = line.get(..64)?;
    let rest = line.get(64..)?;
    let name = rest
        .strip_prefix("  ")
        .or_else(|| rest.strip_prefix(" *"))?;
    (is_sha256_hex(hex) && !name.is_empty()).then_some((hex, name))
}

/// The public keys a release is checked with, each the full text of its
/// `.pub` file: the Ed25519 minisign keys and the SLH-DSA Minisign 2 keys.
#[derive(Debug, Clone, Copy)]
pub struct ReleaseKeys<'k> {
    /// The keys `SHA256SUMS.minisig` is checked with.
    pub ed25519: &'k [&'k str],
    /// The keys `SHA256SUMS.minisig2` is checked with.
    pub slh_dsa: &'k [&'k str],
}

/// Checks both signatures over `sums` and hands back the sums as
/// [`SignedSums`] for the line check: first the Ed25519 minisign signature
/// `minisig` (the text of `SHA256SUMS.minisig`, a pre-hashed signature by
/// a key in `keys.ed25519`), then the post-quantum one, `minisig2`, the bytes of
/// `SHA256SUMS.minisig2`: it must parse, be made by one of `keys.slh_dsa`
/// and name exactly `tag:<tag>`, like the first. `minisig2` is `None` when
/// the release carries no such file; that is [`VerifyError::PqMissing`]
/// under [`PqRequirement::Required`] and accepted under
/// [`PqRequirement::IfPresent`] (the updater passes [`PQ_REQUIREMENT`]).
/// Either key list empty, or holding a key text that does not parse, is
/// [`VerifyError::NoUsableKey`] whether or not the release carries the
/// file, so a broken build shows on every release.
///
/// Both signatures must verify: a break of one scheme alone forges
/// nothing.
pub fn verify_signatures<'a>(
    sums: &'a [u8],
    minisig: &str,
    minisig2: Option<&[u8]>,
    keys: ReleaseKeys<'_>,
    tag: &str,
    requirement: PqRequirement,
) -> Result<SignedSums<'a>, VerifyError> {
    let pq_keys = keys
        .slh_dsa
        .iter()
        .map(|key| PqPublicKey::decode(key))
        .collect::<Option<Vec<_>>>()
        .ok_or(VerifyError::NoUsableKey)?;
    if pq_keys.is_empty() {
        return Err(VerifyError::NoUsableKey);
    }
    let mut signed = verify_signature(sums, minisig, keys.ed25519, tag)?;
    let Some(minisig2) = minisig2 else {
        return match requirement {
            PqRequirement::IfPresent => Ok(signed),
            PqRequirement::Required => Err(VerifyError::PqMissing),
        };
    };
    let signature = PqSignature::decode(minisig2)?;
    signature.verify(sums, &pq_keys)?;
    let comment = signature.trusted_comment();
    if comment != format!("tag:{tag}") {
        return Err(VerifyError::PqWrongTag {
            signed: printable(comment),
            wanted: printable(tag),
        });
    }
    signed.post_quantum = true;
    Ok(signed)
}

/// Checks the minisign signature `minisig` over `sums` with any key in
/// `keys` (each the full text of a `.pub` file), then that its trusted
/// comment is exactly `tag:<tag>`, and hands back the sums as
/// [`SignedSums`] for the line check. Legacy (not pre-hashed) signatures are
/// refused, and so is a key list that is empty or holds a key text that does
/// not parse ([`VerifyError::NoUsableKey`]), so a broken build never reads as
/// an unknown signer. `tag` should come from
/// [`release_tag`](crate::version::release_tag). Outside the tests only
/// [`verify_signatures`] calls it, so no caller can skip the second
/// signature.
///
/// The trusted comment binds the tag, not the kind of file, so a release
/// key must sign nothing but `SHA256SUMS`.
pub(crate) fn verify_signature<'a>(
    sums: &'a [u8],
    minisig: &str,
    keys: &[&str],
    tag: &str,
) -> Result<SignedSums<'a>, VerifyError> {
    let keys = keys
        .iter()
        .map(|key| ed25519_key(key))
        .collect::<Option<Vec<_>>>()
        .ok_or(VerifyError::NoUsableKey)?;
    if keys.is_empty() {
        return Err(VerifyError::NoUsableKey);
    }
    let signature =
        minisign_verify::Signature::decode(minisig).map_err(|_| VerifyError::BadSignature)?;
    // Every key is tried, so two keys that share an id cannot hide the one
    // that verifies.
    let mut key_matched = false;
    let mut verified = false;
    for key in &keys {
        match key.verify(sums, &signature, false) {
            Ok(()) => {
                verified = true;
                break;
            }
            Err(minisign_verify::Error::UnexpectedKeyId) => {}
            Err(_) => key_matched = true,
        }
    }
    if !verified {
        return Err(if key_matched {
            VerifyError::BadSignature
        } else {
            VerifyError::UnknownKey
        });
    }
    let comment = signature.trusted_comment();
    if comment != format!("tag:{tag}") {
        return Err(VerifyError::WrongTag {
            signed: printable(comment),
            wanted: printable(tag),
        });
    }
    let text = std::str::from_utf8(sums).map_err(|_| VerifyError::SumsNotText)?;
    Ok(SignedSums {
        text,
        post_quantum: false,
    })
}

/// Reads the full text of an Ed25519 minisign `.pub` file. `None` when it
/// does not parse or holds an SLH-DSA key: minisign-verify reads those too
/// since 0.3.2, and one of them among the Ed25519 keys would let a release
/// pass on SLH-DSA alone. With Ed25519 keys only, minisign-verify refuses an
/// SLH-DSA signature itself.
pub(crate) fn ed25519_key(text: &str) -> Option<minisign_verify::PublicKey> {
    // The key line is the base64 of the algorithm bytes first; of the ones
    // minisign-verify accepts (`Ed`, `ED`, `SL`), only `SL` starts with `U0`.
    if text.lines().nth(1)?.starts_with("U0") {
        return None;
    }
    minisign_verify::PublicKey::decode(text).ok()
}

/// The longest text a [`VerifyError::WrongTag`] carries.
const SHOWN_CHARS: usize = 64;

/// `text` cut to [`SHOWN_CHARS`] characters, with anything but printable
/// ASCII and the space shown as `?`, so a signed comment cannot steer a
/// terminal.
pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .take(SHOWN_CHARS)
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect()
}

/// The lowercase hex sha256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether `text` is 64 hex digits, either case.
fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(bytes: &[u8]) -> Sha256Digest {
        Sha256Digest::of(bytes)
    }

    /// The signature check alone, its proof dropped.
    fn sig_check(sums: &[u8], minisig: &str, keys: &[&str], tag: &str) -> Result<(), VerifyError> {
        verify_signature(sums, minisig, keys, tag).map(drop)
    }

    const TEST_KEY: &str = include_str!("../../tests/fixtures/update/test.key");
    const TEST_PUB: &str = include_str!("../../tests/fixtures/update/test.pub");
    const ASSET: &str = "crystalline-v0.34.0-linux-amd64.tar.gz";
    const TAG: &str = "v0.34.0";
    const BYTES: &[u8] = b"the release archive";

    /// A `SHA256SUMS` text in the release workflow's shape.
    fn sums_for(asset: &str, bytes: &[u8]) -> String {
        format!(
            "{}  crystalline-v0.34.0-darwin-arm64.tar.gz\n{}  {asset}\n",
            sha256_hex(b"another asset"),
            sha256_hex(bytes),
        )
    }

    /// Signs `data` with the Ed25519 key `secret` and `trusted_comment`.
    fn sign_with(secret: &str, data: &[u8], trusted_comment: &str) -> String {
        let sk = minisign::SecretKeyBox::from_string(secret)
            .unwrap()
            .into_unencrypted_secret_key()
            .unwrap();
        assert_eq!(sk.algorithm(), minisign::KeyAlgorithm::Ed25519);
        minisign::sign(None, &sk, data, Some(trusted_comment), None)
            .unwrap()
            .into_string()
    }

    /// A second throwaway Ed25519 key pair, made fresh: its `.pub` text and
    /// its secret key text. The algorithm is named because minisign's default
    /// is SLH-DSA.
    fn other_key() -> (String, String) {
        let pair = minisign::KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519)
            .unwrap();
        (
            pair.pk.to_box().unwrap().into_string(),
            pair.sk.to_box(None).unwrap().into_string(),
        )
    }

    #[test]
    fn the_fixture_key_says_it_is_a_test_key() {
        let first = "untrusted comment: test key, never used for a release";
        assert_eq!(TEST_KEY.lines().next(), Some(first));
        assert_eq!(TEST_PUB.lines().next(), Some(first));
    }

    #[test]
    fn good_release_verifies() {
        let sums = sums_for(ASSET, BYTES);
        let sig = sign_with(TEST_KEY, sums.as_bytes(), "tag:v0.34.0");
        let download = Sha256Digest::of(BYTES);
        let digest = format!("sha256:{}", sha256_hex(BYTES));
        // The order a caller runs them in: digest, signature, then the line
        // in the signed sums.
        assert_eq!(verify_digest(&download, &digest), Ok(()));
        let signed = verify_signature(sums.as_bytes(), &sig, &[TEST_PUB], TAG).unwrap();
        assert_eq!(signed.line(ASSET, &download), Ok(()));
        assert_eq!(
            signed.line("crystalline-v0.34.0-linux-arm64.tar.gz", &download),
            Err(VerifyError::SumMissing)
        );
        // GitHub writes lowercase; an uppercase digest is the same value.
        let upper = digest.to_uppercase().replacen("SHA256", "sha256", 1);
        assert_eq!(verify_digest(&download, &upper), Ok(()));
        // The binary marker of sha256sum and CRLF line ends count too.
        let binary = format!("{} *{ASSET}\r\n", sha256_hex(BYTES));
        assert_eq!(verify_sums_line(&binary, ASSET, &download), Ok(()));
    }

    #[test]
    fn signed_sums_that_are_not_text_are_refused() {
        let mut sums = sums_for(ASSET, BYTES).into_bytes();
        sums.extend_from_slice(&[0xff, 0xfe, b'\n']);
        let sig = sign_with(TEST_KEY, &sums, "tag:v0.34.0");
        assert_eq!(
            sig_check(&sums, &sig, &[TEST_PUB], TAG),
            Err(VerifyError::SumsNotText)
        );
    }

    #[test]
    fn wrong_digest() {
        let other = format!("sha256:{}", sha256_hex(b"something else"));
        assert_eq!(
            verify_digest(&of(BYTES), &other),
            Err(VerifyError::DigestMismatch)
        );
        let hex = sha256_hex(BYTES);
        for malformed in [
            hex.clone(),
            format!("sha512:{hex}"),
            format!("sha256:{}", &hex[..63]),
            format!("sha256:{hex}0"),
            format!("sha256: {hex}"),
            String::new(),
        ] {
            assert_eq!(
                verify_digest(&of(BYTES), &malformed),
                Err(VerifyError::DigestMismatch),
                "{malformed:?}"
            );
        }
        let sums = sums_for(ASSET, b"something else");
        assert_eq!(
            verify_sums_line(&sums, ASSET, &of(BYTES)),
            Err(VerifyError::SumMismatch)
        );
    }

    #[test]
    fn missing_sum() {
        let sums = sums_for("crystalline-v0.34.0-linux-arm64.tar.gz", BYTES);
        assert_eq!(
            verify_sums_line(&sums, ASSET, &of(BYTES)),
            Err(VerifyError::SumMissing)
        );
        assert_eq!(
            verify_sums_line("", ASSET, &of(BYTES)),
            Err(VerifyError::SumMissing)
        );
        // A line that is not in sha256sum form does not count.
        let loose = format!("{} {ASSET}\n", sha256_hex(BYTES));
        assert_eq!(
            verify_sums_line(&loose, ASSET, &of(BYTES)),
            Err(VerifyError::SumMissing)
        );
    }

    #[test]
    fn a_sums_line_for_a_similar_name_does_not_count() {
        let sums = format!("{}  {ASSET}.bak\n", sha256_hex(BYTES));
        assert_eq!(
            verify_sums_line(&sums, ASSET, &of(BYTES)),
            Err(VerifyError::SumMissing)
        );
        let prefixed = format!("{}  old-{ASSET}\n", sha256_hex(BYTES));
        assert_eq!(
            verify_sums_line(&prefixed, ASSET, &of(BYTES)),
            Err(VerifyError::SumMissing)
        );
    }

    #[test]
    fn a_second_line_for_the_asset_is_refused() {
        let good = sha256_hex(BYTES);
        let other = sha256_hex(b"something else");
        for (first, second) in [(&good, &other), (&other, &good), (&good, &good)] {
            let sums = format!("{first}  {ASSET}\n{second} *{ASSET}\n");
            assert_eq!(
                verify_sums_line(&sums, ASSET, &of(BYTES)),
                Err(VerifyError::SumDuplicate)
            );
        }
    }

    #[test]
    fn bad_signature() {
        let sums = sums_for(ASSET, BYTES);
        let sig = sign_with(TEST_KEY, sums.as_bytes(), "tag:v0.34.0");
        // The same signature over changed sums.
        let changed = sums_for(ASSET, b"a swapped archive");
        assert_eq!(
            sig_check(changed.as_bytes(), &sig, &[TEST_PUB], TAG),
            Err(VerifyError::BadSignature)
        );
        // A trusted comment edited after signing.
        let edited = sig.replace("tag:v0.34.0", "tag:v0.34.1");
        assert_eq!(
            sig_check(sums.as_bytes(), &edited, &[TEST_PUB], "v0.34.1"),
            Err(VerifyError::BadSignature)
        );
        // Not a signature at all.
        for garbage in ["", "untrusted comment: x\nnot base64\n"] {
            assert_eq!(
                sig_check(sums.as_bytes(), garbage, &[TEST_PUB], TAG),
                Err(VerifyError::BadSignature)
            );
        }
    }

    #[test]
    fn wrong_key() {
        let sums = sums_for(ASSET, BYTES);
        let sig = sign_with(TEST_KEY, sums.as_bytes(), "tag:v0.34.0");
        let (other_pub, _) = other_key();
        assert_eq!(
            sig_check(sums.as_bytes(), &sig, &[&other_pub], TAG),
            Err(VerifyError::UnknownKey)
        );
    }

    #[test]
    fn a_key_that_does_not_parse_is_no_usable_key() {
        let sums = sums_for(ASSET, BYTES);
        let sig = sign_with(TEST_KEY, sums.as_bytes(), "tag:v0.34.0");
        // The bare base64 line is not a `.pub` file text.
        let bare = TEST_PUB.lines().nth(1).unwrap();
        for keys in [
            &[][..],
            &["not a key"][..],
            &[bare][..],
            // A good key beside a broken one still refuses: the build is
            // broken, which must not read as a good or an unknown signer.
            &[TEST_PUB, "not a key"][..],
        ] {
            assert_eq!(
                sig_check(sums.as_bytes(), &sig, keys, TAG),
                Err(VerifyError::NoUsableKey),
                "{keys:?}"
            );
        }
    }

    /// minisign-verify reads SLH-DSA keys and signatures since 0.3.2. One in
    /// the place of the Ed25519 ones must not verify, or a release would pass
    /// on SLH-DSA alone.
    #[test]
    fn an_slh_dsa_key_or_signature_never_stands_in_for_the_ed25519_one() {
        let pq_sig = std::str::from_utf8(PQ_SIG).unwrap();
        let key = minisign_verify::PublicKey::decode(PQ_PUB).unwrap();
        let decoded = minisign_verify::Signature::decode(pq_sig).unwrap();
        assert!(
            key.verify(PQ_SUMS, &decoded, false).is_ok(),
            "minisign-verify accepts the pair on its own"
        );
        let ed_sig = sign_with(TEST_KEY, PQ_SUMS, "tag:v0.0.0");
        for sig in [pq_sig, ed_sig.as_str()] {
            for keys in [&[PQ_PUB][..], &[TEST_PUB, PQ_PUB][..]] {
                assert_eq!(
                    sig_check(PQ_SUMS, sig, keys, PQ_TAG),
                    Err(VerifyError::NoUsableKey),
                    "{keys:?}"
                );
            }
        }
        assert_eq!(
            sig_check(PQ_SUMS, pq_sig, &[TEST_PUB], PQ_TAG),
            Err(VerifyError::BadSignature)
        );
    }

    #[test]
    fn a_legacy_signature_is_refused() {
        // Made with `minisign -S -l` and the test key: valid, but not
        // pre-hashed.
        let sums = include_str!("../../tests/fixtures/update/legacy-SHA256SUMS");
        let sig = include_str!("../../tests/fixtures/update/legacy-SHA256SUMS.minisig");
        let key = minisign_verify::PublicKey::decode(TEST_PUB).unwrap();
        let decoded = minisign_verify::Signature::decode(sig).unwrap();
        assert!(
            key.verify(sums.as_bytes(), &decoded, true).is_ok(),
            "the fixture is a genuine legacy signature"
        );
        assert_eq!(
            sig_check(sums.as_bytes(), sig, &[TEST_PUB], TAG),
            Err(VerifyError::BadSignature)
        );
    }

    #[test]
    fn a_valid_signature_for_another_tag_is_refused() {
        let sums = sums_for(ASSET, BYTES);
        let sig = sign_with(TEST_KEY, sums.as_bytes(), "tag:v0.33.0");
        let err = sig_check(sums.as_bytes(), &sig, &[TEST_PUB], TAG).unwrap_err();
        assert_eq!(
            err,
            VerifyError::WrongTag {
                signed: "tag:v0.33.0".to_string(),
                wanted: "v0.34.0".to_string(),
            }
        );
        assert_eq!(
            err.to_string(),
            "the signature over SHA256SUMS is for \"tag:v0.33.0\", not for tag v0.34.0"
        );
        // The default minisign comment names no tag at all.
        let sig = sign_with(TEST_KEY, sums.as_bytes(), "timestamp:1763337600");
        assert!(matches!(
            sig_check(sums.as_bytes(), &sig, &[TEST_PUB], TAG),
            Err(VerifyError::WrongTag { .. })
        ));
        // Only the exact tag counts, in either direction of a prefix.
        for (signed, wanted) in [
            ("tag:v0.34.0 extra", TAG),
            ("tag:v0.34.0-rc1", TAG),
            ("tag:v0.34.01", TAG),
            ("tag:v0.34.0", "v0.34.0-rc1"),
            ("tag:v0.34.0", "v0.34"),
        ] {
            let sig = sign_with(TEST_KEY, sums.as_bytes(), signed);
            assert_eq!(
                sig_check(sums.as_bytes(), &sig, &[TEST_PUB], wanted),
                Err(VerifyError::WrongTag {
                    signed: signed.to_string(),
                    wanted: wanted.to_string(),
                }),
                "{signed} for {wanted}"
            );
        }
    }

    #[test]
    fn a_wrong_tag_shows_only_printable_text() {
        let sums = sums_for(ASSET, BYTES);
        // Over the same sums with the test key, its trusted comment
        // `tag:<ESC>[31m` and 200 times `x`. Made with the minisign crate
        // 0.10.0: since 0.11 its `sign` refuses a control character, which a
        // hostile signer would not.
        let sig = include_str!("../../tests/fixtures/update/escape-comment-SHA256SUMS.minisig");
        assert!(sig.contains("trusted comment: tag:\u{1b}[31mxxx"));
        let Err(VerifyError::WrongTag { signed, .. }) =
            sig_check(sums.as_bytes(), sig, &[TEST_PUB], TAG)
        else {
            panic!("expected WrongTag");
        };
        assert!(signed.starts_with("tag:?[31m"), "{signed}");
        assert!(signed.chars().count() <= 64, "{signed}");
        assert!(signed.bytes().all(|b| b.is_ascii_graphic() || b == b' '));
    }

    #[test]
    fn either_compiled_key_is_accepted() {
        let sums = sums_for(ASSET, BYTES);
        let (first_pub, first_secret) = other_key();
        let keys = [first_pub.as_str(), TEST_PUB];
        let by_second = sign_with(TEST_KEY, sums.as_bytes(), "tag:v0.34.0");
        assert_eq!(sig_check(sums.as_bytes(), &by_second, &keys, TAG), Ok(()));
        let by_first = sign_with(&first_secret, sums.as_bytes(), "tag:v0.34.0");
        assert_eq!(sig_check(sums.as_bytes(), &by_first, &keys, TAG), Ok(()));
    }

    // The post-quantum signature. Its fixtures were made by the minisign
    // 2.0.0 binary with two throwaway SLH-DSA key pairs (their secret keys
    // were never kept): `minisign -G -W`, then `minisign -S -t tag:v0.0.0 -m
    // v0.0.0-SHA256SUMS`. The Ed25519 signature beside them is made here
    // with the Ed25519 test key.

    const PQ_SUMS: &[u8] = include_bytes!("../../tests/fixtures/update/v0.0.0-SHA256SUMS");
    const PQ_TAG: &str = "v0.0.0";
    const PQ_PUB: &str = include_str!("../../tests/fixtures/update/pq-test.pub");
    const PQ_OTHER_PUB: &str = include_str!("../../tests/fixtures/update/pq-test-other.pub");
    const PQ_SIG: &[u8] =
        include_bytes!("../../tests/fixtures/update/v0.0.0-SHA256SUMS.pq-test-key.minisig2");
    const PQ_OTHER_SIG: &[u8] =
        include_bytes!("../../tests/fixtures/update/v0.0.0-SHA256SUMS.pq-test-other-key.minisig2");
    const PQ_DRY_RUN_SIG: &[u8] = include_bytes!(
        "../../tests/fixtures/update/v0.0.0-SHA256SUMS.pq-test-key.dry-run.minisig2"
    );

    /// Both checks with the Ed25519 test key and `pq_keys`.
    fn both(
        sums: &[u8],
        minisig2: Option<&[u8]>,
        pq_keys: &[&str],
        tag: &str,
        requirement: PqRequirement,
    ) -> Result<bool, VerifyError> {
        let minisig = sign_with(TEST_KEY, sums, &format!("tag:{tag}"));
        let keys = ReleaseKeys {
            ed25519: &[TEST_PUB],
            slh_dsa: pq_keys,
        };
        verify_signatures(sums, &minisig, minisig2, keys, tag, requirement)
            .map(|signed| signed.post_quantum())
    }

    /// The signature file's second line decoded, changed by `edit` and
    /// encoded again.
    fn edit_raw(sig: &[u8], edit: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        use base64::Engine as _;
        let engine = base64::engine::general_purpose::STANDARD;
        let text = std::str::from_utf8(sig).unwrap();
        let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        let mut raw = engine.decode(&lines[1]).unwrap();
        edit(&mut raw);
        lines[1] = engine.encode(&raw);
        lines.join("\n").into_bytes()
    }

    #[test]
    fn both_signatures_verify() {
        for requirement in [PqRequirement::IfPresent, PqRequirement::Required] {
            assert_eq!(
                both(PQ_SUMS, Some(PQ_SIG), &[PQ_PUB], PQ_TAG, requirement),
                Ok(true)
            );
        }
        // CRLF line ends, as Minisign reads them too.
        let crlf = String::from_utf8(PQ_SIG.to_vec())
            .unwrap()
            .replace('\n', "\r\n");
        assert_eq!(
            both(
                PQ_SUMS,
                Some(crlf.as_bytes()),
                &[PQ_PUB],
                PQ_TAG,
                PqRequirement::Required
            ),
            Ok(true)
        );
    }

    #[test]
    fn a_release_without_the_pq_signature_follows_the_requirement() {
        assert_eq!(
            both(PQ_SUMS, None, &[PQ_PUB], PQ_TAG, PqRequirement::IfPresent),
            Ok(false),
            "an older release verifies on the Ed25519 signature alone"
        );
        assert_eq!(
            both(PQ_SUMS, None, &[PQ_PUB], PQ_TAG, PqRequirement::Required),
            Err(VerifyError::PqMissing)
        );
        // This build accepts an older release; the switch is one constant.
        assert_eq!(PQ_REQUIREMENT, PqRequirement::IfPresent);
    }

    #[test]
    fn the_ed25519_signature_is_checked_first_and_still_counts() {
        let sig = sign_with(TEST_KEY, PQ_SUMS, "tag:v0.0.0");
        fn keys<'k>(ed25519: &'k [&'k str]) -> ReleaseKeys<'k> {
            ReleaseKeys {
                ed25519,
                slh_dsa: &[PQ_PUB],
            }
        }
        let (other_pub, _) = other_key();
        let other = [other_pub.as_str()];
        assert_eq!(
            verify_signatures(
                PQ_SUMS,
                &sig,
                Some(PQ_SIG),
                keys(&other),
                PQ_TAG,
                PqRequirement::Required
            ),
            Err(VerifyError::UnknownKey),
            "a good post-quantum signature does not stand in for the Ed25519 one"
        );
        assert_eq!(
            verify_signatures(
                PQ_SUMS,
                "",
                Some(PQ_SIG),
                keys(&[TEST_PUB]),
                PQ_TAG,
                PqRequirement::Required
            ),
            Err(VerifyError::BadSignature)
        );
    }

    #[test]
    fn either_pq_key_is_accepted() {
        let keys = [PQ_OTHER_PUB, PQ_PUB];
        for sig in [PQ_SIG, PQ_OTHER_SIG] {
            assert_eq!(
                both(PQ_SUMS, Some(sig), &keys, PQ_TAG, PqRequirement::Required),
                Ok(true)
            );
        }
    }

    #[test]
    fn a_pq_signature_for_another_tag_is_refused() {
        assert_eq!(
            both(
                PQ_SUMS,
                Some(PQ_DRY_RUN_SIG),
                &[PQ_PUB],
                PQ_TAG,
                PqRequirement::IfPresent
            ),
            Err(VerifyError::PqWrongTag {
                signed: "tag:v0.0.0-dry-run".to_string(),
                wanted: "v0.0.0".to_string(),
            })
        );
        let err = both(
            PQ_SUMS,
            Some(PQ_SIG),
            &[PQ_PUB],
            "v0.0.0-dry-run",
            PqRequirement::IfPresent,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "the post-quantum signature over SHA256SUMS is for \"tag:v0.0.0\", not for tag v0.0.0-dry-run"
        );
    }

    #[test]
    fn a_tampered_file_or_comment_is_a_bad_pq_signature() {
        let mut changed = PQ_SUMS.to_vec();
        changed.extend_from_slice(
            b"0000000000000000000000000000000000000000000000000000000000000000  x\n",
        );
        assert_eq!(
            both(
                &changed,
                Some(PQ_SIG),
                &[PQ_PUB],
                PQ_TAG,
                PqRequirement::Required
            ),
            Err(VerifyError::PqBadSignature)
        );
        let edited = String::from_utf8(PQ_SIG.to_vec())
            .unwrap()
            .replace("tag:v0.0.0", "tag:v0.0.1");
        assert_eq!(
            both(
                PQ_SUMS,
                Some(edited.as_bytes()),
                &[PQ_PUB],
                "v0.0.1",
                PqRequirement::Required
            ),
            Err(VerifyError::PqBadSignature)
        );
        // One flipped bit in the signature itself.
        let flipped = edit_raw(PQ_SIG, |raw| raw[100] ^= 1);
        assert_eq!(
            both(
                PQ_SUMS,
                Some(&flipped),
                &[PQ_PUB],
                PQ_TAG,
                PqRequirement::Required
            ),
            Err(VerifyError::PqBadSignature)
        );
        assert_eq!(
            VerifyError::PqBadSignature.to_string(),
            "the post-quantum signature over SHA256SUMS is not valid"
        );
    }

    #[test]
    fn a_pq_signature_by_an_untrusted_key_is_refused() {
        assert_eq!(
            both(
                PQ_SUMS,
                Some(PQ_SIG),
                &[PQ_OTHER_PUB],
                PQ_TAG,
                PqRequirement::Required
            ),
            Err(VerifyError::PqUnknownKey)
        );
        // Another key id written into the signature.
        let renamed = edit_raw(PQ_SIG, |raw| raw[2] ^= 1);
        let err = both(
            PQ_SUMS,
            Some(&renamed),
            &[PQ_PUB],
            PQ_TAG,
            PqRequirement::Required,
        )
        .unwrap_err();
        assert_eq!(err, VerifyError::PqUnknownKey);
        assert_eq!(
            err.to_string(),
            "SHA256SUMS.minisig2 is signed by a key this build does not trust"
        );
        // The other key's bytes under this key's id: the id matches, the
        // signature does not.
        let impostor = {
            use base64::Engine as _;
            let engine = base64::engine::general_purpose::STANDARD;
            let ours = engine.decode(PQ_PUB.lines().nth(1).unwrap()).unwrap();
            let mut theirs = engine.decode(PQ_OTHER_PUB.lines().nth(1).unwrap()).unwrap();
            theirs[2..10].copy_from_slice(&ours[2..10]);
            format!("untrusted comment: x\n{}\n", engine.encode(&theirs))
        };
        assert_eq!(
            both(
                PQ_SUMS,
                Some(PQ_SIG),
                &[&impostor],
                PQ_TAG,
                PqRequirement::Required
            ),
            Err(VerifyError::PqBadSignature)
        );
    }

    #[test]
    fn a_pq_signature_of_another_algorithm_is_refused() {
        let unknown = edit_raw(PQ_SIG, |raw| raw[..2].copy_from_slice(b"XX"));
        let err = both(
            PQ_SUMS,
            Some(&unknown),
            &[PQ_PUB],
            PQ_TAG,
            PqRequirement::Required,
        )
        .unwrap_err();
        assert_eq!(
            err,
            VerifyError::PqAlgorithm {
                found: "XX".to_string()
            }
        );
        assert_eq!(
            err.to_string(),
            "SHA256SUMS.minisig2 is not an SLH-DSA signature (algorithm \"XX\")"
        );
        // An Ed25519 signature in the place of the post-quantum one.
        let ed25519 = sign_with(TEST_KEY, PQ_SUMS, "tag:v0.0.0");
        assert_eq!(
            both(
                PQ_SUMS,
                Some(ed25519.as_bytes()),
                &[PQ_PUB],
                PQ_TAG,
                PqRequirement::Required
            ),
            Err(VerifyError::PqAlgorithm {
                found: "ED".to_string()
            })
        );
    }

    #[test]
    fn a_malformed_pq_signature_names_what_is_wrong() {
        let text = std::str::from_utf8(PQ_SIG).unwrap();
        let lines: Vec<&str> = text.split('\n').collect();
        // Cut inside the base64: once on a 4-character boundary (it decodes,
        // to too few bytes), once off it (it does not decode).
        let cut = |at: usize| format!("{}\n{}\n{}\n", lines[0], &lines[1][..at], lines[2]);
        let short = edit_raw(PQ_SIG, |raw| {
            raw.pop();
        });
        let long = edit_raw(PQ_SIG, |raw| raw.extend_from_slice(&[0, 0, 0]));
        let tiny = format!("{}\nUw==\n{}\n", lines[0], lines[2]);
        let control = text.replace("tag:v0.0.0", "tag:v0.0.0\u{1b}[31m");
        let embedded_cr = text.replace("tag:v0.0.0", "tag:\rv0.0.0");
        let cases: Vec<(Vec<u8>, &str)> = vec![
            (Vec::new(), "it does not start with an untrusted comment"),
            (
                b"garbage".to_vec(),
                "it does not start with an untrusted comment",
            ),
            (vec![0xff, 0xfe, b'\n'], "it is not text"),
            (vec![b'x'; 40_000], "it is larger than any signature"),
            (
                format!("{}\n", lines[0]).into_bytes(),
                "the signature line is missing",
            ),
            (
                lines[0].as_bytes().to_vec(),
                "the signature line is missing",
            ),
            (cut(1000).into_bytes(), "the signature has the wrong length"),
            (cut(1001).into_bytes(), "the signature line is not base64"),
            (
                format!("{}\nnot base64!\n{}\n", lines[0], lines[2]).into_bytes(),
                "the signature line is not base64",
            ),
            (tiny.into_bytes(), "the signature is truncated"),
            (short, "the signature has the wrong length"),
            (long, "the signature has the wrong length"),
            (
                format!("{}\n{}\n", lines[0], lines[1]).into_bytes(),
                "the trusted comment is missing",
            ),
            (
                format!("{}\n{}", lines[0], lines[1]).into_bytes(),
                "the trusted comment is missing",
            ),
            (
                format!("{}\n{}\ncomment: tag:v0.0.0\n", lines[0], lines[1]).into_bytes(),
                "the third line is not a trusted comment",
            ),
            (
                control.into_bytes(),
                "the trusted comment is not printable text",
            ),
            (embedded_cr.into_bytes(), "a line holds a carriage return"),
            (
                format!("{text}more\n").into_bytes(),
                "there is more after the trusted comment",
            ),
            (
                text.replacen("untrusted comment: ", "comment: ", 1)
                    .into_bytes(),
                "it does not start with an untrusted comment",
            ),
        ];
        for (sig, reason) in cases {
            let err = both(
                PQ_SUMS,
                Some(&sig),
                &[PQ_PUB],
                PQ_TAG,
                PqRequirement::Required,
            )
            .unwrap_err();
            assert_eq!(err, VerifyError::PqMalformed(reason), "{reason}");
        }
        assert_eq!(
            VerifyError::PqMalformed("the signature is truncated").to_string(),
            "SHA256SUMS.minisig2 is malformed: the signature is truncated"
        );
    }

    #[test]
    fn a_pq_key_list_that_does_not_parse_is_no_usable_key() {
        let bare = PQ_PUB.lines().nth(1).unwrap();
        for keys in [
            &[][..],
            &["not a key"][..],
            &[bare][..],
            &[PQ_PUB, TEST_PUB][..],
        ] {
            for minisig2 in [Some(PQ_SIG), None] {
                assert_eq!(
                    both(PQ_SUMS, minisig2, keys, PQ_TAG, PqRequirement::IfPresent),
                    Err(VerifyError::NoUsableKey),
                    "{keys:?}"
                );
            }
        }
    }
}
