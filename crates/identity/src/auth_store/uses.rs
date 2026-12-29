//! When each account last used this server, per program, and on which days it
//! was here at all: the `account_use` table, one row per account and program
//! with two times, and the `account_day` table, one row per account and day.
//!
//! They are what the usage metrics are counted from (0.42.0), and they are
//! written only while those are on (`CRYSTALLINE_METRICS_USAGE`). They keep
//! the last activity, the start of the last visit and on which of the last 30
//! days an account was active, never what was done or how often. The rows stay
//! in this database: no answer, no log line and no metric carries one, only
//! counts made from them. They go with the account, and
//! [`AuthStore::prune_account_uses`] removes the old ones.
//!
//! An account cannot be renamed, so its name is a safe key, as in the other
//! tables of this store. Several servers may write the same row, each with
//! its own clock.

use std::ops::RangeInclusive;

use anyhow::{Context, Result};
use turso::Value;

use super::{AuthRow, AuthStore, cell_text, normalize_account_name};

/// The seconds of a day in UTC.
pub(crate) const DAY: i64 = 86_400;

/// One row of `account_use`. The times are Unix seconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountUse {
    /// The login name of the account.
    pub account: String,
    /// The program it used, as [`AuthStore::note_account_use`] was given it.
    pub program: String,
    /// When it was last active there.
    pub last_active_at: i64,
    /// When its last visit there started.
    pub last_visit_at: i64,
}

impl AuthStore {
    /// Note that `account` was active in `program` at `now`; true when that
    /// starts a visit: there is no row yet, or the last activity is older
    /// than `visit_before`, which must not lie after `now`.
    ///
    /// Each step is one statement with its condition in it, so of several
    /// servers that note the same person at the same moment exactly one
    /// starts the visit: the database lets the second one wait for the first
    /// and look at the row again. That needs read committed, which the
    /// Postgres session asks for by itself. The last activity never moves
    /// back, also when the clock of one server is behind.
    ///
    /// A name that is no account (an agent, a removed account) writes
    /// nothing and starts no visit, also when a row of it was left behind.
    /// One order on Postgres still gives a false visit: another server is
    /// removing the account and has deleted this row, but not committed yet.
    /// The insert still sees the account, waits for the deleted row, and
    /// writes it anew once the removal is through. That row is left behind:
    /// nobody is told of it, nothing writes it again, and the next prune or
    /// a new account of the name removes it.
    ///
    /// `program` is stored as it is, an empty one too: the caller gives it a
    /// clean name.
    pub async fn note_account_use(
        &self,
        account: &str,
        program: &str,
        now: i64,
        visit_before: i64,
    ) -> Result<bool> {
        let account = normalize_account_name(account)?;
        let row = |time: i64| {
            vec![
                Value::Text(account.clone()),
                Value::Text(program.to_string()),
                Value::Integer(now),
                Value::Integer(time),
            ]
        };
        let _guard = self.lock().await;
        let visits = self
            .db
            .execute(
                "UPDATE account_use SET last_active_at = ?3, last_visit_at = ?3
                 WHERE account = ?1 AND program = ?2 AND last_active_at < ?4
                 AND EXISTS (SELECT 1 FROM users u WHERE u.name = ?1)",
                row(visit_before),
            )
            .await
            .context("noting a visit of an account")?;
        if visits > 0 {
            return Ok(true);
        }
        let first = self
            .db
            .execute(
                "INSERT INTO account_use (account, program, last_active_at, last_visit_at)
                 SELECT name, ?2, ?3, ?4 FROM users WHERE name = ?1
                 ON CONFLICT DO NOTHING",
                row(now),
            )
            .await
            .context("noting the first use of an account")?;
        if first > 0 {
            return Ok(true);
        }
        self.db
            .execute(
                "UPDATE account_use SET last_active_at = ?3
                 WHERE account = ?1 AND program = ?2 AND last_active_at < ?4
                 AND EXISTS (SELECT 1 FROM users u WHERE u.name = ?1)",
                row(now),
            )
            .await
            .context("noting the last use of an account")?;
        Ok(false)
    }

    /// Every use with an activity at or after `since`, by account and
    /// program. A row whose account is gone or disabled is left out, so there
    /// are never more people in it than [`AuthStore::enabled_account_count`]
    /// counts.
    pub async fn account_uses(&self, since: i64) -> Result<Vec<AccountUse>> {
        let _guard = self.lock().await;
        let rows = self
            .db
            .query(
                "SELECT a.account, a.program, a.last_active_at, a.last_visit_at
                 FROM account_use a
                 JOIN users u ON u.name = a.account AND u.disabled = 0
                 WHERE a.last_active_at >= ?1 ORDER BY a.account, a.program",
                vec![Value::Integer(since)],
            )
            .await
            .context("reading the uses of the accounts")?;
        rows.iter().map(use_from_row).collect()
    }

