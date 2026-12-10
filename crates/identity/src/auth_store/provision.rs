//! What each account decided about the provisioning of a domain: the
//! `account_provision` table, one row per account and domain.
//!
//! A decision is the same [`Provision`] value a machine keeps in its
//! `config.yaml`, stored as the text of its own serde form (`true`,
//! `false`, `{"except":[...],"also":[...]}`, `{"only":[...]}`). A stored
//! decision that no longer parses reads as undecided, so one bad row never
//! fails a listing. The listing still names its domain, so a caller can tell
//! a lost decision from one that was never made: a default a domain sets for
//! people who made no decision must not stand in for a lost one.

use anyhow::{Context, Result};
use crystalline_core::config::Provision;
use turso::Value;

use super::{AuthStore, RefusalKind, cell_text, normalize_account_name, normalize_domain, refuse};

impl AuthStore {
    /// Every decision `account` has made, sorted by domain; `None` for a row
    /// that does not parse.
    pub async fn account_provisions(
        &self,
        account: &str,
    ) -> Result<Vec<(String, Option<Provision>)>> {
        let account = normalize_account_name(account)?;
        let context = || format!("reading the provisioning decisions of '{account}'");
        let _guard = self.lock().await;
        let rows = self
            .db
            .query(
                "SELECT domain, decision FROM account_provision WHERE account = ?1 ORDER BY domain",
                vec![Value::Text(account.clone())],
            )
            .await
            .with_context(context)?;
        let mut out = Vec::new();
        for row in rows {
            let (Some(domain), Some(text)) = (cell_text(&row, 0), cell_text(&row, 1)) else {
                continue;
            };
            let decision = parse_decision(&account, &domain, &text);
            out.push((domain, decision));
        }
        Ok(out)
    }

    /// `account`'s decision on `domain`, or `None` when it has made none (or
    /// the stored one cannot be read).
    pub async fn account_provision(
        &self,
        account: &str,
        domain: &str,
    ) -> Result<Option<Provision>> {
        let account = normalize_account_name(account)?;
        let domain = normalize_domain(domain)?;
        let context = || format!("reading the decision of '{account}' on domain '{domain}'");
        let _guard = self.lock().await;
        let row = self
            .db
            .query_first(
                "SELECT decision FROM account_provision WHERE account = ?1 AND domain = ?2",
                vec![Value::Text(account.clone()), Value::Text(domain.clone())],
            )
            .await
            .with_context(context)?;
        Ok(row
            .and_then(|row| cell_text(&row, 0))
            .and_then(|text| parse_decision(&account, &domain, &text)))
    }

    /// Record `decision` as `account`'s choice for `domain`, replacing an
    /// earlier one. The decision is stored in its normalized form.
    ///
    /// Refused: the reserved name [`crate::scope::OWNER_IDENTITY_NAME`], which
    /// is the machine owner and holds its decisions in `config.yaml`, and an
    /// account that does not exist (`no such user`).
    pub async fn set_account_provision(
        &self,
        account: &str,
        domain: &str,
        decision: &Provision,
    ) -> Result<()> {
        let account = normalize_account_name(account)?;
        let domain = normalize_domain(domain)?;
        if account == crate::scope::OWNER_IDENTITY_NAME {
            return Err(refuse(
                RefusalKind::NoSuchAccount,
                format!("'{account}' is the reserved name of the machine owner, not an account"),
            ));
        }
        let text = serde_json::to_string(&decision.clone().normalized())
            .context("writing a provisioning decision")?;
        let context = || format!("recording the decision of '{account}' on domain '{domain}'");
        let _guard = self.lock().await;
        self.db.begin_immediate().await.with_context(context)?;
        let result = async {
            self.require_user_row(&account).await?;
            self.db
                .execute(
                    "DELETE FROM account_provision WHERE account = ?1 AND domain = ?2",
                    vec![Value::Text(account.clone()), Value::Text(domain.clone())],
                )
                .await
                .with_context(context)?;
            self.db
                .execute(
                    "INSERT INTO account_provision (account, domain, decision) VALUES (?1, ?2, ?3)",
                    vec![
                        Value::Text(account.clone()),
                        Value::Text(domain.clone()),
                        Value::Text(text.clone()),
                    ],
                )
                .await
                .with_context(context)?;
            Ok(())
        }
        .await;
        self.db.finish(result).await
    }

    /// Delete every decision of one account. Inside the caller's transaction;
    /// no lock taken.
    pub(super) async fn delete_account_provisions_of(&self, name: &str) -> Result<()> {
        self.db
            .execute(
                "DELETE FROM account_provision WHERE account = ?1",
                vec![Value::Text(name.to_string())],
            )
            .await
            .with_context(|| format!("removing the provisioning decisions of user '{name}'"))?;
        Ok(())
    }
}

fn parse_decision(account: &str, domain: &str, text: &str) -> Option<Provision> {
    match serde_json::from_str::<Provision>(text) {
        Ok(decision) => Some(decision),
        Err(err) => {
            tracing::warn!(
                account,
                domain,
                "ignoring an unreadable provisioning decision: {err}"
            );
            None
        }
    }
}
