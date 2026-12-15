//! The error taxonomy for GitHub-backed collaboration.
//!
//! Every variant carries an actionable message in product vocabulary: no
//! GitHub jargon, no raw HTTP status text, always a next step the user or
//! agent can take.

use thiserror::Error;

/// An error from the GitHub collaboration plumbing: the provider, the merge
/// engine or the origin state.
#[derive(Debug, Error)]
pub enum RemoteError {
    /// A collaboration operation was attempted while `github.enabled` is
    /// false.
    #[error(
        "GitHub collaboration is not enabled. Set github.enabled to true with the configure tool or crystalline config set github.enabled true."
    )]
    NotEnabled,

    /// A collaboration operation needs a GitHub connection and none exists
    /// yet.
    #[error(
        "Not connected to GitHub yet. Use configure to connect - you will get a short code to confirm at github.com/login/device."
    )]
    NotConnected,

    /// A device-flow sign-in was started but has not been confirmed in the
    /// browser yet.
    #[error(
        "Sign-in is waiting for confirmation: enter the code at github.com/login/device, then check again."
    )]
    AuthPending,

    /// The stored GitHub token no longer works: expired, revoked or the
    /// authorizing app was uninstalled.
    #[error("The GitHub connection has expired or was revoked. Use configure to sign in again.")]
    AuthExpired {
        /// What GitHub answered, when the refusal came from an HTTP answer.
        /// `None` for a device code or refresh token that expired.
        answer: Option<GitHubAnswer>,
    },

    /// A SAML-enforced organization refused the token until the OAuth app is
    /// authorized for it (GitHub 403 with an `X-GitHub-SSO: required` header).
    #[error(
        "GitHub requires single sign-on for the {org} organization before this token can reach it. Authorize the Crystalline app for {org}: open {url}, sign in through your identity provider, then retry. No collaborator change and no reconnect is needed."
    )]
    SsoAuthorizationRequired {
        /// The organization that enforces single sign-on, or `this` when
        /// neither the SSO url nor the repository named one.
        org: String,
        /// Where the person authorizes the app: GitHub's own `X-GitHub-SSO`
        /// url when it sent one, else the authorized-apps page.
        url: String,
    },

    /// An organization with OAuth App access restrictions has not approved
    /// the app (GitHub 403 whose message names the restriction).
    #[error(
        "The {org} organization restricts third-party OAuth apps and has not approved Crystalline yet. Ask an organization owner to approve it under the organization's Settings > Third-party access > OAuth app policy, or request it yourself under GitHub > Settings > Applications > Authorized OAuth Apps > Crystalline (Request next to {org}); then retry."
    )]
    OauthAppRestricted {
        /// The organization that restricts third-party apps, or `this` when
        /// the request named no repository owner.
        org: String,
    },

    /// GitHub is rate limiting requests from this server. Nothing retries
    /// the request on its own (the poller keeps its own pause), so the text
    /// says when the person may try again.
    #[error("{}", rate_limited_text(.reset.as_ref()))]
    RateLimited {
        /// When the rate limit window resets, if GitHub reported one.
        reset: Option<crystalline_core::time::Stamp>,
        /// What GitHub answered, when the limit came from an HTTP answer.
        answer: Option<GitHubAnswer>,
    },

    /// A repository-role lookup through the GitHub App found no such login:
    /// the account is unknown (perhaps renamed) or the repository is not
    /// visible to the installation. Not the same as a login with no access.
    #[error(
        "GitHub has no account named {login} (it may have been renamed), or {repo} is not visible to the App."
    )]
    UserNotFound {
        /// The repository, `owner/name`.
        repo: String,
        /// The login that was looked up.
        login: String,
    },

    /// The configured repository does not exist, or is not visible with the
    /// current GitHub connection.
    #[error(
        "Could not find the GitHub repository {repo}. If it exists, a team admin may need to grant access."
    )]
    RepoNotFound {
        /// The repository, `owner/name`.
        repo: String,
        /// What GitHub answered, when the 404 came from an HTTP answer.
        answer: Option<GitHubAnswer>,
    },

    /// The repository, or the given subpath within it, has no MANIFEST.md, so
    /// it does not look like a domain Crystalline can subscribe to. When the
    /// download the refusal is built from held a MANIFEST.md somewhere else,
    /// `candidates` names it so the caller can copy the path rather than
    /// guess it and re-learn it as folklore.
    #[error(
        "{repo} does not look like a knowledge domain: no MANIFEST.md was found {}{}",
        manifest_location(.path),
        manifest_candidates_clause(candidates, *more_candidates)
    )]
    NotADomain {
        /// The repository, `owner/name`.
        repo: String,
        /// The subpath checked within the repository, or `None` for the
        /// repository root.
        path: Option<String>,
        /// Every other MANIFEST.md this download actually holds, rendered as
        /// the subpath value a retry passes: repository-relative, shallowest
        /// first then lexical, capped at a handful. Empty when none were
        /// found, which keeps the message identical to a repository that
        /// truly has no domain in it anywhere.
        candidates: Vec<String>,
        /// How many further candidates the cap left out, `0` when the list
        /// above is everything that was found.
        more_candidates: usize,
    },

    /// GitHub could not be reached at all: DNS failure, connection refused,
    /// a TLS failure or a timeout. `cause` is the transport error's whole
    /// source chain, never the URL, so it holds no query string and no
    /// token.
    #[error(
        "Could not reach GitHub at {host}: {cause}. Check this server's network, proxy and TLS settings."
    )]
    Offline {
        /// The host the request went to, with its port when it has one.
        host: String,
        /// What failed, for example `dns error: failed to lookup address`.
        cause: String,
    },

    /// A share was attempted while conflicts from a previous pull are still
    /// unresolved. Every proposal must be mergeable at creation, so sharing
    /// refuses until the conflicts are settled.
    #[error(
        "{} before sharing; use resolve_conflict, then try again.",
        conflicts_pending_clause(*count)
    )]
    ConflictsPending {
        /// How many conflicts are outstanding.
        count: usize,
    },

    /// A withdraw named a proposal number that is not among this domain's
    /// open or declined proposals: never registered, already withdrawn, or
    /// merged (and so already moved to history, not withdrawable).
    #[error("no open or declined proposal #{number} found for this domain")]
    ProposalNotFound {
        /// The proposal number that was not found.
        number: u64,
    },

    /// A withdraw with no proposal number found no single open proposal to
    /// act on: none is open, or (only possible in pre-living-proposal state)
    /// several are. Lists every candidate so the caller can retry naming one.
    #[error(
        "no single proposal to withdraw; pass a proposal number. Open: {}; declined: {}",
        join_numbers(open),
        join_numbers(declined)
    )]
    NoWithdrawTarget {
        /// The numbers of every open proposal this domain records.
        open: Vec<u64>,
        /// The numbers of every declined proposal this domain records.
        declined: Vec<u64>,
    },

    /// A resolve named a path with no recorded conflict for this domain.
    /// Names every currently open conflict path so the caller can retry with
    /// one that actually exists.
    #[error(
        "no conflict recorded for {path}; open conflicts: {}",
        if open.is_empty() { "none".to_string() } else { open.join(", ") }
    )]
    ConflictNotFound {
        /// The path that was requested.
        path: String,
        /// Every path with a currently open conflict.
        open: Vec<String>,
    },

    /// The recorded base commit is no longer reachable upstream, for example
    /// because the repository history was rewritten. Recovers automatically:
    /// the next pull re-baselines by fetching head and treating locally
    /// differing files as new local changes.
    #[error("The repository history changed underneath this domain; re-baselining automatically.")]
    BaseUnavailable,

    /// A stack operation was attempted against a provider that does not serve
    /// stacked pull requests. Every provider answers this by default: only a
    /// forge that actually stacks proposals overrides the stack verbs.
    #[error(
        "This forge does not serve stacked pull requests; shares use a single living proposal instead."
    )]
    StacksUnsupported,

    /// A teaching refusal: the caller asked for something the current state
    /// cannot honor, and the message names the way out (which proposal numbers
    /// are actually open, what to withdraw or merge first, what to pull
    /// before retrying). The caller's own request is at fault, never this
    /// machine and never the saved state, so the message travels with no
    /// prefix of any kind and every mapper classes this on the caller-fault
    /// side: a wrong proposal number must not read as a corrupt origin or as a
    /// server error, or the guidance is buried under a verdict that
    /// contradicts it.
    #[error("{0}")]
    Refused(String),

    /// The branch moved between this share's pull and its push: the forge
    /// refused a commit whose parent is no longer the head. Raised only by a
    /// direct share; `ops` pulls once more and retries once before it answers
    /// `BranchMoved`.
    #[error(
        "the branch {branch} moved while this share was prepared; run update_domain and share again"
    )]
    NotFastForward {
        /// The branch that moved.
        branch: String,
    },

    /// The branch's rules do not accept a direct commit. `message` is the
    /// forge's own sentence naming the rule.
    #[error("{}", branch_protected_guidance(branch, message))]
    BranchProtected {
        /// The branch the rule guards.
        branch: String,
        /// The forge's sentence, verbatim.
        message: String,
    },

    /// The GitHub API answered in a shape this client did not expect, with no
    /// more specific variant to map it to.
    #[error(
        "GitHub returned an unexpected answer (status {status}): {message}{}",
        request_id_clause(request_id.as_deref())
    )]
    Api {
        /// The HTTP status code.
        status: u16,
        /// The response body, or a short description of it.
        message: String,
        /// GitHub's `x-github-request-id`, when the answer carried one.
        request_id: Option<String>,
    },

    /// A filesystem error while reading or writing origin state, a base
    /// snapshot or a working-tree file.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// A working-tree file or folder could not be read, written, removed or
    /// listed. It names the path, so a failed share or pull says which file
    /// stopped it. Raw `Io` stays for state and base-snapshot IO, which has
    /// no file of the user's to name.
    #[error("{}", working_tree_message(path, source))]
    WorkingTree {
        /// The file or folder, relative to the domain root where the caller
        /// knows it, otherwise the path as the operating system gave it.
        path: String,
        /// The operating system's error.
        source: std::io::Error,
    },

    /// An on-disk origin state file could not be parsed: corrupt content or
    /// an unexpected shape. A plain read or write failure is `Io`, not this.
    #[error("the origin state is corrupt: {0}")]
    State(String),

    /// The saved GitHub credential, in the OS keychain or the local token
    /// file, could not be read, written or deleted: a credential backend
    /// refusing the operation (locked, revoked permissions, no backend
    /// available at all) or a token file whose content is not valid JSON.
    /// A plain filesystem error opening or creating the token file itself
    /// is `Io`, not this.
    #[error(
        "The saved GitHub sign-in could not be read or written: {detail}. Use configure to sign in again."
    )]
    Credential {
        /// A short, human-readable description of what went wrong.
        detail: String,
    },

    /// The saved sign-in to a Crystalline server (`crystalline connect <url>`)
    /// could not be read, written or deleted: the keychain refused, or the
    /// fallback file is not valid JSON. Its own variant because
    /// [`RemoteError::Credential`]'s sentence names GitHub and tells the reader
    /// to use configure, and neither is true here.
    #[error(
        "The saved sign-in to a Crystalline server could not be read or written: {detail}. Run crystalline connect <url> again."
    )]
    ServerCredential {
        /// A short, human-readable description of what went wrong.
        detail: String,
    },

    /// The GitHub App's private key or client id could not be used to sign:
    /// the PEM is not an RSA key, or signing failed. The text names the
    /// problem and never carries key bytes.
    #[error(
        "The GitHub App credential is unusable: {0}. Check the private key and client id of the App."
    )]
    AppCredential(String),

    /// The GitHub App is configured, but not installed on the repository (or
    /// the installation does not grant it). Never answered with the instance
    /// credential instead: the install url is the way out.
    #[error(
        "the GitHub App is not installed on {repo}: install it at {install_url}, then try again"
    )]
    AppNotInstalled {
        /// The repository, `owner/name`.
        repo: String,
        /// Where an owner of the repository installs the App.
        install_url: String,
    },

    /// GitHub answered 404 for an endpoint that always exists on a GitHub
    /// that supports GitHub Apps: an Enterprise Server too old for it, or a
    /// server that is not GitHub. `ghes_version` is the
    /// `X-GitHub-Enterprise-Version` header when the server sent one.
    #[error(
        "This GitHub server does not offer {endpoint}{}. The GitHub App needs a GitHub Enterprise Server version that GitHub still supports; ask the server's administrator to upgrade, or check github.api_url.",
        ghes_version_clause(ghes_version.as_deref())
    )]
    EndpointMissing {
        /// The request that found no endpoint, `METHOD /path`.
        endpoint: String,
        /// The Enterprise Server version, when the server named one.
        ghes_version: Option<String>,
    },

    /// The instance keeps its secrets sealed in the database, and this
    /// process has no vault to reach them: it runs without the secret key or
    /// is not the active instance. Never answered by falling back to the
    /// keychain or a file.
    #[error(
        "The secrets of this instance are sealed in the database and this process cannot reach them. Run the command on the active instance, or set CRYSTALLINE_SECRET_KEY."
    )]
    VaultUnavailable,

    /// A change to a sealed secret was refused because the row was sealed
    /// with another key than the one this process holds. The row is kept as
    /// it is: never overwritten, never deleted.
    #[error(
        "The secret {name} is sealed with key {row_key_id}, but this process holds key {key_id}. The secret is kept as it is. Set CRYSTALLINE_SECRET_KEY to the key it was sealed with."
    )]
    VaultKeyMismatch {
        /// The row name.
        name: String,
        /// The key id the row was sealed with.
        row_key_id: String,
        /// The key id of the key this process holds.
        key_id: String,
    },
}