    /// Remove the uses whose last activity is older than `before`, the days
    /// that ended by then, and what is kept of an account that is gone: on
    /// Postgres a use noted while its account is being removed can stay
    /// behind. Gives back how many rows went.
    ///
    /// What lies after tomorrow goes too, seen from `now`: a server whose
    /// clock was far ahead left it. Tomorrow stays, because another server
    /// can be past midnight already.
    pub async fn prune_account_uses(&self, before: i64, now: i64) -> Result<u64> {
        let _guard = self.lock().await;
        let uses = self
            .db
            .execute(
                "DELETE FROM account_use WHERE last_active_at < ?1 OR last_active_at >= ?2
                 OR NOT EXISTS (SELECT 1 FROM users u WHERE u.name = account_use.account)",
                vec![
                    Value::Integer(before),
                    Value::Integer((now.div_euclid(DAY) + 2) * DAY),
                ],
            )
            .await
            .context("pruning the uses of the accounts")?;
        let days = self
            .db
            .execute(
                "DELETE FROM account_day WHERE day < ?1 OR day > ?2
                 OR NOT EXISTS (SELECT 1 FROM users u WHERE u.name = account_day.account)",
                vec![
                    Value::Integer(before.div_euclid(DAY)),
                    Value::Integer(now.div_euclid(DAY) + 1),
                ],
            )
            .await
            .context("pruning the days of the accounts")?;
        Ok(uses + days)
    }

    /// Note that `account` was active on `day`, counted in UTC since 1970.
    /// A second time changes nothing, from another server too. A name that is
    /// no account writes nothing.
    pub async fn note_account_day(&self, account: &str, day: i64) -> Result<()> {
        let account = normalize_account_name(account)?;
        let _guard = self.lock().await;
        self.db
            .execute(
                "INSERT INTO account_day (account, day)
                 SELECT name, ?2 FROM users WHERE name = ?1
                 ON CONFLICT DO NOTHING",
                vec![Value::Text(account), Value::Integer(day)],
            )
            .await
            .context("noting a day of an account")?;
        Ok(())
    }

    /// On how many of `days` each enabled account was active: one number per
    /// account, 0 too, and nothing that says whose it is.
    pub async fn account_days(&self, days: RangeInclusive<i64>) -> Result<Vec<u32>> {
        let _guard = self.lock().await;
        let rows = self
            .db
            .query(
                "SELECT COUNT(d.day) FROM users u
                 LEFT JOIN account_day d ON d.account = u.name AND d.day BETWEEN ?1 AND ?2
                 WHERE u.disabled = 0 GROUP BY u.name",
                vec![Value::Integer(*days.start()), Value::Integer(*days.end())],
            )
            .await
            .context("counting the days of the accounts")?;
        rows.iter()
            .map(|row| Ok(u32::try_from(integer(row, 0)?)?))
            .collect()
    }

    /// How many accounts may sign in. Agents are no accounts, and disabled
    /// ones do not count.
    pub async fn enabled_account_count(&self) -> Result<u64> {
        let _guard = self.lock().await;
        let row = self
            .db
            .query_first("SELECT COUNT(*) FROM users WHERE disabled = 0", vec![])
            .await?
            .context("counting the accounts gave no answer")?;
        Ok(integer(&row, 0)?.unsigned_abs())
    }

    /// Delete every use and every day of one account. Inside the caller's
    /// transaction; no lock taken.
    pub(super) async fn delete_account_uses_of(&self, name: &str) -> Result<()> {
        for sql in [
            "DELETE FROM account_use WHERE account = ?1",
            "DELETE FROM account_day WHERE account = ?1",
        ] {
            self.db
                .execute(sql, vec![Value::Text(name.to_string())])
                .await
                .with_context(|| format!("removing the uses of user '{name}'"))?;
        }
        Ok(())
    }
}

/// The use a row of [`AuthStore::account_uses`] holds.
fn use_from_row(row: &AuthRow) -> Result<AccountUse> {
    Ok(AccountUse {
        account: cell_text(row, 0).unwrap_or_default(),
        program: cell_text(row, 1).unwrap_or_default(),
        last_active_at: integer(row, 2)?,
        last_visit_at: integer(row, 3)?,
    })
}

fn integer(row: &AuthRow, column: usize) -> Result<i64> {
    match row.get_value(column)? {
        Value::Integer(n) => Ok(n),
        other => anyhow::bail!("column {column} is no number: {other:?}"),
    }
}
