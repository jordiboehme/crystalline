//! The pure parts of `crystalline update`: how this binary was installed,
//! which release asset fits it, how a download is verified, the check's
//! cache, the release-age gate and the reading of GitHub's release answers.
//! Nothing here touches the network, spawns a process or needs a runtime; the
//! caller hands in the canonical exe path and an environment lookup. The one
//! exception is the debug-only key seam behind [`trusted_keys`].

pub mod cache;
pub mod facts;
pub mod install;
pub mod minisig2;
pub mod offer;
pub mod release;
pub mod verify;

pub use cache::{
    CheckOutcome, FAILED_REASON, Gate, KnownRelease, UPDATE_CACHE_FILE, UPDATE_CACHE_FORMAT,
    UpdateCache, age_gate,
};
pub use facts::{CheckState, OffReason, UpdateFacts};
pub use install::{
    CHANNEL_ENV, DetectedInstall, Detection, InstallMethod, MARKER_FILE, Refusal, archive_member,
    asset_name, detect, display_path, official_build, release_platform,
};
pub use minisig2::PqPublicKey;
pub use offer::{offer, offer_stale_after};
pub use release::{LatestRelease, Lookup};
pub use verify::{
    Checks, PQ_REQUIREMENT, PqRequirement, ReleaseKeys, Sha256Digest, SignedSums, VerifyError,
    verify_digest, verify_signatures,
};

/// The minisign public keys a release's `SHA256SUMS.minisig` (Ed25519) is
/// checked with, each the full text of its `.pub` file: the online key (id
/// AC457F93DB463C6F), which the release job signs with, and the offline key
/// (id 3E3AEE836F215E0C), kept for rotation. A signature by either verifies.
pub const RELEASE_KEYS: [&str; 2] = [
    include_str!("keys/online.pub"),
    include_str!("keys/offline.pub"),
];

/// The Minisign 2 public keys a release's `SHA256SUMS.minisig2`
/// (SLH-DSA-SHA2-128s, post-quantum) is checked with, each the full text of
/// its `.pub` file: the online key (id E836F06919AF5931), which the release
/// job signs with, and the offline key (id F0EB57D3CA001399), kept for
/// rotation. A signature by either verifies. Made with Minisign 2.0.0 on
/// 2026-12-07; first carried by 0.38.0.
pub const PQ_RELEASE_KEYS: [&str; 2] = [
    include_str!("keys/pq-online.pub"),
    include_str!("keys/pq-offline.pub"),
];

/// The public keys an update is checked with, each the full text of its
/// `.pub` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKeys {
    /// The keys for `SHA256SUMS.minisig`: [`RELEASE_KEYS`] and the test
    /// seam's Ed25519 keys.
    pub ed25519: Vec<String>,
    /// The keys for `SHA256SUMS.minisig2`: [`PQ_RELEASE_KEYS`] and the test
    /// seam's SLH-DSA keys.
    pub slh_dsa: Vec<String>,
}

impl TrustedKeys {
    /// The compiled-in release keys, nothing else.
    pub fn release() -> TrustedKeys {
        TrustedKeys {
            ed25519: RELEASE_KEYS.iter().map(|key| key.to_string()).collect(),
            slh_dsa: PQ_RELEASE_KEYS.iter().map(|key| key.to_string()).collect(),
        }
    }

    /// Adds the `.pub` file text `key` to the list its algorithm belongs
    /// to: a Minisign 2 SLH-DSA key to [`slh_dsa`](Self::slh_dsa),
    /// anything else to [`ed25519`](Self::ed25519) (where a text that is no
    /// key fails every check as [`VerifyError::NoUsableKey`]).
    pub fn add(&mut self, key: String) {
        if PqPublicKey::decode(&key).is_some() {
            self.slh_dsa.push(key);
        } else {
            self.ed25519.push(key);
        }
    }

