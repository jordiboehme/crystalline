use super::*;

impl Engine {
    // --- domain import / export / scaffold -----------------------------------

    /// Scaffold a MANIFEST engram into a virtual domain from prebuilt markdown,
    /// unless one already exists. A no-op that reports `created: false` when the
    /// domain already has a `MANIFEST.md`. Refuses on a file domain (its MANIFEST
    /// belongs on disk via `domain init`).
    pub async fn scaffold_virtual_manifest(&self, domain: &str, markdown: &str) -> Result<Value> {
        if let ContentSource::File { .. } = self.content_source(domain)? {
            return Err(EngineError::Invalid(format!(
                "domain '{domain}' is a file domain; scaffold its MANIFEST on disk with `crystalline domain init`"
            )));
        }
        let store = self.store.lock().await;
        let domain_id = store
            .upsert_domain(domain, None, DomainKind::Virtual)
            .await?;
        let existing = store.engram_content(domain_id, "MANIFEST.md").await?;
        drop(store);
        if existing.is_some() {
            return Ok(json!({ "domain": domain, "manifest": "MANIFEST.md", "created": false }));
        }
        let stamp = virtual_stamp(markdown);
        let store = self.store.lock().await;
        self.index_markdown(
            &*store,
            domain_id,
            "MANIFEST.md",
            markdown,
            stamp,
            None,
            true,
        )
        .await?;
        drop(store);
        let permalink = parse_engram(markdown)
            .ok()
            .and_then(|engram| engram.frontmatter.permalink)
            .filter(|permalink| !permalink.is_empty())
            .unwrap_or_else(|| "manifest".to_string());
        self.announce(Change::Engram(EngramChanged {
            domain: domain.to_string(),
            permalink,
            path: "MANIFEST.md".to_string(),
            kind: ChangeKind::Added,
            from: None,
            checksum: Some(sha256_hex(markdown.as_bytes())),
            actor: None,
            draft_of: None,
            audience: None,
        }));

        // The MANIFEST engram just landed; its Scope and When to Use bullets are
        // exactly what the routing block reads for this virtual domain, so
        // refresh the cache the sync `routing_text` serves.
        self.refresh_routing_cache().await;
        self.ask_rename_after_manifest_write(domain).await;

        Ok(json!({ "domain": domain, "manifest": "MANIFEST.md", "created": true }))
    }

    /// Import engram `.md` files from `src` into a virtual domain. Refuses a
    /// file target (that would desync the DB from its files). A note that
    /// lacks what a reader requires is completed the way `crystalline import`
    /// completes it ([`crystalline_core::import::complete_for_import`]); one
    /// that needs nothing is stored byte for byte. The files the notes link
    /// to are stored as attachments under `assets/` and the links rewritten
    /// to them; `files_linked`, `not_linked` (other files no note links,
    /// which are not imported) and `not_taken` report how that went. Files
    /// under the source's `assets/` (an export carries the domain's own
    /// attachments there) are stored as attachments at the same path,
    /// counted in `attachments_written` and `attachments_skipped`; one the
    /// attachment rules refuse is named in `warnings`.
    /// Collisions on an existing path or permalink are skipped unless
    /// `overwrite`; `dry_run` reports without writing. Where the source's own
    /// MANIFEST declares `reflection: on`, nothing under `reflections/` is read
    /// as an engram: each such file is named in `warnings` instead.
    pub async fn import_domain(
        &self,
        domain: &str,
        src: &Path,
        overwrite: bool,
        dry_run: bool,
    ) -> Result<Value> {
        self.import_domain_with(domain, src, overwrite, dry_run, true)
            .await
    }

    /// [`Engine::import_domain`], with completion switched by `complete`.
    ///
    /// Off, every note is stored byte for byte, as it was before imports
    /// completed notes: that is a move of Crystalline's own engrams from one
    /// store to another (the Claude Desktop state merge), not an import of
    /// files from elsewhere, and a move must not change what it moves. Linked
    /// files are taken either way.
    pub async fn import_domain_with(
        &self,
        domain: &str,
        src: &Path,
        overwrite: bool,
        dry_run: bool,
        complete: bool,
    ) -> Result<Value> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        self.refuse_read_only_domain(domain, &crate::scope::Scope::Unrestricted)
            .await?;
        if let ContentSource::File { .. } = self.content_source(domain)? {
            return Err(EngineError::Invalid(format!(
                "domain import loads into a virtual domain; '{domain}' is a file domain. \
                 Use `crystalline import` then `crystalline sync` for a file domain."
            )));
        }
        if !src.is_dir() {
            return Err(EngineError::Invalid(format!(
                "import source '{}' is not a directory",
                src.display()
            )));
        }