/// What GitHub said in an error answer: the status, GitHub's own message and
/// the `x-github-request-id` that GitHub support asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubAnswer {
    /// The HTTP status code.
    pub status: u16,
    /// GitHub's `message`, or a short piece of the body.
    pub message: String,
    /// GitHub's `x-github-request-id`, when the answer carried one.
    pub request_id: Option<String>,
}

/// The ` (GitHub request id X)` clause of [`RemoteError::Api`], empty when
/// GitHub sent none.
fn request_id_clause(request_id: Option<&str>) -> String {
    request_id
        .map(|id| format!(" (GitHub request id {id})"))
        .unwrap_or_default()
}

/// The ` (GitHub Enterprise Server x.y.z)` clause of
/// [`RemoteError::EndpointMissing`], empty when no version was sent.
fn ghes_version_clause(version: Option<&str>) -> String {
    version
        .map(|v| format!(" (GitHub Enterprise Server {v})"))
        .unwrap_or_default()
}

impl RemoteError {
    /// A working-tree failure that names `path`. Use it wherever the share or
    /// pull path touches a file of the user's, so the message says which one.
    pub fn working_tree(path: impl Into<String>, source: std::io::Error) -> Self {
        RemoteError::WorkingTree {
            path: path.into(),
            source,
        }
    }

