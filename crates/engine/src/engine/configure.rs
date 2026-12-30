use super::*;
use crate::scope::DecisionHolder;
use crystalline_core::provision::EngramSkills;

impl Engine {
    // --- configure -------------------------------------------------------------

    /// Show, set or reset an agent-adjustable setting from the
    /// [`crate::settings`] registry. `show` takes only the config's read lock
    /// and is always allowed, even on a read-only instance; `set` and `unset`
    /// refuse with `EngineError::ReadOnly` on a read-only instance (config is
    /// frozen the same way the four content-mutating methods are), otherwise
    /// they validate and apply the change, persist the config file this engine
    /// was started with (or the default path) and update the in-memory config
    /// so a later read (including a concurrent one, once the write lock
    /// releases) sees it.
    ///
    /// A change that moves the MCP tool list is announced here, by
    /// `Engine::announce_a_moved_tool_list`, because this method is the one
    /// seam all three settings callers share.
    pub async fn configure(&self, action: &ConfigureAction) -> Result<Value> {
        self.configure_frozen(action, self.read_only).await
    }

    /// [`Engine::configure`] for the person who runs this instance, over the
    /// control socket or as a command without a daemon. While the
    /// configuration is kept in the database a read-only instance still takes
    /// a settings change from them: a settings write is not a knowledge
    /// write, and with `service.read_only` saved in the document this is the
    /// only way to take it out again. In file mode it is [`Engine::configure`].
    pub async fn configure_as_operator(&self, action: &ConfigureAction) -> Result<Value> {
        self.configure_frozen(action, self.settings_frozen_for_operator())
            .await
    }

    /// Whether the settings are frozen for the operator: on a read-only
    /// instance in file mode, never in document mode.
    fn settings_frozen_for_operator(&self) -> bool {
        self.read_only && !self.config_in_document()
    }

    async fn configure_frozen(&self, action: &ConfigureAction, frozen: bool) -> Result<Value> {
        match action {
            ConfigureAction::Show => {
                let views = {
                    let file = self.file_config.read().unwrap();
                    settings::snapshot(&*self.persisted_view(&file)?, &self.overlay)
                };
                let views =
                    settings::with_effective_share_identity(views, self.share_identity_effective());
                // A default `auth.mcp` follows the address the endpoint binds,
                // which on a daemon is the pinned one (a `--http` flag
                // included), not the configured one.
                let http = self.auth_mcp_state().http;
                let views =
                    settings::with_bound_http(views, &self.config.read().unwrap(), http.as_deref());
                Ok(json!({ "settings": views }))
            }
            ConfigureAction::Set { key, value } => {
                if frozen {
                    return Err(EngineError::ReadOnly);
                }
                let github_before = self.github_enabled();
                // The inner block scopes the lock guards, so they are released
                // before the announcement below awaits.
                let view = {
                    // Take the file-config write lock first to serialize against a
                    // concurrent configure call, so two tasks cannot both clone the
                    // old file and clobber each other's change. `persist_config` is
                    // synchronous (no .await), so holding the guard across it is
                    // safe. Lock order is always file_config then config.
                    let mut file_guard = self.file_config.write().unwrap();
                    let mut file = self.fresh_file_config(&file_guard)?;
                    self.apply_setting(&mut file, key, Some(value))?;
                    let view = self.setting_view_json(&file, key)?;
                    // The effective config is recomputed from the freshly saved
                    // file plus the overlay, so an env-overridden key keeps
                    // reading its env value even after the file value changes
                    // underneath it.
                    self.commit_config(&mut file_guard, file)?;
                    view
                };
                self.contradiction_setting_touched(key);
                self.announce_a_moved_tool_list(github_before).await;
                Ok(view)
            }
            ConfigureAction::Unset { key } => {
                if frozen {
                    return Err(EngineError::ReadOnly);
                }
                let github_before = self.github_enabled();
                let view = {
                    // Same write-lock-first discipline and lock order as Set above.
                    let mut file_guard = self.file_config.write().unwrap();
                    let mut file = self.fresh_file_config(&file_guard)?;
                    self.apply_setting(&mut file, key, None)?;
                    let view = self.with_base_note(self.setting_view_json(&file, key)?);
                    self.commit_config(&mut file_guard, file)?;
                    view
                };
                self.contradiction_setting_touched(key);
                self.announce_a_moved_tool_list(github_before).await;
                Ok(view)
            }
        }
    }

    /// `reflection.cite_shared` and `reflection.backup_sources` as they read
    /// now, to compare after a settings write.
    fn reach_settings(
        &self,
    ) -> (
        crystalline_core::config::CiteShared,
        crystalline_core::config::BackupSources,
    ) {
        (self.cite_shared(), self.backup_sources())
    }

    /// Mark every Reflection for a backup when a change of the configuration
    /// changed what the backup holds back (`reach_before` against now): a
    /// page the new setting lets go goes out at the next pass, and one it
    /// holds back leaves the branch, without waiting for a change to the
    /// page. Called wherever the effective configuration is swapped
    /// ([`Engine::commit_config`], [`Engine::adopt_config`]), so a
    /// configuration adopted from the store marks them too.
    fn reach_setting_touched(
        &self,
        reach_before: (
            crystalline_core::config::CiteShared,
            crystalline_core::config::BackupSources,
        ),
    ) {
        if self.reach_settings() != reach_before {
            self.mark_every_reflection_for_backup();
        }
    }

    /// Announce a moved `tools/list` on every open subscription stream, when
    /// the write that just landed changed what `github.enabled` effectively
    /// reads.
    ///
    /// `github.enabled` gates the listing of the six GitHub collaboration
    /// tools (`crate::mcp`'s `hidden_collab_tool`), so a settings write that
    /// flips it is the one thing on this server that moves a tool list - and
    /// the one that owes an announcement. It lives on the engine rather than
    /// in the MCP handler because three callers write that setting and all
    /// three move every connected peer's list: the `configure` MCP tool,
    /// `crystalline config set` over the control socket (`crate::control`) and
    /// Fluid's Connect button through the REST API
    /// (`crate::rest::github_settings`'s `ensure_enabled`). All three go
    /// through [`Engine::configure`], so putting it here is what makes the
    /// notification unconditional on the route taken.
    ///
    /// The setting is read either side of the write rather than parsed out of
    /// the request: a key can be set to the value it already had, unset back
    /// to the default, or overridden by the environment, and only the
    /// effective setting decides what the next `tools/list` returns.
    ///
    /// It reaches subscribers only. MCP 2026-07-28 removed the unsolicited
    /// channel outright, so a legacy peer - which cannot subscribe at all - is
    /// told nothing and re-reads the list at its own discretion. See
    /// [`crate::subscribers`].
    async fn announce_a_moved_tool_list(&self, github_before: bool) {
        if self.github_enabled() != github_before {
            self.list_subscribers().notify_tool_list_changed().await;
        }
    }

    /// The just-applied setting's snapshot entry, as a JSON value, with a
    /// `note` field attached when [`settings::change_note`] has one (for
    /// example, a startup-effective key reminding the caller that a running
    /// daemon keeps its old value, or an env-overridden key reminding it that
    /// the saved value waits on the variable being removed). `file` is the
    /// freshly saved file config; the snapshot layers the overlay on top, so an
    /// env-overridden key reports its env value with `source: env`. `key` has
    /// already been validated against the registry by `apply`/`unset`, so it is
    /// always found.
    fn setting_view_json(&self, file: &GlobalConfig, key: &str) -> Result<Value> {
        // The config moves only after this answers, so the mode is worked out
        // from the file being saved.
        let view = self.persisted_view(file)?;
        let setting = self.overlay.apply(&view).github_share_identity_setting();
        Ok(settings::with_effective_share_identity(
            settings::snapshot(&view, &self.overlay),
            self.share_identity_given(setting),
        )
        .into_iter()
        .find(|v| v.key == key)
        .map(|v| {
            let mut value = serde_json::to_value(v).unwrap_or(Value::Null);
            if let Some(note) = settings::change_note(key, &self.overlay)
                && let Value::Object(map) = &mut value
            {
                map.insert("note".to_string(), Value::String(note));
            }
            value
        })
        .unwrap_or(Value::Null))
    }

    /// `view` (an unset key's [`Engine::setting_view_json`]) with one more
    /// sentence in its `note` when the configuration is kept in the database
    /// and the value still comes from config.yaml: the unset cleared the
    /// document, and the base, which it never writes, still holds the key.
    fn with_base_note(&self, mut view: Value) -> Value {
        let Some(base) = self.persisted.as_ref().and_then(|p| p.base_path()) else {
            return view;
        };
        if view.get("source") != Some(&json!(settings::SettingSource::Config)) {
            return view;
        }
        let sentence = format!(
            "the value comes from {}, which this command does not change",
            crate::persisted::base_file_words(base)
        );
        if let Value::Object(map) = &mut view {
            let note = match map.get("note").and_then(Value::as_str) {
                Some(note) => format!("{note}; {sentence}"),
                None => sentence,
            };
            map.insert("note".to_string(), Value::String(note));
        }
        view
    }

