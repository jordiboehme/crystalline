//! The download of the GPU add-on against the fake GitHub, with a release
//! signed by the test key. Every refusal leaves nothing in the folder.

use std::collections::BTreeMap;
use std::path::Path;

use axum::body::Body;
use axum::http::{Response, StatusCode};
use crystalline_core::addon::{ADDON_VERSION, addon_dir, addon_root};
use crystalline_core::update::{LatestRelease, Sha256Digest};
use crystalline_core::version::release_version;
use crystalline_service::update::{
    InstalledAddon, ReleaseSource, UpdateError, Verified, download_dir, fetch_addon, take_lock,
};

use super::now::{files_in, fixture, sha256_hex, sign};
use super::{ENV, Fake, respond, use_fake};

const TAG: &str = "v0.34.0";
const ASSET: &str = "crystalline-gpu-v0.34.0-windows-amd64.zip";
/// No text, as a real zip is none.
const ZIP: &[u8] = b"PK\x03\x04\xff\xfe the add-on";

/// What the fake release holds.
#[derive(Clone)]
struct Served {
    asset: Option<Vec<u8>>,
    sums: String,
    sig: String,
    /// Ends the asset's body before its announced length.
    cut: bool,
}

impl Served {
    fn good() -> Served {
        let sums = format!("{}  {ASSET}\n", sha256_hex(ZIP));
        Served {
            asset: Some(ZIP.to_vec()),
            sig: sign(sums.as_bytes(), &format!("tag:{TAG}")),
            sums,
            cut: false,
        }
    }
}

/// Serves `served`; the source names it and trusts the test key.
async fn serve(served: Served) -> (Fake, ReleaseSource) {
    let prefix = format!("/jordiboehme/crystalline/releases/download/{TAG}/");
    let fake = Fake::start(move |_, path, _| match path.strip_prefix(&prefix) {
        Some(ASSET) => match &served.asset {
            Some(bytes) if served.cut => {
                let half = bytes[..bytes.len() / 2].to_vec();
                let pieces: [Result<Vec<u8>, std::io::Error>; 2] =
                    [Ok(half), Err(std::io::Error::other("cut"))];
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::from_stream(futures::stream::iter(pieces)))
                    .unwrap()
            }
            Some(bytes) => Response::builder()
                .status(StatusCode::OK)
                .body(Body::from(bytes.clone()))
                .unwrap(),
            None => respond(StatusCode::NOT_FOUND, &[], ""),
        },
        Some("SHA256SUMS") => respond(StatusCode::OK, &[], &served.sums),
        Some("SHA256SUMS.minisig") => respond(StatusCode::OK, &[], &served.sig),
        _ => respond(StatusCode::NOT_FOUND, &[], ""),
    })
    .await;
    use_fake(&fake);
    let key = std::fs::read_to_string(fixture("test.pub")).unwrap();
    let source = ReleaseSource::for_test(&fake.base, &key);
    (fake, source)
}

/// The release as the API lists it, or as its rate limit leaves it.
fn release(from_api: bool, assets: &[&str]) -> LatestRelease {
    LatestRelease {
        tag: TAG.to_string(),
        version: release_version(TAG).unwrap(),
        published_at: None,
        digests: assets
            .iter()
            .map(|name| (name.to_string(), format!("sha256:{}", sha256_hex(ZIP))))
            .collect::<BTreeMap<_, _>>(),
        from_api,
    }
}

async fn fetch(
    served: Served,
    release: &LatestRelease,
    cache: &Path,
) -> Result<Verified, UpdateError> {
    let (_fake, source) = serve(served).await;
    fetch_addon(&source, release, cache).await
}

#[tokio::test]
async fn a_signed_add_on_is_downloaded_and_checked() {
    let _env = ENV.lock().await;
    let cache = tempfile::tempdir().unwrap();
    for from_api in [true, false] {
        let release = release(from_api, if from_api { &[ASSET] } else { &[] });
        let verified = fetch(Served::good(), &release, cache.path()).await.unwrap();
        assert_eq!(verified.bytes, ZIP);
        assert_eq!(verified.checks.digest, from_api);
        assert!(verified.checks.sums && verified.checks.signature);
        assert_eq!(verified.path, download_dir(cache.path(), TAG).join(ASSET));
    }
}

