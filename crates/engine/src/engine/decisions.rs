//! Whose provisioning decision a caller goes by, and what that decision is.
//!
//! The holder follows the caller ([`DecisionHolder`]): this machine's
//! `config.yaml` for the machine's own callers, an admin and the agents an
//! admin made; the rows of one account for a member and the agents a member
//! made; nobody when no decision can apply. An engine with no accounts store
//! knows no account, so a member or an agent there holds no decision at all
//! (fail closed), while the machine's callers and an admin still read
//! `config.yaml`.

use std::collections::HashMap;

use crystalline_core::config::{DomainEntry, Provision};

use super::*;
use crate::scope::{DecisionHolder, Scope};

impl Engine {
    /// Who holds the provisioning decision `scope` goes by. With an accounts
    /// store installed the store answers ([`crate::scope::DomainAccess::decision_holder`]);
    /// without one, [`Scope::Unrestricted`], [`Scope::Anonymous`],
    /// [`Scope::OpenTierIdentity`] and an admin read this machine's
    /// `config.yaml`, and everybody else holds no decision.
    pub async fn decision_holder(&self, scope: &Scope) -> Result<DecisionHolder> {
        if let Some(access) = self.domain_access.get() {
            return access
                .decision_holder(scope)
                .await
                .map_err(|e| EngineError::Internal(e.to_string()));
        }
        Ok(match scope {
            Scope::Unrestricted
            | Scope::Anonymous
            | Scope::OpenTierIdentity { .. }
            | Scope::User { admin: true, .. } => DecisionHolder::Machine,
            Scope::User { admin: false, .. } | Scope::Agent { .. } => DecisionHolder::Nobody,
        })
    }

    /// The decisions `holder` keeps, by domain: for [`DecisionHolder::Machine`]
    /// every registered domain whose `config.yaml` entry carries a decision
    /// (the entries serving reads, so an env-defined or virtual domain with
    /// no decision stays undecided), for an account its own rows, for
    /// [`DecisionHolder::Nobody`] none. A domain missing from the map is
    /// undecided and serves no skill.
    pub(crate) async fn decisions_for(
        &self,
        holder: &DecisionHolder,
    ) -> Result<HashMap<String, Provision>> {
        match holder {
            DecisionHolder::Machine => Ok(self
                .registered_domain_entries()
                .into_iter()
                .filter_map(|(domain, entry)| entry.provision.map(|p| (domain, p)))
                .collect()),
            DecisionHolder::Account(account) => match self.domain_access.get() {
                Some(access) => access
                    .provision_decisions(account)
                    .await
                    .map_err(|e| EngineError::Internal(e.to_string())),
                // An account holder comes only from an installed store.
                None => Ok(HashMap::new()),
            },
            DecisionHolder::Nobody => Ok(HashMap::new()),
        }
    }

    /// [`Engine::decisions_for`] for a caller that already holds the domain
    /// entries it serves from: the machine's decisions are taken from
    /// `entries`, the same snapshot, so a call reads the configuration once
    /// and never weighs one entry against another copy's decision. Any other
    /// holder reads its own store once.
    pub(crate) async fn decisions_among<'a>(
        &self,
        holder: &DecisionHolder,
        entries: impl IntoIterator<Item = (&'a String, &'a DomainEntry)>,
    ) -> Result<HashMap<String, Provision>> {
        match holder {
            DecisionHolder::Machine => Ok(entries
                .into_iter()
                .filter_map(|(domain, entry)| Some((domain.clone(), entry.provision.clone()?)))
                .collect()),
            other => self.decisions_for(other).await,
        }
    }
}