    /// GitHub could not be reached at `host`, because of `cause`.
    pub fn offline(host: impl Into<String>, cause: impl Into<String>) -> Self {
        RemoteError::Offline {
            host: host.into(),
            cause: cause.into(),
        }
    }

    /// An expired or revoked connection with no HTTP answer behind it.
    pub fn auth_expired() -> Self {
        RemoteError::AuthExpired { answer: None }
    }

    /// A plain [`RemoteError::Api`] with no GitHub request id: this client's
    /// own word for an answer it could not use, or a test double.
    pub fn api(status: u16, message: impl Into<String>) -> Self {
        RemoteError::Api {
            status,
            message: message.into(),
            request_id: None,
        }
    }

    /// What GitHub answered, for the variants built from an error answer.
    pub fn github_answer(&self) -> Option<&GitHubAnswer> {
        match self {
            RemoteError::AuthExpired { answer }
            | RemoteError::RateLimited { answer, .. }
            | RemoteError::RepoNotFound { answer, .. } => answer.as_ref(),
            _ => None,
        }
    }

    /// Whether a later try may succeed with nobody acting: the network, a
    /// rate limit, a server fault or a sign-in a reconnect restores. A branch
    /// cleanup retries a temporary failure quietly on the next sync and stops
    /// deleting after a permanent one (a branch rule, a missing right).
    pub fn is_temporary(&self) -> bool {
        match self {
            RemoteError::Offline { .. }
            | RemoteError::RateLimited { .. }
            | RemoteError::AuthExpired { .. }
            | RemoteError::NotConnected
            | RemoteError::AuthPending => true,
            RemoteError::Api { status, .. } => *status >= 500 || *status == 429,
            RemoteError::NotEnabled
            | RemoteError::SsoAuthorizationRequired { .. }
            | RemoteError::OauthAppRestricted { .. }
            | RemoteError::RepoNotFound { .. }
            | RemoteError::UserNotFound { .. }
            | RemoteError::NotADomain { .. }
            | RemoteError::ConflictsPending { .. }
            | RemoteError::ProposalNotFound { .. }
            | RemoteError::NoWithdrawTarget { .. }
            | RemoteError::ConflictNotFound { .. }
            | RemoteError::BaseUnavailable
            | RemoteError::StacksUnsupported
            | RemoteError::Refused(_)
            | RemoteError::NotFastForward { .. }
            | RemoteError::BranchProtected { .. }
            | RemoteError::Io(_)
            | RemoteError::WorkingTree { .. }
            | RemoteError::State(_)
            | RemoteError::Credential { .. }
            | RemoteError::ServerCredential { .. }
            | RemoteError::AppCredential(_)
            | RemoteError::AppNotInstalled { .. }
            | RemoteError::EndpointMissing { .. }
            | RemoteError::VaultUnavailable
            | RemoteError::VaultKeyMismatch { .. } => false,
        }
    }
}

