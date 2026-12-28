use super::*;
use crate::index_files::Touched;

impl Engine {
    // --- recent --------------------------------------------------------------

    /// Recent engrams within a timeframe, from the domains `scope` may read.
    ///
    /// The visibility filter is pushed into the query rather than applied to
    /// what comes back: the row limit is enforced in SQL, so dropping rows
    /// afterwards would quietly shorten a scoped caller's answer instead of
    /// filling it with the next visible engram.
    pub async fn recent_activity(
        &self,
        p: &RecentParams,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        let timeframe = p.timeframe.clone().unwrap_or_else(|| "7d".to_string());
        let hidden = self.hidden_for(scope).await?;
        let p = &self.localized(p, &hidden).await;
        let domains = match self.scoped_domains(&p.domains, &hidden).await? {
            ScopedDomains::AsAsked => Some(p.domains.clone()).filter(|d| !d.is_empty()),
            ScopedDomains::Only(domains) => Some(domains),
            ScopedDomains::Nothing => {
                return Ok(json!({
                    "timeframe": timeframe,
                    "count": 0,
                    "engrams": Value::Array(Vec::new()),
                }));
            }
        };
        let filter = RecentFilter {
            domains,
            after: timeframe_cutoff(&timeframe),
            engram_types: Some(p.types.clone()).filter(|t| !t.is_empty()),
            limit: 50,
        };
        let mut items = self.reader().recent(&filter).await?;
        // This reader's own drafts, folded in after the screen above exactly as
        // they are on a browse: the domains `hidden_for` already allowed, and
        // only then whose drafts they are.
        self.fold_recent_drafts(&filter, &hidden, scope, &mut items)
            .await?;
        Ok(json!({
            "timeframe": timeframe,
            "count": items.len(),
            "engrams": serde_json::to_value(&items).unwrap_or(Value::Null),
        }))
    }

    /// Fold every reviewing domain's drafts into a recency listing.
    ///
    /// The cross-domain half: which domains this reader may see, which of them
    /// the filter allows, and the one re-sort and re-cut over the whole folded
    /// list. What each domain's own drafts do to the page is
    /// [`DomainView::recent_into`], asked once per domain.
    async fn fold_recent_drafts(
        &self,
        filter: &RecentFilter,
        hidden: &HashSet<String>,
        scope: &crate::scope::Scope,
        items: &mut Vec<EngramSummary>,
    ) -> Result<()> {
        let reviewed: Vec<DomainView<'_>> = self
            .registered_domain_names()
            .into_iter()
            .filter(|name| !hidden.contains(name))
            .filter(|name| {
                filter
                    .domains
                    .as_ref()
                    .is_none_or(|only| only.iter().any(|d| d == name))
            })
            .filter_map(|name| DomainView::for_read(self, &name, hidden, scope).ok())
            .filter(|view| view.actor().is_some())
            .collect();
        if reviewed.is_empty() {
            return Ok(());
        }
        for view in reviewed {
            view.recent_into(filter, items).await?;
        }
        // The statement's own order, re-applied over the folded list.
        items.sort_by(|a, b| {
            b.recorded_at
                .cmp(&a.recorded_at)
                .then_with(|| a.permalink.cmp(&b.permalink))
        });
        let limit = if filter.limit == 0 { 20 } else { filter.limit };
        items.truncate(limit);
        Ok(())
    }

    // --- list domains --------------------------------------------------------

    /// List registered domains with counts and optional routing bullets. A file
    /// domain reports its path and reads routing bullets from its `MANIFEST.md`
    /// on disk; a virtual domain reports a null path, its kind and reads routing
    /// bullets from its MANIFEST engram in the database.
    ///
    /// With `include_routing` the response also carries a top-level `behavior`
    /// array: the same rules the onboarding block renders, from
    /// [`crystalline_core::behavior_bullets`]. Remote clients never show the
    /// model the initialize instructions, so this one call is their whole
    /// onboarding - the routing lines and the rules that govern them together.
    ///
    /// A domain `scope` may not see is absent from the listing, not marked as
    /// withheld: this is the index a caller routes by, and a name in it is the
    /// whole of what a private domain keeps.
    ///
    /// Each row it does keep carries `private`, so a client that draws a badge
    /// reads it off the listing rather than asking after every domain in it.
    /// That is not the same fact as the one above and it is not a leak of it:
    /// a caller who may not see a domain never gets a row for it to read.
    ///
    /// Each row also carries `canonical_name`, `aliases`, `name_origin` and
    /// `shadowed` from the name table (see [`crystalline_core::names::NameTable`]),
    /// and `renaming`, whether a rename has this domain paused right now (see
    /// [`Engine::is_renaming`]). `shadowed` is a bool and never names the other
    /// domain that holds the canonical name, and it is `false` when that
    /// domain is hidden from the caller - a caller who may not see that other
    /// domain must not learn of it this way either. `renaming` is always
    /// present, `false` when nothing is paused, so a list-shaped rendering of
    /// this array keeps one uniform set of columns.
    ///
    /// `read_only` is the exception to that rule: a row carries
    /// `read_only: true` only when this caller cannot write in the domain
    /// ([`Engine::write_block`] is `Some`), and leaves the key out otherwise,
    /// never `false` (spec A-5).
    ///
    /// The rows come back sorted by name, case-insensitively, so the sidebar
    /// and the CLI inherit one order rather than settling it three times.
    /// Registration order is what the config map preserves and it is
    /// meaningless to anybody reading the listing.
    ///
    /// The routing prompt sorts the same way and by the same comparison, in
    /// [`crystalline_core::generate_prompt_unscoped`], rather than through this
    /// call: it builds its block from the config directly. The two are the same
    /// index seen twice - once at session start, once when an agent asks again
    /// mid-session - so they agree.
    pub async fn list_domains(
        &self,
        p: &ListDomainsParams,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        let (private, hidden) = self.visibility_for(scope).await?;
        // A local domain a connected server hides is not listed while it is
        // hidden (decision D19); the mounted domain is listed by the router.
        let mut hidden = hidden;
        hidden.extend(self.shadowed_domains());
        let stats: HashMap<String, _> = self
            .reader()
            .domain_stats()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|d| (d.name.clone(), d))
            .collect();
        // The name table as it stands, read once for every row: each domain's
        // canonical name, its effective aliases and whether its canonical name
        // is shadowed by another domain's local name. A caller who may not see
        // a domain never gets a row for it (filtered below, same as every
        // other field here), so `shadowed` never names the domain that holds
        // the name - it is a bool, and that is the whole of what a caller who
        // cannot see the holder is told.
        let table = self.name_table_now().await;