#[tokio::test]
async fn a_bad_add_on_download_leaves_nothing() {
    let _env = ENV.lock().await;
    let other = Served {
        asset: Some(b"another file".to_vec()),
        ..Served::good()
    };
    let foreign = Served {
        sig: sign(Served::good().sums.as_bytes(), "tag:v0.33.0"),
        ..Served::good()
    };
    let cut = Served {
        cut: true,
        ..Served::good()
    };
    for (what, served) in [("digest", other), ("signature", foreign), ("cut", cut)] {
        for from_api in [true, false] {
            let cache = tempfile::tempdir().unwrap();
            let release = release(from_api, &[ASSET]);
            let err = fetch(served.clone(), &release, cache.path())
                .await
                .expect_err(what);
            match what {
                "cut" => assert!(matches!(err, UpdateError::Http(_)), "{err:?}"),
                _ => assert!(matches!(err, UpdateError::Verify(_)), "{what}: {err:?}"),
            }
            let left = files_in(&download_dir(cache.path(), TAG));
            assert!(left.is_empty(), "{what}: {left:?}");
        }
    }
}

#[tokio::test]
async fn a_release_without_the_add_on_says_so() {
    let _env = ENV.lock().await;
    let none = Served {
        asset: None,
        ..Served::good()
    };
    for from_api in [true, false] {
        let cache = tempfile::tempdir().unwrap();
        let release = release(from_api, &[]);
        let err = fetch(none.clone(), &release, cache.path())
            .await
            .expect_err("no add-on");
        assert!(matches!(err, UpdateError::NoAddon), "{err:?}");
        assert_eq!(
            err.to_string(),
            "the release of this version has no GPU add-on that can be checked"
        );
    }
}

#[tokio::test]
async fn the_add_on_waits_for_no_running_update() {
    let _env = ENV.lock().await;
    let cache = tempfile::tempdir().unwrap();
    let _held = take_lock(cache.path()).unwrap();
    let err = fetch(Served::good(), &release(true, &[ASSET]), cache.path())
        .await
        .expect_err("held");
    assert!(matches!(err, UpdateError::Locked), "{err:?}");
}

#[test]
fn an_add_on_is_the_one_of_a_release_only_by_its_bytes() {
    let installed = InstalledAddon {
        ready: true,
        from: Some(Sha256Digest::of(ZIP)),
    };
    assert!(installed.is_of(&release(true, &[ASSET])));
    // The API did not answer, or lists none.
    assert!(!installed.is_of(&release(false, &[])));
    for other in [
        InstalledAddon {
            ready: false,
            ..installed.clone()
        },
        InstalledAddon {
            from: Some(Sha256Digest::of(b"other files, same version")),
            ..installed.clone()
        },
        InstalledAddon {
            from: None,
            ..installed.clone()
        },
    ] {
        assert!(!other.is_of(&release(true, &[ASSET])), "{other:?}");
    }
}

#[test]
fn an_older_or_a_damaged_add_on_is_there_and_not_ready() {
    let state = tempfile::tempdir().unwrap();
    assert_eq!(InstalledAddon::read(state.path()), None);
    let older = addon_root(state.path()).join("ort1.0.0-webgpu0.1.0");
    std::fs::create_dir_all(older).unwrap();
    let not_ready = InstalledAddon {
        ready: false,
        from: None,
    };
    assert_eq!(InstalledAddon::read(state.path()), Some(not_ready));

    // The folder has the name of this version, but not its files.
    let dir = addon_dir(state.path());
    assert!(dir.ends_with(ADDON_VERSION));
    std::fs::create_dir(&dir).unwrap();
    let from = Sha256Digest::of(ZIP);
    std::fs::write(dir.join("installed-from"), format!("{}\n", from.hex())).unwrap();
    let damaged = InstalledAddon {
        ready: false,
        from: Some(from),
    };
    assert_eq!(InstalledAddon::read(state.path()), Some(damaged));
}