        // The source's own MANIFEST decides what its `reflections/` folder is:
        // where it keeps a Reflection, those pages are no engrams (R33).
        let layout = DomainLayout::at(
            src,
            ReflectionMode::declared(crystalline_core::reflection_at(src)),
        );
        let mut warnings: Vec<String> = Vec::new();
        // A file under `assets/` is an attachment (an export carries the
        // domain's own there) and is stored as one. Every other file is not
        // imported as it is; a note can still take it in by linking it.
        let mut assets: Vec<String> = Vec::new();
        let mut others: Vec<String> = Vec::new();
        let files: Vec<(String, PathBuf)> = walk_classified(src, &layout)
            .into_iter()
            .filter_map(|(rel, abs, class)| {
                if matches!(class, PathClass::Reflection(_)) {
                    warnings.push(format!("{rel}: {REFLECTION_NOT_IMPORTED}"));
                    return None;
                }
                if crystalline_core::is_under_assets(&rel) {
                    assets.push(rel);
                    None
                } else if rel.to_lowercase().ends_with(".md") {
                    Some((rel, abs))
                } else {
                    others.push(rel);
                    None
                }
            })
            .collect();
        // A MANIFEST in the batch that switches `read_only` on meets the owner
        // check (decision D10) once, before anything is written: asked inside
        // the loop, a refusal would land after every file that sorts before
        // `MANIFEST.md` was already imported. A MANIFEST that cannot be read
        // is left to the loop, which warns about it and imports nothing for it.
        if let Some((_, abs)) = files.iter().find(|(rel, _)| is_manifest_path(rel))
            && let Ok(text) = std::fs::read_to_string(abs)
        {
            self.refuse_policy_changes(domain, &text, &crate::scope::Scope::Unrestricted)
                .await?;
            super::refuse_skill_manifest_text(&text)?;
        }
        let store = self.store.lock().await;
        let domain_id = store
            .upsert_domain(domain, None, DomainKind::Virtual)
            .await?;
        let existing = store.all_engram_contents(domain_id).await?;
        drop(store);
        let existing_paths: HashSet<String> = existing.iter().map(|e| e.path.clone()).collect();
        let existing_perms: HashSet<String> =
            existing.iter().map(|e| e.permalink.clone()).collect();

        let mut written = 0usize;
        let mut skipped = 0usize;
        let mut collisions: Vec<String> = Vec::new();
        let mut changes: Vec<Value> = Vec::new();
        // What landed, announced once after the loop through the collapse rule.
        let mut announced: Vec<PathChange> = Vec::new();

        // Phase 1: complete every note and settle which ones will be written,
        // so only those take in the files they link to.
        let now = crystalline_core::time::now().to_offset_utc();
        let mut notes: Vec<crystalline_core::linked::LinkedNote> = Vec::new();
        for (rel, abs) in files {
            let source = match std::fs::read_to_string(&abs) {
                Ok(t) => t,
                Err(e) => {
                    warnings.push(format!("{rel}: could not read: {e}"));
                    continue;
                }
            };
            // A note that does not parse is kept as it is, so the parse
            // below names the reason.
            let completed = if complete {
                crystalline_core::import::complete_for_import(&source, &rel, now)
                    .ok()
                    .flatten()
            } else {
                None
            };
            let text = completed.unwrap_or(source);
            let engram = match parse_engram(&text) {
                Ok(e) => e,
                Err(e) => {
                    warnings.push(format!("{rel}: could not parse: {e}"));
                    continue;
                }
            };
            let record = EngramRecord::from_engram(&engram, &rel, virtual_stamp(&text));
            let collides = (existing_paths.contains(&rel)
                || existing_perms.contains(&record.permalink))
                && !overwrite;
            if collides {
                collisions.push(rel.clone());
                skipped += 1;
                continue;
            }
            notes.push(crystalline_core::linked::LinkedNote { rel, text });
        }

