use super::*;

impl Engine {
    // --- delete --------------------------------------------------------------

    /// Delete an engram and its index rows. A file domain also removes the file
    /// on disk; a virtual domain only drops the database rows.
    ///
    /// An `assets/` identifier deletes that attachment instead - the row plus
    /// the file or the blob - which is what completes an orphaned-attachment
    /// finding without a second write verb existing. The two are one verb
    /// because they are one act from the caller's side ("remove this thing from
    /// the domain"), and the identifier says which thing without ambiguity: an
    /// engram can never live under the reserved `assets/` folder.
    pub async fn delete_engram(&self, p: &DeleteParams) -> Result<Value> {
        self.delete_engram_as(p, None, &crate::scope::Scope::Unrestricted)
            .await
    }

    /// [`Engine::delete_engram`] with the deleting identity and the acting
    /// scope, the pair every other write verb takes.
    ///
    /// `scope` decides where the deletion lands. On a direct domain it removes
    /// the file and the row, as it always has. On a domain in review mode it
    /// writes this actor's tombstone: the file stays, the base row stays, and
    /// the path reads as absent for its author and for nobody else, until the
    /// deletion is reviewed like any other change.
    ///
    /// `client` is still read by neither arm. A delete stamps no `generated`
    /// block - there is no document left to stamp - and a tombstone stands
    /// under the base row's own identity rather than under a new one.
    pub async fn delete_engram_as(
        &self,
        p: &DeleteParams,
        _client: Option<&str>,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        let p = &self.localized_for(p, scope).await?;
        let view = DomainView::for_write(self, &p.domain, scope).await?;
        let overlay = view.actor();
        if let Some(path) = attachment_identifier(&p.identifier) {
            // Refused rather than ignored: `expected_checksum` is a promise
            // about markdown a caller read, and an attachment's bytes are not
            // that. Accepting it silently would let a caller believe a delete
            // was guarded when nothing compared anything.
            if p.expected_checksum.is_some() {
                return Err(EngineError::Invalid(format!(
                    "expected_checksum guards an engram edit and has no meaning for the attachment '{path}'; delete it without one"
                )));
            }
            // The screen REST's delete makes without a join
            // (`Engine::attachment_delete_joined`), ahead of the delete: a
            // path a share-link shows as somebody else's draft is refused in
            // the save's words rather than deleted under this caller's name.
            crate::manager_write::refuse_unless_manifest(&p.domain, &path)?;
            self.screen_granted_path(&p.domain, &path, scope, None)
                .await?;
            // Through the view this verb already built, so an attachment
            // delete lands where an engram delete lands: in review mode as
            // this actor's own deletion, with the folder untouched.
            let draft = self
                .attachment_delete_in(&view, &path, crate::changes::change_label(scope))
                .await?;
            let mut receipt = json!({
                "domain": p.domain,
                "path": path,
                "attachment": true,
                "deleted": true,
            });
            if draft {
                receipt["draft"] = json!(true);
            }
            if let Some(hint) = self.skill_file_hint(&view, &path).await {
                receipt["skill_hint"] = json!(hint);
            }
            return Ok(receipt);
        }
        let (desc, source) = match view.resolve(&p.identifier).await {
            Ok(resolved) => resolved,
            Err(EngineError::NotFound(missing)) => {
                self.refuse_reflection_identifier(&p.domain, &p.identifier)
                    .await?;
                return Err(EngineError::NotFound(missing));
            }
            Err(e) => return Err(e),
        };
        // A hit can be a stale row: a file that became the Reflection's page
        // since the last sync still has its engram row until the next one.
        self.refuse_reflection_identifier(&p.domain, &desc.path)
            .await?;
        // A delete the manager fallback admitted removes the MANIFEST this
        // view resolved, or nothing.
        crate::manager_write::refuse_unless_manifest(&desc.domain, &desc.path)?;
        // A file domain's MANIFEST is never deleted, in a draft either: the
        // domain needs it.
        refuse_manifest_removal(&source, &desc.path)?;
        // A virtual domain's MANIFEST row may go, but that sets every policy
        // key back to its default, so a key that is not at its default makes
        // the delete a manager's, as changing that key would be.
        if matches!(source, ContentSource::Virtual) && names_the_manifest(&desc.path) {
            self.refuse_manifest_reset(&p.domain, scope).await?;
        }
        // **The open document outranks both substrates, and the probe is above
        // the lock.** A caller's `expected_checksum` came from a read, and a
        // read of a page somebody has open answers the live text and its
        // checksum - so comparing against the file here would refuse the
        // caller who did exactly what the read told them to, for as long as
        // the person kept typing, with a re-read that answers the same value
        // again. The deletion itself still takes the file or the row: a delete
        // does not compose into a document, it ends the engram the document is
        // of, and the room is closed by the removal that follows. See
        // `Engine::live_text_at` for why this cannot move below the lock.
        let live = self.live_text_at(&desc, &view).await;
        // Held across the comparison and the removal, so a guarded delete
        // cannot check a text that a concurrent save then rewrites underneath
        // it - the draft's own lock when this deletion lands in an overlay, the
        // file's when it lands in the folder. See `Engine::draft_lock` and
        // `Engine::write_lock`.
        let write_lock = match overlay {
            Some(who) => Some(self.draft_lock(&p.domain, who, &desc.path)?),
            None => match &source {
                ContentSource::File { root } => Some(self.write_lock(&join_rel(root, &desc.path))),
                ContentSource::Virtual => None,
            },
        };
        let _guard = match &write_lock {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        // The text the guard compares against is the one this caller read: the
        // open document where there is one, and in review mode their own draft
        // where they hold one.
        let visible = match &live {
            Some(live) => Some(live.text.clone()),
            None => match overlay {
                Some(_) => view.text_at(&source, &desc).await?,
                None => Some(self.load_content(&source, &desc).await?),
            },
        };
        // A skill engram's files go with it, so its name is read from the
        // stored text, never from a room's live text, where a half-typed
        // name would leave the real folder behind. Any other engram pays
        // nothing.
        let skill_text = if desc.engram_type.trim() == crystalline_core::skill_engram::SKILL_TYPE {
            match (&live, overlay) {
                (None, _) => visible.clone(),
                (Some(_), Some(_)) => view.text_at(&source, &desc).await?,
                (Some(_), None) => Some(self.load_content(&source, &desc).await?),
            }
        } else {
            None
        };
        // A MANIFEST that is a skill takes the skill's files with it, which
        // the manager fallback never covers.
        crate::manager_write::refuse_skill_manifest_delete(&desc.domain, skill_text.as_deref())?;
        if let Some(expected) = &p.expected_checksum {
            let current = visible.clone().ok_or_else(|| {
                EngineError::NotFound(format!(
                    "no engram '{}' in domain '{}'",
                    p.identifier, p.domain
                ))
            })?;
            let found = sha256_hex(current.as_bytes());
            // A clean room also accepts the stored bytes' checksum it hands
            // out (see `LiveText`).
            let room_token = live.as_ref().map(|live| live.checksum.as_str());
            if &found != expected && room_token != Some(expected.as_str()) {
                return Err(EngineError::Conflict(stale_edit_message(expected, &found)));
            }
        }

        // The third place a delete can land, and neither arm below runs for
        // it: the file the team reviewed stays where it is, and this actor's
        // deletion of it stands beside it as a draft.
        if let Some(who) = overlay {
            if visible.is_none() {
                return Err(EngineError::NotFound(format!(
                    "no engram '{}' in domain '{}'",
                    p.identifier, p.domain
                )));
            }
            let mut warning = None;
            // A draft of a path no file holds is this actor's alone, so
            // deleting it takes the draft and its mirror away rather than
            // standing a tombstone over a base row that was never there.
            // By PATH, not by permalink: a tombstone stands over the base row
            // at a path, so "is there one to stand over" is a question about
            // that path. Asking by permalink would take the tombstone branch
            // for a draft whose permalink happens to match a base row
            // somewhere else, and then read a file that path does not have.
            let base = {
                let store = self.store.lock().await;
                store
                    .list_engrams(&desc.domain, Some(&desc.path), None)
                    .await?
                    .into_iter()
                    .find(|found| found.path == desc.path)
            };
            match base {
                None => {
                    view.drop(desc.domain_id, &desc.path).await?;
                }
                Some(_) => {
                    // The tombstone stands under the BASE row's own identity
                    // and its own text, never under the draft it replaces:
                    // that is the shape the journal restore rebuilds after a
                    // wipe, and the two have to be one shape or a restored
                    // deletion says something different from a written one.
                    let base_text = self.load_content(&source, &desc).await?;
                    // The text she was looking at, unless a room's live text
                    // stood in front of it, which is nobody's start.
                    let read = match (&live, &visible) {
                        (None, Some(read)) => read.as_str(),
                        _ => base_text.as_str(),
                    };
                    warning = self
                        .write_overlay_tombstone(&desc.domain, who, &desc, &base_text, read)
                        .await?;
                }
            }
            // Either way the draft that stood here is over - dropped outright,
            // or replaced by this actor's deletion of the team's page - so
            // every link on it and every session inside it ends with it.
            self.end_draft_grants(&desc.domain, who, &desc.path).await;
            let mut receipt = json!({
                "domain": desc.domain,
                "permalink": desc.permalink,
                "path": desc.path,
                "deleted": true,
                "draft": true,
            });
            note_unmirrored(&mut receipt, warning);
            drop(_guard);
            self.finish_skill_delete(
                &view,
                &desc,
                skill_text.as_deref(),
                &mut receipt,
                change_label(scope),
                scope,
            )
            .await;
            return Ok(receipt);
        }

        let mut before: Option<Vec<u8>> = None;
        if let ContentSource::File { root } = &source {
            let abs = join_rel(root, &desc.path);
            // The row of an engram only the previous host of a host move has
            // is the only shared copy of it: say so and name the remedy,
            // rather than fail on the missing file.
            if !abs.exists() {
                self.refuse_only_elsewhere(
                    &desc.domain,
                    desc.domain_id,
                    ElsewhereRow::Engram(&desc.path),
                )
                .await?;
            }
            before = std::fs::read(&abs).ok();
            std::fs::remove_file(&abs).map_err(|source| EngineError::Io {
                path: abs.display().to_string(),
                source,
            })?;
        }
        let store = self.store.lock().await;
        // One transaction for the index half of a delete: the rows, the
        // unbinding of every reference that named them and, for a MANIFEST,
        // its alias rows land together or not at all. Behind the host-lock
        // fence for a file domain.
        let tx = store.begin().await?;
        let removed = async {
            if let ContentSource::File { root } = &source {
                self.file_row_fence(&*store, desc.domain_id, root).await?;
            }
            store.delete_engram(desc.domain_id, &desc.path).await?;
            // Deleting a MANIFEST removes its `## Tag Aliases` declarations, so
            // clear the domain's derived alias rows: the content is already
            // gone, so the refresh folds to no pairs and replaces the rows
            // with nothing.
            if desc.path == "MANIFEST.md" {
                crystalline_index::refresh_tag_aliases(&*store, desc.domain_id).await?;
            }
            Ok::<(), EngineError>(())
        }
        .await;
        match removed {
            Ok(()) => tx.commit().await?,
            Err(e) => {
                let _ = tx.rollback().await;
                drop(store);
                // The host lock moved while the file was removed: the file
                // comes back, so nothing of this delete landed.
                if let ContentSource::File { root } = &source
                    && super::fence::is_file_host_refusal(&e)
                {
                    return Err(self.refuse_file_delete(
                        e,
                        &desc.domain,
                        &join_rel(root, &desc.path),
                        before.as_deref(),
                    ));
                }
                return Err(e);
            }
        }
        drop(store);
        self.announce(Change::Engram(EngramChanged {
            domain: desc.domain.clone(),
            permalink: desc.permalink.clone(),
            path: desc.path.clone(),
            kind: ChangeKind::Deleted,
            from: None,
            checksum: None,
            actor: change_label(scope),
            draft_of: None,
            audience: None,
        }));

        // Deleting a MANIFEST empties a virtual domain's routing bullets and
        // takes back the name either kind declared, so refresh once the store
        // lock is released.
        self.after_source_write(&desc.domain, &source, &desc.path)
            .await;
        // The deleted engram must leave its folder's generated index, and an
        // emptied folder loses the index file altogether.
        self.refresh_index_files(&desc.domain, crate::index_files::Touched::path(&desc.path))
            .await;

        let mut receipt = json!({
            "domain": desc.domain,
            "permalink": desc.permalink,
            "path": desc.path,
            "deleted": true,
        });
        drop(_guard);
        self.finish_skill_delete(
            &view,
            &desc,
            skill_text.as_deref(),
            &mut receipt,
            change_label(scope),
            scope,
        )
        .await;
        Ok(receipt)
    }

    /// How many bytes [`Engine::attachment_delete`] would remove, or
    /// [`EngineError::NotFound`] when it would remove nothing. The review-mode
    /// delete asks it whether the folder holds a path at all
    /// ([`DomainView::tombstone_file`]), and so does the join screen that
    /// asks whether anybody holds an attachment.
    ///
    /// **Deliberately not [`Engine::attachment_read`].** That read refuses a
    /// file over [`crystalline_core::MAX_ATTACHMENT_BYTES`] and, on a virtual
    /// domain, insists on both a row and a blob. The delete does neither: it
    /// reads no bytes and succeeds when either half is there. A presence
    /// check built on the read would answer "not there" for exactly the files
    /// the delete is the escape hatch for: the stray oversized file the walker
    /// skipped and so never gave a row, and the half-present pair a
    /// hand-edited domain leaves behind. **A check must never be stricter than
    /// the act it answers for.**
    ///
    /// So the size is looked up rather than measured: the file's own metadata
    /// where there is a file, the recorded row where the file is already gone
    /// and only the row stands. No bytes are read and nothing is written,
    /// unlike the read, which heals the row it serves.
    pub(crate) async fn attachment_delete_size(&self, domain: &str, path: &str) -> Result<u64> {
        validate_attachment_path(path)?;
        let (domain_id, source) = self.domain_source(domain).await?;
        let row = {
            let store = self.store.lock().await;
            store.get_attachment(domain_id, path).await?
        };
        // Whichever half the delete would find, in the order that gives the
        // truest number: a row can be stale about a file that is right there,
        // and a file cannot be stale about itself.
        if let ContentSource::File { root } = &source {
            let abs = contained_asset_path(root, path)?;
            match std::fs::metadata(&abs) {
                Ok(meta) => return Ok(meta.len()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(EngineError::Io {
                        path: abs.display().to_string(),
                        source,
                    });
                }
            }
        }
        row.map(|row| row.size)
            .ok_or_else(|| EngineError::NotFound(missing_attachment(domain, path)))
    }
}
