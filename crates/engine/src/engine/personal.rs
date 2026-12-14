//! Owner-private domains and the gate to the connected sources.
//!
//! A domain is owner-private when only the machine owner reads it: it is a
//! local domain (registered here, not a copy a connected server hides, not
//! a mount, not virtual on a shared database), it has no GitHub origin (an
//! origin backs its Reflection up to a repository others read), and no
//! account other than the instance admins has any right on it, while the
//! anonymous tier and the open MCP tier reach nothing on it. On this
//! machine an instance admin stands in for the owner. Only a page of such a
//! domain, written by the owner, may draw on the domains a connected server
//! serves ([`Engine::may_reach_mounts`]).
//!
//! An agent of the loops (`Scope::Agent`) reads every private domain, the
//! owner-private ones included: only an admin creates one, so that is access
//! an admin delegated. [`caller_is_owner`] still refuses an agent.

use super::*;
use crate::scope::{PageReaders, Scope};

/// Whether `scope` is the machine owner: a stdio session or a command
/// (`Scope::Unrestricted`), or an instance admin, who stands in for the
/// owner on this machine.
pub fn caller_is_owner(scope: &Scope) -> bool {
    matches!(scope, Scope::Unrestricted | Scope::User { admin: true, .. })
}

impl Engine {
    /// Whether `domain` is a local domain only the owner (and the instance admins) may reach.
    pub async fn owner_private(&self, domain: &str) -> Result<bool> {
        // An entry that cannot be read is no owner's: fail closed.
        let Ok(entry) = self.domain_entry(domain) else {
            return Ok(false);
        };
        if entry.origin.is_some()
            || !self.knows_domain(domain)
            || self.shadowed_domains().contains(domain)
            || self
                .sources()
                .is_some_and(|sources| sources.holder_of(domain).is_some())
        {
            return Ok(false);
        }
        if entry.is_virtual() && self.store_is_shared().await {
            return Ok(false);
        }
        let Some(access) = self.domain_access.get() else {
            // No accounts store: the machine owner is the only reader. One
            // that could not be opened, or appeared later, fails closed.
            return Ok(self.readers_unknown().is_none());
        };
        let internal = |e: anyhow::Error| EngineError::Internal(e.to_string());
        if !access.has_private_record(domain).await.map_err(internal)? {
            return Ok(false);
        }
        let Some(mut accounts) = access.readers_of(domain).await.map_err(internal)? else {
            return Ok(false);
        };
        match access.page_readers(domain).await.map_err(internal)? {
            PageReaders::Everyone => return Ok(false),
            PageReaders::Accounts(readers) => accounts.extend(readers),
        }
        for account in &accounts {
            if !access.account_is_admin(account).await.map_err(internal)? {
                return Ok(false);
            }
        }
        // The anonymous tier, and the open MCP tier, which is anonymous
        // outside the domains GitHub governs.
        let anonymous = access
            .visibility(&Scope::Anonymous)
            .await
            .map_err(internal)?;
        if anonymous.screen().admits(domain) {
            return Ok(false);
        }
        let agent = self
            .config
            .read()
            .unwrap()
            .github_agent_identity()
            .map(str::to_string);
        if let Some(agent) = agent {
            let open_tier = access
                .open_tier_visibility(&agent)
                .await
                .map_err(internal)?;
            if open_tier.screen().admits(domain) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a write by `scope` into `page_domain` may reach the domains a connected server serves.
    pub async fn may_reach_mounts(&self, page_domain: &str, scope: &Scope) -> Result<bool> {
        if self.sources().is_none() || !caller_is_owner(scope) {
            return Ok(false);
        }
        // Any read limit closes them for now, `lifted` included. Task 8
        // adds `read_limit::Limit::mounts`, the mounted domains a limited
        // request may still reach; this line then reads that field.
        if crate::read_limit::current().is_some() {
            return Ok(false);
        }
        self.owner_private(page_domain).await
    }
}