        // Phase 2: take the files the notes link to. An attachment the
        // domain already holds with the same bytes is reused, so importing
        // the same source twice stores each file once.
        let held: HashMap<String, String> = self
            .attachment_list(domain)
            .await?
            .into_iter()
            .map(|row| (row.path, row.sha256))
            .collect();
        let source = crystalline_core::linked::DirSource {
            root: src.to_path_buf(),
        };
        // The source's own `assets/` files that will be stored, by path and
        // sha256, each with the reason it is refused when it cannot be.
        let mut incoming: HashMap<String, String> = HashMap::new();
        let mut refused: Vec<(String, &'static str)> = Vec::new();
        for rel in &assets {
            let len = std::fs::metadata(src.join(rel)).map_or(0, |m| m.len());
            if let Some(reason) = crystalline_core::attachment::asset_refusal(rel, len) {
                refused.push((rel.clone(), reason));
                continue;
            }
            match crystalline_core::linked::LinkedSource::sha256(&source, rel) {
                Ok(sha) => {
                    incoming.insert(rel.clone(), sha);
                }
                Err(e) => warnings.push(format!("{rel}: could not read: {e}")),
            }
        }
        // A dest one of them claims holds its bytes once it is stored, unless
        // the attachment already there is kept because `overwrite` is off.
        let outcome =
            crystalline_core::linked::take_linked_files(&mut notes, &source, &|dest| match (
                held.get(dest),
                incoming.get(dest),
            ) {
                (Some(kept), _) if !overwrite => Some(kept.clone()),
                (kept, new) => new.or(kept).cloned(),
            });
        let not_linked = others
            .iter()
            .filter(|rel| !outcome.linked_sources.contains(*rel))
            .count();

        // Phase 3: store the attachments first, the source's own and the
        // taken ones, so a failed write leaves no note that links a missing
        // attachment; then the notes. An attachment already at a path is
        // replaced only under `overwrite`, and the same bytes are not written
        // again.
        let mut attachments_written = 0usize;
        let mut attachments_skipped = 0usize;
        for (rel, reason) in refused {
            warnings.push(format!("{rel}: {reason}"));
            attachments_skipped += 1;
        }
        for rel in assets.iter().filter(|rel| incoming.contains_key(*rel)) {
            let same = held.get(rel) == incoming.get(rel);
            if same || (held.contains_key(rel) && !overwrite) {
                attachments_skipped += 1;
                continue;
            }
            if !dry_run {
                let from = src.join(rel);
                let bytes = std::fs::read(&from).map_err(|e| {
                    EngineError::Invalid(format!("could not read {}: {e}", from.display()))
                })?;
                self.attachment_write(domain, rel, bytes).await?;
            }
            attachments_written += 1;
        }
        if !dry_run {
            for taken in outcome.taken.iter().filter(|taken| !taken.reused) {
                let from = src.join(&taken.source_rel);
                let bytes = std::fs::read(&from).map_err(|e| {
                    EngineError::Invalid(format!("could not read {}: {e}", from.display()))
                })?;
                self.attachment_write(domain, &taken.dest, bytes).await?;
            }
        }

        // A skill engram whose name the domain already uses is imported
        // and noted, in verify's K006 words. The domain's skill name lock
        // is held from that read until the import is done, so a create of
        // one of its names waits or is seen.
        let _skill_names_guard = self.skill_name_guard(domain).await;
        let mut skill_names = self.import_skill_names(domain).await;
        let mut note_skill = |rel: &str, text: &str, warnings: &mut Vec<String>| {
            let clash = super::skill_engrams::note_imported_skill(&mut skill_names, rel, text);
            if let Some(clash) = &clash {
                warnings.push(format!("{rel}: K006 {clash}"));
            }
            clash
        };
        for crystalline_core::linked::LinkedNote { rel, text } in notes {
            let engram = match parse_engram(&text) {
                Ok(e) => e,
                Err(e) => {
                    warnings.push(format!("{rel}: could not parse: {e}"));
                    continue;
                }
            };
            let record = EngramRecord::from_engram(&engram, &rel, virtual_stamp(&text));
            if dry_run {
                let mut row = json!({ "path": rel, "permalink": record.permalink });
                if let Some(clash) = note_skill(&rel, &text, &mut warnings) {
                    row["skill_clash"] = json!(clash);
                }
                changes.push(row);
                written += 1;
                continue;
            }
            let stamp = virtual_stamp(&text);
            let store = self.store.lock().await;
            match self
                .index_markdown(&*store, domain_id, &rel, &text, stamp, None, true)
                .await
            {
                Ok(_) => {
                    announced.push(PathChange {
                        kind: if existing_paths.contains(&rel) {
                            crystalline_index::PathChangeKind::Modified
                        } else {
                            crystalline_index::PathChangeKind::Added
                        },
                        path: rel.clone(),
                        from: None,
                        from_permalink: None,
                        permalink: Some(record.permalink.clone()),
                        checksum: Some(record.stamp.sha256.clone()),
                    });
                    let mut row = json!({ "path": rel, "permalink": record.permalink });
                    if let Some(clash) = note_skill(&rel, &text, &mut warnings) {
                        row["skill_clash"] = json!(clash);
                    }
                    changes.push(row);
                    written += 1;
                }
                Err(e) => {
                    warnings.push(format!("{rel}: {e}"));
                    skipped += 1;
                }
            }
        }

        // A virtual domain's MANIFEST lives in the database, so its routing
        // bullets, its declared name and its read_only flag are cached; an
        // import that wrote one refreshes the cache, as every other virtual
        // MANIFEST write does.
        if announced
            .iter()
            .any(|change| is_manifest_path(&change.path))
        {
            self.refresh_routing_cache().await;
            self.ask_rename_after_manifest_write(domain).await;
        }
        self.announce_paths(domain, announced, None);
        Ok(json!({
            "domain": domain,
            "dry_run": dry_run,
            "files_written": written,
            "files_skipped": skipped,
            "files_linked": outcome.taken.len(),
            "not_linked": not_linked,
            "attachments_written": attachments_written,
            "attachments_skipped": attachments_skipped,
            "not_taken": outcome.not_taken,
            "collisions": collisions,
            "warnings": warnings,
            "files": changes,
        }))
    }