    /// Set (`Some`) or unset (`None`) the setting `key` in `file`, with the
    /// pair rule of [`settings::apply_checked`]. In document mode a
    /// `database.*` key is refused (where the configuration lives is decided
    /// by that block, so it stays in config.yaml and the environment), so are
    /// `service.http` and a `service.public_url` that moves the base path
    /// (both read before the document is read), and the
    /// pair rule is checked over the document merged with its base, the way
    /// the running server reads it.
    fn apply_setting(&self, file: &mut GlobalConfig, key: &str, value: Option<&str>) -> Result<()> {
        if !self.config_in_document() {
            match value {
                Some(value) => settings::apply_checked(file, &self.overlay, key, value)?,
                None => settings::unset_checked(file, &self.overlay, key)?,
            }
            return Ok(());
        }
        settings::refuse_database_key_in_document(key)
            .and_then(|()| settings::refuse_bind_key_in_document(key))
            .and_then(|()| {
                settings::refuse_public_url_in_document(
                    self.config_base
                        .as_ref()
                        .unwrap_or(&GlobalConfig::default()),
                    &self.overlay,
                    key,
                    value,
                )
            })
            .map_err(|e| EngineError::Refused(e.to_string()))?;
        let mut next = file.clone();
        match value {
            Some(value) => settings::apply(&mut next, key, value)?,
            None => settings::unset(&mut next, key)?,
        }
        settings::check_pair(&*self.persisted_view(&next)?, &self.overlay, key)?;
        *file = next;
        Ok(())
    }

    /// The file config a mutation starts from, read under the `file_config`
    /// write lock the caller holds: the file on disk as it stands right now,
    /// not the snapshot this engine took at startup.
    ///
    /// The file has other writers. The CLI's local `domain add` registers a
    /// domain by editing it from its own process, and an operator edits it by
    /// hand; neither reaches this engine's snapshot. A mutation that started
    /// from the snapshot persisted a copy of the file without whatever those
    /// writers had added, which is how a daemon-side `config set` used to drop
    /// a freshly added domain from the registry, and how `domain remove` of
    /// one answered "not registered" while naming it among the registered.
    /// Loading the file first makes every mutation the load-modify-save
    /// [`Engine::persist_config`] promises.
    ///
    /// The snapshot is the base only when there is no file to load: an engine
    /// built over a configuration never written to disk, which is what a
    /// one-shot command and many test engines are. A file that is there and
    /// does not parse is an error: saving the snapshot over it would throw
    /// away whatever somebody is editing by hand, and a daemon that did so
    /// put a good file back under a broken one `crystalline status` was about
    /// to report. The write is refused and the file stays as it is. Who is
    /// told why is [`Engine::config_left_as_it_is`]'s to say.
    ///
    /// In document mode the in-memory document is the truth (this engine is
    /// its only writer), so it is the answer and nothing is read.
    pub(super) fn fresh_file_config(&self, snapshot: &GlobalConfig) -> Result<GlobalConfig> {
        if self.config_in_document() {
            return Ok(snapshot.clone());
        }
        match self.config_file_path() {
            Some(path) if path.is_file() => self
                .config_reader
                .read(&path)
                .map(ConfigFile::into_config)
                .map_err(|e| self.config_left_as_it_is(&e)),
            _ => Ok(snapshot.clone()),
        }
    }

    /// The refusal of a configuration write over a file that cannot be read.
    /// The path and the reason are for the machine owner
    /// ([`crate::owner_call`]). Anybody else, an admin over HTTP too, reads
    /// that the file is the problem and that the log has the details: the
    /// [`ConfigReader`] that made `error` wrote them there.
    fn config_left_as_it_is(&self, error: &ConfigReadError) -> EngineError {
        EngineError::ConfigUnreadable(crate::owner_call::may_name_files().then(|| error.clone()))
    }

    /// Refuse up front when the configuration file is there and does not
    /// parse, with the same error [`Engine::fresh_file_config`] answers.
    ///
    /// A verb whose last step writes the configuration (a rename, a
    /// subscribe, a folder `domain add`) asks this before its first side
    /// effect, so a broken file stops it before it moves, downloads or
    /// scaffolds anything instead of at the end, with the work half done.
    /// The write itself still loads the file again under the lock.
    pub(super) fn refuse_a_config_that_does_not_parse(&self) -> Result<()> {
        if self.config_in_document() {
            return Ok(());
        }
        match self.config_file_path() {
            Some(path) if path.is_file() => self
                .config_reader
                .read(&path)
                .map(drop)
                .map_err(|e| self.config_left_as_it_is(&e)),
            _ => Ok(()),
        }
    }

    /// Whether this engine keeps its configuration in a database document
    /// over a read-only `config.yaml` base.
    pub fn config_in_document(&self) -> bool {
        matches!(
            self.persisted,
            Some(crate::persisted::PersistedConfig::Document { .. })
        )
    }

    /// In document mode, run the registration `register` (one of
    /// [`crate::registration`]'s `_saving` functions) over this engine's own
    /// configuration: under the `file_config` write guard, checked against
    /// the base and the held document, and saved through
    /// `Engine::commit_config`, so memory moves with the saved document and
    /// a later lookup finds the domain. This engine is the document's only
    /// writer, so a registration a client asks of it (the ctl
    /// `domain_register`) must never write the document beside it.
    ///
    /// `None` in file mode: there a registration loads and writes
    /// `config.yaml` itself, as it always did.
    pub fn register_in_document(
        &self,
        register: impl FnOnce(
            crate::overlay::LoadedConfig,
            crate::registration::SaveRegistration<'_>,
        ) -> anyhow::Result<crate::registration::Registered>,
    ) -> Option<anyhow::Result<crate::registration::Registered>> {
        let Some(crate::persisted::PersistedConfig::Document { doc, .. }) = &self.persisted else {
            return None;
        };
        let mut guard = self.file_config.write().unwrap();
        let loaded = crate::overlay::LoadedConfig {
            path: self.config_file_path().unwrap_or_default(),
            file: guard.clone(),
            effective: self.config(),
            overlay: self.overlay.clone(),
            mode: crate::overlay::ConfigMode::Document,
            base: Some(self.config_base.clone().unwrap_or_default()),
            document: Some(doc.clone()),
        };
        let held = &mut *guard;
        let mut save = |cfg: GlobalConfig, _name: &str| -> anyhow::Result<()> {
            self.commit_config(held, cfg)
                .map_err(|e| anyhow::anyhow!("{e}"))
        };
        Some(register(loaded, &mut save))
    }

