use super::*;

impl Engine {
    // --- domain add (local and virtual) ---------------------------------------

    /// Create or adopt a local file domain and bring it into the index, the
    /// non-GitHub half of `add_domain`. Resolves the on-disk root (an explicit
    /// `folder`, otherwise `<domains_root>/<name>`), decides the registration
    /// and only then creates it, scaffolds a
    /// `MANIFEST.md` when the folder does not already carry one (so a fresh
    /// folder becomes a domain and an existing one is adopted in place, its
    /// files untouched), registers it in the global config and syncs.
    ///
    /// At least one of `name`/`folder` is required. Without `name`, the name is
    /// derived from the folder's basename (auto-suffixed on collision); with an
    /// explicit `name`, a different-folder or virtual clash is refused. Pointing
    /// at a folder already registered adopts it idempotently. Refuses on a
    /// read-only instance; no `github.enabled` gate, so it works on a fresh
    /// install. Returns `{ domain, root, kind, manifest_created, adopted, sync }`.
    pub async fn domain_add_local(
        &self,
        name: Option<&str>,
        folder: Option<&str>,
    ) -> Result<Value> {
        self.domain_add_local_as(name, folder, &crate::scope::Scope::Unrestricted)
            .await
    }

    /// [`Engine::domain_add_local`] for `scope`, which decides only how the
    /// report's note names a connected server: by name for the machine
    /// owner, not at all for anyone else.
    pub async fn domain_add_local_as(
        &self,
        name: Option<&str>,
        folder: Option<&str>,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        if name.is_none() && folder.is_none() {
            return Err(EngineError::Invalid(
                "provide a domain name, a folder, or both".to_string(),
            ));
        }
        // Before the folder is created or a MANIFEST scaffolded: the
        // registration at the end would refuse a file that does not parse.
        self.refuse_a_config_that_does_not_parse()?;
        // Before the configuration changes and before the default folder is
        // derived: an install whose domains live in the old default root
        // keeps it, and a first add is recorded however it is placed.
        let mut pin = self.pin_before_registration();

        // Against every registration this instance has, not the startup
        // snapshot alone: a domain the CLI registered after this engine
        // started is in the file and would otherwise be re-registered over,
        // or handed a name derived as if it were free.
        let mut cfg = self.config();
        cfg.domains = self.registered_domain_entries();

        // A name a connected server already gave out is the mount's; a new
        // local domain under it is the latecomer and gets the local suffix
        // (decision D13), before the default folder is derived from it. A
        // registration of that name here keeps its name.
        let mut wanted = name.map(str::to_string);
        let beside = name.map(|n| self.beside_mounts(n));
        let name = beside.as_deref();
        if let Some(n) = name {
            // An env-defined domain of this name is owned by its variable.
            if let Some(env) = self.overlay.env_domain(n) {
                return Err(EngineError::Conflict(format!(
                    "domain '{n}' is defined by the environment variable {}; unset it to manage this domain in the config file",
                    env.var
                )));
            }
            // A name nothing holds is a new registration, and a new name is
            // checked before anything touches the disk: the default folder is
            // `<domains_root>/<name>`, so `../up` would otherwise be created
            // beside the root before the refusal. A registered name is never
            // re-checked here; the decision below adopts or refuses it.
            if !cfg.domains.contains_key(n) {
                validate_domain_name(n).map_err(EngineError::Invalid)?;
            }
        }

        // An explicit folder wins; otherwise a named domain lands under the
        // configured root at `<root>/<name>`.
        let mut default_root = None;
        let root = match folder {
            Some(f) => crystalline_core::config::expand_tilde(f),
            None => {
                let domains_root = self.fresh_domains_root(&pin)?;
                let root =
                    origin::default_domain_folder(&domains_root, name.expect("checked above"));
                default_root = Some(domains_root);
                root
            }
        };
        // Decided on the folder as it will be spelled once it exists, before
        // anything is created: a refused add leaves no folder behind. A
        // folder that is not there yet is its nearest existing ancestor,
        // canonicalized, with the rest appended, so `/tmp` on macOS and
        // Windows' verbatim prefix compare equal before and after creation.
        let planned = crate::rename::canonical_path(&root);

        // Decide the domain name, whether we adopt an existing registration,
        // and how the name was arrived at. A caller-given name is always
        // explicit; a name derived from the folder's MANIFEST or, failing
        // that, its basename is derived. `taken` for the MANIFEST-declared
        // name is the one rule every surface uses: a registered local
        // name, or any spelling the name table already resolves - not just
        // another file domain at a different path, which is all
        // `unique_domain_name`'s own fallback checks.
        let (domain_name, adopted, origin) = match name {
            Some(n) => match decide_registration(
                n,
                cfg.domains.get(n),
                &RegistrationRequest::File { root: &planned },
            ) {
                Registration::Adopt => (n.to_string(), true, NameOrigin::Explicit),
                Registration::Register => {
                    self.refuse_case_twin(n, None, scope).await?;
                    (n.to_string(), false, NameOrigin::Explicit)
                }
                Registration::Conflict(msg) => return Err(EngineError::Conflict(msg)),
            },
            // No name: adopt an existing registration of this exact folder,
            // else the MANIFEST's own declared name (stepped if taken), else
            // a fresh unique name derived from the folder basename.
            None => match existing_file_domain_at(&planned, &cfg) {
                Some(existing) => (existing.to_string(), true, NameOrigin::Derived),
                None => {
                    let table = self.name_table_now().await;
                    let manifest_name = domain_name_at(&planned);
                    let choice = choose_domain_name(
                        None,
                        manifest_name.as_deref(),
                        || unique_domain_name(&planned, &cfg),
                        |candidate| {
                            cfg.domains.contains_key(candidate)
                                || table.resolve(candidate).is_some()
                                || case_twin(candidate, None, cfg.domains.iter()).is_some()
                        },
                    );
                    let name = self.beside_mounts(&choice.name);
                    wanted = Some(choice.name);
                    (name, false, choice.origin)
                }
            },
        };
        let wanted = wanted.unwrap_or_else(|| domain_name.clone());
        if !adopted {
            pin.refuse_a_new_domain()?;
            self.set_aside_orphan_kept(&domain_name);
        }

        // Decided: only now does the folder come into being, and the root
        // with it when the domain lands at the default placement.
        if let Some(domains_root) = &default_root {
            root_pin::prepare_default_root(domains_root)?;
        }
        std::fs::create_dir_all(&root).map_err(|e| {
            EngineError::Internal(format!("creating domain directory {}: {e}", root.display()))
        })?;
        let canonical = std::fs::canonicalize(&root)
            .map_err(|e| EngineError::Internal(format!("resolving {}: {e}", root.display())))?;

        // Create-or-adopt: scaffold a MANIFEST.md only when the folder lacks one.
        let manifest = canonical.join("MANIFEST.md");
        let manifest_created = if manifest.exists() {
            false
        } else {
            let today = time::today_utc().ymd();
            std::fs::write(
                &manifest,
                crystalline_core::manifest_template(&domain_name, &today),
            )
            .map_err(|e| EngineError::Internal(format!("writing {}: {e}", manifest.display())))?;
            true
        };

        // Register a genuinely new domain, mirroring `origin_add`'s write-lock-
        // first file-then-effective pattern so a concurrent read never observes a
        // half-applied config and no env value bakes into the saved file. An
        // adopted registration is already in the config.
        if !adopted {
            let mut file_guard = self.file_config.write().unwrap();
            let mut file = self.fresh_file_config(&file_guard)?;
            file.domains.insert(
                domain_name.clone(),
                DomainEntry::file(canonical.clone()).with_name_origin(origin),
            );
            self.commit_config(&mut file_guard, file)?;
        }
        if !adopted {
            self.sync_sources_local();
        }

        // Tell a running daemon's watcher to watch the new root; an adopted
        // domain is already watched. This engine's own sync runs regardless.
        if !adopted && let Some(tx) = &self.watch_tx {
            let _ = tx.send(WatchEvent::Add(domain_name.clone(), canonical.clone()));
        }

        let sync = self.sync(Some(&domain_name)).await?;
        // Best effort: a registration that already landed and synced must not
        // be undone by a MANIFEST write that fails afterwards.
        if let Err(e) = self.write_back_domain_name(&domain_name).await {
            tracing::warn!(
                domain = %domain_name,
                error = %e,
                "writing the domain name back into its MANIFEST failed"
            );
        }
        self.refresh_names().await;
        // A reference elsewhere may already name this domain, and it waited
        // pending while nothing answered to the prefix. Its own domain's next
        // sync is not coming on its own, so it is bound here.
        self.resolve_references_into(&domain_name).await;
        if !self.request_embed()
            && let Err(e) = self.embed_pending().await
        {
            tracing::warn!("embedding after creating '{domain_name}' failed: {e}");
        }

        let mut result = json!({
            "domain": domain_name,
            "root": canonical.display().to_string(),
            "kind": "file",
            "manifest_created": manifest_created,
            "adopted": adopted,
            "sync": sync,
        });
        self.append_name_fields(&mut result, &domain_name).await?;
        self.note_beside_mounts(&mut result, &wanted, &domain_name, scope);
        Ok(result)
    }