    /// Import in-memory engram files - an unpacked archive - into a domain of
    /// either storage kind, classifying every entry as `create`, `overwrite`,
    /// `skip`, `invalid` or `ignored`.
    ///
    /// One verb backs both the preview and the commit: `dry_run` runs the whole
    /// classification and writes nothing, so what an operator is shown is what
    /// the same call would then do. Each kind is written through its own normal
    /// road rather than a shortcut: a file domain gets the exact incoming bytes
    /// on disk and is indexed by one targeted [`Engine::sync_paths`] after the
    /// loop, the same pass the watcher runs for an external edit, and a virtual
    /// domain is indexed directly because the row is its only source of truth.
    /// Two files must never claim one permalink, so a permalink already held at
    /// a different path is refused under both policies - `overwrite` decides
    /// what happens at the SAME path, nothing more. Where a Reflection keeps
    /// `reflections/` (the receiving domain's switch is on, or the batch's own
    /// MANIFEST declares it), an entry there is `ignored`, never an engram.
    pub async fn import_domain_files(
        &self,
        domain: &str,
        files: &[(String, String)],
        overwrite: bool,
        dry_run: bool,
    ) -> Result<Value> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        self.refuse_read_only_domain(domain, &crate::scope::Scope::Unrestricted)
            .await?;
        // An import writes the folder the team shares under an admin's hand,
        // and a domain that reviews changes has no answer for whose draft that
        // would be. The preview is exempt because it writes nothing: a question
        // about a refusal is not the refusal.
        if !dry_run {
            self.refuse_write_into_reviewed_folder(
                domain,
                "an imported archive cannot land there",
            )?;
        }
        // Delta 2 vs `import_domain`: a file domain is served too, so the source
        // decides how a write lands rather than being refused outright.
        let source = self.content_source(domain)?;
        let store = self.store.lock().await;
        let domain_id = match &source {
            ContentSource::File { root } => {
                store
                    .upsert_domain(domain, Some(&root.to_string_lossy()), DomainKind::File)
                    .await?
            }
            ContentSource::Virtual => {
                store
                    .upsert_domain(domain, None, DomainKind::Virtual)
                    .await?
            }
        };
        let existing = store.all_engram_contents(domain_id).await?;
        drop(store);
        // The skill names the domain holds, so an imported skill engram whose
        // name is taken is noted the way verify's K006 notes it. Only noted:
        // an import restores what an archive holds. The domain's skill name
        // lock is held from that read until the import is done, so a create
        // of one of its names waits or is seen.
        let _skill_names_guard = self.skill_name_guard(domain).await;
        let mut skill_names = self.import_skill_names(domain).await;