    /// The persisted layers of `file` together, without the environment: the
    /// file itself in file mode, the base with `file` (the document) merged on
    /// top in document mode. What a check that must see every registered
    /// domain or setting reads.
    pub(crate) fn persisted_view<'a>(
        &self,
        file: &'a GlobalConfig,
    ) -> Result<std::borrow::Cow<'a, GlobalConfig>> {
        Ok(match &self.config_base {
            Some(base) => std::borrow::Cow::Owned(crate::persisted::merge(base, file)?),
            None => std::borrow::Cow::Borrowed(file),
        })
    }

    /// The effective configuration `file` gives: the environment overlay
    /// applied to [`Engine::persisted_view`]. In file mode exactly
    /// `overlay.apply(file)`, as it always was.
    pub(crate) fn effective_of(&self, file: &GlobalConfig) -> Result<GlobalConfig> {
        Ok(self.overlay.apply(&*self.persisted_view(file)?))
    }

    /// Make `file` the configuration without persisting it, for a caller
    /// that found the persisted truth already says it: `held` (the
    /// `file_config` write guard the caller holds) and the effective config
    /// both move to it.
    pub(super) fn adopt_config(&self, held: &mut GlobalConfig, file: GlobalConfig) -> Result<()> {
        let effective = self.effective_of(&file)?;
        let reach_before = self.reach_settings();
        *held = file;
        *self.config.write().unwrap() = effective;
        self.reach_setting_touched(reach_before);
        Ok(())
    }

    /// Persist `file` (see [`Engine::persist_config`]) and then make it the
    /// configuration, `held` being the `file_config` write guard the caller
    /// holds across the whole load-modify-save. A failed save changes nothing
    /// in memory.
    #[track_caller]
    pub(super) fn commit_config(&self, held: &mut GlobalConfig, file: GlobalConfig) -> Result<()> {
        let effective = self.effective_of(&file)?;
        self.persist_config(held, &file)?;
        let reach_before = self.reach_settings();
        *held = file;
        *self.config.write().unwrap() = effective;
        self.reach_setting_touched(reach_before);
        Ok(())
    }

    /// Persist a config to where this engine keeps it: the path this engine
    /// was started with (its `--config` override), or the default global
    /// config path when none was given, or the database document in document
    /// mode (see [`Engine::with_persisted`]). Never touches unrelated
    /// content: the caller always passes the current, load-modify-save typed
    /// config (see [`Engine::fresh_file_config`] for the load), so the serde
    /// round trip keeps every other key byte-for-byte. In document mode
    /// `config` is the document alone, never merged with its base or the
    /// environment.
    ///
    /// `held` is the `file_config` write guard the caller holds. It is
    /// touched only when the database cannot say whether a document save
    /// landed: the document is read back and this engine takes what is
    /// stored: a change that landed is a plain success, one that did not is
    /// an error that says so (see [`Engine::settle_an_unknown_save`]).
    ///
    /// Every write logs one line naming its caller, so a daemon log says
    /// which path saved the file when it changed under somebody's feet.
    #[track_caller]
    pub(super) fn persist_config(
        &self,
        held: &mut GlobalConfig,
        config: &GlobalConfig,
    ) -> Result<()> {
        let caller = std::panic::Location::caller();
        match &self.persisted {
            None => {
                let path = match &self.config_path {
                    Some(p) => p.clone(),
                    None => crystalline_core::config::global_config_path()
                        .map_err(|e| EngineError::Internal(e.to_string()))?,
                };
                tracing::info!(caller = %caller, path = %path.display(), "saving the configuration");
                crate::persisted::PersistedConfig::File(path).save(config, &caller.to_string())?;
            }
            Some(crate::persisted::PersistedConfig::File(path)) => {
                tracing::info!(caller = %caller, path = %path.display(), "saving the configuration");
                crate::persisted::PersistedConfig::File(path.clone())
                    .save(config, &caller.to_string())?;
            }
            Some(persisted @ crate::persisted::PersistedConfig::Document { .. }) => {
                tracing::info!(caller = %caller, "saving the configuration document");
                match persisted.save(config, &caller.to_string()) {
                    Ok(()) => {}
                    Err(EngineError::ConfigMaybeStored(detail)) => {
                        self.settle_an_unknown_save(held, config, &detail)?;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        // A saved configuration may register, remove or re-alias a domain,
        // and the name table is built from the registrations. Marked here,
        // the one place every configuration write goes through, so a verb
        // that fails after its write (a sync after a registration) still
        // leaves the next lookup building from what the file says.
        self.mark_names_stale();
        Ok(())
    }

    /// After a document save whose outcome the database did not confirm:
    /// read the document back and make what is stored this engine's
    /// configuration (`held` and the effective config). A change that
    /// landed is a plain success, so the caller's verb runs on (a domain
    /// add registers and syncs); one that did not land is an error that says
    /// so. When the read back fails too, memory stays as it was and the
    /// error says the outcome is unknown.
    fn settle_an_unknown_save(
        &self,
        held: &mut GlobalConfig,
        intended: &GlobalConfig,
        detail: &str,
    ) -> Result<()> {
        let Some(crate::persisted::PersistedConfig::Document { doc, .. }) = &self.persisted else {
            return Err(EngineError::ConfigMaybeStored(detail.to_string()));
        };
        let unknown = |why: String| {
            EngineError::ConfigMaybeStored(format!(
                "the database did not confirm saving the configuration ({detail}), and reading it back failed ({why}); the change may or may not be stored, and this instance keeps the configuration it had"
            ))
        };
        let (stored, landed) = crate::persisted::read_back(doc.as_ref(), intended)
            .map_err(|e| unknown(e.to_string()))?;
        let effective = self
            .effective_of(&stored)
            .map_err(|e| unknown(e.to_string()))?;
        let reach_before = self.reach_settings();
        *held = stored;
        *self.config.write().unwrap() = effective;
        self.reach_setting_touched(reach_before);
        self.mark_names_stale();
        if landed {
            tracing::warn!(
                "the database did not confirm saving the configuration ({detail}); reading it back shows the change was stored"
            );
            return Ok(());
        }
        Err(EngineError::ConfigMaybeStored(format!(
            "the database did not confirm saving the configuration ({detail}); reading it back shows the change was not stored, so this instance uses the stored configuration; try again"
        )))
    }

    /// In document mode, refuse removing, purging or renaming `name` when the
    /// read-only base registers it, shadowed by the document or not (see
    /// [`crate::persisted::refuse_base_domain`]). Nothing to refuse in file
    /// mode.
    pub(super) fn refuse_base_domain(&self, name: &str) -> Result<()> {
        match (&self.config_base, &self.persisted) {
            (Some(base), Some(persisted)) => {
                let path = persisted
                    .base_path()
                    .map(Path::to_path_buf)
                    .or_else(|| self.config_file_path())
                    .unwrap_or_default();
                crate::persisted::refuse_base_domain(base, name, &path)
            }
            _ => Ok(()),
        }
    }

    /// In document mode, give the document its own copy of the base entry of
    /// `name` when it has none, so an edit of that one entry (its review
    /// mode, a provisioning decision, a rename question) lands in the
    /// document and shadows the base entry whole. Nothing to do in file mode
    /// or when the document already has the entry.
    pub(super) fn shadow_base_entry(&self, file: &mut GlobalConfig, name: &str) {
        if let Some(base) = &self.config_base
            && !file.domains.contains_key(name)
            && let Some(entry) = base.domains.get(name)
        {
            file.domains.insert(name.to_string(), entry.clone());
        }
    }

    // --- provision ---------------------------------------------------------

    /// The artifacts `domain` ships, for the REST manifest answer: what
    /// [`crystalline_core::provision::list_artifacts`] reports for a file
    /// domain, and nothing for a virtual domain or a name that is not
    /// registered. It does no scope check of its own; the caller has already
    /// resolved the domain for whoever asks.
    ///
    /// Like the provisioning scan, the listing follows source roots that
    /// leave the domain folder (`../tools/skills`). That is accepted: it is
    /// the same right the Provisioning card already has to show those roots.
    pub fn provision_listing(&self, domain: &str) -> Vec<ArtifactListing> {
        match self.domain_entry(domain) {
            Ok(entry) if !entry.is_virtual() => {
                crystalline_core::provision::list_artifacts(domain, &entry).artifacts
            }
            _ => Vec::new(),
        }
    }

    /// Apply, inspect or record a decision for domain-declared artifact
    /// provisioning (the skills, commands, agents and MCP servers a domain's
    /// `## Provisioning` section ships into a harness's own config
    /// directory). [`ProvisionAction::Status`] reports every domain's
    /// decision and every installed harness's counts, writing nothing -
    /// always allowed, even on a read-only instance, mirroring
    /// `configure`'s `Show`. [`ProvisionAction::Allow`],
    /// [`ProvisionAction::Deny`], [`ProvisionAction::Take`] and
    /// [`ProvisionAction::Skip`] change one domain's decision (the same
    /// file-config write-lock-first discipline as `configure`'s `Set`, see
    /// [`Engine::configure`]) and then reconcile, and their report carries a
    /// top-level `decided` object; [`ProvisionAction::Apply`] reconciles
    /// without changing any decision. Every action but `Status` refuses with
    /// `EngineError::ReadOnly` on a read-only instance.
    ///
    /// The harnesses reconciled into always come from this machine's install
    /// receipt (`crystalline install`'s own memory of which harnesses are
    /// onboarded), never a caller-supplied list: provisioning targets every
    /// harness this machine has actually wired up.
    ///
    /// The decision goes to the store of whoever holds it
    /// ([`Engine::decision_holder`]). The machine's own callers, the open tier
    /// and an admin write `config.yaml` and reconcile as described above. A
    /// member's decision is kept on their own account and nothing is written
    /// to `config.yaml` or installed on this machine; their `Status` reports
    /// their own decisions and no harness. A member may also decide on a
    /// domain defined by an environment variable, which the machine cannot,
    /// because `config.yaml` cannot keep that decision and an account row
    /// can. An agent never changes a decision (`EngineError::Forbidden`),
    /// and neither does a caller no decision applies to.
    pub async fn provision(
        &self,
        action: &ProvisionAction,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        self.provision_frozen(action, scope, self.read_only).await
    }

    /// [`Engine::provision`] for the person who runs this instance, as
    /// [`Engine::configure_as_operator`] is for `configure`: while the
    /// configuration is kept in the database a decision is a settings write,
    /// so a read-only instance takes it from them.
    pub async fn provision_as_operator(
        &self,
        action: &ProvisionAction,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        self.provision_frozen(action, scope, self.settings_frozen_for_operator())
            .await
    }

    async fn provision_frozen(
        &self,
        action: &ProvisionAction,
        scope: &crate::scope::Scope,
        frozen: bool,
    ) -> Result<Value> {
        // Resolved once, and used two different ways below because the two
        // arms owe different things. `Status` is a pure read, so it must not
        // even compute over a domain this caller may not see: the config it is
        // given is narrowed first. The decisions and `Apply` reconcile this
        // *machine's* harnesses, and narrowing what they reconcile over would
        // make a stranger's call retire a hidden domain's installed artifacts -
        // worse than the disclosure it would close - so those keep the whole
        // config and only their report is narrowed.
        //
        // One consequence of narrowing `Status` at the input, recorded because
        // it is a choice rather than an accident: a hidden domain's artifacts
        // fall out of the desired set with it, so its installed files read back
        // as orphaned or drifted in that caller's `harnesses` counts. Numbers
        // only - `HarnessStatus` carries no name - and the alternative is
        // computing the harness rows over a config the caller may not see,
        // which trades a count nobody acts on for the disclosure this closes.
        let hidden = self.hidden_for(scope).await?;
        let install_receipt = crystalline_core::provision::install_receipt_path()
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        let harnesses = crystalline_core::provision::installed_harnesses(&install_receipt);
        // Without it a `provision` call would copy the skills back to a
        // harness that reads them over MCP.
        let skills_over_mcp =
            crystalline_core::provision::harnesses_with_mcp_skills(&install_receipt);
        let receipt_path = crystalline_core::provision::receipt_path()
            .map_err(|e| EngineError::Internal(e.to_string()))?;

        let env_domains: HashSet<&str> = self
            .overlay
            .env_domains()
            .map(|(name, _)| name.as_str())
            .collect();

        match action {
            ProvisionAction::Status => {
                // Whose decisions the report shows: the machine's
                // `config.yaml`, an account's own rows, or nobody's.
                let holder = self.decision_holder(scope).await?;
                if holder != DecisionHolder::Machine {
                    return self
                        .provision_status_for(scope, &holder, &hidden, &receipt_path, &env_domains)
                        .await;
                }
                let mut config = self.config.read().unwrap().clone();
                // The whole of the scoping for this arm: `provision::status`
                // walks `config.domains` and pushes one entry per registered
                // domain whether or not it declares anything, so its report is
                // a complete list of domain names. Subtracting first drops a
                // hidden domain out of `domains`, `pending` and
                // `virtual_with_decision` at once, and out of the counts that
                // are derived from them.
                config.domains.retain(|name, _| !hidden.contains(name));
                // Digests are enough to count drift. Narrowed like `config`
                // above: a hidden domain's skill engrams are not counted.
                let engram_skills = match self.engram_skill_digests().await {
                    EngramSkills::Known(mut listing) => {
                        listing.retain(|skill| match &skill.origin {
                            crystalline_core::served_skill::SkillOrigin::Engram {
                                domain, ..
                            } => !hidden.contains(domain),
                            _ => false,
                        });
                        EngramSkills::Known(listing)
                    }
                    EngramSkills::Unknown => EngramSkills::Unknown,
                };
                let mut report = crystalline_core::provision::status(
                    &config,
                    &receipt_path,
                    &harnesses,
                    &skills_over_mcp,
                    &engram_skills,
                    &env_domains,
                )
                .map_err(|e| EngineError::Internal(e.to_string()))?;
                self.keep_skill_engrams_fresh(&mut report, scope, &hidden)
                    .await;
                Ok(status_report_json(&report))
            }
            ProvisionAction::Allow { .. }
            | ProvisionAction::Deny { .. }
            | ProvisionAction::Take { .. }
            | ProvisionAction::Skip { .. } => {
                // An agent never changes a decision, not even one an admin
                // made and that goes by `config.yaml`: refused by its scope
                // before its holder is looked at, so a store error never
                // hides that answer.
                if matches!(scope, crate::scope::Scope::Agent { .. }) {
                    return Err(Self::agent_decision_refusal());
                }
                // Whose decision this is: the machine's `config.yaml`, an
                // account's own rows, or nobody's.
                let holder = self.decision_holder(scope).await?;
                if holder == DecisionHolder::Nobody {
                    return Err(Self::nobody_decision_refusal());
                }
                let (domain, change, names) = action
                    .decision()
                    .expect("every decision arm names a domain");
                if frozen {
                    return Err(EngineError::ReadOnly);
                }
                // A member's decision goes to their own rows: no
                // `config.yaml` write and nothing installed on this machine.
                if let DecisionHolder::Account(account) = &holder {
                    return self
                        .provision_for_account(action, scope, account, &hidden)
                        .await;
                }
                // Deciding about a domain is a way of asking whether it exists,
                // so the name is checked before anything can describe the
                // domain: a domain this caller may not see is refused with
                // exactly the bytes a name nobody registered gets, from the one
                // helper every scoped refusal uses, ahead of the env check that
                // would name the domain's variable. The MCP verb asks the same
                // first; asking here keeps the engine safe on its own.
                let entry = self.domain_entry_scoped(domain, &hidden)?;
                // An env-defined domain's source of truth is its variable: the
                // overlay re-inserts a fresh entry (provision unset) on every
                // effective-config recompute, so a decision written to the
                // file would be silently discarded. Checked before the
                // registered-domain lookup so a shadowed and an env-only name
                // both get the env message, mirroring `origin_add`.
                if let Some(env) = self.overlay.env_domain(domain) {
                    return Err(EngineError::Conflict(env_domain_decision_refusal(
                        domain,
                        &env.var,
                        domain_default_allows(&entry),
                    )));
                }
                // What the domain ships, read from its effective entry before
                // any lock is taken: the walk touches the filesystem, and the
                // file-config lock below is one every reader waits on. Only
                // after the scope and env checks, so a domain this caller may
                // not see is never listed.
                // Skill engrams included, so a take or skip can name one.
                let listing = self
                    .decision_listing_with_engrams(domain, &entry, change, scope, &hidden)
                    .await?;
                let domain_allows = domain_default_allows(&entry);
                // Take the file-config write lock first, the same discipline
                // `configure`'s Set uses: serialize against a concurrent
                // decision, mutate a clone, persist, then swap both configs
                // in. Lock order is always file_config then config.
                let outcome = {
                    let mut file_guard = self.file_config.write().unwrap();
                    let mut file = self.fresh_file_config(&file_guard)?;
                    // The name was resolved above; a domain removed from the
                    // file since is refused through the same helper, so even
                    // that race lists only what this caller may see.
                    self.shadow_base_entry(&mut file, domain);
                    let outcome = set_domain_provision(
                        &mut file,
                        domain,
                        change,
                        names,
                        &listing,
                        domain_allows,
                    )
                    .map_err(|e| match e {
                        EngineError::UnknownDomain { domain, .. } => {
                            self.unknown_domain(&domain, &hidden)
                        }
                        other => other,
                    })?;
                    self.commit_config(&mut file_guard, file)?;
                    outcome
                };
                // The decision is written, so the skills this domain serves
                // moved, even when the reconcile below fails.
                self.announce_skills_changed().await;
                let mut value = self
                    .run_provision_apply(
                        &receipt_path,
                        &harnesses,
                        &skills_over_mcp,
                        &hidden,
                        false,
                    )
                    .await?;
                // After the hidden-domain filter: the domain passed the scope
                // check above, so what the decision says about it is the
                // caller's to read.
                decorate_decided(&mut value, domain, &outcome);
                Ok(value)
            }
            ProvisionAction::Apply => {
                if frozen {
                    return Err(EngineError::ReadOnly);
                }
                self.run_provision_apply(
                    &receipt_path,
                    &harnesses,
                    &skills_over_mcp,
                    &hidden,
                    false,
                )
                .await
            }
        }
    }

    /// This machine's skill engrams by their digests alone, for a count;
    /// [`EngramSkills::Unknown`] when they cannot be read (logged).
    async fn engram_skill_digests(&self) -> EngramSkills {
        match self.served_skill_files(&[]).await {
            Ok(listing) => EngramSkills::Known(listing),
            Err(e) => {
                tracing::warn!("listing the skill engrams to copy failed: {e}");
                EngramSkills::Unknown
            }
        }
    }

    /// This machine's skill engrams for an apply: the digests, with the bytes
    /// of every skill a copy needs ([`engram_skills_to_fetch`]). A copy
    /// someone edited while the skill stayed the same is kept as it is.
    /// [`EngramSkills::Unknown`] when they cannot be read (logged), which
    /// keeps every copy.
    ///
    /// [`engram_skills_to_fetch`]: crystalline_core::provision::engram_skills_to_fetch
    async fn engram_skills_for_apply(
        &self,
        receipt_path: &Path,
        harnesses: &[HarnessKind],
        skills_over_mcp: &[HarnessKind],
    ) -> EngramSkills {
        let EngramSkills::Known(listing) = self.engram_skill_digests().await else {
            return EngramSkills::Unknown;
        };
        // An explicit apply writes a deleted copy again, as for folder skills.
        let config = self.config.read().unwrap().clone();
        let wanted = crystalline_core::provision::engram_skills_to_fetch(
            &config,
            receipt_path,
            harnesses,
            skills_over_mcp,
            &listing,
            true,
        );
        if wanted.is_empty() {
            return EngramSkills::Known(listing);
        }
        match self.served_skill_files(&wanted).await {
            Ok(listing) => EngramSkills::Known(listing),
            Err(e) => {
                tracing::warn!("reading the skill engrams to copy failed: {e}");
                EngramSkills::Unknown
            }
        }
    }

    /// Reconcile every opted-in domain's declared artifacts, and this
    /// machine's skill engrams, into `harnesses` through the real system MCP
    /// runner - the shared tail of `provision`'s decision arms and its
    /// `Apply` arm.
    /// The reconcile this machine runs on its own when a connected
    /// domain's bundle changed or a source went, as session start runs one:
    /// files only, every MCP server change deferred to an explicit
    /// `provision apply` (a local one too), and a connected domain whose
    /// MANIFEST default was never told here left as it is, so the next
    /// session start installs it with its notice. Nothing on a read-only
    /// instance.
    pub async fn provision_in_background(&self) -> Result<Value> {
        if self.settings_frozen_for_operator() {
            return Err(EngineError::ReadOnly);
        }
        let install_receipt = crystalline_core::provision::install_receipt_path()
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        let harnesses = crystalline_core::provision::installed_harnesses(&install_receipt);
        let skills_over_mcp =
            crystalline_core::provision::harnesses_with_mcp_skills(&install_receipt);
        let receipt_path = crystalline_core::provision::receipt_path()
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        self.run_provision_apply(
            &receipt_path,
            &harnesses,
            &skills_over_mcp,
            &HashSet::new(),
            true,
        )
        .await
    }

    async fn run_provision_apply(
        &self,
        receipt_path: &Path,
        harnesses: &[HarnessKind],
        skills_over_mcp: &[HarnessKind],
        hidden: &HashSet<String>,
        background: bool,
    ) -> Result<Value> {
        let engram_skills = self
            .engram_skills_for_apply(receipt_path, harnesses, skills_over_mcp)
            .await;
        let mut config = self.config.read().unwrap().clone();
        // The domains of connected servers install from their cached
        // bundles; one without a usable bundle keeps what it installed.
        let mut connected = self
            .sources()
            .map(|set| crystalline_remote::connected_provision(&set))
            .unwrap_or_default();
        // In the background a default nobody was told about yet waits for
        // session start, which says so as it installs.
        let told = if background {
            crystalline_core::provision::load(receipt_path)
                .map(|r| r.default_told)
                .unwrap_or_default()
        } else {
            Default::default()
        };
        for (name, entry) in connected.entries {
            if background && entry.provision.is_none() && !told.contains(&name) {
                connected.held.insert(name);
                continue;
            }
            config.domains.entry(name).or_insert(entry);
        }
        let mut system = crate::harness_cli::SystemMcpRunner;
        let mut deferring = crystalline_core::provision::DeferringMcpRunner;
        let mcp: &mut dyn crystalline_core::provision::McpRunner = if background {
            &mut deferring
        } else {
            &mut system
        };
        let env_domains: HashSet<&str> = self
            .overlay
            .env_domains()
            .map(|(name, _)| name.as_str())
            .collect();
        let report = crystalline_core::provision::apply_holding(
            &config,
            receipt_path,
            harnesses,
            skills_over_mcp,
            &engram_skills,
            mcp,
            &env_domains,
            &connected.held,
        )
        .map_err(|e| EngineError::Internal(e.to_string()))?;
        // The reconcile ran over the whole machine, as it must; the report goes
        // back to one caller, so it names only the domains that caller may see.
        // An action carries its domain, so an action of a hidden domain (a
        // skill engram copied from it, a folder skill of it) leaves the
        // report here; `pending` and `notices` are narrowed below.
        let mut report = report;
        for (_, actions) in &mut report.harnesses {
            actions.retain(|action| !hidden.contains(&action.domain));
        }
        let mut value = apply_report_json(&report);
        if let Some(pending) = value["pending"].as_array_mut() {
            pending.retain(|entry| {
                entry["domain"]
                    .as_str()
                    .is_none_or(|name| !hidden.contains(name))
            });
        }
        // `notices` is free prose, so it is filtered by what the prose does
        // rather than by a field: every notice that names a domain writes it
        // between backticks (the virtual-domain skip, the unsupported-kind
        // skip, both collision notices, the foreign-file keep and the
        // already-registered MCP server), so a backtick-anchored match drops
        // exactly those and leaves a notice about a visible domain that merely
        // happens to contain the hidden name as a substring. Anchored rather
        // than bare on purpose: a bare match would silence a visible domain's
        // own collision notice whenever a hidden domain's name appeared inside
        // one of the file names it reports.
        if let Some(notices) = value["notices"].as_array_mut() {
            notices.retain(|notice| {
                notice.as_str().is_none_or(|text| {
                    !hidden
                        .iter()
                        .any(|name| text.contains(&format!("`{name}`")))
                })
            });
        }
        Ok(value)
    }
}

/// What a caller who is not the machine owner reads when a configuration write
/// is refused because the file cannot be read: no path and no reason.
const CONFIG_UNREADABLE: &str = "the server's config file cannot be read, so it is left as it is; \
     the server's log has the details";

/// The text of an [`EngineError::ConfigUnreadable`].
pub(super) fn config_unreadable_text(error: Option<&ConfigReadError>) -> String {
    match error {
        Some(error) => {
            format!("{error}; the configuration file is left as it is until it parses again")
        }
        None => CONFIG_UNREADABLE.to_string(),
    }
}

#[cfg(test)]
mod document_tests {
    use super::*;
    use crate::persisted::{MemoryDocument, PersistedConfig};
    use crystalline_core::config::SearchConfig;
    use crystalline_index::TursoStore;

    /// The read-only base: one virtual domain and one search weight.
    fn base() -> GlobalConfig {
        let mut base = GlobalConfig {
            search: Some(SearchConfig {
                salience_weight: None,
                retired_weight: Some(0.1),
            }),
            ..Default::default()
        };
        base.domains
            .insert("base-only".into(), DomainEntry::virtual_domain());
        base
    }

    /// An engine in document mode over `doc` and [`base`], with a setting and
    /// a domain from the environment, and a config.yaml on disk holding the
    /// base. Answers the engine and the bytes of that file.
    async fn engine_on(doc: Arc<MemoryDocument>) -> (Engine, Vec<u8>, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        crystalline_core::config::save_yaml(&path, &base()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let overlay = EnvOverlay::from_vars([
            (
                "CRYSTALLINE_SEARCH_SALIENCE_WEIGHT".to_string(),
                "0.3".to_string(),
            ),
            (
                "CRYSTALLINE_DOMAIN_FROM_ENV".to_string(),
                tmp.path().display().to_string(),
            ),
        ])
        .unwrap();
        let document = match doc.stored() {
            Some(body) => crate::persisted::config_from_document(body).unwrap().0,
            None => GlobalConfig::default(),
        };
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            document,
            None,
            Some(path.clone()),
        )
        .with_env_overlay(overlay)
        .with_state_dir(tmp.path().join("state"))
        .with_persisted(
            PersistedConfig::Document {
                doc,
                base: Some(path),
            },
            Some(base()),
        )
        .unwrap();
        (engine, bytes, tmp)
    }

    fn set(key: &str, value: &str) -> ConfigureAction {
        ConfigureAction::Set {
            key: key.into(),
            value: value.into(),
        }
    }

    /// `set auto` wins over an `off` of config.yaml, and `unset` gives that
    /// one back and says where it comes from.
    #[tokio::test]
    async fn auto_in_the_document_undoes_an_off_in_config_yaml() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(
            &path,
            "embeddings:\n  provider: bedrock\n  model: us.cohere.embed-v4:0\n  acceleration: off\n",
        )
        .unwrap();
        let base: GlobalConfig = crystalline_core::config::load_yaml(&path).unwrap();
        let doc = Arc::new(MemoryDocument::default());
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            Some(path.clone()),
        )
        .with_state_dir(tmp.path().join("state"))
        .with_persisted(
            PersistedConfig::Document {
                doc: doc.clone(),
                base: Some(path),
            },
            Some(base),
        )
        .unwrap();
        const KEY: &str = "embeddings.acceleration";

        let view = engine.configure(&set(KEY, "auto")).await.unwrap();
        assert_eq!(view["value"], "auto", "{view}");
        assert_eq!(
            doc.stored().unwrap()["embeddings"],
            serde_json::json!({ "acceleration": "auto" })
        );
        let block = engine.config.read().unwrap().embeddings.clone().unwrap();
        assert_eq!(block.provider, "bedrock");

        let view = engine
            .configure(&ConfigureAction::Unset { key: KEY.into() })
            .await
            .unwrap();
        assert_eq!(view["value"], "off", "{view}");
        let note = view["note"].as_str().unwrap();
        assert!(note.contains("config.yaml"), "{note}");
        // No empty block is stored: versions before 0.43.0 cannot read one.
        let stored = doc.stored().unwrap();
        assert!(stored.get("embeddings").is_none(), "{stored}");
    }

    /// A registration run through the engine in document mode saves the
    /// document, moves memory with it (the domain resolves at once) and
    /// leaves config.yaml alone; a name the base registers is adopted with
    /// no save. In file mode the engine has nothing to run.
    #[tokio::test]
    async fn a_registration_through_the_engine_lands_in_document() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, bytes, tmp) = engine_on(doc.clone()).await;
        let done = engine
            .register_in_document(|loaded, save| {
                crate::registration::register_virtual_domain_saving(
                    loaded, "fresh", None, None, save,
                )
            })
            .expect("document mode")
            .unwrap();
        assert!(!done.adopted);
        let (stored, _) = crate::persisted::config_from_document(doc.stored().unwrap()).unwrap();
        assert!(stored.domains.contains_key("fresh"), "{stored:?}");
        assert!(!stored.domains.contains_key("base-only"));
        assert!(engine.config().domains.contains_key("fresh"));
        assert!(engine.discover_registered_domain("fresh"));
        assert_eq!(
            std::fs::read(tmp.path().join("config.yaml")).unwrap(),
            bytes
        );

        let before = doc.stored();
        let done = engine
            .register_in_document(|loaded, save| {
                crate::registration::register_virtual_domain_saving(
                    loaded,
                    "base-only",
                    None,
                    None,
                    save,
                )
            })
            .unwrap()
            .unwrap();
        assert!(done.adopted);
        assert_eq!(doc.stored(), before);

        // A failed save changes nothing in memory.
        *doc.fail.lock().unwrap() = Some(EngineError::Internal("the database is gone".into()));
        let err = engine
            .register_in_document(|loaded, save| {
                crate::registration::register_virtual_domain_saving(
                    loaded, "other", None, None, save,
                )
            })
            .unwrap()
            .unwrap_err();
        assert!(err.to_string().contains("the database is gone"), "{err}");
        assert!(!engine.config().domains.contains_key("other"));

        let store = TursoStore::open_in_memory().await.unwrap();
        let file_engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            Some(tmp.path().join("other.yaml")),
        );
        assert!(
            file_engine
                .register_in_document(|_, _| unreachable!("file mode runs nothing"))
                .is_none()
        );
    }

    #[tokio::test]
    async fn config_set_database_url_refused_in_document_mode() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, _tmp) = engine_on(doc.clone()).await;
        for key in [
            "database.url",
            "database.schema",
            "database.backend",
            "database.iam_auth",
            "database.iam_region",
            "database.iam_host",
        ] {
            let err = engine
                .configure(&set(key, "postgres://elsewhere/db"))
                .await
                .unwrap_err();
            assert!(matches!(err, EngineError::Refused(_)), "{key}: {err}");
            assert!(err.to_string().contains("kept in the database"), "{err}");
            let err = engine
                .configure(&ConfigureAction::Unset { key: key.into() })
                .await
                .unwrap_err();
            assert!(matches!(err, EngineError::Refused(_)), "{key}: {err}");
        }
        assert_eq!(doc.stored(), None, "nothing was saved");
    }

    /// `service.http` is bound before the document is read, so a document
    /// value could never apply: set and unset are refused, naming where it
    /// belongs.
    #[tokio::test]
    async fn config_set_service_http_refused_in_document_mode() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, _tmp) = engine_on(doc.clone()).await;
        let err = engine
            .configure(&set("service.http", "0.0.0.0:7411"))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        assert!(
            err.to_string().contains("CRYSTALLINE_SERVICE_HTTP"),
            "{err}"
        );
        let err = engine
            .configure(&ConfigureAction::Unset {
                key: "service.http".into(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        // service.allowed_hosts is read after the takeover and stays allowed.
        engine
            .configure(&set("service.allowed_hosts", "example.org"))
            .await
            .unwrap();
        assert_eq!(
            doc.stored().unwrap()["service"]["http"],
            serde_json::Value::Null
        );
    }

    /// A `service.public_url` with a path splits the base path between the
    /// early probes and the full router, so a set of one is refused in
    /// document mode, naming where it belongs. A url at the root is saved,
    /// and an unset is always allowed. In file mode a path is saved as
    /// before.
    #[tokio::test]
    async fn a_public_url_with_a_path_is_refused_in_document_mode() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, tmp) = engine_on(doc.clone()).await;
        let err = engine
            .configure(&set("service.public_url", "https://kb.example/crystalline"))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        assert!(
            err.to_string().contains("CRYSTALLINE_SERVICE_PUBLIC_URL"),
            "{err}"
        );
        assert_eq!(doc.stored(), None, "nothing was saved");
        engine
            .configure(&set("service.public_url", "https://kb.example/"))
            .await
            .unwrap();
        assert_eq!(
            doc.stored().unwrap()["service"]["public_url"],
            serde_json::json!("https://kb.example")
        );
        engine
            .configure(&ConfigureAction::Unset {
                key: "service.public_url".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            doc.stored().unwrap()["service"]["public_url"],
            serde_json::Value::Null
        );

        let store = TursoStore::open_in_memory().await.unwrap();
        let path = tmp.path().join("file-mode.yaml");
        let file_engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            Some(path.clone()),
        );
        file_engine
            .configure(&set("service.public_url", "https://kb.example/crystalline"))
            .await
            .unwrap();
        let saved: GlobalConfig = crystalline_core::config::load_yaml(&path).unwrap();
        assert_eq!(
            saved.service_public_url(),
            Some("https://kb.example/crystalline")
        );
    }

    /// A daemon pins `auth.mcp` to its start value, as its MCP door does. A
    /// `config set` saves the new value and every reader keeps the start value
    /// until the restart: the open tier keeps its rights. An engine with no pin
    /// (the CLI) reads the live config.
    #[tokio::test]
    async fn a_pinned_auth_mcp_waits_for_the_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap())),
            GlobalConfig::default(),
            None,
            Some(tmp.path().join("pinned.yaml")),
        )
        .with_auth_mcp_pinned(crystalline_core::config::McpAuth::resolve(
            Some(false),
            None,
        ));
        engine
            .configure_as_operator(&set("auth.mcp", "true"))
            .await
            .unwrap();
        assert_eq!(
            engine.config().auth_mcp_setting(),
            Some(true),
            "the saved value changed"
        );
        assert!(
            !engine.auth_mcp(),
            "the running engine keeps its start value"
        );
        assert!(engine.is_open_tier(&crate::scope::Scope::Anonymous));

        let live = Engine::new(
            Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap())),
            GlobalConfig::default(),
            None,
            Some(tmp.path().join("live.yaml")),
        );
        live.configure_as_operator(&set("auth.mcp", "true"))
            .await
            .unwrap();
        assert!(live.auth_mcp(), "with no pin the live config answers");
        assert!(!live.is_open_tier(&crate::scope::Scope::Anonymous));
    }

    /// `configure show` on a daemon that binds an address other machines can
    /// reach over a loopback configuration (a `serve --http` flag) reports
    /// the default `auth.mcp` and `auth.oauth` rows as that daemon resolved
    /// them, so the settings view agrees with the door. A value that was set
    /// is shown as set.
    #[tokio::test]
    async fn the_settings_view_reports_auth_mcp_for_the_bound_address() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap())),
            GlobalConfig::default(),
            None,
            Some(tmp.path().join("bound.yaml")),
        )
        .with_auth_mcp_pinned(crystalline_core::config::McpAuth::resolve(
            None,
            Some("0.0.0.0:7411"),
        ));
        let row = |shown: &Value, key: &str| {
            shown["settings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["key"] == key)
                .cloned()
                .unwrap()
        };
        let shown = engine
            .configure_as_operator(&ConfigureAction::Show)
            .await
            .unwrap();
        assert_eq!(row(&shown, "auth.mcp")["value"], "true");
        assert_eq!(row(&shown, "auth.mcp")["source"], "default");
        assert_eq!(row(&shown, "auth.oauth")["value"], "true");
        assert!(engine.auth_mcp() && engine.auth_oauth());

        engine
            .configure_as_operator(&set("auth.mcp", "false"))
            .await
            .unwrap();
        let shown = engine
            .configure_as_operator(&ConfigureAction::Show)
            .await
            .unwrap();
        assert_eq!(row(&shown, "auth.mcp")["value"], "false");
        assert_ne!(row(&shown, "auth.mcp")["source"], "default");
        assert_eq!(row(&shown, "auth.oauth")["value"], "false");
    }

    /// With `service.read_only` saved in the document, the operator can still
    /// change the settings (that is how the flag is taken out again), while
    /// an agent's settings change and every knowledge write stay refused. In
    /// file mode a read-only instance refuses the operator too, as before.
    #[tokio::test]
    async fn a_read_only_document_takes_settings_from_the_operator() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, tmp) = engine_on(doc.clone()).await;
        engine
            .configure(&set("service.read_only", "true"))
            .await
            .unwrap();
        let engine = engine.with_read_only(true);
        let err = engine
            .configure(&set("service.response_format", "json"))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::ReadOnly), "{err}");
        let err = engine
            .provision(&ProvisionAction::Apply, &crate::scope::Scope::Unrestricted)
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::ReadOnly), "{err}");
        let err = engine
            .delete_engram_as(
                &DeleteParams {
                    identifier: "anything".into(),
                    domain: "base-only".into(),
                    expected_checksum: None,
                },
                None,
                &crate::scope::Scope::Unrestricted,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::ReadOnly), "{err}");

        engine
            .configure_as_operator(&ConfigureAction::Unset {
                key: "service.read_only".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            doc.stored().unwrap()["service"]["read_only"],
            serde_json::Value::Null
        );
        assert!(engine.read_only(), "the running engine keeps its mode");

        let store = TursoStore::open_in_memory().await.unwrap();
        let file_engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            Some(tmp.path().join("file-mode.yaml")),
        )
        .with_read_only(true);
        let err = file_engine
            .configure_as_operator(&set("service.response_format", "json"))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::ReadOnly), "{err}");
        let err = file_engine
            .provision_as_operator(&ProvisionAction::Apply, &crate::scope::Scope::Unrestricted)
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::ReadOnly), "{err}");
    }

    /// An unset in document mode clears the document only; when config.yaml
    /// still holds the key, the answer says the value comes from there, with
    /// the path for the owner only.
    #[tokio::test]
    async fn an_unset_of_a_base_key_names_config_yaml() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, tmp) = engine_on(doc.clone()).await;
        let unset = ConfigureAction::Unset {
            key: "search.retired_weight".into(),
        };
        let view = crate::owner_call::within(engine.configure(&unset))
            .await
            .unwrap();
        let note = view["note"].as_str().unwrap_or_default();
        assert!(
            note.contains(&format!(
                "the value comes from config.yaml at {}, which this command does not change",
                tmp.path().join("config.yaml").display()
            )),
            "{view}"
        );
        let view = engine.configure(&unset).await.unwrap();
        assert!(
            view["note"].as_str().unwrap_or_default().contains(
                "the value comes from the server's config.yaml, which this command does not change"
            ),
            "{view}"
        );
        // A key config.yaml does not hold gets no such sentence.
        let view = engine
            .configure(&ConfigureAction::Unset {
                key: "service.response_format".into(),
            })
            .await
            .unwrap();
        assert!(
            !view["note"]
                .as_str()
                .unwrap_or_default()
                .contains("config.yaml"),
            "{view}"
        );
    }

    /// A save stores the document alone: no base domain, no base setting,
    /// no environment value or domain, no database block. The effective
    /// configuration still has all of them, and config.yaml is untouched.
    #[tokio::test]
    async fn a_document_save_stores_document_only_state() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, bytes, tmp) = engine_on(doc.clone()).await;
        engine
            .configure(&set("service.response_format", "json"))
            .await
            .unwrap();
        engine.domain_add_virtual("fresh").await.unwrap();
        let stored = doc.stored().unwrap();
        assert_eq!(stored["service"]["response_format"], "json", "{stored}");
        let names: Vec<_> = stored["domains"].as_object().unwrap().keys().collect();
        assert_eq!(names, ["fresh"], "{stored}");
        assert!(stored.get("search").is_none(), "{stored}");
        assert!(stored.get("database").is_none(), "{stored}");

        let effective = engine.config();
        assert!(effective.domains.contains_key("base-only"));
        assert!(effective.domains.contains_key("fresh"));
        assert!(effective.domains.contains_key("from-env"));
        let search = effective.search.unwrap();
        assert_eq!(search.salience_weight, Some(0.3));
        assert_eq!(search.retired_weight, Some(0.1));
        assert_eq!(
            std::fs::read(tmp.path().join("config.yaml")).unwrap(),
            bytes
        );
    }

    /// Document mode never reads config.yaml again: an edit of the file
    /// after start is not seen, and the document in memory is the truth.
    #[tokio::test]
    async fn document_mode_reads_memory_not_the_file() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, tmp) = engine_on(doc).await;
        let mut edited = base();
        edited
            .domains
            .insert("added-by-hand".into(), DomainEntry::virtual_domain());
        crystalline_core::config::save_yaml(&tmp.path().join("config.yaml"), &edited).unwrap();
        let names = engine.registered_domain_names();
        assert!(names.contains("base-only"));
        assert!(!names.contains("added-by-hand"), "{names:?}");
    }

    /// The document decides, not the file, so the file is not named to the
    /// owner either.
    #[tokio::test]
    async fn an_unknown_domain_in_document_mode_names_no_file() {
        let (engine, _, _tmp) = engine_on(Arc::new(MemoryDocument::default())).await;
        let error = crate::owner_call::within(async { engine.domain_entry("nope") })
            .await
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("domain 'nope' not registered"), "{error}");
        assert!(!error.contains("config"), "{error}");
    }

    #[tokio::test]
    async fn a_failed_document_save_changes_nothing() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, _tmp) = engine_on(doc.clone()).await;
        let before = engine.config();
        *doc.fail.lock().unwrap() = Some(EngineError::Internal("down".into()));
        let err = engine
            .configure(&set("service.response_format", "json"))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Internal(_)), "{err}");
        assert_eq!(engine.config(), before);
        assert_eq!(doc.stored(), None);
    }

    /// A save the database did not confirm: memory becomes what is stored.
    /// When the read back shows the change landed, the verb goes on as after
    /// a plain save; otherwise the answer says which way it went.
    #[tokio::test]
    async fn an_unconfirmed_save_takes_what_is_stored() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, _tmp) = engine_on(doc.clone()).await;

        // Stored after all: a plain success.
        *doc.fail_after_store.lock().unwrap() =
            Some(EngineError::ConfigMaybeStored("no answer".into()));
        engine
            .configure(&set("service.response_format", "json"))
            .await
            .unwrap();
        assert_eq!(
            doc.stored().unwrap()["service"]["response_format"],
            "json",
            "the change is stored"
        );
        assert_eq!(
            engine.config().service.unwrap().response_format,
            Some(crystalline_core::config::ResponseFormat::Json)
        );
        assert!(engine.config().domains.contains_key("base-only"));

        // Not stored: memory is what is stored, the earlier change.
        *doc.fail.lock().unwrap() = Some(EngineError::ConfigMaybeStored("no answer".into()));
        let err = engine
            .configure(&set("service.response_format", "toon"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("was not stored"), "{err}");
        assert_eq!(
            engine.config().service.unwrap().response_format,
            Some(crystalline_core::config::ResponseFormat::Json)
        );

        // The read back fails too: memory stays as it was.
        *doc.fail.lock().unwrap() = Some(EngineError::ConfigMaybeStored("no answer".into()));
        *doc.fail_load.lock().unwrap() = Some(EngineError::Internal("down".into()));
        let err = engine
            .configure(&set("service.response_format", "toon"))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::ConfigMaybeStored(_)), "{err}");
        assert!(
            err.to_string().contains("may or may not be stored"),
            "{err}"
        );
        assert_eq!(
            engine.config().service.unwrap().response_format,
            Some(crystalline_core::config::ResponseFormat::Json)
        );
    }

    /// A domain add whose save the database did not confirm but which landed
    /// runs on like a plain success: registered, and its folder synced into
    /// the index.
    #[tokio::test]
    async fn a_landed_unconfirmed_domain_add_is_indexed() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, tmp) = engine_on(doc.clone()).await;
        let folder = tmp.path().join("team");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("MANIFEST.md"),
            crystalline_core::manifest_template("team", "2026-11-17"),
        )
        .unwrap();
        std::fs::write(
            folder.join("landed.md"),
            "---\ntitle: Landed\ntype: note\nstatus: current\n---\n\n# Landed\n\nA fact.\n",
        )
        .unwrap();
        *doc.fail_after_store.lock().unwrap() =
            Some(EngineError::ConfigMaybeStored("no answer".into()));
        let added = engine
            .domain_add_local(Some("team"), Some(folder.to_str().unwrap()))
            .await
            .unwrap();
        assert_eq!(added["domain"], "team", "{added}");
        assert_eq!(
            added["sync"]["reports"][0]["added"], 2,
            "the folder was indexed: {added}"
        );
        let stored = doc.stored().unwrap();
        assert!(stored["domains"].get("team").is_some(), "{stored}");
        assert!(engine.registered_domain_names().contains("team"));
    }

    #[tokio::test]
    async fn removing_a_base_only_domain_is_refused() {
        let doc = Arc::new(MemoryDocument::default());
        let (engine, _, tmp) = engine_on(doc.clone()).await;
        let err = crate::owner_call::within(engine.domain_remove("base-only"))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        assert_eq!(
            err.to_string(),
            format!(
                "domain 'base-only' comes from config.yaml at {}; edit that file",
                tmp.path().join("config.yaml").display()
            )
        );
        // Anybody but the owner reads it without the path.
        let err = engine.domain_remove("base-only").await.unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        assert_eq!(
            err.to_string(),
            "domain 'base-only' comes from the server's config.yaml; edit that file"
        );
        // A rename of it refuses before its first step.
        let err = engine
            .rename_domain_local(
                "base-only",
                "renamed",
                NameOrigin::Explicit,
                &crate::scope::Scope::Unrestricted,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        // The whole removal refuses before it purges or sweeps anything.
        let err = engine
            .unregister_domain("base-only", &crate::scope::Scope::Unrestricted, true, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        assert_eq!(doc.stored(), None);
        assert!(engine.config().domains.contains_key("base-only"));
    }

    /// A base domain the document shadows (its review mode was changed, which
    /// copies the entry into the document) is still the base's: removing,
    /// purging and renaming it are refused, and nothing is dropped, purged or
    /// moved.
    #[tokio::test]
    async fn a_shadowed_base_domain_is_not_removed_or_renamed() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("team");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("MANIFEST.md"),
            "---\ntitle: team\ntype: manifest\nstatus: active\n---\n# team\n",
        )
        .unwrap();
        std::fs::write(
            folder.join("note.md"),
            "---\ntitle: note\ntype: note\nstatus: active\n---\nbody\n",
        )
        .unwrap();
        let mut entry = DomainEntry::file(folder.clone());
        entry.review = Some(crystalline_core::config::ReviewMode::Overlay);
        entry.origin = Some(crystalline_core::config::OriginConfig {
            repo: "acme/team".into(),
            path: None,
            branch: Some("main".into()),
            poll_secs: None,
        });
        let mut base = GlobalConfig::default();
        base.domains.insert("team".into(), entry);
        let path = tmp.path().join("config.yaml");
        crystalline_core::config::save_yaml(&path, &base).unwrap();
        let doc = Arc::new(MemoryDocument::default());
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            Some(path.clone()),
        )
        .with_state_dir(tmp.path().join("state"))
        .with_persisted(
            PersistedConfig::Document {
                doc: doc.clone(),
                base: Some(path),
            },
            Some(base),
        )
        .unwrap();
        let scope = crate::scope::Scope::Unrestricted;

        // Leaving review mode shadows the base entry in the document.
        engine
            .set_review_mode(
                "team",
                None,
                ReviewModeConfirm::Confirmed { folds: Vec::new() },
                &scope,
            )
            .await
            .unwrap();
        let shadowed = doc.stored().unwrap();
        assert!(shadowed["domains"]["team"].is_object(), "{shadowed}");
        assert!(engine.config().domains["team"].review.is_none());

        let err = engine.domain_remove("team").await.unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        assert!(
            err.to_string()
                .contains("comes from the server's config.yaml"),
            "{err}"
        );
        let err = engine
            .unregister_domain("team", &scope, true, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        let err = engine
            .rename_domain_local("team", "renamed", NameOrigin::Explicit, &scope)
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");

        // Nothing dropped, purged or moved.
        assert_eq!(doc.stored().unwrap(), shadowed);
        assert!(engine.config().domains.contains_key("team"));
        assert!(engine.registered_domain_names().contains("team"));
        assert!(folder.join("note.md").is_file());
        assert!(!tmp.path().join("renamed").exists());
    }

    /// File mode is what it always was: no document, the file written.
    #[tokio::test]
    async fn file_mode_writes_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            Some(path.clone()),
        );
        assert!(!engine.config_in_document());
        engine
            .configure(&set("service.response_format", "json"))
            .await
            .unwrap();
        let mut expected = GlobalConfig::default();
        settings::apply(&mut expected, "service.response_format", "json").unwrap();
        let theirs = tmp.path().join("theirs.yaml");
        crystalline_core::config::save_yaml(&theirs, &expected).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            std::fs::read(&theirs).unwrap()
        );
    }
}