    /// Create a virtual (database-backed) domain, the DB half of `add_domain`.
    /// Registers a `DomainEntry::virtual_domain()` in the global config, then
    /// scaffolds a `MANIFEST.md` engram into the database (a no-op when one is
    /// already present). Re-creating an existing virtual domain is idempotent; a
    /// file domain of the same name is refused. No filesystem root, no watcher,
    /// no sync. Refuses on a read-only instance; no `github.enabled` gate.
    /// Returns `{ domain, kind, manifest_created, registered }`.
    pub async fn domain_add_virtual(&self, name: &str) -> Result<Value> {
        self.domain_add_virtual_as(name, &crate::scope::Scope::Unrestricted)
            .await
    }

    /// [`Engine::domain_add_virtual`] for `scope`, which decides only how the
    /// report's note names a connected server.
    pub async fn domain_add_virtual_as(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        // Recorded like every registration, so a later file domain under the
        // old default root is not mistaken for an install from before 0.37.
        let mut pin = self.pin_before_registration();
        // A name a connected server already gave out is the mount's; a new
        // local domain under it is the latecomer and gets the local suffix
        // (decision D13).
        // A retry is idempotent: the `<name>-local` an earlier add of the same
        // name registered is answered again rather than counted past.
        let wanted = name;
        let beside = self.beside_mounts(wanted);
        let first = format!("{wanted}-{}", crystalline_remote::LOCAL_SUFFIX);
        let earlier_virtual = beside != wanted
            && self
                .config
                .read()
                .unwrap()
                .domains
                .get(&first)
                .is_some_and(DomainEntry::is_virtual);
        let name = &if earlier_virtual { first } else { beside };
        if let Some(env) = self.overlay.env_domain(name) {
            return Err(EngineError::Conflict(format!(
                "domain '{name}' is defined by the environment variable {}; unset it to manage this domain in the config file",
                env.var
            )));
        }
        // The same source this path always read (this instance's own
        // config), not `registered_domain_entries()`: a discovered-only entry
        // must not be adopted here without being written to the config.
        let existing = self.config.read().unwrap().domains.get(name).cloned();
        let is_new =
            match decide_registration(name, existing.as_ref(), &RegistrationRequest::Virtual) {
                Registration::Adopt => false,
                Registration::Register => {
                    validate_domain_name(name).map_err(EngineError::Invalid)?;
                    self.refuse_case_twin(name, None, scope).await?;
                    true
                }
                Registration::Conflict(msg) => return Err(EngineError::Conflict(msg)),
            };

        // Register before scaffolding: `scaffold_virtual_manifest` reads the
        // content source, which requires the domain to already be registered.
        // A domain added this way is always named on purpose: there is no
        // repository or folder to derive a default from.
        if is_new {
            pin.refuse_a_new_domain()?;
            self.set_aside_orphan_kept(name);
            let mut file_guard = self.file_config.write().unwrap();
            let mut file = self.fresh_file_config(&file_guard)?;
            // Asked again of the file as it is now, under the guard: another
            // process may have registered this name since the snapshot above
            // was read. A file domain there is refused, not overwritten; a
            // virtual one is the same registration and is kept as it is.
            // In document mode the base's domains are registered too.
            let registered = self.persisted_view(&file)?.into_owned();
            match decide_registration(
                name,
                registered.domains.get(name),
                &RegistrationRequest::Virtual,
            ) {
                Registration::Conflict(msg) => return Err(EngineError::Conflict(msg)),
                Registration::Adopt => self.adopt_config(&mut file_guard, file)?,
                Registration::Register => {
                    if let Some(twin) = case_twin(name, None, registered.domains.iter()) {
                        return Err(EngineError::Conflict(case_twin_refusal(name, &twin)));
                    }
                    file.domains.insert(
                        name.to_string(),
                        DomainEntry::virtual_domain().with_name_origin(NameOrigin::Explicit),
                    );
                    self.commit_config(&mut file_guard, file)?;
                }
            }
        }
        if is_new {
            self.sync_sources_local();
        }

        let today = time::today_utc().ymd();
        let scaffold = self
            .scaffold_virtual_manifest(name, &crystalline_core::manifest_template(name, &today))
            .await?;
        let manifest_created = scaffold
            .get("created")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Best effort, for the same reason the local path's write-back is:
        // the registration already landed and must not be undone by a
        // MANIFEST write that fails afterwards. A no-op whenever the scaffold
        // above already declared the name, which is the common case.
        if let Err(e) = self.write_back_domain_name(name).await {
            tracing::warn!(
                domain = %name,
                error = %e,
                "writing the domain name back into its MANIFEST failed"
            );
        }
        // Once, after the write-back: a MANIFEST engram that was already in
        // the index (another instance over the same index wrote it) may
        // declare a name, and a virtual domain's declared name is only read
        // by a refresh.
        self.refresh_names().await;
        // As for a file domain: a reference elsewhere that already named this
        // one binds now rather than on its own domain's next sync.
        self.resolve_references_into(name).await;

        let mut result = json!({
            "domain": name,
            "kind": "virtual",
            "manifest_created": manifest_created,
            "registered": is_new,
        });
        self.append_name_fields(&mut result, name).await?;
        self.note_beside_mounts(&mut result, wanted, name, scope);
        Ok(result)
    }