    /// [`verify_signatures`] with these keys.
    pub fn verify_signatures<'a>(
        &self,
        sums: &'a [u8],
        minisig: &str,
        minisig2: Option<&[u8]>,
        tag: &str,
        requirement: PqRequirement,
    ) -> Result<SignedSums<'a>, VerifyError> {
        let ed25519: Vec<&str> = self.ed25519.iter().map(String::as_str).collect();
        let slh_dsa: Vec<&str> = self.slh_dsa.iter().map(String::as_str).collect();
        let keys = ReleaseKeys {
            ed25519: &ed25519,
            slh_dsa: &slh_dsa,
        };
        verify_signatures(sums, minisig, minisig2, keys, tag, requirement)
    }
}

/// The public keys an update signature is checked with: [`RELEASE_KEYS`],
/// [`PQ_RELEASE_KEYS`] and, in a debug build only, the keys in the `.pub`
/// files `CRYSTALLINE_TEST_UPDATE_KEY` names (one path, or several joined
/// like `PATH`), each added by its algorithm ([`TrustedKeys::add`]), so a
/// test can sign with throwaway keys. A release build has no such seam: the
/// environment never chooses a trusted key there (S11). `Err` only when such
/// a file cannot be read.
pub fn trusted_keys() -> std::io::Result<TrustedKeys> {
    #[allow(unused_mut)]
    let mut keys = TrustedKeys::release();
    #[cfg(debug_assertions)]
    if let Some(paths) = test_update_key() {
        for path in std::env::split_paths(&paths) {
            let key = std::fs::read_to_string(&path).map_err(|err| {
                std::io::Error::new(err.kind(), format!("cannot read {}: {err}", path.display()))
            })?;
            keys.add(key);
        }
    }
    Ok(keys)
}

/// The test-only seam behind [`trusted_keys`]: the paths of extra trusted
/// `.pub` files. Compiled into debug builds only.
#[cfg(debug_assertions)]
fn test_update_key() -> Option<std::ffi::OsString> {
    std::env::var_os("CRYSTALLINE_TEST_UPDATE_KEY")
}

/// The Apple Team ID that signs the macOS release binaries; public in every
/// signed binary, and part of the code signature requirement an update checks.
pub const APPLE_TEAM_ID: &str = "77PA95K95V";

/// The code signing identifier of the macOS release binaries.
pub const CODESIGN_IDENTIFIER: &str = "io.github.jordiboehme.crystalline";

#[cfg(test)]
mod tests {
    use super::*;

    /// The key id minisign prints for a `.pub` file, read from the decoded
    /// key (its keynum, little-endian), never from the untrusted comment.
    fn key_id(public: &str) -> String {
        let key = minisign::PublicKeyBox::from_string(public)
            .and_then(|key| key.into_public_key())
            .expect("a minisign public key");
        assert_eq!(key.algorithm(), minisign::KeyAlgorithm::Ed25519);
        let keynum: [u8; 8] = key.keynum().try_into().expect("an 8-byte keynum");
        format!("{:016X}", u64::from_le_bytes(keynum))
    }

    #[test]
    fn key_id_reads_the_keynum_as_minisign_prints_it() {
        // Made by `minisign -G -W` (0.12), which printed this id.
        let cli = include_str!("../../tests/fixtures/update/cli-test.pub");
        assert_eq!(key_id(cli), "0B545B948F0D5530");
    }

    #[test]
    fn release_keys_parse() {
        for key in RELEASE_KEYS {
            verify::ed25519_key(key).expect("a release key decodes");
        }
        assert_ne!(RELEASE_KEYS[0], RELEASE_KEYS[1]);
        assert_eq!(key_id(RELEASE_KEYS[0]), "AC457F93DB463C6F", "online key");
        assert_eq!(key_id(RELEASE_KEYS[1]), "3E3AEE836F215E0C", "offline key");
    }

