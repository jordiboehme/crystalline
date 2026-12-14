//! Owner-private domains and the gate to the connected sources: only a
//! page in a domain nobody but the owner (or an instance admin standing in
//! for the owner) may read, with no GitHub origin, may cite a domain a
//! connected server serves, and only when the owner writes it.

use std::sync::Arc;

use crystalline_core::config::OriginConfig;
use crystalline_remote::SourceSet;
use crystalline_service::engine::caller_is_owner;
use crystalline_service::read_limit::{Limit, within};
use crystalline_service::rest::{AuthStore, MemberLevel, ReflectionLevel, Role};
use crystalline_service::{DomainAccess, Scope};

use crate::fixture::{Fx, fixture, fixture_with};

/// `eng` with an accounts store installed: `boss` an instance admin, `ann`
/// an instance editor.
async fn with_accounts() -> (Fx, Arc<AuthStore>) {
    let fx = fixture(&[]).await;
    let auth = Arc::new(
        AuthStore::open(&fx.tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("boss", "boss", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    auth.add_user("ann", "ann", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    fx.engine
        .set_domain_access(Arc::new(DomainAccess::new(auth.clone())));
    (fx, auth)
}

/// Install an empty set of connected sources, as the daemon does at start.
fn mount(fx: &Fx) {
    fx.engine.set_sources(Arc::new(SourceSet::load(
        fx.tmp.path().join("remote"),
        fx.engine.local_domains(),
        |_| None,
    )));
}

fn user(name: &str, admin: bool) -> Scope {
    Scope::User {
        account: name.into(),
        admin,
    }
}

#[tokio::test]
async fn a_local_domain_with_no_accounts_store_is_owner_private() {
    let fx = fixture(&[]).await;
    assert!(fx.engine.owner_private("eng").await.unwrap());
    assert!(
        !fx.engine.owner_private("nowhere").await.unwrap(),
        "a domain nobody registered is no owner's"
    );
}

#[tokio::test]
async fn a_stack_that_cannot_tell_its_readers_has_no_owner_private_domain() {
    let fx = fixture(&[]).await;
    fx.engine
        .set_domain_access_unavailable("the accounts store is locked".into());
    assert!(!fx.engine.owner_private("eng").await.unwrap());

    let late = fixture(&[]).await;
    late.engine
        .set_domain_access_absent(late.tmp.path().to_path_buf());
    assert!(
        !late.engine.owner_private("eng").await.unwrap(),
        "an accounts store that appeared after the start"
    );
}

#[tokio::test]
async fn a_domain_another_account_may_read_is_not_owner_private() {
    let (fx, auth) = with_accounts().await;
    auth.set_domain_visibility("eng", true, "boss")
        .await
        .unwrap();
    assert!(
        fx.engine.owner_private("eng").await.unwrap(),
        "private to an admin, nobody else reads it"
    );

    auth.upsert_domain_member("eng", "ann", MemberLevel::Viewer, None, "boss")
        .await
        .unwrap();
    assert!(
        !fx.engine.owner_private("eng").await.unwrap(),
        "ann reads its engrams"
    );

    // Its Reflection alone is a right on it too.
    auth.upsert_domain_member(
        "eng",
        "ann",
        MemberLevel::None,
        Some(ReflectionLevel::Reader),
        "boss",
    )
    .await
    .unwrap();
    assert!(
        !fx.engine.owner_private("eng").await.unwrap(),
        "ann reads its Reflection"
    );
}

#[tokio::test]
async fn a_shared_domain_is_not_owner_private() {
    let (fx, _auth) = with_accounts().await;
    assert!(!fx.engine.owner_private("eng").await.unwrap());
}

#[tokio::test]
async fn a_domain_with_a_github_origin_is_not_owner_private() {
    let fx = fixture_with(&[], |cfg, _| {
        cfg.domains.get_mut("eng").unwrap().origin = Some(OriginConfig {
            repo: "acme/kb".into(),
            path: None,
            branch: Some("main".into()),
            poll_secs: None,
        });
    })
    .await;
    assert!(!fx.engine.owner_private("eng").await.unwrap());
}

#[tokio::test]
async fn a_non_admin_caller_may_not_reach_mounts() {
    let (fx, auth) = with_accounts().await;
    auth.set_domain_visibility("eng", true, "boss")
        .await
        .unwrap();
    mount(&fx);
    assert!(fx.engine.owner_private("eng").await.unwrap());
    for scope in [user("ann", false), Scope::Anonymous] {
        assert!(!caller_is_owner(&scope), "{scope:?}");
        assert!(
            !fx.engine.may_reach_mounts("eng", &scope).await.unwrap(),
            "{scope:?}"
        );
    }
}

#[tokio::test]
async fn an_admin_caller_may_reach_mounts_for_an_owner_private_domain() {
    let (fx, auth) = with_accounts().await;
    auth.set_domain_visibility("eng", true, "boss")
        .await
        .unwrap();
    let admin = user("boss", true);
    assert!(
        !fx.engine.may_reach_mounts("eng", &admin).await.unwrap(),
        "nothing is connected yet"
    );

    mount(&fx);
    for scope in [admin.clone(), Scope::Unrestricted] {
        assert!(caller_is_owner(&scope), "{scope:?}");
        assert!(
            fx.engine.may_reach_mounts("eng", &scope).await.unwrap(),
            "{scope:?}"
        );
    }

    // An unattended request does not reach them (yet).
    let limited = within(
        Some(Limit::default()),
        fx.engine.may_reach_mounts("eng", &admin),
    )
    .await
    .unwrap();
    assert!(!limited, "a read limit closes the connected sources");

    // Once ann may read the domain, its pages no longer reach them.
    auth.upsert_domain_member("eng", "ann", MemberLevel::Viewer, None, "boss")
        .await
        .unwrap();
    assert!(!fx.engine.may_reach_mounts("eng", &admin).await.unwrap());
}

#[tokio::test]
async fn a_name_a_connected_server_holds_is_never_owner_private() {
    let fx = fixture(&[]).await;
    assert!(fx.engine.owner_private("eng").await.unwrap());
    // A server `acme` that hands out the name `eng` and has never answered:
    // its `sources.json` record holds the name, with no cache and no network.
    let remote = fx.tmp.path().join("remote");
    crystalline_remote::update_sources(&remote, |file| {
        file.upsert(crystalline_remote::SourceRecord {
            url: "http://127.0.0.1:9".to_string(),
            name: "acme".to_string(),
            account: "ada".to_string(),
            kind: crystalline_remote::CredentialKind::Token,
            token_endpoint: None,
            revocation_endpoint: None,
            connected_at: crystalline_core::time::now(),
            mounts: vec![crystalline_remote::MountRecord {
                remote: "eng".to_string(),
                local: "eng".to_string(),
            }],
            domains: None,
            from_env: false,
        });
        Ok(())
    })
    .unwrap();
    mount(&fx);
    assert!(!fx.engine.owner_private("eng").await.unwrap());
    assert!(
        !fx.engine
            .may_reach_mounts("eng", &Scope::Unrestricted)
            .await
            .unwrap()
    );
}