    /// Write `domain_name: <local>` into the MANIFEST of `local` when it
    /// declares none and [`needs_manifest_write_back`] says so, from a fresh
    /// read of the registration and the MANIFEST as they stand now - not from
    /// whatever a caller decided a moment ago, which is what makes this safe
    /// to call unconditionally after every registration, adoption included.
    /// A team domain (`entry.origin` set) never qualifies, whatever its
    /// name's origin: the owner adds the name upstream by hand, so this
    /// never plants a pending local change that would block review mode or
    /// conflict with what the owner adds later.
    ///
    /// Goes through the ordinary source-edit path (`DomainView::for_write`
    /// plus [`Engine::apply_source_edit`]), the way
    /// [`Engine::set_manifest_policies`] writes a policy key: a review-mode
    /// domain gets a draft, which counts as written.
    /// [`crate::scope::Scope::Unrestricted`] is the acting scope, the same
    /// one every other write this engine makes on its own account uses -
    /// there is no external caller here to carry a scope from.
    ///
    /// Returns whether it wrote. Never returns `Ok(true)` twice in a row for
    /// an unchanged MANIFEST: the second call reads a `domain_name` the first
    /// one just wrote and answers `Ok(false)`.
    pub(crate) async fn write_back_domain_name(&self, local: &str) -> Result<bool> {
        let entry = self.domain_entry(local)?;
        // A read-only domain keeps its MANIFEST as the team wrote it; the
        // name stays the registration's.
        if self.domain_is_read_only(local).await {
            return Ok(false);
        }
        let scope = crate::scope::Scope::Unrestricted;
        let view = DomainView::for_write(self, local, &scope).await?;
        let (desc, source) = view.resolve("manifest").await?;
        super::refuse_unless_manifest_row(local, &desc.path)?;
        let current = view.text_at(&source, &desc).await?.ok_or_else(|| {
            EngineError::Internal(format!(
                "the MANIFEST of '{local}' vanished between registering it and writing its \
                 name back"
            ))
        })?;
        let manifest_declares = domain_name_of_source(&current).is_some();
        if !needs_manifest_write_back(&entry, manifest_declares) {
            return Ok(false);
        }
        let overlay = view.actor().map(str::to_string);
        let actor = self.actor_for(None, overlay.as_deref());
        let local_owned = local.to_string();
        self.apply_source_edit(
            &desc,
            &source,
            &view,
            None,
            &actor,
            None,
            &scope,
            move |current| {
                Ok(crystalline_core::manifest::set_declared_name(
                    current,
                    &local_owned,
                ))
            },
        )
        .await?;
        Ok(true)
    }

    /// Add the fields every registration result carries about the name it
    /// landed on: `name_origin` (the registration's, `null` for a legacy
    /// entry nothing has inferred yet), `canonical_name` and `aliases` (from
    /// the name table), and `shadowed`. When `local`'s own canonical name is
    /// shadowed - another domain's local name already owns it - a `note`
    /// explains it in the one sentence every surface shows, so a caller who
    /// registered by folder or by a bare name learns it without a second
    /// call.
    ///
    /// Reads the name table as it stands: every caller has already run
    /// `refresh_names` since its own write, so this costs no rebuild of its
    /// own.
    pub(crate) async fn append_name_fields(&self, result: &mut Value, local: &str) -> Result<()> {
        let entry = self.domain_entry(local)?;
        let table = self.name_table_now().await;
        let canonical_name = table.canonical(local).unwrap_or(local).to_string();
        let aliases = table.aliases(local).to_vec();
        let shadowed = table.is_shadowed(local);
        if let Value::Object(map) = result {
            map.insert("name_origin".to_string(), json!(entry.name_origin));
            map.insert("canonical_name".to_string(), json!(canonical_name));
            map.insert("aliases".to_string(), json!(aliases));
            map.insert("shadowed".to_string(), json!(shadowed));
            if shadowed {
                map.insert(
                    "note".to_string(),
                    json!(crystalline_core::names::shadowed_note(
                        &canonical_name,
                        local
                    )),
                );
            }
        }
        Ok(())
    }