    #[test]
    fn pq_release_keys_parse_with_their_ids() {
        let id = |text: &str| {
            PqPublicKey::decode(text)
                .expect("a post-quantum release key decodes")
                .key_id()
        };
        assert_eq!(id(PQ_RELEASE_KEYS[0]), "E836F06919AF5931", "online key");
        assert_eq!(id(PQ_RELEASE_KEYS[1]), "F0EB57D3CA001399", "offline key");
        // The id the untrusted comment names is the id in the key itself.
        for key in PQ_RELEASE_KEYS {
            let named = key.lines().next().unwrap().rsplit(' ').next().unwrap();
            assert_eq!(named, id(key));
        }
        assert_eq!(
            PQ_RELEASE_KEYS[0].lines().nth(1),
            Some("U0wxWa8ZafA26MRGfhtZcFZrzv0Kt9MWJ3WyhnFQGSyijE6MYKNGcvvC")
        );
        assert_eq!(
            PQ_RELEASE_KEYS[1].lines().nth(1),
            Some("U0yZEwDK01fr8HzXQHm3SJ3+QShH9Udatlk//h3t+uKCC1p4tT5OCcmP")
        );
        // An Ed25519 key is never taken for one, nor the other way round.
        for key in RELEASE_KEYS {
            assert!(PqPublicKey::decode(key).is_none());
        }
        for key in PQ_RELEASE_KEYS {
            assert!(verify::ed25519_key(key).is_none());
        }
    }

    #[test]
    fn trusted_keys_sort_an_added_key_by_its_algorithm() {
        let mut keys = TrustedKeys::release();
        let pq = include_str!("../../tests/fixtures/update/pq-test.pub");
        let ed = include_str!("../../tests/fixtures/update/test.pub");
        keys.add(pq.to_string());
        keys.add(ed.to_string());
        keys.add("not a key".to_string());
        assert_eq!(keys.slh_dsa.len(), 3);
        assert_eq!(keys.slh_dsa[2], pq);
        assert_eq!(keys.ed25519[2..], [ed.to_string(), "not a key".to_string()]);
    }

    #[test]
    fn a_signature_made_by_the_minisign_cli_verifies() {
        // A throwaway key pair made by `minisign -G -W` (0.12), as the online
        // key was, and `minisign -S -t tag:v0.0.0`: the release signer's shape.
        let sums = include_bytes!("../../tests/fixtures/update/v0.0.0-SHA256SUMS");
        let sig =
            include_str!("../../tests/fixtures/update/v0.0.0-SHA256SUMS.cli-test-key.minisig");
        let key = include_str!("../../tests/fixtures/update/cli-test.pub");
        let signed =
            verify::verify_signature(sums, sig, &[key], "v0.0.0").expect("the signature verifies");
        signed
            .line(
                "crystalline-v0.0.0-linux-amd64.tar.gz",
                &Sha256Digest::of(b"test"),
            )
            .expect("the asset line matches");
        assert_eq!(
            TrustedKeys::release().verify_signatures(
                sums,
                sig,
                None,
                "v0.0.0",
                PqRequirement::IfPresent
            ),
            Err(VerifyError::UnknownKey),
            "the release keys do not trust a test key"
        );
        let pq =
            include_bytes!("../../tests/fixtures/update/v0.0.0-SHA256SUMS.pq-test-key.minisig2");
        let mut keys = TrustedKeys::release();
        keys.add(key.to_string());
        assert_eq!(
            keys.verify_signatures(sums, sig, Some(pq), "v0.0.0", PqRequirement::Required),
            Err(VerifyError::PqUnknownKey),
            "the post-quantum release keys do not trust a test key"
        );
    }

    #[test]
    fn the_codesign_constants_name_the_release_signer() {
        assert_eq!(APPLE_TEAM_ID, "77PA95K95V");
        assert_eq!(CODESIGN_IDENTIFIER, "io.github.jordiboehme.crystalline");
    }
}