/// The Windows error `ERROR_REPARSE_POINT_ENCOUNTERED`: a link or a
/// redirected folder that a file operation was told not to go through.
const ERROR_REPARSE_POINT_ENCOUNTERED: i32 = 4395;

/// Whether `err` is Windows error 4395. The number is checked on every
/// platform so the mapping can be tested everywhere; no other system uses it
/// as an errno.
pub fn is_reparse_point_error(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(ERROR_REPARSE_POINT_ENCOUNTERED)
}

/// The sentence for a failed working-tree operation on `path`.
fn working_tree_message(path: &str, source: &std::io::Error) -> String {
    if is_reparse_point_error(source) {
        format!(
            "'{path}' is a link or a redirected folder that Crystalline cannot go through. Replace the link with a real folder that holds the same files, then try again."
        )
    } else {
        format!("'{path}' could not be read or changed: {source}.")
    }
}

/// The sentence a caller is given when a branch rule refused a direct
/// commit: what the forge said, and the way out, a proposal of the same
/// changes. Never a change to the MANIFEST: the policy is the team's.
///
/// Lives here rather than beside each surface that renders it, so the
/// [`RemoteError::BranchProtected`] display and every receipt carrying a
/// `guidance` field say the same thing word for word.
pub fn branch_protected_guidance(branch: &str, message: &str) -> String {
    format!(
        "The branch {branch} does not accept direct commits from you ({message}). Share the same changes as a proposal instead: share_changes with as_proposal: true (crystalline origin share --proposal)."
    )
}

/// The guidance of a refused direct commit when no proposal can be offered:
/// only another person's proposal is open on the domain, and no share goes
/// into it (see `ProposeOutcome::BranchProtected::offers_proposal`). Every
/// surface shows it as given.
pub fn branch_protected_blocked_guidance(branch: &str, message: &str) -> String {
    format!(
        "The branch {branch} does not accept direct commits from you ({message}). Another person's proposal is open on this domain, so share again once it is merged or closed."
    )
}

/// The line a share receipt carries when the branch refused its direct
/// commit and the same commit opened a proposal.
pub fn fell_back_line(branch: &str) -> String {
    format!(
        "The branch {branch} does not accept direct commits from you, so this share opened a proposal."
    )
}

/// The line a share receipt carries when a direct commit landed after a
/// recorded refusal.
pub fn direct_works_again_line(branch: &str) -> String {
    format!("Direct commits to {branch} work for you now.")
}

/// The status line while a refusal is recorded.
pub fn direct_refused_line(branch: &str) -> String {
    format!("Direct commits to {branch} are refused for you, so your shares go as proposals.")
}

/// What a share preview says while a refusal is recorded and the share would
/// try the direct commit again. Whole sentences, so every surface shows it as
/// given.
pub const PREVIEW_FALLS_BACK: &str =
    "This share tries a direct commit first. If the branch refuses it again, it opens a proposal.";

/// What a share preview says when the share goes into the acting login's
/// open proposal instead of a direct commit. A whole sentence, like
/// [`PREVIEW_FALLS_BACK`].
pub fn preview_proposal_open_note(number: u64) -> String {
    format!("This share opens a proposal because your proposal #{number} is still open.")
}

/// The sentence a share gets when the account cannot write the repository
/// at all: GitHub refused the blob or the commit before any branch moved.
pub fn no_write_access_guidance(repo: &str) -> String {
    format!(
        "Your GitHub account cannot write to {repo}, so neither a direct commit nor a proposal can be made. Ask the repository's admins for write access."
    )
}

/// The sentence a caller is given when a direct share gave up because the
/// branch moved a second time, after the retry's pull had already caught up
/// with the first move.
///
/// Deliberately not [`RemoteError::NotFastForward`]'s own text: that one is
/// raised on the first refusal, which the share answers by pulling and
/// retrying, and this one is what a person reads once the retry lost the
/// race too ("moved again").
pub fn branch_moved_guidance(branch: &str) -> String {
    format!(
        "the branch {branch} moved again while this share was prepared; run update_domain and share again"
    )
}

/// Renders where a MANIFEST.md was expected, for the `NotADomain` message.
fn manifest_location(path: &Option<String>) -> String {
    match path {
        Some(p) => format!("at {p}"),
        None => "at the repository root".to_string(),
    }
}

/// Renders the `NotADomain` suggestion clause: empty when nothing else was
/// found, so the message reads exactly as it always did for a repository with
/// no domain in it anywhere. Otherwise names every MANIFEST.md the download
/// actually held and the subpath value a retry passes for each, so the
/// caller copies a fact instead of guessing one.
fn manifest_candidates_clause(candidates: &[String], more: usize) -> String {
    if candidates.is_empty() {
        return String::new();
    }
    let manifests: Vec<String> = candidates
        .iter()
        .map(|c| format!("{c}/MANIFEST.md"))
        .collect();
    let found = if more > 0 {
        format!("{}, and {more} more", manifests.join(", "))
    } else {
        join_with(&manifests, "and")
    };
    let pass = join_with(candidates, "or");
    // The value has to be named as what it is passed as. "pass memory" reads
    // like an instruction to pass something called memory somewhere; the
    // subpath is the `path` parameter, and saying so is the difference between
    // a fact to copy and a guess to make.
    format!(". Found MANIFEST.md at {found}; pass {pass} as the path.")
}