    /// What a caller is told when they may see a domain and may not end it.
    ///
    /// One sentence for both surfaces, naming who can rather than saying only
    /// that the caller cannot: an instance admin always, and for a private
    /// domain its owner. The owner is never named - who owns a domain is a
    /// membership fact, and a refusal is not the place to hand it out.
    fn removal_refusal(name: &str) -> EngineError {
        EngineError::Forbidden(format!(
            "unregistering domain '{name}' is for an instance admin, or for the owner of a \
             private domain; ask an admin to remove it"
        ))
    }

    /// What a caller is told when a removal would delete a virtual domain's
    /// engrams and nothing said the loss was intended.
    ///
    /// One sentence for every surface, naming the flag in each of their
    /// spellings, because the rule is one rule and the surfaces are three. It
    /// speaks only about a virtual domain: a file or team domain's markdown is
    /// never touched by a removal, so there is nothing there to confirm.
    /// `held` is `None` when the count could not be read at all, which is a
    /// refusal in its own right: an unreadable index is not an empty one, and
    /// the one branch that decides whether knowledge is deleted must not read
    /// a failure as "there was nothing there".
    fn purge_refusal(name: &str, held: Option<i64>) -> EngineError {
        let holding = match held {
            Some(1) => "holding 1 engram".to_string(),
            Some(n) => format!("holding {n} engrams"),
            None => "whose engrams could not be counted, because the index could not be read"
                .to_string(),
        };
        EngineError::ConfirmationRequired(format!(
            "domain '{name}' is a virtual domain {holding}: its knowledge lives in the \
             database, so unregistering it DELETES those engrams and leaves no files to \
             re-adopt. Export or share what is worth keeping first, then repeat the removal \
             with purge set - 'purge: true' over MCP, '?purge=true' on the JSON API, '--purge' \
             at the command line. A file or team domain needs no purge, since a removal never \
             touches its files."
        ))
    }