#[cfg(test)]
mod unreadable_file_tests {
    use super::*;
    use crate::failure_watch::tests::capture;
    use crystalline_index::TursoStore;
    use crystalline_remote::reflections_takeover::HomeKey;

    /// A caller who is not the owner is sent to the log, so the log has the
    /// path and the reason, without the value.
    #[tokio::test]
    async fn a_refusal_without_details_leaves_them_in_the_log() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        let broken = "domains: {}\ndatabase: postgres://u:hunter2@h/db\n";
        std::fs::write(&path, broken).unwrap();
        let store = Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
        let engine = Engine::new(store, GlobalConfig::default(), None, Some(path.clone()))
            .with_state_dir(tmp.path().join("state"));
        let set = ConfigureAction::Set {
            key: "service.response_format".into(),
            value: "json".into(),
        };

        let (lines, _guard) = capture();
        let refused = engine.configure(&set).await.unwrap_err().to_string();
        assert_eq!(refused, CONFIG_UNREADABLE);
        let warned: Vec<String> = lines
            .take()
            .into_iter()
            .filter(|l| l.contains("WARN"))
            .collect();
        assert_eq!(warned.len(), 1, "{warned:?}");
        let logged_path = format!("{:?}", path.display().to_string());
        assert!(warned[0].contains(&logged_path), "{warned:?}");
        assert!(warned[0].contains("database: invalid type"), "{warned:?}");
        assert!(!warned[0].contains("hunter2"), "{warned:?}");