        // The snapshot is taken once, before the loop, and then kept live as the
        // batch is classified: an entry accepted here claims its path and its
        // permalink for the rest of the batch, so two files of one archive
        // claiming one permalink are resolved deterministically in input order
        // (first wins, second skips) instead of both passing a stale snapshot.
        let mut path_perms: HashMap<String, String> = HashMap::new();
        let mut perm_paths: HashMap<String, String> = HashMap::new();
        for e in &existing {
            path_perms.insert(e.path.clone(), e.permalink.clone());
            perm_paths.insert(e.permalink.clone(), e.path.clone());
        }

        let mut created = 0usize;
        let mut overwritten = 0usize;
        let mut skipped = 0usize;
        let mut invalid = 0usize;
        let mut ignored = 0usize;
        // Delta 6: every entry gets a row, whatever became of it.
        let mut entries: Vec<Value> = Vec::new();
        let mut changed_paths: Vec<String> = Vec::new();
        let mut pending = PendingAnnouncements::new(self);

        // A Reflection keeps `reflections/` when the receiving domain switched
        // it on (pending included, so no new engram lands in the folder the
        // switch waits on) or the batch's own MANIFEST declares it (R33).
        let held = self.reflection_switch(domain) == crystalline_core::ReflectionSwitch::On
            || files.iter().any(|(path, text)| {
                names_the_manifest(path) && super::reflection::declares_on(text)
            });
        let layout = DomainLayout::bare(if held {
            ReflectionMode::Effective
        } else {
            ReflectionMode::Off
        });

