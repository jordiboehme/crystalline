//! The decision a domain runs on: what the person decided, or the default
//! the domain's MANIFEST sets (`provisioning: allow`, [`PROVISIONING_KEY`])
//! for a person who made no decision.
//!
//! Every reader of a decision asks here and never the stored value alone:
//! a reader that missed the default would show a person one thing while
//! another one installs or serves something else. The default is worked out
//! at each read and never stored, so a change of the MANIFEST follows at the
//! next read and a person's own decision always wins.
//!
//! [`PROVISIONING_KEY`]: crate::manifest::PROVISIONING_KEY

use crate::config::{DomainEntry, Provision};
use crate::manifest::{ProvisioningDefault, provisioning_default_at};

/// The decision one domain runs on for one holder, and whose it is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum EffectiveDecision {
    /// Nobody decided and the domain sets no default: nothing installs.
    #[default]
    Undecided,
    /// The person decided.
    Person(Provision),
    /// The person made no decision and the domain's MANIFEST allows what it
    /// ships: exactly a plain `allow`.
    Default,
}

/// What [`EffectiveDecision::Default`] stands for.
static ALLOWED: Provision = Provision::all();

impl EffectiveDecision {
    /// The decision `entry`'s domain runs on for a holder whose own decision
    /// is `stored`.
    ///
    /// Without one the MANIFEST on disk is read, which is the main version of
    /// the domain: a draft in review mode changes nothing. A MANIFEST that is
    /// missing, cannot be read or says something else sets no default. Nor
    /// does a virtual domain, ever: no decision can be recorded there, so
    /// nobody could opt out.
    pub fn of(stored: Option<&Provision>, entry: &DomainEntry) -> EffectiveDecision {
        match stored {
            Some(decision) => EffectiveDecision::Person(decision.clone()),
            None if manifest_allows(entry) => EffectiveDecision::Default,
            None => EffectiveDecision::Undecided,
        }
    }

    /// [`EffectiveDecision::of`] for this machine, whose decisions are the
    /// entries' own (`config.yaml`).
    pub fn of_machine(entry: &DomainEntry) -> EffectiveDecision {
        EffectiveDecision::of(entry.provision.as_ref(), entry)
    }

    /// The decision in force, whoever made it; `None` while undecided.
    pub fn decision(&self) -> Option<&Provision> {
        match self {
            EffectiveDecision::Undecided => None,
            EffectiveDecision::Person(decision) => Some(decision),
            EffectiveDecision::Default => Some(&ALLOWED),
        }
    }

    /// The decision in force when it installs anything at all
    /// ([`Provision::includes_any`]).
    pub fn installing(&self) -> Option<&Provision> {
        self.decision().filter(|p| p.includes_any())
    }

    /// Whether the domain's MANIFEST decided, not the person.
    pub fn is_default(&self) -> bool {
        *self == EffectiveDecision::Default
    }
}

/// Whether `entry`'s MANIFEST on disk allows what the domain ships for people
/// who made no decision. Never for a virtual domain.
fn manifest_allows(entry: &DomainEntry) -> bool {
    !entry.is_virtual()
        && entry
            .file_path()
            .is_some_and(|root| provisioning_default_at(&root) == ProvisioningDefault::Allow)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domain(key: &str) -> (tempfile::TempDir, DomainEntry) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("MANIFEST.md"),
            format!(
                "---\ntype: manifest\ntitle: harbor\npermalink: manifest\n{key}---\n\n# harbor\n"
            ),
        )
        .unwrap();
        let entry = DomainEntry::file(dir.path());
        (dir, entry)
    }

    #[test]
    fn a_manifest_that_allows_stands_in_for_a_plain_allow() {
        let (_dir, entry) = domain("provisioning: allow\n");
        let effective = EffectiveDecision::of(None, &entry);
        assert!(effective.is_default());
        assert_eq!(effective.decision(), Some(&Provision::all()));
        assert_eq!(effective.installing(), Some(&Provision::all()));
        assert_eq!(entry.provision, None, "resolved, never stored");
    }

    #[test]
    fn a_persons_decision_always_wins_over_the_default() {
        let (_dir, entry) = domain("provisioning: allow\n");
        for own in [
            Provision::Deny,
            Provision::all(),
            Provision::Only(vec!["skills/tide".into()]),
        ] {
            let effective = EffectiveDecision::of(Some(&own), &entry);
            assert!(!effective.is_default());
            assert_eq!(effective.decision(), Some(&own));
        }
        assert_eq!(
            EffectiveDecision::of(Some(&Provision::Deny), &entry).installing(),
            None
        );
    }

    #[test]
    fn no_default_without_an_exact_allow_on_disk() {
        for key in ["", "provisioning: ask\n", "provisioning: force\n"] {
            let (_dir, entry) = domain(key);
            assert_eq!(
                EffectiveDecision::of_machine(&entry),
                EffectiveDecision::Undecided,
                "{key:?}"
            );
        }
        let gone = DomainEntry::file(Path::new("/nowhere/harbor"));
        assert_eq!(
            EffectiveDecision::of_machine(&gone),
            EffectiveDecision::Undecided
        );
        let (dir, entry) = domain("provisioning: allow\n");
        std::fs::write(
            dir.path().join("MANIFEST.md"),
            "---\ntype: manifest\nprovisioning: allow\n---\n\0\n",
        )
        .unwrap();
        assert_eq!(
            EffectiveDecision::of_machine(&entry),
            EffectiveDecision::Undecided,
            "a MANIFEST that does not parse"
        );
    }

    #[test]
    fn a_virtual_domain_never_gets_the_default() {
        // A path beside the kind cannot lend a virtual domain a MANIFEST.
        let (_dir, with_manifest) = domain("provisioning: allow\n");
        let mut entry = DomainEntry::virtual_domain();
        entry.path = with_manifest.path;
        assert_eq!(
            EffectiveDecision::of_machine(&entry),
            EffectiveDecision::Undecided
        );
    }

    use std::path::Path;
}
