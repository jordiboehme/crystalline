//! Moving the evolve home of a domain to this server, and nothing else: the
//! steps of a takeover up to the merge, with [`HomeKey::Evolve`]. Nothing here
//! is replaced, so the move is done once the MANIFEST that names this server
//! is pulled ([`Engine::finish_evolve_home_move`]).
//!
//! A takeover changes the same file, so only one of the two starts at a time.

use super::*;

/// Why no move may start while the Reflection's own change runs.
fn takeover_runs(domain: &str) -> EngineError {
    EngineError::Refused(format!(
        "a takeover or restore of the Reflection of '{domain}' runs; wait until it is done, or cancel it, then move the evolve home"
    ))
}

fn nothing_to_move(domain: &str) -> EngineError {
    EngineError::Refused(format!(
        "no other server is the evolve home of '{domain}', so there is nothing to move"
    ))
}

/// A start whose admin saw another home than the one GitHub names now.
fn not_the_confirmed_home(domain: &str, named: Option<&str>) -> EngineError {
    let names = match named {
        Some(home) => format!("names {home} as the evolve home of '{domain}' now"),
        None => format!("names no evolve home for '{domain}' now"),
    };
    EngineError::Refused(format!(
        "MANIFEST.md on GitHub {names}; that is not what you confirmed, so nothing was started. Sync the domain, then look again"
    ))
}

impl Engine {
    /// Where the move of `domain`'s evolve home to this server stands, and
    /// whether one is offered. Asks GitHub nothing.
    ///
    /// `home` is the other server the home moves away from, `null` when there
    /// is none; `refusal` says why a move of it cannot start now. `step` is
    /// `none`, `changing_home`, `waiting_merge`, `done` or `declined`, and
    /// `null` with a `last_error` when the record cannot be read. `can_cancel`
    /// says whether [`Engine::cancel_evolve_home_move`] has something to
    /// cancel.
    pub async fn evolve_home_move_status(&self, domain: &str) -> Result<Value> {
        let entry = self.domain_entry(domain)?;
        let home = self.evolve_home_from(domain, &entry);
        let mut out = json!({
            "step": "none",
            "home": home,
            "refusal": null,
            "number": null,
            "url": null,
            "old_home": null,
            "last_error": null,
            "next_try": null,
            "can_cancel": false,
        });
        if entry.origin.is_none() || entry.is_virtual() {
            return Ok(out);
        }
        let dir = self.origin_state_dir(domain)?;
        let record = match takeover::read_move(&dir, HomeKey::Evolve) {
            Ok(record) => record,
            Err(e) => {
                out["step"] = Value::Null;
                out["last_error"] = json!(e.to_string());
                None
            }
        };
        let running = record.as_ref().is_some_and(|r| waits_for_home(&r.step));
        // Of one that runs `last_error` says what keeps it.
        if home.is_some() && !running {
            let refusal = self.evolve_home_move_allowed(domain, &dir).await.err();
            out["refusal"] = json!(refusal.map(|e| e.to_string()));
        }
        let Some(record) = record else {
            return Ok(out);
        };
        let step = match &record.step {
            Step::ChangingHome | Step::SendingHome | Step::HomeLanded => "changing_home",
            Step::WaitingMerge { number, url } => {
                out["number"] = json!(number);
                out["url"] = json!(url);
                "waiting_merge"
            }
            Step::Done if self.is_evolve_home(domain) => "done",
            Step::Declined => "declined",
            Step::Superseded { home, left_open } => {
                out["last_error"] = json!(superseded(
                    HomeKey::Evolve,
                    domain,
                    home.as_deref(),
                    *left_open
                ));
                "declined"
            }
            // The home moved on since, or a step a move does not have.
            Step::Done | Step::Restoring | Step::BackupHeld { .. } => return Ok(out),
        };
        out["step"] = json!(step);
        out["old_home"] = json!(record.old_home);
        out["can_cancel"] = json!(
            !matches!(takeover::read(&dir), Ok(Some(r)) if r.step == Step::Restoring)
                && self.can_cancel_move(domain, &record).await
        );
        if running {
            out["last_error"] = json!(self.takeovers.move_errors.lock().unwrap().get(domain));
            out["next_try"] = self.next_takeover_ask(domain, HomeKey::Evolve);
            // It goes on by itself once the reason is gone, so there is no
            // time.
            if let Err(e) = self.takeover_may_work(domain, HomeKey::Evolve).await {
                out["last_error"] = json!(e.to_string());
                out["next_try"] = Value::Null;
            }
        }
        Ok(out)
    }

    /// Whether the MANIFEST of `domain` here names this server as the evolve
    /// home.
    pub(super) fn is_evolve_home(&self, domain: &str) -> bool {
        let ContentSource::File { root } = self.read_source(domain) else {
            return false;
        };
        crystalline_core::evolve_home_at(&root)
            .is_some_and(|home| self.own_public_url().as_deref() == Some(home.as_str()))
    }