    /// The kind a removal speaks about: three, where the registry itself knows
    /// two.
    ///
    /// A team domain is a file domain carrying an origin, and for every other
    /// purpose that distinction is the origin's business. It matters here
    /// because the recovery differs: re-adding the FOLDER of a team domain
    /// registers a plain local one and drops the origin, the base commit and
    /// the team connection, so a confirmation that offered that recovery would
    /// be telling somebody the wrong thing on the way to a destructive act.
    fn removal_kind(entry: &DomainEntry) -> &'static str {
        if entry.is_virtual() {
            "virtual"
        } else if entry.origin.is_some() {
            "team"
        } else {
            "file"
        }
    }

    /// What a person reads about this machine's own domain `name` when the
    /// name also stands for a connected server's domain (Task 15): its kind,
    /// its folder (none for a virtual domain) and how many engrams the index
    /// holds for it (`null` when the index could not say). Read whether or
    /// not a mount hides it.
    pub async fn local_place_facts(&self, name: &str) -> Result<Value> {
        let entry = self.domain_entry(name)?;
        let store = self.store.lock().await;
        let stats = store.domain_stats().await;
        drop(store);
        let engrams = stats
            .ok()
            .and_then(|rows| rows.iter().find(|d| d.name == name).map(|d| d.engrams));
        let path = (!entry.is_virtual())
            .then(|| entry.path.as_ref().map(|p| p.display().to_string()))
            .flatten();
        Ok(json!({
            "kind": Engine::removal_kind(&entry),
            "path": path,
            "engrams": engrams,
        }))
    }

    /// How many engrams the index holds for `name`, refusing a virtual domain
    /// that holds knowledge unless `purge` says the loss was intended.
    ///
    /// The count and the refusal come out of one read on purpose: they are the
    /// same fact asked twice, and a preview whose count disagreed with the
    /// refusal that follows it would be worse than either alone.
    ///
    /// **The KIND is the primary key of this decision, and it comes from the
    /// config entry, which cannot fail to be read.** Only a virtual domain can
    /// lose knowledge to a removal, so a file or team domain never reaches the
    /// refusal at all and its count is a display value: an unreadable index
    /// costs it nothing more than an absent number. That ordering is what keeps
    /// this gate from failing open, and it is why the kind is tested before the
    /// count rather than after it.
    ///
    /// **For a virtual domain, a count that cannot be read is a refusal.** An
    /// error from the index is not the same fact as an empty index, and reading
    /// it as one would delete somebody's only copy of their knowledge on the
    /// strength of a failed query - `domain_stats` is an aggregate sweep over
    /// every domain and can time out on a database whose targeted delete would
    /// have succeeded, so "the clear would probably have failed too" is not an
    /// argument a confirmation gate may rest on. With `purge` already set there
    /// is nothing left to confirm, so the error costs the caller only the
    /// number in the receipt.
    ///
    /// A `None` count for a virtual domain that COULD be read is a domain the
    /// index has no row for, which is one nothing ever synced; it is not
    /// knowledge to protect, since there is nothing recorded to lose. In
    /// practice that case is unreachable for a domain a caller could be looking
    /// at, because `domain_add_virtual` scaffolds a MANIFEST engram into the
    /// database from the moment the domain exists.
    async fn removal_engrams(
        &self,
        name: &str,
        entry: &DomainEntry,
        purge: bool,
    ) -> Result<RemovalCount> {
        let store = self.store.lock().await;
        let stats = store.domain_stats().await;
        drop(store);
        let counted = match &stats {
            Ok(rows) => match rows.iter().find(|d| d.name == name) {
                Some(row) => RemovalCount::Known(row.engrams),
                None => RemovalCount::Absent,
            },
            Err(_) => RemovalCount::Unreadable,
        };
        // The kind first: a file or team domain loses no knowledge here, so a
        // read that failed only costs it the number.
        if !entry.is_virtual() {
            return Ok(counted);
        }
        match (counted, purge) {
            (RemovalCount::Unreadable, false) => return Err(Engine::purge_refusal(name, None)),
            (RemovalCount::Unreadable, true) => {
                // Already confirmed: the removal proceeds. Nothing is lost
                // from the removal's own receipt, which never carried a count -
                // the number belongs to the PREVIEW, and a preview that could
                // not read it says so with `engrams_unknown`. What is lost is
                // the chance to have shown the figure before the decision, and
                // that decision was already taken. Logged rather than swallowed
                // silently, because an index that cannot be swept is worth
                // knowing about.
                tracing::warn!(
                    domain = name,
                    error = stats
                        .as_ref()
                        .err()
                        .map(|e| format!("{e:#}"))
                        .unwrap_or_default(),
                    "the engram count for '{name}' could not be read; the confirmed removal \
                     proceeds without it"
                );
            }
            (RemovalCount::Known(n), false) if n > 0 => {
                return Err(Engine::purge_refusal(name, Some(n)));
            }
            _ => {}
        }
        Ok(counted)
    }

    /// Every actor's draft count in one domain, as the index rows have them,
    /// or `None` when the index could not be asked at all.
    ///
    /// **The rows are the authority and the journal is their mirror.** A draft
    /// row can land while its journal entry fails - `write_overlay_entry`
    /// reports that as a `draft_warning` and keeps the row - so a count read
    /// from the mirror would quietly drop exactly those, in front of the calls
    /// that end somebody's unshared work for good. This is the one place a
    /// count is derived, so the removal's question, the status surfaces and the
    /// drafts route cannot answer "who is drafting here" three different ways.
    ///
    /// **A deletion counts as an entry.** A draft that takes a file away is
    /// unshared work exactly as a draft that writes one is, and a count that
    /// left it out would tell somebody they hold nothing while a removal is
    /// still theirs to lose.
    ///
    /// A pure read, and deliberately: [`ReadStore::domain_id`] is the read-only way
    /// to a domain id, so a status call on a read-only instance can ask this
    /// without registering anything. A domain the index holds no row for has no
    /// drafts in it either - a registration nothing has synced yet - and that
    /// is an honest empty rather than an unknown.
    pub(crate) async fn overlay_counts_by_actor(&self, name: &str) -> Option<Vec<(String, u64)>> {
        let mut held: BTreeMap<String, u64> = BTreeMap::new();
        {
            let store = self.store.lock().await;
            let id = match store.domain_id(name).await {
                Ok(Some(id)) => Some(id),
                // A domain this index holds no row for has no drafted rows in
                // it - a registration nothing has synced yet - and that is an
                // honest empty rather than an unknown. It can still hold FILES,
                // so this is a `None` to skip the row half with and never an
                // early return.
                Ok(None) => None,
                Err(e) => {
                    tracing::warn!(
                        domain = name,
                        error = format!("{e:#}"),
                        "the index could not say which domain '{name}' is, so nobody's drafts in \
                         it can be counted"
                    );
                    return None;
                }
            };
            if let Some(id) = id {
                match store.overlay_counts(id).await {
                    Ok(counts) => held.extend(counts),
                    Err(e) => {
                        tracing::warn!(
                            domain = name,
                            error = format!("{e:#}"),
                            "the drafts held in domain '{name}' could not be counted"
                        );
                        return None;
                    }
                }
            }
        }
        if let Some(files) = self.overlay_file_counts(name)? {
            for (actor, entries) in files {
                *held.entry(actor).or_default() += entries;
            }
        }
        Some(held.into_iter().collect())
    }

    /// Every actor's files-overlay count in one domain, `None` when it could
    /// not be read at all, and `Some(None)` for a domain that cannot hold one.
    ///
    /// **Only a domain that reviews changes is walked**, which is what keeps a
    /// domain taking changes directly byte for byte the answer it was: nothing
    /// writes a files overlay outside review mode, so a walk there could only
    /// ever report zero - and a state directory somebody has damaged would turn
    /// every direct domain's count into an unknown over a tree that holds
    /// nothing. It also keeps a directory walk off the listing of a machine
    /// whose domains all take changes directly.
    ///
    /// A state directory that cannot be resolved is unknown rather than empty:
    /// this tree is the only place a draft file's bytes exist, so "nowhere to
    /// look" is not "nothing there".
    ///
    /// The one corner where a direct domain is not byte for byte what it was:
    /// it is not this function (gated, so a direct domain never reaches the
    /// tree) but its ungated listing twin, which flags every actor of a direct
    /// domain whose `<state>/overlays/<domain>` is damaged. What that changes
    /// is one case and only one: a **mid-fold recovery** there - a domain the
    /// key came off mid-verb, still holding rows or visible files - refuses
    /// where it used to fold half. That is the more correct answer, and it is
    /// named here rather than discovered. A plain statement that an
    /// already-direct domain takes changes directly is untouched:
    /// [`Engine::refuse_unlistable_files`] applies only where the domain
    /// reviews changes or a draft file is actually visible.
    pub(super) fn overlay_file_counts(&self, name: &str) -> Option<Option<BTreeMap<String, u64>>> {
        if !self.reviews_changes(name) {
            return Some(None);
        }
        let Ok(state_dir) = self.journal_state_dir() else {
            tracing::warn!(
                domain = name,
                "the files overlay of '{name}' could not be located, so what anybody has \
                 drafted there is unknown"
            );
            return None;
        };
        let held = crate::overlay_files::by_actor(&state_dir, name);
        if held.unlistable().is_some() {
            return None;
        }
        Some(Some(held.counts()))
    }

    /// Refuse `name` for a new domain, or as `own`'s new name, when it
    /// differs only in letter case from another registered domain's local
    /// name: the two would share one state folder on a disk that ignores
    /// case. Aliases name no folder and are not compared. A twin `scope` may
    /// not see is not named.
    pub(super) async fn refuse_case_twin(
        &self,
        name: &str,
        own: Option<&str>,
        scope: &crate::scope::Scope,
    ) -> Result<()> {
        let entries = self.registered_domain_entries();
        let Some(twin) = case_twin(name, own, entries.iter()) else {
            return Ok(());
        };
        let hidden = self.hidden_for(scope).await?;
        Err(EngineError::Conflict(if hidden.contains(&twin) {
            format!("'{name}' cannot be used as a name here")
        } else {
            case_twin_refusal(name, &twin)
        }))
    }

    /// Sweep a domain's overlay journal as part of ending it, answering with
    /// how many mirrored drafts went. Its kept texts are moved aside first
    /// (see [`Engine::set_aside_kept`]), never deleted.
    ///
    /// Best effort, like [`Engine::forget_domain_records`] beside it and for
    /// the same reason: by the time this runs the rows are already cleared, and
    /// answering with an error would tell the caller their removal did not
    /// happen when it did. A journal that could not be removed is logged, and
    /// nothing restores from it either way - [`Engine::restore_overlays`]
    /// refuses a domain nobody registers.
    pub(super) async fn sweep_domain_journal(&self, name: &str) -> u64 {
        self.set_aside_kept(name);
        let state_dir = match self.journal_state_dir() {
            Ok(dir) => dir,
            Err(e) => {
                tracing::warn!(
                    domain = name,
                    error = format!("{e:#}"),
                    "the overlay journal for '{name}' could not be located and was not swept"
                );
                return 0;
            }
        };
        match crate::overlay_journal::journal_remove_domain(&state_dir, name) {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!(
                    domain = name,
                    error = format!("{e:#}"),
                    "the overlay journal for '{name}' could not be swept; the drafts it \
                     mirrors are unreachable (nothing restores into an unregistered domain) \
                     but the folder is left on disk"
                );
                0
            }
        }
    }

    /// The one refusal for a write that would land in the folder of a domain
    /// that reviews changes, wherever it comes from.
    ///
    /// Review mode rests on one rule: the folder the team shares changes only
    /// by a pull, and everything else joins its author's own draft. Two verbs
    /// can still reach that folder sideways, and neither has an answer for
    /// "whose draft is this" - a cross-domain move builds its view from the
    /// SOURCE domain, and an archive import is an admin handing a domain a zip
    /// that belongs to nobody in particular. So both are refused here, in one
    /// sentence, which teaches the rule and names the way in: write it there,
    /// as a draft, and share it.
    ///
    /// `what` is what the caller was doing, so the refusal reads as an answer
    /// to their own request rather than as a fact about the domain.
    #[doc(hidden)]
    pub fn refuse_write_into_reviewed_folder(&self, domain: &str, what: &str) -> Result<()> {
        if !self.reviews_changes(domain) {
            return Ok(());
        }
        Err(EngineError::Refused(format!(
            "domain '{domain}' reviews changes before they land, so its folder changes only \
             through a reviewed proposal and {what} has nowhere to go: a draft belongs to one \
             domain's overlay. Write it there - the write joins your own draft - and share it, \
             or take review mode off first"
        )))
    }

    /// Whether `name` is a domain the environment defines, as the conflict both
    /// surfaces answer with.
    ///
    /// An environment-defined domain is immune to unregistration: the variable
    /// is its source of truth, so no version of this request would succeed and
    /// the way out is to unset the variable. Spelled once here so a preview and
    /// the removal itself cannot word it differently.
    ///
    /// [`Engine::set_review_mode`] answers with it too, including for the call
    /// that takes review mode OFF, and that is deliberate rather than
    /// over-broad: `CRYSTALLINE_DOMAIN_<NAME>_REVIEW` rides on an env-defined
    /// domain, whose review key is not in the config file this would write, and
    /// the environment would put the mode straight back on the effective config
    /// while the fold was still running. So the exit for such a domain is the
    /// variable first and the verb second: unset it, restart, and then
    /// `crystalline domain review <name> direct` (or its REST twin) folds or
    /// discards the drafts that are left - which works, because leaving review
    /// mode never asks whether the domain is in it, only what rows it holds.
    /// Pinned by `a_domain_that_reviews_nothing_can_still_fold_the_drafts_it_holds`.
    pub(super) fn env_domain_conflict(&self, name: &str) -> Option<EngineError> {
        self.overlay.env_domain(name).map(|env| {
            EngineError::Conflict(format!(
                "domain '{name}' is defined by the environment variable {}; unset it to manage this domain in the config file",
                env.var
            ))
        })
    }

    /// The one gate on ending a domain, for every surface.
    ///
    /// Two steps, in this order and for the reason the write gate states:
    ///
    /// 1. **A domain this caller may not see is the not-found.** Decided first,
    ///    so a stranger naming a private domain learns exactly what a stranger
    ///    naming a domain nobody registered learns. A permission refusal here
    ///    would be an existence oracle.
    /// 2. **Then the right, which must be [`DomainRight::Own`].** That is the
    ///    whole of Jordi's rule, and it falls out of the ladder rather than
    ///    being restated: an instance admin owns every domain, a private
    ///    domain's owner owns theirs, and nobody else ever reaches `Own` - a
    ///    manager stops at `Manage`, and on a shared domain the best a
    ///    non-admin gets is `Write`. So "owner-of-private or admin, shared
    ///    domains admins only" is one comparison.
    ///
    /// [`Scope::Anonymous`] is refused by an arm of its own rather than by the
    /// fold. The fold would refuse it too, but only because a resolver happens
    /// to be installed; nobody in particular does not end a domain on an
    /// instance that never made anyone authenticate either, and that is a rule
    /// rather than a consequence.
    ///
    /// [`DomainRight::Own`]: crate::scope::DomainRight::Own
    /// [`Scope::Anonymous`]: crate::scope::Scope::Anonymous
    pub async fn require_domain_owner(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
    ) -> Result<()> {
        self.require_domain_owner_refusing(name, scope, Engine::removal_refusal(name))
            .await
    }

    /// The same gate, worded for a call that is about the domain rather than
    /// about ending it.
    ///
    /// One ladder, two sentences: the rule about who holds a domain is the same
    /// whether they are ending it or reading who is drafting in it, and a
    /// second copy of the ladder is how the two would drift apart. `refusal` is
    /// built by the caller so its own verb is the one named in the answer.
    ///
    /// A caller who would own the domain but for its write list is refused
    /// with the list's sentence instead of `refusal`; an instance editor on a
    /// shared domain keeps `refusal`, since the list is not why it does not
    /// own the domain.
    pub(super) async fn require_domain_owner_refusing(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
        refusal: EngineError,
    ) -> Result<()> {
        self.require_domain_right_refusing(name, scope, crate::scope::DomainRight::Own, refusal)
            .await
    }

    /// The same gate one rung lower: a manager of the domain, its owner or
    /// an instance admin. What a MANIFEST policy key and the MANIFEST itself
    /// need, since managing a domain is what they are about.
    pub(super) async fn require_domain_manager_refusing(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
        refusal: EngineError,
    ) -> Result<()> {
        self.require_domain_right_refusing(name, scope, crate::scope::DomainRight::Manage, refusal)
            .await
    }

    /// The one ladder both gates above climb: the domain right, read
    /// uncapped by the instance role (a private domain's manager who is an
    /// instance viewer manages it), must reach `needed`.
    async fn require_domain_right_refusing(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
        needed: crate::scope::DomainRight,
        refusal: EngineError,
    ) -> Result<()> {
        self.require_domain(name, scope).await?;
        if matches!(scope, crate::scope::Scope::Anonymous) {
            return Err(refusal);
        }
        if self.domain_right(scope, name).await? < needed {
            // A caller who holds the right but for its write list is told
            // so, not that the step needs a right it holds.
            if let Some(account) = self.write_list_refusal(scope, name, Some(needed)).await? {
                return Err(EngineError::Forbidden(
                    super::WriteBlock::WriteList { account }.sentence(name),
                ));
            }
            return Err(refusal);
        }
        Ok(())
    }

    /// Who is drafting in one domain and how much, for whoever holds it.
    ///
    /// The coordination view: names and counts, never a path and never a line
    /// of anybody's work. A draft is unshared by definition, and what its
    /// author has not shared stays theirs until they do; what the person
    /// answerable for the domain needs in order to coordinate is that somebody
    /// is holding something and roughly how much, which is exactly this.
    ///
    /// A deletion counts as an entry, for the reason
    /// `Engine::overlay_counts_by_actor` gives. A domain that takes changes
    /// directly answers with an empty list rather than a refusal: nobody can
    /// draft there, so nobody is, and a client asking the same question of
    /// every domain gets one shape back.
    ///
    /// Gated exactly as unregistering it is - an instance admin, or a private
    /// domain's owner - and a caller who may not see the domain is answered as
    /// one naming a domain nobody registered.
    pub async fn domain_drafts(&self, name: &str, scope: &crate::scope::Scope) -> Result<Value> {
        self.require_domain_owner_refusing(
            name,
            scope,
            EngineError::Forbidden(format!(
                "who is drafting in domain '{name}' is for an instance admin, or for the owner \
                 of a private domain; your own drafts are in this domain's status"
            )),
        )
        .await?;
        match self.overlay_counts_by_actor(name).await {
            Some(counts) => Ok(json!({ "actors": crate::review::counts_json(&counts) })),
            None => Err(EngineError::Internal(format!(
                "who is drafting in domain '{name}' could not be read, because the index could \
                 not be asked"
            ))),
        }
    }

    /// What a removal would end, for a surface that asks before it acts.
    ///
    /// `{ domain, kind, engrams, files_kept }` - the three things somebody
    /// needs in order to answer the question, plus the one that decides how it
    /// is worded: a file or team domain's files stay on disk and a virtual
    /// domain's rows ARE its knowledge.
    ///
    /// Every refusal the removal itself would raise is raised here first, in
    /// the same order - the gate, the environment conflict, the unconfirmed
    /// purge, the unnamed drafts of other actors - so a question is never put
    /// about a removal that would refuse anyway. Advisory rather than
    /// authoritative: the removal re-decides all of it under its own lock,
    /// which is where the decision has to hold.
    pub async fn domain_remove_preview(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
        purge: bool,
        end_drafts: &[String],
    ) -> Result<Value> {
        self.require_domain_owner(name, scope).await?;
        if let Some(conflict) = self.env_domain_conflict(name) {
            return Err(conflict);
        }
        let entry = self.domain_entry(name)?;
        let engrams = self.removal_engrams(name, &entry, purge).await?;
        let counts = self.overlay_counts_by_actor(name).await;
        crate::review::removal_choices(
            name,
            counts.as_deref(),
            crate::scope::overlay_actor(scope).as_deref(),
            end_drafts,
        )?;
        let (drafts, drafts_unknown) = match &counts {
            Some(counts) => (crate::review::counts_json(counts), false),
            None => (Vec::new(), true),
        };
        Ok(json!({
            "domain": name,
            "kind": Engine::removal_kind(&entry),
            "drafts": drafts,
            // The same distinction `engrams_unknown` draws, for the same
            // reason: nobody drafting here and "the index could not be asked"
            // are different answers to a question about somebody's unshared
            // work. Two things can set it now
            // ([`Engine::overlay_counts_by_actor`]): an index that could not
            // answer, and a files overlay that could not be listed. The journal
            // mirror beside them still sets nothing, because the count was
            // never the mirror's to give - but the files under the same
            // `overlays/<domain>` root are not a mirror, they are the only copy
            // of what they hold, so they do.
            "drafts_unknown": drafts_unknown,
            "engrams": engrams.as_json(),
            // Why the count is absent, so the question can say which: an index
            // that could not be read is a number that exists and is
            // unavailable, and it reads nothing like a domain that has synced
            // nothing yet.
            "engrams_unknown": engrams.is_unreadable(),
            "files_kept": !entry.is_virtual(),
        }))
    }

    /// Unregister a domain, gate and ordering included: the one entry point
    /// every surface calls.
    ///
    /// [`Engine::domain_remove`] below is the registry step alone. This is the
    /// whole of it, and the order of the four steps is not free to rearrange
    /// (see [`crate::collab::session::CollabSessions::dispose_domain`], which
    /// records the argument in full):
    ///
    /// 1. The domain-admin lock and the join fence go up, so no socket can open
    ///    a room in this domain from here on and no registration of the same
    ///    name can interleave. Without the fence the sweep would close what is
    ///    open and a join arriving one instant later would open a fresh room
    ///    over a domain that is about to vanish.
    /// 2. Every refusal is decided **inside** those guards: the gate
    ///    ([`Engine::require_domain_owner`]), the environment conflict, the
    ///    unconfirmed purge of a virtual domain's engrams, and the private
    ///    drafts of every OTHER actor, which have to be named before they are
    ///    ended (`crate::review::removal_choices`). That ordering is the
    ///    point of holding the lock at all - a gate decided outside it is a
    ///    check somebody's ownership transfer can land behind - and it is what
    ///    makes the preview above advisory rather than authoritative.
    /// 3. The rooms are swept while the domain is STILL registered, so each
    ///    room's final save lands in the file that stays on disk.
    /// 4. Only then is the domain unregistered, and only then are its
    ///    visibility and membership records swept.
    ///
    /// **The records go last, and that direction is deliberate.** They live in
    /// the accounts database and the registration lives in the config file, so
    /// there is no transaction spanning both and there cannot be one. Sweeping
    /// first and then failing the unregistration would leave a domain that is
    /// still registered and now SHARED - visible to everyone, the opposite of
    /// what its owner asked for. Failing the other way round leaves an acl row
    /// for a domain nobody has registered, which grants nothing until a domain
    /// of that name exists again; it is logged, and the residue is that a later
    /// re-add of the same name comes back private under the old owner rather
    /// than shared. That is the safe direction.
    ///
    /// The report is [`Engine::domain_remove`]'s plus `rooms_closed`, so a
    /// client can say how many co-editing sessions it just ended.
    pub async fn unregister_domain(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
        purge: bool,
        end_drafts: &[String],
    ) -> Result<Value> {
        // Ahead of the guards, and only this one: its answer is the same for
        // every caller and every name, so it discloses nothing and there is
        // nothing for a concurrent change to move.
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        self.refuse_hidden_admin(name, scope).await?;
        let admin = self.domain_admin().await;
        let fence = self.fence_joins().await;
        self.require_domain_owner(name, scope).await?;
        if let Some(conflict) = self.env_domain_conflict(name) {
            return Err(conflict);
        }
        // A domain the read-only config.yaml registers stays there, refused
        // before anything below purges or sweeps.
        self.refuse_base_domain(name)?;
        // Before the sweep, not after: a removal that is going to refuse must
        // not have closed somebody's co-editing room on the way to refusing.
        let entry = self.domain_entry(name)?;
        // For the takeover's end below, which no longer finds it registered.
        let root = match self.read_source(name) {
            ContentSource::File { root } => Some(root),
            ContentSource::Virtual => None,
        };
        self.removal_engrams(name, &entry, purge).await?;
        // Beside the purge and for the same reason, and before the sweep for
        // the same one again: a removal that is going to refuse must not have
        // closed somebody's co-editing room on the way to refusing. The count
        // is re-read here rather than carried from the preview, because the
        // preview ran outside these guards and somebody may have started
        // drafting since.
        crate::review::removal_choices(
            name,
            self.overlay_counts_by_actor(name).await.as_deref(),
            crate::scope::overlay_actor(scope).as_deref(),
            end_drafts,
        )?;
        // Counted here and not after the sweep, and here rather than below the
        // registry step: the files overlay is only walked for a domain that
        // reviews changes, and one line further down this domain is not
        // registered at all. The journal's own `remove_tree` takes these
        // files with the drafts by construction, so what is missing without
        // this line is the NUMBER - a removal that swept files it never
        // mentioned in front of the person who confirmed it.
        // Gated on the domain still reviewing changes, like every other reader
        // of that count: a domain whose fold failed mid-way and left files
        // behind reports a number that excludes them, while the journal sweep
        // below still takes them. The same under-report the orphan collector
        // beside it carries, and named here rather than hidden.
        let files_swept: u64 = self
            .overlay_file_counts(name)
            .flatten()
            .map(|per_actor| per_actor.values().sum())
            .unwrap_or(0);
        // Who could read the domain a moment before it goes, read while the
        // privacy records still name it (ruled 2026-09-27): the removal's
        // event carries this snapshot, never a registry the removal is about
        // to empty.
        let audience = self.domain_audience(name).await;
        // From here every event under this name carries that snapshot: the
        // last room saves just below, the ring's earlier entries for it, and
        // the domain event itself, since a path under the name leaks it as
        // surely as the domain event does.
        let _captured = self.capture_audience(name, audience.clone());
        let rooms_closed = match self.collab.get().and_then(std::sync::Weak::upgrade) {
            Some(sessions) => sessions.dispose_domain(name).await,
            None => 0,
        };
        let mut report = self.domain_remove(name).await?;
        self.announce_domain(name, None, Some(audience));
        self.forget_domain_records(name).await;
        // Every draft in this domain has just ended, whichever way each one
        // ended, so every link on one and every session inside one ends with
        // them - the same call, for the same reason, that leaving review mode
        // makes.
        self.end_domain_grants(name).await;
        // The rows are cleared; the mirror that would bring them back goes with
        // them. A domain's removal takes every actor's drafts with it, and
        // leaving the journal behind would mean a domain re-added under this
        // name resurrecting somebody's old private drafts into it.
        let drafts_swept = self.sweep_domain_journal(name).await + files_swept;
        // The local copies of the files this domain's proposals carry hold
        // content nobody has shared into the team copy yet, and with the
        // domain gone nothing restores from them, so they go with it. The
        // rest of the origin state folder (the base snapshot, `state.json`)
        // stays, as it always has. Best effort: the removal has happened.
        if let Ok(dir) = self.origin_state_dir(name)
            && let Err(e) = crystalline_remote::state::prune_proposed_copies(
                &dir,
                &std::collections::BTreeSet::new(),
            )
        {
            tracing::warn!(
                domain = name,
                "the copies of the removed domain's proposed files could not be removed: {e}"
            );
        }
        if let Value::Object(map) = &mut report {
            map.insert("rooms_closed".to_string(), Value::from(rooms_closed));
            map.insert("drafts_swept".to_string(), Value::from(drafts_swept));
        }
        // The domain's skills left every subscriber's list that had them.
        // Announced once both guards are let go: the announcement reads
        // every subscriber's skills and sends to every stream, and neither
        // may hold up the next registry change or join.
        drop(fence);
        drop(admin);
        // A restore that runs is waited for, so not under the guards either.
        self.drop_reflection_takeover(name, root).await;
        self.announce_skills_changed().await;
        Ok(report)
    }
}