        let refused = crate::owner_call::within(engine.configure(&set))
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains(&path.display().to_string()), "{refused}");
        assert!(refused.contains("database: invalid type"), "{refused}");
        assert!(!refused.contains("hunter2"), "{refused}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
    }

    /// Four places keep the text of an error, and other people read it there
    /// later: the last pull, a restore, a takeover and a move of the evolve
    /// home. None of them keeps what only the owner was told.
    #[tokio::test]
    async fn a_kept_error_does_not_say_what_only_the_owner_was_told() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(&path, "database: hunter2\n").unwrap();
        let store = Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
        let engine = Engine::new(store, GlobalConfig::default(), None, Some(path))
            .with_state_dir(tmp.path().join("state"));
        let unset = ConfigureAction::Unset {
            key: "service.response_format".into(),
        };
        let (refused, unknown) = crate::owner_call::within(async {
            (
                engine.configure(&unset).await.unwrap_err(),
                engine.domain_entry("x").unwrap_err(),
            )
        })
        .await;
        for (error, kept) in [
            (refused, CONFIG_UNREADABLE),
            (unknown, "domain 'x' not registered; registered: []"),
        ] {
            assert!(error.to_string().contains("config.yaml"), "{error}");
            let now = std::time::Instant::now();
            let failed = Err(error);
            engine.record_pull("pulled", &failed);
            let Err(error) = failed else { unreachable!() };
            let failed = Err(error);
            engine.settle_restore_attempt("restored", &failed, now);
            let Err(error) = failed else { unreachable!() };
            let failed = Err(error);
            for key in HomeKey::ALL {
                engine.settle_takeover_step("taken", key, &failed, now);
            }
            assert_eq!(
                engine.origin_poller.last_result("pulled").unwrap().0,
                crate::poller::DomainPollOutcome::Error(kept.to_string())
            );
            for domain in ["restored", "taken"] {
                let errors = engine.restore_errors.lock().unwrap();
                assert_eq!(errors[domain], kept, "{domain}");
            }
            let errors = engine.takeovers.move_errors.lock().unwrap();
            assert_eq!(errors["taken"], kept);
        }
    }
}

