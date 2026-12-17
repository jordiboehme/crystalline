//! RDS IAM sign-in, end to end on a local Postgres: every connection path
//! of the owner, the stores and the accounts gets the token as its password.
//!
//! The test seam (`iam_testing::use_fixed_token`) makes the signer hand out a
//! fixed token for one database user, and a role is created whose password
//! is that token. The target is built only with `PgTarget::from_config`, as
//! production builds it. The seam also skips the `sslmode` check for that
//! user, because the local test database has no TLS.
//!
//! Runs when `CRYSTALLINE_TEST_POSTGRES_URL` is set, and skips with a note
//! otherwise.

use std::time::Duration;

use crystalline_core::config::{AccountsLocation, DatabaseBackend, DatabaseConfig};
use crystalline_index::postgres::{
    Acquired, OwnerIdentity, PgOwner, PgSessionOptions, SecretTable, count_sealed_secrets,
    iam_states, iam_testing, probe_owner, read_config_document, read_owner_row,
};
use sqlx::{AssertSqlSafe, Connection, PgConnection};

use super::AuthStore;

fn pg_url() -> Option<String> {
    let url = std::env::var("CRYSTALLINE_TEST_POSTGRES_URL")
        .ok()
        .filter(|u| !u.is_empty());
    if url.is_none() {
        eprintln!("skipped: CRYSTALLINE_TEST_POSTGRES_URL is not set");
    }
    url
}

/// A role and a schema of the test's own, removed at the end.
struct IamRole {
    admin_url: String,
    role: String,
}

impl IamRole {
    async fn drop_all(&self, schema: &str) {
        let Ok(mut admin) = PgConnection::connect(&self.admin_url).await else {
            eprintln!("could not clean up the role {}", self.role);
            return;
        };
        for sql in [
            // Grants on the database and DROP OWNED change one catalog row
            // that other tests' roles change too; a shared advisory lock keeps
            // them apart ("tuple concurrently updated").
            "SELECT pg_advisory_lock(7401771)".to_string(),
            format!(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = '{}'",
                self.role
            ),
            format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
            format!("DROP OWNED BY \"{}\"", self.role),
            format!("DROP ROLE IF EXISTS \"{}\"", self.role),
            "SELECT pg_advisory_unlock(7401771)".to_string(),
        ] {
            if let Err(e) = sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut admin).await {
                eprintln!("cleanup of the role {}: {e}", self.role);
            }
        }
        let _ = admin.close().await;
    }
}

#[tokio::test]
async fn every_connection_path_signs_in_with_the_iam_token() {
    let Some(admin_url) = pg_url() else {
        return;
    };
    let n = std::process::id();
    let role = format!("iam_e2e_{n}");
    let schema = format!("iam_e2e_{n}");
    // A token-shaped password: what the signer would hand out, never logged.
    let token = format!(
        "iam-e2e-token-{n}-{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let parsed = url::Url::parse(&admin_url).unwrap();
    let database = parsed.path().trim_start_matches('/').to_string();
    let mut admin = PgConnection::connect(&admin_url).await.unwrap();
    for sql in [
        // Grants on the database and DROP OWNED change one catalog row
        // that other tests' roles change too; a shared advisory lock keeps
        // them apart ("tuple concurrently updated").
        "SELECT pg_advisory_lock(7401771)".to_string(),
        format!("DROP ROLE IF EXISTS \"{role}\""),
        format!("CREATE ROLE \"{role}\" LOGIN PASSWORD '{token}'"),
        format!("GRANT CONNECT, CREATE ON DATABASE \"{database}\" TO \"{role}\""),
        format!("GRANT USAGE ON SCHEMA public TO \"{role}\""),
        "SELECT pg_advisory_unlock(7401771)".to_string(),
    ] {
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut admin)
            .await
            .unwrap();
    }
    let _ = admin.close().await;
    let cleanup = IamRole {
        admin_url: admin_url.clone(),
        role: role.clone(),
    };
    iam_testing::use_fixed_token(&role, &token);

    let mut iam_url = parsed.clone();
    iam_url.set_username(&role).unwrap();
    iam_url.set_password(None).unwrap();
    let cfg = DatabaseConfig {
        backend: DatabaseBackend::Postgres,
        url: Some(iam_url.to_string()),
        schema: Some(schema.clone()),
        iam_auth: Some(true),
        ..Default::default()
    };

    let outcome = async {
        let target = crystalline_index::postgres::PgTarget::from_config(&cfg).unwrap();
        assert!(target.iam.is_some());

        // The store: its pool, the migrations and a read on a read
        // connection.
        let store = crystalline_index::open_store(&cfg, None, false)
            .await
            .expect("open_store signs in");
        store.lock().await.domain_names().await.unwrap();
        let reader = store
            .lock()
            .await
            .read_pool()
            .expect("the store has read connections");
        reader
            .domain_spellings()
            .await
            .expect("a read connection signs in");

        // The owner: the lock session, then the side channel.
        let owner = PgOwner::start(
            target.clone(),
            OwnerIdentity {
                instance_id: "1a3e0000-0000-4000-8000-000000000000".to_string(),
                label: "iam".to_string(),
                command: None,
                version: "0.40.2-test".to_string(),
            },
        )
        .unwrap();
        let mut held = false;
        for _ in 0..100 {
            if let Acquired::Held { .. } = owner
                .try_acquire()
                .await
                .expect("the lock session signs in")
            {
                held = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(held, "the owner lock was not taken");
        owner
            .side()
            .load_config()
            .await
            .expect("the side channel signs in");

        // The vault beside the owner, on a thread of its own.
        let secrets = SecretTable::new(target.clone(), None);
        tokio::task::spawn_blocking(move || secrets.vault_summary())
            .await
            .unwrap()
            .expect("the secret table signs in");

        // The four lock-free probes.
        probe_owner(&target).await.expect("probe_owner signs in");
        read_owner_row(&target)
            .await
            .expect("read_owner_row signs in");
        read_config_document(&target)
            .await
            .expect("read_config_document signs in");
        count_sealed_secrets(&target)
            .await
            .expect("count_sealed_secrets signs in");

        // The accounts.
        let accounts = AuthStore::open_at(
            &AccountsLocation::Postgres(cfg.clone()),
            &PgSessionOptions::default(),
        )
        .await
        .expect("the account store signs in");
        accounts.user_count().await.unwrap();

        let state = iam_states()
            .into_iter()
            .find(|s| s.user == role)
            .expect("the signer is listed");
        assert!(state.good_until.is_some());
        assert!(state.last_error.is_none());
        assert!(!format!("{state:?}").contains(&token));

        owner.release().await.unwrap();
        drop(accounts);
        drop(store);
    };
    let result = tokio::time::timeout(Duration::from_secs(120), outcome).await;
    cleanup.drop_all(&schema).await;
    result.expect("the test finished in time");
}