/// Joins a list in natural language with `conj` ("and" or "or") before the
/// last item: one item alone, `"a {conj} b"` for two, `"a, b, {conj} c"` for
/// three or more.
fn join_with(items: &[String], conj: &str) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} {conj} {second}"),
        [init @ .., last] => format!("{}, {conj} {last}", init.join(", ")),
    }
}

/// Renders a proposal-number list for the `NoWithdrawTarget` message:
/// `"none"` for an empty list, `"#3, #7"` otherwise.
fn join_numbers(numbers: &[u64]) -> String {
    if numbers.is_empty() {
        "none".to_string()
    } else {
        numbers
            .iter()
            .map(|n| format!("#{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The leading clause of the `ConflictsPending` message, singular or plural
/// depending on `count`: `"1 conflict needs to be settled"` or `"N conflicts
/// need to be settled"`.
fn conflicts_pending_clause(count: usize) -> String {
    if count == 1 {
        "1 conflict needs to be settled".to_string()
    } else {
        format!("{count} conflicts need to be settled")
    }
}

/// The sentence of [`RemoteError::RateLimited`]: when to try again, in
/// whole seconds, or "in a few minutes" when GitHub named no time.
fn rate_limited_text(reset: Option<&crystalline_core::time::Stamp>) -> String {
    let when = reset
        .and_then(|reset| crystalline_core::time::Stamp::from_unix(reset.unix_seconds(), 0))
        .map_or_else(
            || "in a few minutes".to_string(),
            |reset| format!("after {}", reset.display_utc()),
        );
    format!("GitHub is rate limiting this server. Nothing is lost. Try again {when}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_enabled_message_is_actionable() {
        assert_eq!(
            RemoteError::NotEnabled.to_string(),
            "GitHub collaboration is not enabled. Set github.enabled to true with the configure tool or crystalline config set github.enabled true."
        );
    }

    /// A refusal renders bare. The whole point of the variant is that the
    /// teaching text reaches the caller with nothing in front of it: a
    /// framing clause like "the origin state is corrupt" would blame this
    /// machine for what the request asked for, and the reader would stop
    /// at the verdict instead of following the way out.
    #[test]
    fn refused_renders_its_message_with_no_prefix() {
        let text = "proposal #9 is not an open layer of this domain; open layers: #3 (layer 1)";
        assert_eq!(RemoteError::Refused(text.to_string()).to_string(), text);
    }

    /// A branch rule refusing a direct commit has to name three things: the
    /// branch, the forge's own sentence for the rule and what to do instead.
    /// The way out is a proposal of the same changes, never a change to the
    /// MANIFEST: the policy is the team's.
    #[test]
    fn branch_protected_names_the_branch_the_rule_and_the_way_out() {
        let text = RemoteError::BranchProtected {
            branch: "main".to_string(),
            message: "Changes must be made through a pull request.".to_string(),
        }
        .to_string();
        assert_eq!(
            text,
            "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Share the same changes as a proposal instead: share_changes with as_proposal: true (crystalline origin share --proposal)."
        );
        assert!(!text.contains("MANIFEST"), "{text}");
    }

    #[test]
    fn the_fallback_texts_name_the_branch_and_the_repository() {
        assert_eq!(
            fell_back_line("main"),
            "The branch main does not accept direct commits from you, so this share opened a proposal."
        );
        assert_eq!(
            direct_works_again_line("main"),
            "Direct commits to main work for you now."
        );
        assert_eq!(
            direct_refused_line("main"),
            "Direct commits to main are refused for you, so your shares go as proposals."
        );
        assert_eq!(
            PREVIEW_FALLS_BACK,
            "This share tries a direct commit first. If the branch refuses it again, it opens a proposal."
        );
        assert_eq!(
            preview_proposal_open_note(4),
            "This share opens a proposal because your proposal #4 is still open."
        );
        assert_eq!(
            no_write_access_guidance("acme/kb"),
            "Your GitHub account cannot write to acme/kb, so neither a direct commit nor a proposal can be made. Ask the repository's admins for write access."
        );
    }

    /// The two guidance sentences are one move apart: the error a refused
    /// push raises says the branch moved, the guidance a given-up share
    /// carries says it moved again - after the retry's own pull.
    #[test]
    fn branch_moved_guidance_names_the_second_move() {
        let guidance = branch_moved_guidance("main");
        assert!(guidance.contains("moved again while"), "{guidance}");
        assert!(guidance.contains("share again"), "{guidance}");
        let first = RemoteError::NotFastForward {
            branch: "main".to_string(),
        }
        .to_string();
        assert!(
            first.contains("moved while this share was prepared"),
            "{first}"
        );
        assert!(!first.contains("moved again"), "{first}");
    }

    #[test]
    fn not_connected_message_points_to_the_device_flow() {
        assert_eq!(
            RemoteError::NotConnected.to_string(),
            "Not connected to GitHub yet. Use configure to connect - you will get a short code to confirm at github.com/login/device."
        );
    }

    #[test]
    fn auth_pending_message_is_actionable() {
        assert_eq!(
            RemoteError::AuthPending.to_string(),
            "Sign-in is waiting for confirmation: enter the code at github.com/login/device, then check again."
        );
    }

    #[test]
    fn auth_expired_message_is_actionable() {
        assert_eq!(
            RemoteError::auth_expired().to_string(),
            "The GitHub connection has expired or was revoked. Use configure to sign in again."
        );
    }

    #[test]
    fn offline_message_names_the_host_and_the_cause() {
        assert_eq!(
            RemoteError::offline("api.github.com", "connection refused").to_string(),
            "Could not reach GitHub at api.github.com: connection refused. Check this server's network, proxy and TLS settings."
        );
    }

    #[test]
    fn an_api_error_names_github_s_request_id_when_it_has_one() {
        let plain = RemoteError::api(422, "Validation Failed");
        assert_eq!(
            plain.to_string(),
            "GitHub returned an unexpected answer (status 422): Validation Failed"
        );
        let traced = RemoteError::Api {
            status: 422,
            message: "Validation Failed".to_string(),
            request_id: Some("AAAA:1".to_string()),
        };
        assert_eq!(
            traced.to_string(),
            "GitHub returned an unexpected answer (status 422): Validation Failed (GitHub request id AAAA:1)"
        );
    }

    #[test]
    fn rate_limited_message_says_when_to_try_again() {
        let err = RemoteError::RateLimited {
            reset: None,
            answer: None,
        };
        assert_eq!(
            err.to_string(),
            "GitHub is rate limiting this server. Nothing is lost. Try again in a few minutes."
        );
        let reset = crystalline_core::time::Stamp::from_unix(1_797_084_300, 250_000_000).unwrap();
        let err = RemoteError::RateLimited {
            reset: Some(reset),
            answer: None,
        };
        assert_eq!(
            err.to_string(),
            "GitHub is rate limiting this server. Nothing is lost. Try again after 2026-12-12 14:05:00 UTC."
        );
    }

    #[test]
    fn rate_limited_carries_an_optional_reset_time() {
        let reset = crystalline_core::time::now();
        let err = RemoteError::RateLimited {
            reset: Some(reset),
            answer: None,
        };
        match err {
            RemoteError::RateLimited { reset: got, .. } => assert_eq!(got, Some(reset)),
            _ => panic!("expected RateLimited"),
        }
    }

    /// The single sign-on refusal is the one 403 the person can clear alone,
    /// so its message has to carry the org, the exact url and the two things
    /// that are NOT the fix: no collaborator change, no reconnect.
    #[test]
    fn sso_authorization_required_names_the_org_the_url_and_what_is_not_needed() {
        let err = RemoteError::SsoAuthorizationRequired {
            org: "acme".to_string(),
            url: "https://github.com/orgs/acme/sso?authorization_request=abc".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "GitHub requires single sign-on for the acme organization before this token can reach it. Authorize the Crystalline app for acme: open https://github.com/orgs/acme/sso?authorization_request=abc, sign in through your identity provider, then retry. No collaborator change and no reconnect is needed."
        );
    }

    /// The OAuth App restriction is the one 403 somebody ELSE has to clear,
    /// so the message names the owner's page and the person's own request
    /// path rather than any retry-and-hope instruction.
    #[test]
    fn oauth_app_restricted_names_both_the_owner_page_and_the_request_path() {
        let err = RemoteError::OauthAppRestricted {
            org: "acme".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "The acme organization restricts third-party OAuth apps and has not approved Crystalline yet. Ask an organization owner to approve it under the organization's Settings > Third-party access > OAuth app policy, or request it yourself under GitHub > Settings > Applications > Authorized OAuth Apps > Crystalline (Request next to acme); then retry."
        );
    }

    #[test]
    fn repo_not_found_names_the_repo_and_hints_at_access() {
        let err = RemoteError::RepoNotFound {
            repo: "acme/brand-knowledge".to_string(),
            answer: None,
        };
        let msg = err.to_string();
        assert!(msg.contains("acme/brand-knowledge"), "{msg}");
        assert!(msg.contains("team admin"), "{msg}");
    }

    #[test]
    fn not_a_domain_mentions_the_subpath_when_present() {
        let err = RemoteError::NotADomain {
            repo: "acme/brand-knowledge".to_string(),
            path: Some("knowledge".to_string()),
            candidates: vec![],
            more_candidates: 0,
        };
        let msg = err.to_string();
        assert!(msg.contains("acme/brand-knowledge"), "{msg}");
        assert!(msg.contains("at knowledge"), "{msg}");
        assert!(msg.contains("MANIFEST.md"), "{msg}");
    }

    #[test]
    fn not_a_domain_mentions_the_repository_root_when_path_absent() {
        let err = RemoteError::NotADomain {
            repo: "acme/brand-knowledge".to_string(),
            path: None,
            candidates: vec![],
            more_candidates: 0,
        };
        assert!(err.to_string().contains("at the repository root"));
    }

    /// A repository whose only manifest sits one folder down: the refusal
    /// names it, and the value it names is exactly what a retry passes as
    /// the subpath - copied, not translated.
    #[test]
    fn not_a_domain_names_a_manifest_found_one_folder_down() {
        let err = RemoteError::NotADomain {
            repo: "atlas-dev/harbor-knowledge".to_string(),
            path: None,
            candidates: vec!["memory".to_string()],
            more_candidates: 0,
        };
        let msg = err.to_string();
        assert!(
            msg.contains("no MANIFEST.md was found at the repository root"),
            "{msg}"
        );
        assert!(msg.contains("memory/MANIFEST.md"), "{msg}");
        assert!(msg.contains("pass memory"), "{msg}");
    }

    /// Two depths: both are listed, shallowest first, so the caller sees the
    /// more likely one named first without having to compare depths itself.
    #[test]
    fn not_a_domain_lists_manifests_at_two_depths_shallowest_first() {
        let err = RemoteError::NotADomain {
            repo: "acme/brand-knowledge".to_string(),
            path: None,
            candidates: vec!["memory".to_string(), "archive/notes".to_string()],
            more_candidates: 0,
        };
        let msg = err.to_string();
        let memory_at = msg.find("memory/MANIFEST.md").expect(&msg);
        let archive_at = msg.find("archive/notes/MANIFEST.md").expect(&msg);
        assert!(memory_at < archive_at, "{msg}");
        assert!(msg.contains("pass memory or archive/notes"), "{msg}");
    }

    /// No MANIFEST.md anywhere in what was downloaded: the message is
    /// unchanged from before this feature existed, which is now true and
    /// complete rather than a guess about what else might be there.
    #[test]
    fn not_a_domain_keeps_todays_wording_when_nothing_else_was_found() {
        let err = RemoteError::NotADomain {
            repo: "acme/brand-knowledge".to_string(),
            path: None,
            candidates: vec![],
            more_candidates: 0,
        };
        assert_eq!(
            err.to_string(),
            "acme/brand-knowledge does not look like a knowledge domain: no MANIFEST.md was found at the repository root"
        );
    }

    /// Asked for at a subpath that itself has no manifest, while one exists
    /// nested under that same subpath: the candidate names the OTHER path,
    /// composed with the requested subpath folded back in, since that is
    /// what a retry must pass from the repository root.
    #[test]
    fn not_a_domain_names_a_manifest_found_elsewhere_under_the_requested_subpath() {
        let err = RemoteError::NotADomain {
            repo: "acme/brand-knowledge".to_string(),
            path: Some("wrong".to_string()),
            candidates: vec!["wrong/memory".to_string()],
            more_candidates: 0,
        };
        let msg = err.to_string();
        assert!(msg.contains("no MANIFEST.md was found at wrong"), "{msg}");
        assert!(msg.contains("wrong/memory/MANIFEST.md"), "{msg}");
        assert!(msg.contains("pass wrong/memory"), "{msg}");
    }

    /// The cap: more candidates exist than the message lists, and it says
    /// so rather than pretending the list is exhaustive.
    #[test]
    fn not_a_domain_says_how_many_more_candidates_the_cap_left_out() {
        let err = RemoteError::NotADomain {
            repo: "acme/brand-knowledge".to_string(),
            path: None,
            candidates: vec![
                "a".to_string(),
                "b".to_string(),
                "c".to_string(),
                "d".to_string(),
                "e".to_string(),
            ],
            more_candidates: 3,
        };
        let msg = err.to_string();
        assert!(msg.contains("a/MANIFEST.md"), "{msg}");
        assert!(msg.contains("e/MANIFEST.md"), "{msg}");
        assert!(msg.contains("3 more"), "{msg}");
    }

    #[test]
    fn conflicts_pending_carries_the_count() {
        let err = RemoteError::ConflictsPending { count: 3 };
        let msg = err.to_string();
        assert!(msg.contains('3'), "{msg}");
        assert!(msg.contains("resolve_conflict"), "{msg}");
    }

    #[test]
    fn conflicts_pending_uses_singular_wording_for_one() {
        assert_eq!(
            RemoteError::ConflictsPending { count: 1 }.to_string(),
            "1 conflict needs to be settled before sharing; use resolve_conflict, then try again."
        );
    }

    #[test]
    fn conflicts_pending_uses_plural_wording_for_more_than_one() {
        assert_eq!(
            RemoteError::ConflictsPending { count: 2 }.to_string(),
            "2 conflicts need to be settled before sharing; use resolve_conflict, then try again."
        );
    }

    #[test]
    fn proposal_not_found_names_the_number() {
        let err = RemoteError::ProposalNotFound { number: 7 };
        let msg = err.to_string();
        assert!(msg.contains('7'), "{msg}");
        assert!(msg.contains("proposal"), "{msg}");
    }

    #[test]
    fn no_withdraw_target_reports_none_when_nothing_is_open_or_declined() {
        let err = RemoteError::NoWithdrawTarget {
            open: vec![],
            declined: vec![],
        };
        let msg = err.to_string();
        assert!(msg.contains("pass a proposal number"), "{msg}");
        assert!(msg.contains("Open: none"), "{msg}");
        assert!(msg.contains("declined: none"), "{msg}");
    }

    #[test]
    fn no_withdraw_target_lists_every_candidate_number() {
        let err = RemoteError::NoWithdrawTarget {
            open: vec![3, 7],
            declined: vec![1],
        };
        let msg = err.to_string();
        assert!(msg.contains("Open: #3, #7"), "{msg}");
        assert!(msg.contains("declined: #1"), "{msg}");
    }

    #[test]
    fn conflict_not_found_names_the_path_and_lists_open_conflicts() {
        let err = RemoteError::ConflictNotFound {
            path: "notes/missing.md".to_string(),
            open: vec!["notes/a.md".to_string(), "notes/b.md".to_string()],
        };
        let msg = err.to_string();
        assert!(msg.contains("notes/missing.md"), "{msg}");
        assert!(msg.contains("notes/a.md"), "{msg}");
        assert!(msg.contains("notes/b.md"), "{msg}");
    }

    #[test]
    fn conflict_not_found_reports_none_when_no_conflicts_are_open() {
        let err = RemoteError::ConflictNotFound {
            path: "notes/missing.md".to_string(),
            open: vec![],
        };
        assert!(err.to_string().contains("none"));
    }

    #[test]
    fn base_unavailable_mentions_re_baselining() {
        assert!(
            RemoteError::BaseUnavailable
                .to_string()
                .contains("re-baselining")
        );
    }

    #[test]
    fn stacks_unsupported_says_what_happens_instead() {
        assert_eq!(
            RemoteError::StacksUnsupported.to_string(),
            "This forge does not serve stacked pull requests; shares use a single living proposal instead."
        );
    }

    #[test]
    fn api_error_carries_status_and_message() {
        let err = RemoteError::api(502, "bad gateway".to_string());
        let msg = err.to_string();
        assert!(msg.contains("502"), "{msg}");
        assert!(msg.contains("bad gateway"), "{msg}");
    }

    #[test]
    fn io_error_converts_via_from() {
        let io_err = std::io::Error::other("disk full");
        let err: RemoteError = io_err.into();
        assert!(matches!(err, RemoteError::Io(_)));
        assert!(err.to_string().contains("disk full"));
    }

    #[test]
    fn state_error_carries_its_message() {
        let err = RemoteError::State("unexpected version 3".to_string());
        assert!(err.to_string().contains("unexpected version 3"));
    }

    #[test]
    fn credential_error_carries_its_detail_and_points_to_signing_in_again() {
        let err = RemoteError::Credential {
            detail: "the keychain is locked".to_string(),
        };
        let msg = err.to_string();
        assert!(msg.contains("the keychain is locked"), "{msg}");
        assert!(msg.contains("configure to sign in again"), "{msg}");
    }

    #[test]
    fn no_style_lint_violations_in_messages() {
        // A cheap in-process guard mirroring scripts/style-lint.sh: no em
        // dash and no en dash in any rendered message.
        let em_dash = '\u{2014}';
        let en_dash = '\u{2013}';
        let samples = [
            RemoteError::NotEnabled.to_string(),
            RemoteError::NotConnected.to_string(),
            RemoteError::AuthPending.to_string(),
            RemoteError::auth_expired().to_string(),
            RemoteError::offline("api.github.com", "connection refused").to_string(),
            RemoteError::RateLimited {
                reset: None,
                answer: None,
            }
            .to_string(),
            RemoteError::SsoAuthorizationRequired {
                org: "acme".to_string(),
                url: "https://github.com/orgs/acme/sso".to_string(),
            }
            .to_string(),
            RemoteError::OauthAppRestricted {
                org: "acme".to_string(),
            }
            .to_string(),
            RemoteError::RepoNotFound {
                repo: "acme/brand-knowledge".to_string(),
                answer: None,
            }
            .to_string(),
            RemoteError::NotADomain {
                repo: "acme/brand-knowledge".to_string(),
                path: Some("knowledge".to_string()),
                candidates: vec!["knowledge/memory".to_string(), "archive/notes".to_string()],
                more_candidates: 2,
            }
            .to_string(),
            RemoteError::ConflictsPending { count: 1 }.to_string(),
            RemoteError::ProposalNotFound { number: 1 }.to_string(),
            RemoteError::NoWithdrawTarget {
                open: vec![3],
                declined: vec![],
            }
            .to_string(),
            RemoteError::ConflictNotFound {
                path: "notes/a.md".to_string(),
                open: vec!["notes/b.md".to_string()],
            }
            .to_string(),
            RemoteError::BaseUnavailable.to_string(),
            RemoteError::StacksUnsupported.to_string(),
            RemoteError::Refused("withdraw the proposal and share again".to_string()).to_string(),
            RemoteError::api(500, "boom".to_string()).to_string(),
            RemoteError::State("bad".to_string()).to_string(),
            RemoteError::Credential {
                detail: "boom".to_string(),
            }
            .to_string(),
            RemoteError::AppNotInstalled {
                repo: "acme/knowledge".to_string(),
                install_url: "https://github.com/apps/acme/installations/new".to_string(),
            }
            .to_string(),
            RemoteError::UserNotFound {
                repo: "acme/knowledge".to_string(),
                login: "octocat".to_string(),
            }
            .to_string(),
            RemoteError::EndpointMissing {
                endpoint: "GET /app".to_string(),
                ghes_version: Some("3.14.2".to_string()),
            }
            .to_string(),
            RemoteError::EndpointMissing {
                endpoint: "GET /app".to_string(),
                ghes_version: None,
            }
            .to_string(),
        ];
        for msg in samples {
            assert!(!msg.contains(em_dash), "{msg}");
            assert!(!msg.contains(en_dash), "{msg}");
        }
    }

    #[test]
    fn a_delete_error_is_temporary_only_when_a_later_try_can_succeed() {
        let api = |status| RemoteError::api(status, "x".to_string());
        for temporary in [
            RemoteError::offline("api.github.com", "connection refused"),
            RemoteError::RateLimited {
                reset: None,
                answer: None,
            },
            RemoteError::auth_expired(),
            RemoteError::NotConnected,
            RemoteError::AuthPending,
            api(500),
            api(502),
            api(503),
            api(429),
        ] {
            assert!(temporary.is_temporary(), "{temporary:?}");
        }
        for permanent in [
            api(403),
            api(404),
            api(409),
            api(422),
            RemoteError::RepoNotFound {
                repo: "team/knowledge".to_string(),
                answer: None,
            },
            RemoteError::BranchProtected {
                branch: "crystalline/share-1".to_string(),
                message: "rule".to_string(),
            },
            RemoteError::SsoAuthorizationRequired {
                org: "team".to_string(),
                url: "https://github.com/orgs/team/sso".to_string(),
            },
            RemoteError::OauthAppRestricted {
                org: "team".to_string(),
            },
            RemoteError::Refused("no".to_string()),
            RemoteError::NotEnabled,
            RemoteError::AppNotInstalled {
                repo: "team/knowledge".to_string(),
                install_url: "https://github.com/apps/acme/installations/new".to_string(),
            },
            RemoteError::EndpointMissing {
                endpoint: "GET /app".to_string(),
                ghes_version: None,
            },
        ] {
            assert!(!permanent.is_temporary(), "{permanent:?}");
        }
    }
}

#[cfg(test)]
mod working_tree_tests {
    use super::*;

    #[test]
    fn error_4395_is_named_with_the_file_and_the_way_out() {
        let err = RemoteError::working_tree(
            "notes/a.md",
            std::io::Error::from_raw_os_error(ERROR_REPARSE_POINT_ENCOUNTERED),
        );
        assert_eq!(
            err.to_string(),
            "'notes/a.md' is a link or a redirected folder that Crystalline cannot go through. Replace the link with a real folder that holds the same files, then try again."
        );
        assert!(!err.to_string().contains("OneDrive"));
    }

    #[test]
    fn another_working_tree_error_names_the_file_and_the_os_text() {
        let err = RemoteError::working_tree(
            "notes/a.md",
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        );
        let text = err.to_string();
        assert!(
            text.contains("'notes/a.md'") && text.contains("denied"),
            "{text}"
        );
        assert!(!text.contains("link or a redirected folder"));
    }
}