    /// The other server the evolve home of `domain` moves away from, by a move
    /// that runs or by one that could start.
    pub(super) fn evolve_home_from(&self, domain: &str, entry: &DomainEntry) -> Option<String> {
        entry.origin.as_ref()?;
        if entry.is_virtual() {
            return None;
        }
        let dir = self.origin_state_dir(domain).ok()?;
        match waiting_move(&dir, HomeKey::Evolve) {
            Some(running) => running.old_home,
            None => self.evolve_home_elsewhere(domain),
        }
    }

    /// Why no move may start on `domain` now, or nothing. Asks GitHub nothing.
    async fn evolve_home_move_allowed(&self, domain: &str, dir: &Path) -> Result<()> {
        if self.reflection_takeover_runs(dir) {
            return Err(takeover_runs(domain));
        }
        self.takeover_allowed(domain, HomeKey::Evolve).await
    }

    /// Start: make this server the evolve home of `domain`. `confirmed_home`
    /// is the home the admin saw, `actor` the admin as a share sees them, `by`
    /// their account. Answers the status once the first try is over. A step
    /// that fails is in it, and the daemon goes on with it; an error here means
    /// that nothing was started. While one runs, the answer is its status.
    pub async fn start_evolve_home_move(
        &self,
        domain: &str,
        confirmed_home: &str,
        actor: ShareActor,
        by: &str,
    ) -> Result<Value> {
        let begun = self
            .begin_evolve_move(domain, confirmed_home, actor, by)
            .await?;
        if let Some(begun) = begun {
            self.go_on_with(domain, begun).await;
        }
        self.evolve_home_move_status(domain).await
    }

    /// [`Engine::start_evolve_home_move`] for a caller that does not wait for
    /// GitHub to take the change: answers the status as soon as the first step
    /// is saved, and the rest runs on a task of its own.
    pub async fn begin_evolve_home_move(
        self: &Arc<Self>,
        domain: &str,
        confirmed_home: &str,
        actor: ShareActor,
        by: &str,
    ) -> Result<Value> {
        let begun = self
            .begin_evolve_move(domain, confirmed_home, actor, by)
            .await?;
        let status = self.evolve_home_move_status(domain).await;
        self.go_on_alone(domain, begun);
        status
    }

    /// The part of a start before its first step is saved, which refuses, and
    /// the save. `None` when there is nothing left to do.
    async fn begin_evolve_move(
        &self,
        domain: &str,
        confirmed_home: &str,
        actor: ShareActor,
        by: &str,
    ) -> Result<Option<Begun>> {
        const KEY: HomeKey = HomeKey::Evolve;
        self.domain_entry(domain)?;
        let dir = self.origin_state_dir(domain)?;
        // A restore holds the step lock for minutes.
        let step = self
            .unless_reflection_at(&dir, is_running, self.step_lock_for_start(domain, KEY))
            .await
            .ok_or_else(|| takeover_runs(domain))??;
        let Some(step) = step else {
            return Ok(None);
        };
        if self.reflection_takeover_runs(&dir) {
            return Err(takeover_runs(domain));
        }
        let entry = self.domain_entry(domain)?;
        if entry.origin.is_none() || entry.is_virtual() {
            return Err(nothing_to_move(domain));
        }
        let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
        if let Some(before) = waiting_move(&dir, KEY) {
            return self
                .resume_move(domain, &spec, &dir, before, actor, by, step)
                .await;
        }
        // A folder that is not mounted reads like one without a home.
        require_mounted(domain, &root)?;
        if self.evolve_home_from(domain, &entry).is_none() {
            return Err(nothing_to_move(domain));
        }
        self.takeover_allowed(domain, KEY).await?;
        let new_home = self.takeover_address()?;
        if confirmed_home == new_home {
            return Err(nothing_to_move(domain));
        }
        // Before the record, or a move nobody can finish would wait.
        self.resolve_share_provider(&actor, &spec.repo).await?;
        let provider = self.resolve_origin_provider()?;
        let text = answers_logged_quietly(takeover::manifest_text(provider.as_ref(), &spec))
            .await
            .map_err(as_refusal)?;
        let named = KEY.home_of(&text);
        if named.as_deref() != Some(confirmed_home) {
            return Err(not_the_confirmed_home(domain, named.as_deref()));
        }
        let record = Takeover {
            v: takeover::TAKEOVER_VERSION,
            step: Step::ChangingHome,
            old_home: named,
            new_home,
            by: by.to_string(),
            started_at: time::now().rfc3339_secs_z(),
            branch: Some(takeover::takeover_branch(KEY, domain)),
            set_aside: None,
            commit: None,
            files: 0,
            key: KEY,
        };
        {
            let lock = self.origin_lock(domain);
            let _guard = lock.lock().await;
            self.same_registration(domain, &entry)?;
            takeover::save(&dir, &record)?;
            self.forget_failures(domain, KEY);
        }
        tracing::info!(domain = %domain, by = %by, "{}: started for {domain}", log_name(KEY));
        Ok(Some(Begun {
            left: Left::SendHome(KEY, actor),
            _step: step,
            _origin: None,
        }))
    }