        // Delta 1: the files arrive in memory, already unpacked by the caller,
        // so there is no folder to walk and no source directory to validate.
        for (path, text) in files {
            // Imported as LF, the one line ending anything is stored with.
            let text = crystalline_core::to_lf(text);
            let text: &str = &text;
            // Delta 4: a MANIFEST at any depth is ignored - defense in depth,
            // the REST layer screens these before the engine ever sees them.
            // Matched case-insensitively because the filesystem underneath is:
            // on APFS or NTFS a `manifest.md` entry lands on the domain's real
            // MANIFEST.md, so an exact-string screen would let a third-party
            // archive replace the one file a domain cannot regenerate.
            if Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(names_the_manifest)
            {
                entries.push(json!({
                    "path": path,
                    "permalink": Value::Null,
                    "action": "ignored",
                    "reason": "a MANIFEST belongs to the domain, which keeps its own",
                }));
                ignored += 1;
                continue;
            }
            // A Reflection's pages are no engrams: it is restored from its
            // backup branch, never imported.
            if matches!(layout.classify(path), PathClass::Reflection(_)) {
                entries.push(json!({
                    "path": path,
                    "permalink": Value::Null,
                    "action": "ignored",
                    "reason": REFLECTION_NOT_IMPORTED,
                }));
                ignored += 1;
                continue;
            }
            // Only markdown is an engram. Anything else would land in the folder
            // as junk a sync never walks, or as a row no reader can parse, so it
            // is reported rather than written.
            if !path.to_lowercase().ends_with(".md") {
                entries.push(json!({
                    "path": path,
                    "permalink": Value::Null,
                    "action": "ignored",
                    "reason": "not a markdown engram file",
                }));
                ignored += 1;
                continue;
            }
            // The OKF reserved names are never imported: `index.md` is rebuilt
            // from the folder it sits in, and `log.md` is reserved without ever
            // being generated at all, so an import can only damage it.
            //
            // Matched case-insensitively, and deliberately stricter than
            // `crystalline_core::is_reserved_path` (whose exact match is a
            // documented rule about what Crystalline generates and exports).
            // Import faces the filesystem instead, and that filesystem is
            // case-insensitive on APFS and NTFS: a `Log.md` entry renames onto
            // the existing `log.md`, replacing its bytes while the on-disk name
            // stays lowercase. Nothing regenerates a log, so that loss is
            // permanent - the same argument that makes the MANIFEST screen
            // above case-insensitive.
            if Path::new(path).file_name().is_some_and(|name| {
                name.eq_ignore_ascii_case(crystalline_core::INDEX_FILE)
                    || name.eq_ignore_ascii_case(crystalline_core::LOG_FILE)
            }) {
                entries.push(json!({
                    "path": path,
                    "permalink": Value::Null,
                    "action": "ignored",
                    "reason": "a reserved OKF index or log is never imported",
                }));
                ignored += 1;
                continue;
            }
            // An archive is untrusted input and `join_rel` joins segment by
            // segment, `..` included, so containment is decided before any path
            // is built: an entry can never address a byte outside the domain.
            if !is_contained_rel(path) {
                entries.push(json!({
                    "path": path,
                    "permalink": Value::Null,
                    "action": "invalid",
                    "reason": "path escapes the domain root",
                }));
                invalid += 1;
                continue;
            }
            // Delta 5: unparseable content is a first-class `invalid` entry
            // carrying the parse error, not a warning on the side.
            let engram = match parse_engram(text) {
                Ok(e) => e,
                Err(e) => {
                    entries.push(json!({
                        "path": path,
                        "permalink": Value::Null,
                        "action": "invalid",
                        "reason": e.to_string(),
                    }));
                    invalid += 1;
                    continue;
                }
            };
            // `parse_engram` is deliberately permissive - a file with no
            // frontmatter at all parses into an engram with empty fields - so
            // the required OKF keys are checked here. Without them there is
            // nothing to import: the permalink would be invented from the file
            // name and the engram would carry no type.
            if engram.frontmatter.engram_type.trim().is_empty()
                || engram.frontmatter.title.trim().is_empty()
            {
                entries.push(json!({
                    "path": path,
                    "permalink": Value::Null,
                    "action": "invalid",
                    "reason": "not an engram: the frontmatter needs a type and a title",
                }));
                invalid += 1;
                continue;
            }
            let record = EngramRecord::from_engram(&engram, path, virtual_stamp(text));

            // Delta 3: a permalink held at a different path is refused under
            // BOTH policies - `overwrite` is a same-path decision only.
            if let Some(held_at) = perm_paths.get(&record.permalink)
                && held_at != path
            {
                entries.push(json!({
                    "path": path,
                    "permalink": record.permalink,
                    "action": "skip",
                    "reason": format!(
                        "permalink '{}' already exists at another path",
                        record.permalink
                    ),
                }));
                skipped += 1;
                continue;
            }
            // A file domain's truth is the file on disk, so an entry that never
            // made it into the index still counts as existing there.
            let exists = path_perms.contains_key(path)
                || match &source {
                    ContentSource::File { root } => join_rel(root, path).exists(),
                    ContentSource::Virtual => false,
                };
            if exists && !overwrite {
                entries.push(json!({
                    "path": path,
                    "permalink": record.permalink,
                    "action": "skip",
                    "reason": format!("'{path}' already exists"),
                }));
                skipped += 1;
                continue;
            }

            if !dry_run {
                let outcome = match &source {
                    // Delta 2: the exact incoming bytes go to disk and the index
                    // follows afterwards through the targeted sync, so an import
                    // takes the same road as any external write.
                    ContentSource::File { root } => {
                        write_file(&join_rel(root, path), text).map(|()| {
                            changed_paths.push(path.clone());
                        })
                    }
                    // A virtual domain has no file: the row is the document, so
                    // the full markdown is indexed directly.
                    ContentSource::Virtual => {
                        let stamp = virtual_stamp(text);
                        let store = self.store.lock().await;
                        self.index_markdown(&*store, domain_id, path, text, stamp, None, true)
                            .await
                            .map(|_| {
                                pending.push_path(
                                    domain,
                                    PathChange {
                                        kind: if exists {
                                            crystalline_index::PathChangeKind::Modified
                                        } else {
                                            crystalline_index::PathChangeKind::Added
                                        },
                                        path: path.clone(),
                                        from: None,
                                        from_permalink: None,
                                        permalink: Some(record.permalink.clone()),
                                        checksum: Some(sha256_hex(text.as_bytes())),
                                    },
                                );
                            })
                    }
                };
                if let Err(e) = outcome {
                    entries.push(json!({
                        "path": path,
                        "permalink": record.permalink,
                        "action": "skip",
                        "reason": e.to_string(),
                    }));
                    skipped += 1;
                    continue;
                }
            }

            if exists {
                overwritten += 1;
            } else {
                created += 1;
            }
            let mut row = json!({
                "path": path,
                "permalink": record.permalink,
                "action": if exists { "overwrite" } else { "create" },
                "reason": Value::Null,
            });
            if let Some(clash) =
                super::skill_engrams::note_imported_skill(&mut skill_names, path, text)
            {
                row["skill_clash"] = json!(clash);
            }
            entries.push(row);
            // Claim both for the rest of the batch. An overwrite that changes an
            // engram's permalink releases the one that path used to hold, so a
            // later entry is judged against what the batch will really leave
            // behind - in a dry run too, where the preview must match the commit.
            if let Some(prev) = path_perms.insert(path.clone(), record.permalink.clone())
                && prev != record.permalink
            {
                perm_paths.remove(&prev);
            }
            perm_paths.insert(record.permalink, path.clone());
        }