        let mut out = Vec::new();
        // Every registration this instance has, not the startup snapshot
        // alone: a domain `domain add` wrote into the config file after this
        // daemon started is registered, and a listing that left it out while
        // named reads and search served it is the gap issue #70 reported.
        // Cloned out from behind the locks before any `.await` below.
        let domains = self.registered_domain_entries();
        // Sorted by name rather than left in registration order, which is what
        // the map preserves and what a reader scanning a sidebar has no use
        // for. Case-insensitive first, so capitalization never sorts a domain
        // away from its neighbours, then exact as the tie-break so two names
        // differing only in case have one settled order.
        let mut listed: Vec<_> = domains
            .iter()
            .filter(|(name, _)| !hidden.contains(*name))
            .collect();
        listed.sort_by_cached_key(|(name, _)| (name.to_lowercase(), (*name).clone()));
        // The caller's rights, read once for the whole listing (B-3).
        let mut marks = self.write_marks(scope).await;
        for (name, entry) in listed {
            let source = self.source_of(entry);
            let s = stats.get(name.as_str());
            // With routing, a file domain's MANIFEST is read once for both
            // its bullets and its lock.
            let file_bullets = match &source {
                ContentSource::File { root } if p.include_routing => {
                    let (locked, bullets) = manifest_lock_and_bullets(root);
                    marks.seed_lock(name, locked);
                    Some(bullets)
                }
                _ => None,
            };
            // Whether THIS caller can write here (spec A-5): the domain lock, a
            // viewer's role or a domain off the caller's write list all say
            // no. The write gate's own answer, so the MCP open tier, which
            // writes through its carve-out, is marked only where the domain
            // is locked or reviews changes.
            let blocked = self.mark(&mut marks, name).await;
            let mut obj = json!({
                "name": name,
                "kind": if entry.is_virtual() { "virtual" } else { "file" },
                "path": entry.file_path().map(|r| r.display().to_string()),
                "engrams": s.map(|d| d.engrams),
                "observations": s.map(|d| d.observations),
                "relations": s.map(|d| d.relations),
                "last_sync": self.last_sync_of(name, s.and_then(|d| d.last_sync.as_deref())),
                // Whether this domain is private, so a client badges the row it
                // already has instead of asking after each one. Every domain a
                // caller may not read was dropped above, so this only ever says
                // "private" about a domain that caller can already see.
                //
                // False on an installation with no accounts database, which is
                // every domain on it: privacy is a membership record, and a
                // machine with no accounts has none.
                "private": private.contains(name),
                // Whether this domain reviews changes before they land, so a
                // client says which way a write in it will go rather than
                // finding out from the receipt. Absent as `null` on a domain
                // that takes changes directly, which is how a domain starts
                // out.
                "review": entry.is_overlay().then_some("overlay"),
                // The name this domain's content carries (its MANIFEST
                // `domain_name`, else its local name), its machine-local former
                // names still accepted as input, how this registration got its
                // name (`null` for a legacy entry nothing has inferred yet),
                // whether its own canonical name is shadowed by another
                // domain's local name here, and whether a rename has this
                // domain paused right now. `renaming` is always a bool, never
                // left out when false, so every row keeps the same columns.
                "canonical_name": table.canonical(name).unwrap_or(name),
                "aliases": table.aliases(name),
                "name_origin": entry.name_origin,
                // Only when the domain holding the name is one this caller
                // may see: for a hidden holder the name reaches nothing this
                // caller can read, and a `true` would tell them a domain of
                // that name exists here.
                "shadowed": table.is_shadowed(name)
                    && table
                        .canonical(name)
                        .and_then(|canonical| table.resolve(canonical))
                        .is_some_and(|holder| !hidden.contains(holder)),
                "renaming": self.is_renaming(name),
                // The rename a sync saw this domain's MANIFEST make and a
                // person has not settled yet; `null` when there is none, so
                // every row keeps the same columns.
                "rename_pending": entry
                    .rename_question
                    .as_ref()
                    .filter(|question| question.answered.is_none())
                    .map(|question| json!({
                        "from": question.from,
                        "to": question.to,
                        "seen_at": question.seen_at,
                    })),
            });
            // Present only when true: "you cannot write here", for whatever
            // reason; a writable row keeps the columns it always had. Not the
            // top-level `read_only` other answers carry for the instance.
            if blocked {
                obj["read_only"] = json!(true);
            }
            // What THIS caller is holding in a domain that reviews changes, so
            // a screen can say "you have work waiting here" off the listing it
            // already reads. It rides here rather than only on the domain's
            // sync status because that status is gated with the share verbs: a
            // plain member of a reviewing domain could not reach their own
            // count, which is a fact about them rather than about the team.
            // Absent on a domain that takes changes directly, exactly as
            // `review` is and for the same reason; null when the index could
            // not be counted, which is not the same as holding nothing.
            if entry.is_overlay() {
                obj["my_drafts"] = crate::review::DraftView::new(
                    self.overlay_counts_by_actor(name).await,
                    crate::scope::overlay_actor(scope),
                    false,
                )
                .mine();
            }
            // In a shared database a file domain names its current host so an
            // agent and an operator see who syncs what; `hosted_here` is true when
            // this instance holds the lock.
            if let Some(host) = s.and_then(|d| d.host_instance_id.clone()) {
                let hosted_here = !self.instance_id.is_empty() && host == self.instance_id;
                obj["host"] = json!({
                    "label": s.and_then(|d| d.host_label.clone()).unwrap_or_else(|| host.clone()),
                    "instance_id": host,
                    "heartbeat_at": s.and_then(|d| d.host_heartbeat_at.clone()),
                    "hosted_here": hosted_here,
                });
            }
            if p.include_routing {
                let bullets = match file_bullets {
                    Some(bullets) => bullets,
                    None => self.virtual_routing_bullets_for(name).await,
                };
                obj["when_to_use"] = json!(bullets);
            }
            out.push(obj);
        }
        if p.include_routing {
            return Ok(json!({
                "behavior": crystalline_core::behavior_bullets(self.read_only()),
                "domains": out,
            }));
        }
        Ok(json!({ "domains": out }))
    }

    /// The names of the domains the index holds a shared `MANIFEST.md` for, or
    /// `None` when the index did not answer, so a caller leaves the fact out
    /// instead of saying "no". For the JSON API's listing only:
    /// [`Engine::list_domains`] keeps the columns agents know.
    pub async fn domains_with_manifest(&self) -> Option<HashSet<String>> {
        let names = self.reader().domains_with_manifest().await.ok()?;
        Some(names.into_iter().collect())
    }

    /// The domains this machine offers from connected servers, for a screen
    /// that lists them and links to each server's own Fluid (decision D23).
    /// Read from disk only, never from a server, so the sidebar never waits
    /// on one: names and `source_url` from this machine's own
    /// `sources.json`, and `web_url` from the page address template the
    /// server's last facts answer gave (its domain page), or else from the
    /// server address. Either goes through [`public_source_address`], so
    /// `web_url` is `null` unless it is plain http or https, and never
    /// carries userinfo, a query or a fragment.
    ///
    /// [`public_source_address`]: crate::web_url::public_source_address
    pub fn mounted_listing(&self) -> Value {
        let Some(sources) = self.sources() else {
            return json!([]);
        };
        let table = sources.table();
        let records = sources.records();
        Value::Array(
            table
                .mounts
                .iter()
                .filter_map(|m| {
                    let url = sources.source_url(&m.source)?;
                    let (url, fallback) = crate::web_url::public_source_address(&url, &m.remote);
                    let kept = records
                        .iter()
                        .find(|record| record.name == m.source)
                        .and_then(|record| {
                            crystalline_remote::read_web_template(
                                &record.host_dir(sources.remote_dir()),
                            )
                        })
                        .and_then(|template| {
                            crate::web_url::domain_page_from_template(&template, &m.remote)
                        });
                    let web_url = kept.or(fallback);
                    Some(json!({
                        "name": m.local,
                        "source": m.source,
                        "source_url": url,
                        "remote_name": m.remote,
                        "web_url": web_url,
                    }))
                })
                .collect(),
        )
    }

    /// One domain's MANIFEST markdown, read through the same source its routing
    /// bullets are read through: a file domain's `MANIFEST.md` on disk, a
    /// virtual domain's MANIFEST engram in the database.
    ///
    /// The source, not a reduction of it: a client that renders or edits a
    /// manifest needs the frontmatter and every section, not the routing
    /// bullets [`Engine::list_domains`] already extracts. An unregistered domain
    /// errors with the registered set named, like every other verb; a domain
    /// that carries no MANIFEST yet is a `NotFound`, since a manifest is what
    /// routes an agent to a domain at all rather than an optional extra.
    pub async fn manifest_markdown(&self, domain: &str) -> Result<String> {
        match self.content_source(domain)? {
            ContentSource::File { root } => {
                let path = root.join("MANIFEST.md");
                match std::fs::read_to_string(&path) {
                    Ok(source) => Ok(source),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        Err(EngineError::NotFound(format!(
                            "domain '{domain}' has no MANIFEST.md at {}",
                            path.display()
                        )))
                    }
                    Err(source) => Err(EngineError::Io {
                        path: path.display().to_string(),
                        source,
                    }),
                }
            }
            ContentSource::Virtual => {
                // A read: the automation status asks it on every poll.
                let store = self.reader();
                let content = match store.find_engram(domain, "manifest").await? {
                    Some(d) => store.engram_content(d.domain_id, &d.path).await?,
                    // A row at the path under another permalink is the
                    // MANIFEST all the same, and it is the row
                    // `save_manifest` compares against: read it the same
                    // way, so the editor is handed the checksum a save
                    // accepts rather than the empty text's.
                    None => match store.domain_id(domain).await? {
                        Some(domain_id) => store.engram_content(domain_id, "MANIFEST.md").await?,
                        None => None,
                    },
                };
                content.ok_or_else(|| {
                    EngineError::NotFound(format!("domain '{domain}' has no MANIFEST engram yet"))
                })
            }
        }
    }

    /// [`Engine::manifest_markdown`] for the editor: a domain that carries no
    /// MANIFEST yet answers `missing: true` with empty markdown instead of a
    /// `NotFound`, on file and virtual domains alike. An unregistered domain
    /// still errors with the registered set named.
    ///
    /// Built on `manifest_markdown` because its only `NotFound`s are the two
    /// "no MANIFEST yet" answers; `content_source` fails with
    /// `UnknownDomain`, never `NotFound`.
    pub async fn manifest_source(&self, domain: &str) -> Result<ManifestSource> {
        match self.manifest_markdown(domain).await {
            Ok(markdown) => Ok(ManifestSource {
                markdown,
                missing: false,
            }),
            Err(EngineError::NotFound(_)) => Ok(ManifestSource {
                markdown: String::new(),
                missing: true,
            }),
            Err(e) => Err(e),
        }
    }

    /// [`Engine::manifest_source`] as `scope` reads it: in a domain that
    /// reviews changes, a caller who holds a draft of the MANIFEST reads that
    /// draft, and a draft that deletes it reads as missing. Everyone else,
    /// and every domain that takes changes directly, reads the domain's own.
    ///
    /// This is the text a whole-MANIFEST save from `scope` is compared with
    /// ([`Engine::save_manifest`]), so the editor reads it here. The caller
    /// asks whether `scope` may see the domain first.
    pub async fn manifest_source_as(
        &self,
        domain: &str,
        scope: &crate::scope::Scope,
    ) -> Result<ManifestSource> {
        if self.reviews_changes(domain)
            && let Some(actor) = crate::scope::overlay_actor(scope)
        {
            let store = self.store.lock().await;
            if let Some(domain_id) = store.domain_id(domain).await? {
                match store
                    .overlay_entry(domain_id, &actor, "MANIFEST.md")
                    .await?
                {
                    Some(draft) if draft.tombstone => {
                        return Ok(ManifestSource {
                            markdown: String::new(),
                            missing: true,
                        });
                    }
                    Some(draft) => {
                        return Ok(ManifestSource {
                            markdown: draft.content,
                            missing: false,
                        });
                    }
                    None => {}
                }
            }
        }
        self.manifest_source(domain).await
    }

    /// Refuse a caller who may not save `domain`'s whole MANIFEST: one who
    /// does not manage it (a manager of it, its owner or an instance admin,
    /// the domain right Manage read uncapped by the instance role). A caller
    /// off their write list gets the write list's sentence. The gate
    /// [`Engine::save_manifest`] opens with, public so a surface can ask it
    /// before it reads a precondition the save would answer first.
    pub async fn require_manifest_saver(
        &self,
        domain: &str,
        scope: &crate::scope::Scope,
    ) -> Result<()> {
        self.require_domain_manager_refusing(domain, scope, Self::manifest_refusal(domain))
            .await
    }

    /// Save a domain's MANIFEST markdown verbatim, guarded by the checksum of
    /// the version the caller read - the manifest counterpart of
    /// [`Engine::save_engram`], through the same `expected_checksum` seam and
    /// the same "stale edit" wording on both domain kinds.
    ///
    /// `refresh_routing_cache` runs unconditionally afterwards, on both file
    /// and virtual domains, even though the cache it fills
    /// (`Engine::routing_virtual`) only ever holds virtual-domain bullets: a
    /// file domain's bullets are read straight off `MANIFEST.md` on disk by
    /// `routing_text` at request time, so a file-domain save has nothing in
    /// the cache to refresh. Calling it unconditionally keeps this call site
    /// correct without the caller needing to know which kind answered.
    ///
    /// A MANIFEST that is not there yet reads as the empty text (see
    /// [`Engine::manifest_source`]), so a save whose `expected_checksum` is
    /// the checksum of the empty text creates it: the file for a file
    /// domain, the `MANIFEST.md` row for a virtual one. Any other token is a
    /// stale edit, and so is a second create with the empty token.
    ///
    /// `scope` must manage the domain: a manager of it, its owner or an
    /// instance admin (the domain right Manage, read uncapped by the instance
    /// role). A MANIFEST holds the domain's routing and its policies, and
    /// managing the domain is what changes them. `scope` also decides the
    /// read-only screen: on a read-only domain the editor is refused like
    /// every other write.
    ///
    /// In a domain that reviews changes the save is the caller's draft, as a
    /// policies PATCH is, for a manager and an instance admin alike; the
    /// answer then says `draft: true` and carries the draft as stored (see
    /// `Engine::save_manifest_draft`).
    ///
    /// `keep_name` is the MANIFEST editor's "Save without renaming": when the
    /// saved text declares a `domain_name` other than the one the MANIFEST
    /// declared before, the rename question the adoption would ask is
    /// recorded as already answered "keep" once the save has landed.
    pub async fn save_manifest(
        &self,
        domain: &str,
        markdown: &str,
        expected_checksum: &str,
        scope: &crate::scope::Scope,
        keep_name: bool,
    ) -> Result<Value> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        // Before the document is read, so a caller who may not save it
        // learns nothing about what it sent.
        self.require_manifest_saver(domain, scope).await?;
        // Saved as LF, the one line ending anything is stored with.
        let markdown = crystalline_core::to_lf(markdown);
        let markdown: &str = &markdown;
        // Same hard gate as `save_engram`: a MANIFEST with no frontmatter (or
        // an empty block) is not a manifest at all - it carries the domain's
        // routing bullets and Tag Aliases, so losing the frontmatter here
        // silently strips those too. `parse_engram` alone would not catch
        // this, since an empty frontmatter span parses to
        // `Frontmatter::default()` rather than an error.
        let parsed =
            parse_engram_lossless(markdown).map_err(|e| EngineError::Invalid(e.to_string()))?;
        if !parsed.has_frontmatter || parsed.raw_frontmatter.trim().is_empty() {
            return Err(EngineError::Invalid(
                "the document carries no frontmatter, so it is not a MANIFEST; \
                 keep the --- delimited frontmatter block at the top of the file"
                    .into(),
            ));
        }
        // The MANIFEST editor writes the whole document, so on a read-only
        // domain it is refused like every other write; the switch-off goes
        // through the domain policies, which is what the sentence says.
        self.refuse_read_only_domain(domain, scope).await?;
        self.refuse_policy_changes(domain, markdown, scope).await?;
        // A MANIFEST that switches Reflection on meets the screens the
        // domain policies meet.
        self.screen_manifest_write(domain, None, markdown).await?;
        let switch_before = self.reflection_switch(domain);
        // The name the MANIFEST declares before the save, read only when the
        // save keeps the links of a new one.
        let kept_name = if keep_name {
            let before = self
                .domain_entry(domain)
                .ok()
                .and_then(|entry| self.declared_domain_name(domain, &entry));
            crystalline_core::manifest::domain_name_of_source(markdown)
                .filter(|after| before.as_deref() != Some(after.as_str()))
        } else {
            None
        };

        // A domain that reviews changes takes the save as the caller's draft,
        // as it takes the policies PATCH, `configure` and an `edit_engram`
        // of the MANIFEST: the owner's review mode holds for a manager and an
        // instance admin alike. A caller with no identity is refused there.
        if self.reviews_changes(domain) {
            let view = DomainView::for_write(self, domain, scope).await?;
            if view.actor().is_some() {
                return self
                    .save_manifest_draft(&view, domain, markdown, expected_checksum, scope)
                    .await;
            }
        }

        let (rel, created) = match self.content_source(domain)? {
            ContentSource::File { root } => {
                let path = root.join("MANIFEST.md");
                // A MANIFEST that switches the Reflection off closes its rooms
                // first, while it is still on, and before the write lock below:
                // the close takes the co-editing registry, which is never taken
                // under a file's write lock. Only for a save that should land:
                // the token is read here once ahead of the guarded compare, so
                // a stale save closes nobody's room.
                let fresh = sha256_hex(
                    std::fs::read_to_string(&path)
                        .unwrap_or_default()
                        .as_bytes(),
                ) == expected_checksum;
                if fresh {
                    self.close_reflection_rooms_if_switching_off(domain, Some(markdown))
                        .await;
                }
                // The same compare-then-write section `save_engram` holds, for
                // the same reason: two saves of one MANIFEST must not both find
                // their token fresh. See `Engine::write_lock`.
                let lock = self.write_lock(&path);
                let _guard = lock.lock().await;
                // A MANIFEST that is not there reads as the empty text, so
                // the token a client was handed for it is the checksum of
                // nothing, and a save carrying it creates the file.
                let current = match std::fs::read_to_string(&path) {
                    Ok(source) => Some(source),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(source) => {
                        return Err(EngineError::Io {
                            path: path.display().to_string(),
                            source,
                        });
                    }
                };
                let found = sha256_hex(current.as_deref().unwrap_or("").as_bytes());
                if found != expected_checksum {
                    return Err(EngineError::Conflict(stale_edit_message(
                        expected_checksum,
                        &found,
                    )));
                }
                write_file(&path, markdown)?;
                let indexed = async {
                    let store = self.store.lock().await;
                    let domain_id = store
                        .upsert_domain(domain, Some(&root.to_string_lossy()), DomainKind::File)
                        .await?;
                    self.reindex_file(&*store, domain_id, &root, "MANIFEST.md")
                        .await
                }
                .await;
                if let Err(e) = indexed {
                    let actor = crate::scope::overlay_actor(scope).unwrap_or_default();
                    return Err(self.refuse_file_write(
                        e,
                        domain,
                        &path,
                        current.as_deref().map(str::as_bytes),
                        markdown.as_bytes(),
                        Some(super::fence::EngramKeep {
                            rel: "MANIFEST.md",
                            text: markdown,
                            account: crate::scope::overlay_actor(scope),
                            actor: &actor,
                        }),
                    ));
                }
                ("MANIFEST.md".to_string(), current.is_none())
            }
            ContentSource::Virtual => {
                // One store guard from the lookup to the write, so two creates
                // in this process cannot both find the row absent.
                let store = self.store.lock().await;
                match store.find_engram(domain, "manifest").await? {
                    Some(desc) => {
                        super::refuse_unless_manifest_row(domain, &desc.path)?;
                        let stamp = virtual_stamp(markdown);
                        self.index_markdown(
                            &*store,
                            desc.domain_id,
                            &desc.path,
                            markdown,
                            stamp,
                            Some(expected_checksum),
                            true,
                        )
                        .await?;
                        (desc.path, false)
                    }
                    None => {
                        let domain_id = store
                            .upsert_domain(domain, None, DomainKind::Virtual)
                            .await?;
                        // A row at the path under another permalink is a
                        // MANIFEST all the same: comparing against its text
                        // keeps a create from overwriting it unguarded.
                        let current = store
                            .engram_content(domain_id, "MANIFEST.md")
                            .await?
                            .unwrap_or_default();
                        let found = sha256_hex(current.as_bytes());
                        if found != expected_checksum {
                            return Err(EngineError::Conflict(stale_edit_message(
                                expected_checksum,
                                &found,
                            )));
                        }
                        let stamp = virtual_stamp(markdown);
                        // No expected checksum: there is no row for the
                        // store's compare and swap to compare against, and the
                        // guard above already did the comparison.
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
                        ("MANIFEST.md".to_string(), true)
                    }
                }
            }
        };

        // Where the MANIFEST row answers, read back the way a save's receipt
        // reads it, then announced under the account that saved it.
        let permalink = {
            let store = self.store.lock().await;
            let found = store
                .list_engrams(domain, Some(&rel), None)
                .await
                .map_err(EngineError::from)
                .map(|rows| {
                    rows.into_iter()
                        .find(|found| found.path == rel)
                        .map(|found| found.permalink)
                });
            receipt_permalink(found, "manifest".to_string())
        };
        self.announce(Change::Engram(EngramChanged {
            domain: domain.to_string(),
            permalink,
            path: rel,
            kind: if created {
                ChangeKind::Added
            } else {
                ChangeKind::Modified
            },
            from: None,
            checksum: Some(sha256_hex(markdown.as_bytes())),
            actor: change_label(scope),
            draft_of: None,
            audience: None,
        }));

        // The MANIFEST is written: a failure here costs the person a banner
        // they then answer, never the save.
        if let Some(name) = &kept_name
            && let Err(e) = self.record_kept_rename(domain, name)
        {
            tracing::warn!(
                domain,
                "the MANIFEST is saved, but keeping the links of its new name '{name}' could \
                 not be recorded ({e}); the rename is asked about after the next sync"
            );
        }
        self.refresh_routing_cache().await;
        // A switch written here moves the Reflection's mode for every file
        // in the folder; the index follows before the switch is announced,
        // so a client that refetches on the announce sees it whole.
        self.heal_reflection_rows_after(domain, "MANIFEST.md").await;
        self.announce_switch_if_moved(domain, switch_before, change_label(scope));

        Ok(json!({
            "domain": domain,
            "checksum": sha256_hex(markdown.as_bytes()),
            "markdown": markdown,
            "draft": false,
        }))
    }

    /// [`Engine::save_manifest`] in a domain that reviews changes: the whole
    /// text goes into the caller's draft of the MANIFEST through the edit
    /// path, guarded by `expected_checksum` against what the caller reads
    /// ([`Engine::manifest_source_as`]: their draft, or the folder's MANIFEST
    /// while they hold none). The folder, the routing and the Reflection's
    /// switch stay as they are until the draft lands, so nothing of the
    /// folder save's tail runs here, and a kept name is not recorded: the
    /// name changes only when the draft lands.
    ///
    /// Answers `{ domain, markdown, checksum, draft: true }`, the draft as it
    /// is stored, which is the token the next save compares.
    async fn save_manifest_draft(
        &self,
        view: &DomainView<'_>,
        domain: &str,
        markdown: &str,
        expected_checksum: &str,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        let who = view.writing_actor()?.to_string();
        let actor = self.actor_for(None, Some(&who));
        let (desc, source) = view.resolve("manifest").await?;
        super::refuse_unless_manifest_row(domain, &desc.path)?;
        let text = markdown.to_string();
        self.apply_source_edit(
            &desc,
            &source,
            view,
            Some(expected_checksum),
            &actor,
            None,
            scope,
            move |_| Ok(text.clone()),
        )
        .await?;
        self.refresh_routing_cache().await;
        // Read back as stored: the edit path stamps the generated fields. A
        // co-editing room open over the draft took the text instead, and
        // saves it itself; the answer is then the text as sent.
        let saved = {
            let store = self.store.lock().await;
            store
                .overlay_entry(desc.domain_id, &who, &desc.path)
                .await?
                .filter(|row| !row.tombstone)
                .map(|row| row.content)
        }
        .unwrap_or_else(|| markdown.to_string());
        Ok(json!({
            "domain": domain,
            "checksum": sha256_hex(saved.as_bytes()),
            "markdown": saved,
            "draft": true,
        }))
    }

    /// Change one or more MANIFEST policy keys - `generated_indexes`,
    /// `sharing` - through the edit path an engram edit takes: on a file
    /// domain the file changes under the write lock and the index follows; on
    /// a virtual domain the row is rewritten through the store's compare and
    /// swap; in a reviewing domain the write lands in the acting actor's draft
    /// of the MANIFEST and the folder's policy is unchanged until that draft
    /// lands; on a team domain the MANIFEST becomes an unshared local change,
    /// which is how the policy reaches the team.
    ///
    /// Every key is validated before the first is written, so a body with one
    /// bad key writes nothing. A key whose registry row says `Manager` needs
    /// [`DomainRight::Manage`] on this domain; `Admin` keys are the caller's gate
    /// (the REST layer's `require_admin`), since the engine cannot ask a scope
    /// whether it administers the instance. No `expected_checksum`: the edit
    /// is one keyed line, and `apply_source_edit`'s compare-and-write
    /// serializes it against a concurrent editor save.
    ///
    /// The MANIFEST is resolved by its own permalink, `manifest`, the way
    /// [`Engine::manifest_markdown`] resolves a virtual domain's: the template
    /// always writes one, and going through the view is what puts the edit in
    /// the acting actor's draft rather than in the folder the team reviewed.
    ///
    /// Answers `{ domain, markdown, draft }`: the MANIFEST as it now reads for
    /// this caller, and whether that is their draft rather than the domain's.
    ///
    /// The open tier passes where `edit_engram` writes (see
    /// `Engine::require_policy_writer`); REST asks for an account first, so it
    /// never reaches that branch.
    ///
    /// [`DomainRight::Manage`]: crate::scope::DomainRight::Manage
    pub async fn set_manifest_policies(
        &self,
        domain: &str,
        changes: &[(String, String)],
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        let edits: Vec<PolicyEdit> = changes
            .iter()
            .map(|(key, value)| PolicyEdit::Set {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();
        self.edit_manifest_policies(domain, &edits, scope).await
    }

    /// Routing bullets for one virtual domain, read from its `MANIFEST.md`
    /// engram in the database. Empty when there is no MANIFEST engram yet.
    async fn virtual_routing_bullets_for(&self, name: &str) -> Vec<String> {
        self.virtual_manifest_facts(name).await.0
    }

    /// Routing bullets for every virtual domain, keyed by domain name. Supplied
    /// to `crystalline_core::generate_prompt` (which never touches a database),
    /// served over the `routing_bullets` ctl request so `prompt system` stays
    /// inside its latency budget for virtual domains too and snapshotted by
    /// [`Engine::refresh_routing_cache`] for the MCP server instructions.
    pub async fn virtual_routing_bullets(&self) -> BTreeMap<String, Vec<String>> {
        let mut out = BTreeMap::new();
        // Every registration, not the startup snapshot: a virtual domain the
        // CLI registered after this engine started asks it only to scaffold
        // the MANIFEST, and the refresh that follows caches bullets for the
        // domains found here.
        let domains = self.registered_domain_entries();
        for (name, entry) in &domains {
            if entry.is_virtual() {
                out.insert(name.clone(), self.virtual_routing_bullets_for(name).await);
            }
        }
        out
    }

    /// The routing facts of every virtual domain for `prompt system`: each
    /// one's bullets, and the names whose MANIFEST says `read_only: on`. One
    /// read of each MANIFEST engram answers both, over the same registrations
    /// as [`Engine::virtual_routing_bullets`], so a domain the CLI registered
    /// after this engine started is marked as well as routed.
    pub async fn virtual_routing(&self) -> (BTreeMap<String, Vec<String>>, BTreeSet<String>) {
        let mut bullets = BTreeMap::new();
        let mut read_only = BTreeSet::new();
        for (name, entry) in &self.registered_domain_entries() {
            if !entry.is_virtual() {
                continue;
            }
            let (routing, _, locked, _) = self.virtual_manifest_facts(name).await;
            bullets.insert(name.clone(), routing);
            if locked {
                read_only.insert(name.clone());
            }
        }
        (bullets, read_only)
    }

    // --- generated index files -----------------------------------------------

    /// Regenerate a file domain's OKF `index.md` files, so the knowledge on
    /// disk keeps navigating statically after a mutation or a sync.
    ///
    /// Silently does nothing for a virtual domain (no files to navigate), for a
    /// read-only engine (the curating side owns the index files), for a
    /// read-only domain and while the `index.files` setting is off. The pass itself is idempotent: a
    /// regeneration that renders the same bytes writes nothing, so an unchanged
    /// index file keeps its mtime and the watcher stays quiet. Failures are
    /// logged, never propagated: a generated navigation file is a convenience,
    /// and losing it must never fail the write, move, delete or sync that
    /// triggered the pass.
    ///
    /// One refresh of a domain runs at a time, behind the domain's memo
    /// lock, and each reads the disk only after it holds the lock, so the
    /// last one to finish writes the newest listing. The memo spares the
    /// pass the read of every concept file whose stat did not change; the
    /// paths in `touched` are read again in any case.
    pub(super) async fn refresh_index_files(&self, domain: &str, touched: Touched) {
        if self.read_only || !self.config.read().unwrap().index_files() {
            // Nothing is kept while the listings are off: a domain changes
            // unseen meanwhile, and the memory is better given back.
            self.index_memos.lock().unwrap().clear();
            return;
        }
        let ContentSource::File { root } = self.read_source(domain) else {
            return;
        };
        // Nothing is written into a read-only domain, and a listing
        // regenerated after a pull would be an unshared change that can never
        // be shared. A file domain, so this is a MANIFEST read and never the
        // store lock.
        if self.writes_refused(domain).await {
            return;
        }
        let memo = self.index_memo(domain).lock_owned().await;
        // The switch in effect, so the listings follow what the index holds:
        // an engram still waiting under a pending switch keeps its entry. A
        // mode that cannot be read lists the folder, as with the switch off.
        let mode = self.reflection_mode(domain).await.unwrap_or_default();
        let name = domain.to_string();
        // A full walk plus one stat per concept file (and a read of each one
        // the memo cannot vouch for) is blocking IO, so it runs on the
        // blocking pool rather than on a runtime worker. The memo's guard goes
        // with it and is released when the pass ends.
        let forced = touched.forced();
        let joined = tokio::task::spawn_blocking(move || {
            let mut memo = memo;
            crate::index_files::refresh_with(&root, mode, &mut memo, &forced)
        })
        .await;
        match joined {
            Ok(report) if report.written > 0 || report.removed > 0 => {
                tracing::debug!(
                    "refreshed index files of '{name}': {} written, {} removed",
                    report.written,
                    report.removed
                );
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("index refresh of '{name}' did not run: {e}"),
        }
    }

    /// Fill the index refresh memo of every file domain, so the first write
    /// after a start reads only its own file instead of every concept file
    /// of its domain. Since a sync that changed nothing skips the refresh,
    /// the startup sync of an unchanged domain leaves the memo empty; this
    /// is the pass that fills it. It is an ordinary refresh, so a listing
    /// out of step with its folder is put right on the way. Callers run it
    /// in the background after the startup sync: a write that arrives first
    /// waits for the domain's pass and then finds the memo full.
    ///
    /// Only the file domains a full sync walks: the startup snapshot and the
    /// domains already discovered, never one found only by re-reading the
    /// configuration file. A refresh resolves its domain by name, and a name
    /// only the file knows would be discovered there, which arms a watch and
    /// runs a catch-up sync. A background pass must not be what decides
    /// whether a domain added by editing the file is indexed, and whether it
    /// did would depend on when this task ran.
    pub async fn warm_index_files(&self) {
        let targets = match self.sync_targets(None) {
            Ok(targets) => targets,
            Err(e) => {
                tracing::warn!("index warm-up did not run: {e}");
                return;
            }
        };
        for (name, _) in targets {
            self.refresh_index_files(&name, Touched::Full).await;
        }
    }

    // --- routing instructions ------------------------------------------------

    /// Recompute the cached virtual-domain routing bullets from the database.
    /// The async companion to [`Engine::routing_text`]: a virtual domain's
    /// bullets live in its MANIFEST engram in the store, so they need an await
    /// to read, but `routing_text` is sync and must not block. The daemon and
    /// the embedded stdio stack call this off the async path (at each MCP
    /// connection's initialize, and after every write that touches a virtual
    /// source) so the sync render only ever reads the cache under the lock.
    ///
    /// The same MANIFEST read carries the domain's declared name, so this is
    /// [`Engine::refresh_names`]: both caches from one pass, then the name
    /// table and its spellings in the index. The push writes only when the
    /// table changed, so a refresh per connection costs reads.
    pub async fn refresh_routing_cache(&self) {
        self.refresh_names().await;
    }

    /// The routing instructions a fresh MCP connection is handed at initialize:
    /// the "CRYSTALLINE KNOWLEDGE ROUTING" block over every registered domain.
    /// Synchronous, because rmcp's `get_info` is sync and runs once per
    /// connection; it never blocks on async work, so the virtual bullets come
    /// from the `Engine::routing_virtual` cache alone (refreshed off the async
    /// path by [`Engine::refresh_routing_cache`]) and the file bullets are read
    /// straight from each domain's `MANIFEST.md` on disk.
    ///
    /// There is no workspace over MCP: a server serves one index to every
    /// connecting agent, so `prompt.rules` path-glob filters and repo-local
    /// `preferred_domains` never apply here (both need a workspace path). The
    /// effective config is composed live: with a `--config` override this
    /// re-reads that file and re-applies the environment overlay (mirroring
    /// `Engine::refresh_domain`) so a domain registered after startup shows up
    /// on the next connection; without one (tests and standalone) it takes the
    /// in-memory config plus any domain discovered since, and never touches the
    /// default global config path. Staleness is bounded to one connection: the
    /// block is an initialize-time snapshot, and the virtual bullets are only as
    /// fresh as the last cache refresh.
    ///
    /// This re-read looks redundant with `self.config` (in-memory), and mostly
    /// is: `configure`'s `Set`/`Unset` (Engine::configure), `domain_add`'s file
    /// and virtual arms and `origin_add` all persist to disk and then write
    /// `self.config` in the same call, under `file_config`-then-`config` lock
    /// order, before returning - a concurrent reader sees the new value the
    /// instant the write lock releases, no re-read needed. The CLI's local
    /// `domain add` (`cmd::domain_add_register` in the CLI crate) is the one
    /// path that does not: it is a free function with no `Engine` reference
    /// at all, so it edits the config file directly regardless of whether a
    /// daemon is live, and the only in-process signal a running daemon gets is
    /// the `sync` ctl call that follows, which resolves the name through
    /// `refresh_domain` into `discovered_domains` and never touches
    /// `self.config`. (`domain remove` used to be this path too; it now goes
    /// through `Engine::domain_remove`, over ctl when a daemon runs.) Serving
    /// from `self.config` alone would therefore leave a freshly added domain
    /// out of every connection's routing block until the daemon restarts, not
    /// just for one racing connection - a real regression, not the
    /// already-accepted bounded staleness this comment describes for the
    /// `None` branch below. So the re-read stays for as long as `domain add`
    /// is a mutation path that does not refresh `self.config`, and
    /// `Engine::registered_domain_entries` is the same rule for the listing.
    ///
    /// On a machine with connected servers the block also lists every
    /// mounted domain, after every local one and in mount-table order, and
    /// leaves out each local domain a mount hides (decision D25). With
    /// nothing mounted it is the same bytes as on a machine with no source.
    pub fn routing_text(&self) -> String {
        let mut output = self.routing_output(&self.shadowed_domains());
        self.append_mounts(&mut output);
        crystalline_core::render_instructions(&output)
    }

    /// Every mounted domain as a routing row, after the rows already in
    /// `output` and in mount-table order, and the connected servers as
    /// places. Nothing when no server is connected.
    fn append_mounts(&self, output: &mut crystalline_core::PromptOutput) {
        if let Some(sources) = self.sources() {
            // The places this owner works in besides this machine (Task 15),
            // each server by its name, in connect order. A run creates
            // nothing anywhere, so it is shown no place.
            if crate::read_limit::current().is_none() {
                output.places = sources.records().into_iter().map(|r| r.name).collect();
            }
            // A run is shown only the mounted domains its limit admits.
            output.domains.extend(
                sources
                    .table()
                    .mounts
                    .iter()
                    .filter(|m| crate::read_limit::admits_mount(&m.local))
                    .map(|m| crystalline_core::PromptDomain {
                        name: m.local.clone(),
                        bullets: m.bullets.clone(),
                        preferred: false,
                        read_only: m.domain_read_only,
                        // The onboarding block stays count-free: session
                        // start is where the counts are named.
                        reflect_open: 0,
                        hint: m.hint.clone(),
                    }),
            );
        }
    }

    /// The routing block's model over every registered domain except the named
    /// ones. The body of [`Engine::routing_text`] and
    /// [`Engine::routing_text_scoped`], so a filtered block is the unfiltered
    /// one minus some bullets rather than a second rendering.
    fn routing_output(&self, hidden: &HashSet<String>) -> crystalline_core::PromptOutput {
        // (1) The effective config, composed the same way a fresh load would
        // see it. With a config path this is a fresh file read plus the overlay.
        // A read error falls back to what memory holds.
        // In document mode the configuration lives in memory, so there is
        // nothing to re-read.
        let path = self
            .config_path
            .as_ref()
            .filter(|_| !self.config_in_document());
        let fresh = path.and_then(|path| {
            super::reread_config_at(&self.config_reader, path, &self.overlay).ok()
        });
        let global = match fresh {
            Some(fresh) => fresh,
            None => {
                // The file cannot be read, or there is no config path to
                // re-read (tests, standalone): start from the
                // in-memory config and append any domain discovered since
                // startup that it does not already carry, sorted for
                // determinism. Never touch the default global config path.
                let mut global = self.config();
                let discovered = self.discovered_domains.read().unwrap().clone();
                let mut extra: Vec<(String, DomainEntry)> = discovered
                    .into_iter()
                    .filter(|(name, _)| !global.domains.contains_key(name))
                    .collect();
                extra.sort_by(|a, b| a.0.cmp(&b.0));
                for (name, entry) in extra {
                    global.domains.insert(name, entry);
                }
                global
            }
        };

        // (2) Generate over every registered domain from the cached virtual map,
        // (3) force the engine's effective read-only mode, then (4) render.
        // A domain the caller may not see is dropped from both halves: out of
        // the config so it names no routing line, and out of the cached bullets
        // so nothing of its MANIFEST is rendered.
        let mut global = global;
        let virtual_bullets = self.routing_virtual.read().unwrap().clone();
        let virtual_bullets = if hidden.is_empty() {
            virtual_bullets
        } else {
            global.domains.retain(|name, _| !hidden.contains(name));
            virtual_bullets
                .into_iter()
                .filter(|(name, _)| !hidden.contains(name))
                .collect()
        };
        let mut output = crystalline_core::generate_prompt_unscoped(&global, &virtual_bullets);
        // A file domain's lock came off its MANIFEST in core; a virtual
        // one's is in the cache the same refresh fills for its bullets. The
        // scoped blocks then mark per caller (`mark_unwritable_rows`).
        let locked = self.virtual_read_only.read().unwrap().clone();
        let hints = self.routing_virtual_hints.read().unwrap().clone();
        for domain in &mut output.domains {
            if locked.contains(&domain.name) {
                domain.read_only = true;
            }
            // A virtual domain's Scope hint comes from the same cache refresh
            // as its bullets; a file domain's came off its MANIFEST in core.
            if domain.hint.is_none()
                && let Some(hint) = hints.get(&domain.name)
            {
                domain.hint = Some(hint.clone());
            }
        }
        output.read_only = self.read_only();
        // `skills.serve = false` takes the skills tool off the list, so the
        // instructions do not point at it.
        output.skills_tool = self.skills_serve() != crystalline_core::config::SkillsServe::Never;
        // The service appends the TOON note after the block on the same
        // check, so the block leaves it room inside the budget.
        if self.response_format() == crystalline_core::config::ResponseFormat::Toon {
            output.reserved_bytes = crystalline_core::TOON_INSTRUCTIONS_NOTE.len();
        }
        output
    }

    /// Mark every local routing row `scope` cannot write in as read-only:
    /// the lock, a viewer's role, a domain off the caller's write list (spec
    /// A-5, B-6), from the same batched marks the listing asks, so the rights
    /// are read once per block (B-3) and an unreadable store leaves a row to
    /// `read_only_mark`. Mounted rows are appended after this and keep what
    /// their server said (Task 19).
    async fn mark_unwritable_rows(
        &self,
        output: &mut crystalline_core::PromptOutput,
        scope: &crate::scope::Scope,
    ) {
        let mut marks = self.write_marks(scope).await;
        for domain in &mut output.domains {
            domain.read_only = self.mark(&mut marks, &domain.name).await;
        }
    }

    /// [`Engine::routing_text`] for a caller who may not see every domain: the
    /// same block, with the hidden domains' routing bullets left out.
    ///
    /// Async because resolving a scope reads the accounts database, which is
    /// also why the sync render cannot do this and does not try. The sync one
    /// stays, and stays unfiltered, for the surfaces that have no caller to
    /// resolve: the CLI and the control socket are the machine owner, and they
    /// already have the files on disk.
    ///
    /// Every MCP channel over HTTP that hands out the block carries a request
    /// context and is scoped: the legacy `initialize` and the era's
    /// `server/discover` render [`Engine::routing_model_scoped`], the
    /// `onboarding` prompt goes through here. Only the stdio
    /// handshake, which is the machine owner, gets the unfiltered block.
    ///
    /// Each domain this caller cannot write is marked (read-only).
    pub async fn routing_text_scoped(&self, scope: &crate::scope::Scope) -> Result<String> {
        let output = self.routing_model_scoped(scope).await?;
        Ok(crystalline_core::render_instructions(&output))
    }

    /// [`Engine::routing_text_scoped`] for this machine's owner: the same
    /// block with every mounted domain appended, as [`Engine::routing_text`]
    /// appends them (decision D25). Only an owner session asks for it (a
    /// stdio MCP session); an HTTP session never sees a mounted domain, so
    /// the caller decides by the transport, never by the scope (decision
    /// D8). With nothing mounted it is the same bytes as the scoped block.
    pub async fn routing_text_scoped_with_mounts(
        &self,
        scope: &crate::scope::Scope,
    ) -> Result<String> {
        let hidden = self.hidden_for(scope).await?;
        let mut output = self.routing_output(&hidden);
        self.mark_unwritable_rows(&mut output, scope).await;
        self.append_mounts(&mut output);
        Ok(crystalline_core::render_instructions(&output))
    }

    /// The routing model `scope` may see, for a client that renders the block
    /// itself: a connected Crystalline's session-start hook, which has no
    /// MANIFEST on disk to read. The same model [`Engine::routing_text_scoped`]
    /// renders, minus the rendering.
    pub async fn routing_model_scoped(
        &self,
        scope: &crate::scope::Scope,
    ) -> Result<crystalline_core::PromptOutput> {
        let hidden = self.hidden_for(scope).await?;
        let mut output = self.routing_output(&hidden);
        self.mark_unwritable_rows(&mut output, scope).await;
        Ok(output)
    }

    // --- browse --------------------------------------------------------------

    /// Browse a domain's engrams under a folder path. Works for any registered
    /// domain, file or virtual, since it lists rows from the store rather than
    /// walking a filesystem.
    ///
    /// One level at a time and bounded: at most [`TREE_LEVEL_CAP`] engrams come
    /// back, with `total` saying how many the level holds and `truncated`
    /// saying whether the two differ. `folders` is never cut - it is derived
    /// from the paths themselves rather than from the rows that survived the
    /// cap, so a truncated level still names every folder a reader can descend
    /// into.
    ///
    /// `total` counts the level, not the folder: it moves with `depth` and
    /// leaves out everything nested deeper, so a folder of ten engrams holding a
    /// subfolder of a thousand reports ten here. The paged listing scoped to the
    /// same folder ([`Engine::search_engrams_under`]) counts recursively and
    /// reports the larger number. Neither is the other's approximation: a level
    /// states a fact about the rows it drew, a folder listing promises the
    /// folder, and a client that means to say "N engrams in this folder" takes
    /// the number from the listing, or from `folder_counts`, which carries that
    /// recursive number for each child folder of the level.
    ///
    /// A `glob` narrows the rows this level returned, so on a truncated level
    /// it selects within the cap rather than across the whole folder. The tree
    /// is a navigation aid; a folder too big to draw is what the paged listing
    /// is for.
    ///
    /// A domain `scope` may not see is refused exactly as an unregistered one,
    /// down to the registered set the error names.
    pub async fn browse_domain(
        &self,
        p: &BrowseParams,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        // A domain-exists check, not a filesystem-root requirement, so a virtual
        // domain browses.
        let hidden = self.hidden_for(scope).await?;
        let p = &self.localized(p, &hidden).await;
        self.domain_entry_scoped(&p.domain, &hidden)?;
        let raw = p.path.clone().unwrap_or_else(|| "/".to_string());
        let prefix = folder_prefix(&raw);
        let depth = p.depth.unwrap_or(1).clamp(1, TREE_MAX_DEPTH);
        let matcher = match &p.glob {
            Some(g) => Some(
                globset::Glob::new(g)
                    .map_err(|e| EngineError::Invalid(format!("invalid glob '{g}': {e}")))?
                    .compile_matcher(),
            ),
            None => None,
        };

        // Three bounded queries in the store rather than one listing of the
        // whole domain filtered here: the prefix and the depth cut are pushed
        // into SQL in every case, the root included, so a client that refetches
        // its tree can never pull tens of thousands of rows across per request.
        let mut level = self
            .reader()
            .browse_level(&p.domain, prefix.as_deref(), depth, TREE_LEVEL_CAP)
            .await?;

        // This reader's own drafts shadow the level they are in: a path they
        // have tombstoned leaves it, a path they are drafting is described by
        // their draft, and a draft at a path the domain's files never held
        // joins it. Applied AFTER the domain screen above, which is the order
        // the whole actor dimension composes in.
        {
            let view = DomainView::for_read(self, &p.domain, &hidden, scope)?;
            view.level(prefix.as_deref(), depth, &mut level).await?;
        }

        // Whether the level was cut is a fact about the rows, decided before the
        // glob narrows them: a glob that matches two of five hundred rows has
        // not un-truncated the level, and `total` stays the level's own count so
        // a client can offer the listing instead.
        let truncated = level.total > level.engrams.len();
        let entries: Vec<Value> = level
            .engrams
            .iter()
            .filter(|d| matcher.as_ref().is_none_or(|m| m.is_match(&d.path)))
            .map(|d| {
                // `status` rides along with the rest of the descriptor, which
                // already carries it: a browse row is what a navigation tree is
                // drawn from, and whether an engram is retired is the one thing
                // such a tree has to say about a row it is not otherwise
                // describing. Leaving it out meant every client browsing a
                // domain had to fetch the listing again to learn it.
                json!({
                    "permalink": d.permalink,
                    "title": d.title,
                    "type": d.engram_type,
                    "status": d.status,
                    "path": d.path,
                })
            })
            .collect();

        let mut out = json!({
            "domain": p.domain,
            "path": raw,
            "folders": level.folders,
            // Each folder's engrams at any depth, this reader's drafts
            // included: the total the listing scoped to it reports.
            "folder_counts": level.folder_counts,
            "engrams": entries,
            "truncated": truncated,
            "total": level.total,
        });
        // `read_only: true` when this caller cannot write in the domain (spec
        // A-5), the same answer the listing's row gives; left out otherwise.
        if self.read_only_mark(scope, &p.domain).await {
            out["read_only"] = json!(true);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod public_address_tests {
    use crate::web_url::public_source_address;

    #[test]
    fn credentials_never_reach_a_listing() {
        let (url, page) = public_source_address("https://user:pass@kb.acme.com/", "jordi");
        assert_eq!(url, "https://kb.acme.com");
        assert_eq!(page.as_deref(), Some("https://kb.acme.com/d/jordi"));
        let (url, page) = public_source_address("https://tok@kb.acme.com", "j");
        assert!(!url.contains("tok") && !page.unwrap().contains("tok"));
    }

    #[test]
    fn a_query_or_fragment_is_dropped_and_a_slash_trimmed() {
        let (url, page) = public_source_address("http://kb.local:8080/x//?a=b#c", "j");
        assert_eq!(url, "http://kb.local:8080/x");
        assert_eq!(page.as_deref(), Some("http://kb.local:8080/x/d/j"));
    }

    #[test]
    fn another_scheme_or_garbage_has_no_address_and_no_page() {
        assert_eq!(
            public_source_address("javascript:alert(1)", "j"),
            (String::new(), None)
        );
        assert_eq!(
            public_source_address("ftp://u:p@h/", "j"),
            (String::new(), None)
        );
        assert_eq!(
            public_source_address("not a url", "j"),
            (String::new(), None)
        );
    }

    #[test]
    fn a_kept_template_gives_the_domain_page_on_its_own_base() {
        use crate::web_url::domain_page_from_template;
        assert_eq!(
            domain_page_from_template("https://kb.acme.com/d/{domain}/e/{permalink}", "hand book")
                .as_deref(),
            Some("https://kb.acme.com/d/hand%20book")
        );
        // A server behind a path, its base not the address this machine dialled.
        assert_eq!(
            domain_page_from_template("https://u:p@web.acme.com/kb/d/{domain}/e/{permalink}", "j")
                .as_deref(),
            Some("https://web.acme.com/kb/d/j")
        );
    }

    #[test]
    fn a_template_of_another_shape_or_scheme_gives_no_page() {
        use crate::web_url::domain_page_from_template;
        for template in [
            "javascript:alert(1)//d/{domain}/e/{permalink}",
            "ftp://kb.acme.com/d/{domain}/e/{permalink}",
            "https://kb.acme.com/x/{permalink}",
            "https://{domain}.acme.com/d/{domain}/e/{permalink}",
            "",
        ] {
            assert_eq!(domain_page_from_template(template, "j"), None, "{template}");
        }
    }
}