    /// End a move whose change is not on the connected branch: its pull
    /// request is closed, and nothing has changed. Any instance admin may,
    /// with their own credential or the instance's.
    pub async fn cancel_evolve_home_move(
        &self,
        domain: &str,
        actor: ShareActor,
        by: &str,
    ) -> Result<Value> {
        let _step = self
            .cancel_home_change(domain, HomeKey::Evolve, actor, by)
            .await?;
        self.evolve_home_move_status(domain).await
    }

    /// The domains whose evolve home is another server, or moves to this one
    /// right now, sorted by name, each with where its move stands. A domain
    /// that refuses one says why in `refusal`, and `home` is the old home also
    /// while a move runs. Asks GitHub nothing.
    pub async fn evolve_home_moves(&self) -> Result<Value> {
        self.home_moves(HomeKey::Evolve).await
    }

    /// End the move `record` stands for when this server is the evolve home by
    /// now, and say whether it did. Both the MANIFEST in the folder and the
    /// copy of GitHub's text beside it must say so: a line nobody shared is no
    /// home. The caller holds the step lock.
    ///
    /// A pull request of ours that is still open is closed before the end is
    /// saved, because somebody made its change by hand: a server that stops in
    /// between looks for it again. GitHub gets [`CLOSE_WAIT`] for that, and
    /// whatever it answers, the move ends.
    pub(super) async fn finish_evolve_home_move(
        &self,
        domain: &str,
        record: &Takeover,
        spare: SparePullRequest,
    ) -> Result<bool> {
        let (spec, root, dir) = self.origin_spec_for_domain(domain)?;
        let named_in = |folder: &Path| {
            crystalline_core::evolve_home_at(folder).as_ref() == Some(&record.new_home)
        };
        if !named_in(&root) || !named_in(&dir.join("base")) {
            return Ok(false);
        }
        // Before the step is saved, so a crash in between repeats both.
        self.forget_declined_evolve_claim(domain);
        self.close_spare_proposal(domain, &spec, &dir, record, spare)
            .await;
        let done = Takeover {
            step: Step::Done,
            ..record.clone()
        };
        if !self.move_takeover_step(&dir, &record.step, &done)? {
            return Err(went_on(HomeKey::Evolve, domain));
        }
        self.forget_failures(domain, HomeKey::Evolve);
        self.home_failures(HomeKey::Evolve).succeeded(domain);
        tracing::info!(
            domain = %domain,
            "{}: this server is the evolve home of {domain} now",
            log_name(HomeKey::Evolve)
        );
        Ok(true)
    }

    /// Close the pull request of `record` when it is still open, and remember
    /// its branch, so a later pass deletes it. A failure is only logged.
    async fn close_spare_proposal(
        &self,
        domain: &str,
        spec: &OriginSpec,
        dir: &Path,
        record: &Takeover,
        spare: SparePullRequest,
    ) {
        let mut number = match record.step {
            Step::WaitingMerge { number, .. } => Some(number),
            Step::SendingHome | Step::HomeLanded if spare == SparePullRequest::MayBeOpen => None,
            // Nothing was sent, or nothing is left.
            _ => return,
        };
        let branch = record.branch.as_deref().unwrap_or_default();
        let closing = async {
            let provider = self.resolve_origin_provider()?;
            let provider = provider.as_ref();
            // Asks nothing when the branch is remembered already.
            if !note_own_branch(domain, HomeKey::Evolve, provider, spec, dir, branch).await {
                return Ok(());
            }
            if let Some(number) = number {
                let state = answers_logged_quietly(provider.proposal_state(spec, number)).await?;
                if state != ProposalState::Open {
                    return Ok(());
                }
            } else {
                let open =
                    answers_logged_quietly(takeover::open_proposal(provider, spec, branch)).await?;
                if let Some(HomeChange::Proposed { number: found, .. }) = open {
                    number = Some(found);
                }
            }
            let Some(number) = number else {
                return Ok(());
            };
            self.close_takeover_proposal(provider, &admin(&record.by), spec, number)
                .await
        };
        let closed: Result<()> = tokio::time::timeout(CLOSE_WAIT, closing)
            .await
            .unwrap_or_else(|_| {
                Err(EngineError::Refused(format!(
                    "GitHub did not answer within {} seconds",
                    CLOSE_WAIT.as_secs()
                )))
            });
        if let Err(e) = closed {
            let which = match number {
                Some(number) => format!("pull request #{number}"),
                None => format!("a pull request from the branch {branch}"),
            };
            tracing::warn!(
                domain = %domain,
                "{}: {which} for {domain} may still be open although its change is made; close it on GitHub: {e}",
                log_name(HomeKey::Evolve)
            );
        }
    }
}