        // Delta 2, after the loop and only once: one targeted sync for the whole
        // batch, the pass the watcher runs for a small debounced set of paths,
        // rather than a full rescan or a per-file reindex. A dry run collected
        // no path here, so it never reaches the sync either. The skill name
        // lock is still held: a create checks names against the index, which
        // holds the imported skill engrams only once this sync is done.
        if !changed_paths.is_empty() {
            self.sync_paths(domain, changed_paths).await?;
        }
        // A virtual domain's rows skipped the sync, so they announce here.
        drop(pending);

        Ok(json!({
            "domain": domain,
            "dry_run": dry_run,
            "files": entries,
            "created": created,
            "overwritten": overwritten,
            "skipped": skipped,
            "invalid": invalid,
            "ignored": ignored,
        }))
    }

    /// Every file of a domain as `(domain-relative path, bytes)`, MANIFEST and
    /// attachments included: the portable view an archive download is built
    /// from, byte for byte as the domain holds it. A Reflection's pages,
    /// threads, baseline and files come along while its switch is on or
    /// pending.
    ///
    /// Bytes rather than text, and that is the whole reason for the type: an
    /// attachment is a PNG or a slide deck, and a collection of `String` could
    /// only carry a domain's markdown. Markdown entries are the same bytes they
    /// always were - UTF-8 is validated where a body is parsed, not here, since
    /// nothing on this path parses anything.
    ///
    /// Each storage kind is read from its own source of truth, which is why
    /// this is not simply `export_domain`'s read half. A file domain's truth is
    /// the markdown on disk, walked exactly the way a sync walks it: the index
    /// keeps only the body there, with the frontmatter shredded into columns,
    /// so reading the store would hand back headerless engrams and a MANIFEST
    /// that never indexed would go missing entirely. A virtual domain has no
    /// disk at all - the row IS the file, and it carries the full text.
    ///
    /// Attachments come last, and through the seam rather than off either
    /// source directly ([`Engine::attachment_list`] then
    /// [`Engine::attachment_read`]), so both kinds hand over the same bytes
    /// under the same `assets/` paths - which is what lets an export of one
    /// kind be imported as the other. An attachment whose row stands but whose
    /// bytes cannot be read (a file deleted behind the index) is logged and
    /// skipped, like an unreadable markdown file: a backup missing one file
    /// beats no backup.
    pub async fn domain_files(&self, domain: &str) -> Result<Vec<(String, Vec<u8>)>> {
        let entry = self.domain_entry(domain)?;
        let mut files = match self.source_of(&entry) {
            ContentSource::File { root } => {
                // The declared switch, so a Reflection that is on or pending
                // travels; with it off, `reflections/` is an ordinary folder
                // and its markdown is exported as engrams, as before.
                let layout = DomainLayout::at(
                    &root,
                    ReflectionMode::declared(self.reflection_switch(domain)),
                );
                let mut files = Vec::new();
                for (rel, abs, class) in walk_classified(&root, &layout) {
                    let markdown = rel.to_lowercase().ends_with(".md");
                    let keep = match &class {
                        PathClass::Engram => true,
                        PathClass::Artifact => markdown,
                        // Markdown the attachment rules refuse only: an
                        // attachment, a skill's markdown file included,
                        // travels once, through its row, below.
                        PathClass::EngramAsset => {
                            markdown
                                && crystalline_core::canonical_asset_path(&rel).is_none_or(
                                    |canonical| {
                                        crystalline_core::validate_asset_path(&canonical).is_err()
                                    },
                                )
                        }
                        // A Reflection's own files while the switch is on or
                        // pending: pages, the pact, threads, the baseline and
                        // its files, never a temp or stray file. Markdown the
                        // folder holds as no page (`assets/notes.md`) is an
                        // engram that keeps the switch pending, so it travels
                        // as it did before.
                        PathClass::Reflection(_) => {
                            class.backs_up()
                                || DomainLayout::bare(ReflectionMode::Off).classify(&rel)
                                    == PathClass::Engram
                        }
                        // The OKF reserved names are excluded, as everywhere
                        // else: `index.md` is generated from the folder it
                        // sits in and regenerates itself wherever this
                        // archive is restored, and writing either name back
                        // is refused by design.
                        PathClass::Reserved | PathClass::Hidden | PathClass::Other => false,
                    };
                    if !keep {
                        continue;
                    }
                    match std::fs::read(&abs) {
                        // A Reflection's file is passed on as its bytes, under
                        // the attachment ceiling.
                        Ok(bytes)
                            if matches!(
                                class,
                                PathClass::Reflection(
                                    crystalline_core::reflection::ReflectionFile::Asset(_)
                                )
                            ) =>
                        {
                            if bytes.len() as u64 <= crystalline_core::MAX_ATTACHMENT_BYTES {
                                files.push((rel, bytes));
                            } else {
                                tracing::warn!(
                                    "archive of '{domain}' skipped '{rel}': {} bytes, over the attachment ceiling",
                                    bytes.len()
                                );
                            }
                        }
                        // Handed over as LF, like every other read: markdown
                        // that is UTF-8 text is converted, anything else is
                        // passed on as its bytes.
                        Ok(bytes) => files.push((
                            rel,
                            match String::from_utf8(bytes) {
                                Ok(text) => {
                                    crystalline_core::to_lf(&text).into_owned().into_bytes()
                                }
                                Err(e) => e.into_bytes(),
                            },
                        )),
                        // One unreadable file must not deny the operator the
                        // rest of the backup: it is skipped and logged rather
                        // than failing the whole archive.
                        Err(e) => {
                            tracing::warn!("archive of '{domain}' skipped '{rel}': {e}");
                        }
                    }
                }
                files
            }
            ContentSource::Virtual => {
                let store = self.store.lock().await;
                let domain_id = store
                    .upsert_domain(domain, None, DomainKind::Virtual)
                    .await?;
                let all = store.all_engram_contents(domain_id).await?;
                drop(store);
                all.into_iter()
                    .map(|e| {
                        (
                            e.path,
                            crystalline_core::to_lf(&e.content)
                                .into_owned()
                                .into_bytes(),
                        )
                    })
                    .collect()
            }
        };
        for row in self.attachment_list(domain).await? {
            match self.attachment_read(domain, &row.path).await {
                Ok((bytes, _)) => files.push((row.path, bytes)),
                Err(e) => {
                    tracing::warn!("archive of '{domain}' skipped '{}': {e}", row.path);
                }
            }
        }
        Ok(files)
    }

    /// Export every file of a domain (file or virtual) to `dest` as a normal
    /// filesystem engram folder. Refuses to write into a non-empty directory
    /// unless `force`; `dry_run` reports without writing.
    ///
    /// The read half is [`Engine::domain_files`], the same one the archive
    /// download uses, so an export is a copy of the domain rather than a
    /// re-serialization of the index: a file domain hands over its disk bytes
    /// (frontmatter included, MANIFEST included, markdown as LF), a virtual domain the
    /// full text of every row, both hand over their attachments under
    /// `assets/`, and the OKF reserved names are excluded from both. A
    /// Reflection's pages, threads, baseline and files come along while its
    /// switch is on or pending. Reading
    /// the store directly instead - the shape this verb had - wrote
    /// frontmatter-less markdown for file domains, since their index rows keep
    /// only the body, and silently dropped MANIFEST.md.
    ///
    /// Report shape follows from that source: `domain_files` carries
    /// `(path, bytes)` and no permalink column, so each row reports its
    /// path and byte count instead of the former path/permalink pair. Parsing
    /// every body back just to re-derive a permalink would re-introduce the
    /// re-serialization this verb exists to avoid, and no caller reads the
    /// field: the two callers (`ctl` and the daemonless CLI) print the report
    /// as-is.
    pub async fn export_domain(
        &self,
        domain: &str,
        dest: &Path,
        force: bool,
        dry_run: bool,
    ) -> Result<Value> {
        let all = self.domain_files(domain).await?;

        if !dry_run && dir_is_nonempty(dest) && !force {
            return Err(EngineError::Conflict(format!(
                "destination '{}' is not empty; pass force to overwrite",
                dest.display()
            )));
        }

        let mut written = 0usize;
        let mut files: Vec<Value> = Vec::new();
        for (path, content) in &all {
            files.push(json!({ "path": path, "bytes": content.len() }));
            if dry_run {
                continue;
            }
            let abs = join_rel(dest, path);
            write_bytes(&abs, content)?;
            written += 1;
        }

        Ok(json!({
            "domain": domain,
            "dest": dest.display().to_string(),
            "dry_run": dry_run,
            "files_written": if dry_run { all.len() } else { written },
            "files": files,
        }))
    }
}