/// `embeddings.acceleration` takes effect when the engine starts: every layer
/// the configuration comes from counts, and a later change waits.
#[cfg(test)]
mod acceleration_tests {
    use super::*;
    use crate::persisted::{MemoryDocument, PersistedConfig};
    use crystalline_index::TursoStore;
    use crystalline_index::device::{OffBy, acceleration_off};

    async fn engine_over(config: GlobalConfig, path: Option<std::path::PathBuf>) -> Engine {
        let store = TursoStore::open_in_memory().await.unwrap();
        Engine::new(Arc::new(StoreLock::new(store)), config, None, path)
    }

    fn switched_off() -> GlobalConfig {
        serde_yaml_ng::from_str("embeddings:\n  acceleration: off\n").unwrap()
    }

    #[tokio::test]
    async fn the_engine_takes_the_setting_at_start_from_every_layer() {
        // The variable would hide what the engine set.
        if std::env::var_os(crystalline_index::device::ACCELERATION_ENV).is_some() {
            return;
        }
        struct PutBack(bool);
        impl Drop for PutBack {
            fn drop(&mut self) {
                crystalline_index::device::set_acceleration_setting(self.0);
            }
        }
        let _put_back = PutBack(acceleration_off() == Some(OffBy::Setting));
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");

        // config.yaml.
        let engine = engine_over(switched_off(), Some(path.clone())).await;
        assert_eq!(acceleration_off(), Some(OffBy::Setting));
        // A running engine saves the change and keeps what it started with.
        crystalline_core::config::save_yaml(&path, &switched_off()).unwrap();
        engine
            .configure(&ConfigureAction::Set {
                key: "embeddings.acceleration".into(),
                value: "auto".into(),
            })
            .await
            .unwrap();
        assert_eq!(acceleration_off(), Some(OffBy::Setting));

        // The environment over the file.
        let engine = engine_over(GlobalConfig::default(), None).await;
        assert_eq!(acceleration_off(), None);
        let overlay = EnvOverlay::from_vars([(
            "CRYSTALLINE_EMBEDDINGS_ACCELERATION".to_string(),
            "off".to_string(),
        )])
        .unwrap();
        // Parsing the variable alone switches nothing.
        assert_eq!(acceleration_off(), None);
        let _engine = engine.with_env_overlay(overlay);
        assert_eq!(acceleration_off(), Some(OffBy::Setting));

        // The document in the database.
        let _engine = engine_over(GlobalConfig::default(), None).await;
        assert_eq!(acceleration_off(), None);
        let engine = engine_over(switched_off(), None).await;
        crystalline_index::device::set_acceleration_setting(false);
        let _engine = engine
            .with_persisted(
                PersistedConfig::Document {
                    doc: Arc::new(MemoryDocument::default()),
                    base: None,
                },
                None,
            )
            .unwrap();
        assert_eq!(acceleration_off(), Some(OffBy::Setting));
    }
}
