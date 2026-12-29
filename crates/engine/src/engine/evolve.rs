use super::*;
use crystalline_remote::digests::Digests;

/// The domain names a sweep reads, built once per sweep by
/// [`Engine::sweep_domain_names`].
struct SweepNames {
    /// Every spelling of every domain the caller may see (`V102`).
    known: Vec<String>,
    /// The `(spelling, canonical name)` pairs `V110` reads.
    respell: Vec<(String, String)>,
    /// The spellings among `respell` whose domain's MANIFEST rename waits
    /// for a person's answer.
    asked: Vec<String>,
}

/// The close-folder rule, whose acknowledgment answers a pair of folders and
/// so can sit on any engram of the two.
pub(super) const FOLDER_PAIR_RULE: &str = "V112";

/// What [`Engine::evolve_findings`] swept, before the queue is shaped.
pub(super) struct SweptFindings {
    pub(super) today: Day,
    pub(super) families: Vec<Family>,
    pub(super) rules: Vec<&'static str>,
    pub(super) class: Option<Class>,
    pub(super) swept_scope: Vec<String>,
    pub(super) read_only_left_out: Vec<String>,
    /// Filtered and ranked.
    pub(super) findings: Vec<Finding>,
    pub(super) truncations: Vec<String>,
    pub(super) engrams_scanned: usize,
    pub(super) unparsed: usize,
    pub(super) acknowledged: AckCounts,
    /// The parameters with their domain names localized.
    pub(super) p: EvolveParams,
}

/// Why a take-back left a holder alone that another account shared with the
/// caller to read.
const SHARED_NOT_JOINED: &str =
    "a draft shared with you to read and not joined; join it to take the acknowledgment back there";

/// One engram of a pair's two folders that holds the pair's acknowledgment,
/// found before anything is written (see `Engine::folder_pair_holders`).
pub(super) struct PairHolder {
    desc: EngramDescriptor,
    source: ContentSource,
    pairs: Vec<String>,
    /// Whether it also holds a `V112` entry with no pair, in a folder one of
    /// the pairs names: the sweep reads such an entry as an answer for every
    /// pair of the engram's own folder (see
    /// [`crystalline_index::in_own_folder`]), so it goes with them.
    pairless: bool,
    /// Why the caller may not rewrite it, when they may not.
    refused: Option<String>,
}

/// Whether `source` holds a `V112` entry with no pair, which the sweep reads
/// as an answer for every pair of its engram's own folder.
fn holds_pairless_folder_ack(source: &str) -> bool {
    acks_of(source)
        .iter()
        .any(|a| a.rule.eq_ignore_ascii_case(FOLDER_PAIR_RULE) && a.scope.is_none())
}

/// `source` with every `V112` entry that names no pair dropped and every
/// other entry left as it was.
fn without_pairless_folder_ack(source: &str) -> String {
    let kept: Vec<EvolveAck> = acks_of(source)
        .into_iter()
        .filter(|a| !(a.rule.eq_ignore_ascii_case(FOLDER_PAIR_RULE) && a.scope.is_none()))
        .collect();
    set_evolve_ack(source, &kept)
}

/// What a take-back did on the other engrams of the two folders.
#[derive(Default)]
pub(super) struct PairTakeBack {
    /// The permalinks whose entries went.
    pub(super) removed: Vec<String>,
    /// The permalinks still holding one, each with the reason.
    pub(super) not_removed: Vec<(String, String)>,
}

impl PairTakeBack {
    /// Put the take-back on a receipt: `evolve_ack_removed_from` and
    /// `evolve_ack_not_removed_from`, each only when it names anything.
    pub(super) fn note(&self, receipt: &mut Value) {
        if !self.removed.is_empty() {
            receipt["evolve_ack_removed_from"] = json!(self.removed);
        }
        if !self.not_removed.is_empty() {
            receipt["evolve_ack_not_removed_from"] = json!(
                self.not_removed
                    .iter()
                    .map(|(permalink, reason)| json!({ "permalink": permalink, "reason": reason }))
                    .collect::<Vec<_>>()
            );
        }
    }
}

impl Engine {
    // --- evolve --------------------------------------------------------------

    /// Run the consolidation sweep over a scope and return one page of its
    /// ranked queue, recording that the sweep ran.
    ///
    /// The thin half of the seam: [`Engine::evolve_detect`] does the work and
    /// this adds the one side effect, stamping the sweep into the maintenance
    /// state so the Stop hook stops nudging about domains this sweep just
    /// looked at - the swept scope for a scoped call, the whole backlog for an
    /// unscoped one. Detection is shared and pure, so a surface that
    /// only wants to show the queue (the REST queue view) calls `evolve_detect`
    /// and never counts as a run; an agent that actually works the queue comes
    /// through here.
    ///
    /// The recording is best effort by design - see [`crate::maintenance`] -
    /// and the response is returned exactly as detection built it.
    pub async fn evolve_engrams(
        &self,
        p: &EvolveParams,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        let value = self.evolve_detect(p, scope).await?;
        // The swept scope is read back out of the response rather than
        // re-derived from the parameters: an unscoped call defaults to every
        // registered domain, and only the response knows which those were.
        let names = |key: &str| -> Vec<String> {
            value["scope"][key]
                .as_array()
                .map(|domains| {
                    domains
                        .iter()
                        .filter_map(|d| d.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let swept: Vec<String> = names("domains")
            .into_iter()
            .chain(names("read_only_left_out"))
            .collect();
        // A sweep with no scope of its own looked at every registered domain,
        // so it settles the whole backlog rather than subtracting the names it
        // saw. That is what heals the state file: a domain a human wrote to and
        // then unregistered can never appear in a swept scope again, and
        // subtracting would leave it pending for ever with the Stop hook naming
        // a ghost nothing can act on. A scoped call keeps the exact opposite
        // property, settling its own domains and leaving the rest of the
        // backlog standing at its original age.
        if p.domains.is_empty() {
            crate::maintenance::record_run_unscoped();
        } else {
            crate::maintenance::record_run(&swept);
        }
        Ok(value)
    }

    /// The sweep half of [`Engine::evolve_detect`]: the scope resolved, every
    /// domain in it swept, the findings filtered and ranked, nothing shaped.
    /// The automation status reads the findings themselves from it, since a
    /// due item's version is the scope an acknowledgment records.
    pub(super) async fn evolve_findings(
        &self,
        p: &EvolveParams,
        scope: &crate::scope::Scope,
    ) -> Result<SweptFindings> {
        // The clock is read only when the sweep is measured.
        let started = crystalline_core::metrics::on().then(tokio::time::Instant::now);
        let hidden = self.hidden_for(scope).await?;
        let p = &self.localized(p, &hidden).await;
        let today = match p.today.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => time::parse_date(s).ok_or_else(|| {
                EngineError::Invalid(format!("today '{s}' is not an ISO date (YYYY-MM-DD)"))
            })?,
            None => time::today_utc(),
        };
        let families = parse_families(&p.families)?;
        let rules = parse_rules(&p.rules)?;
        let class = parse_class(p.class.as_deref())?;

        // Every LOCAL domain name this caller may see: the default sweep
        // scope, one domain swept once whatever it also answers to.
        let mut local_domains = self.known_domain_names();
        local_domains.retain(|name| !hidden.contains(name));
        local_domains.sort();
        local_domains.dedup();

        // Every spelling of every domain this caller may see - `V102`'s idea
        // of which `[[domain:Target]]` prefixes name a real domain, so it no
        // longer calls a target spelled by a canonical name or a
        // machine-local alias unregistered - and, among those, the pairs
        // `V110` reads: a spelling the name table would rewrite on write to
        // its domain's canonical name. Both are filtered by `hidden` the way
        // a write's own normalization is, so a finding never names a domain
        // this caller may not see (see [`Engine::sweep_domain_names`]).
        let names = self.sweep_domain_names(&hidden).await;

        let named: Vec<String> = if p.domains.is_empty() {
            local_domains.clone()
        } else {
            let mut named = Vec::new();
            for name in &p.domains {
                // The same resolution every other tool uses, so an unknown name
                // errors identically and a domain registered after startup is
                // still found - and a domain this caller may not see is one of
                // the names that errors.
                self.domain_entry_scoped(name, &hidden)?;
                if !named.contains(name) {
                    named.push(name.clone());
                }
            }
            named
        };

        // From here on this is a sweep, measured however it ends. The domain
        // is named when the caller asked for exactly one, and only now that
        // the name is known to be one of theirs.
        let _measured = started.map(|started| {
            let domain = match (p.domains.is_empty(), named.as_slice()) {
                (false, [name]) => Some(name.clone()),
                _ => None,
            };
            crate::timing::Measured::new("evolve sweep", domain, started)
        });

        // A read-only domain's findings are findings nobody could act on, so
        // the sweep leaves it out, a named one included, and says which. They
        // come back the moment the flag is switched off.
        let mut read_only_left_out: Vec<String> = Vec::new();
        let mut swept_scope = Vec::with_capacity(named.len());
        for name in named {
            if self.writes_refused(&name).await {
                read_only_left_out.push(name);
            } else {
                swept_scope.push(name);
            }
        }

        let mut findings: Vec<Finding> = Vec::new();
        let mut truncations: Vec<String> = Vec::new();
        let mut engrams_scanned = 0usize;
        let mut unparsed = 0usize;
        let mut acknowledged = AckCounts::default();

        // One domain at a time: `SweepInput` is domain-scoped (two rules are
        // domain-relative) and processing them in turn bounds the memory an
        // unscoped sweep needs to whatever the largest domain costs.
        for name in &swept_scope {
            let Some(swept) = self
                .sweep_domain(
                    name,
                    today,
                    &names,
                    p.include_acknowledged,
                    true,
                    scope,
                    &hidden,
                )
                .await?
            else {
                continue;
            };
            engrams_scanned += swept.report.engrams_scanned;
            unparsed += swept.unparsed;
            // A cap that fired is domain-local, so the merged list names the
            // domain it fired in. A line belongs to the rule it opens with and
            // follows the same family and rule filters as the findings.
            truncations.extend(
                swept
                    .report
                    .truncations
                    .iter()
                    .filter(|t| truncation_in_scope(t, &families, &rules))
                    .map(|t| format!("{name} - {t}")),
            );
            // Counted before the family and rule filters below, because what an
            // acknowledgment suppressed is a fact about the domain rather than
            // about the slice of it this call asked for.
            acknowledged.total += swept.report.acknowledged.total;
            acknowledged.temporal += swept.report.acknowledged.temporal;
            acknowledged.structure += swept.report.acknowledged.structure;
            acknowledged.redundancy += swept.report.acknowledged.redundancy;
            acknowledged.meaning += swept.report.acknowledged.meaning;
            findings.extend(swept.report.findings);
        }

        findings.retain(|f| {
            (families.is_empty() || families.contains(&f.family))
                && (rules.is_empty() || rules.contains(&f.rule))
                && p.min_priority.is_none_or(|min| f.priority >= min)
                && class.is_none_or(|c| f.class == c)
        });
        // Re-ranked after the merge: each domain's report is ranked on its own,
        // and the sort is total and deterministic, so consecutive pages of an
        // unscoped sweep stay coherent.
        rank(&mut findings);
        Ok(SweptFindings {
            today,
            families,
            rules,
            class,
            swept_scope,
            read_only_left_out,
            findings,
            truncations,
            engrams_scanned,
            unparsed,
            acknowledged,
            p: p.clone(),
        })
    }

    /// The detection half of the consolidation sweep: one page of the ranked
    /// queue over a scope, with no side effect of any kind.
    ///
    /// Read-only end to end: it resolves the scope, assembles the facts every
    /// detector reads, runs [`crystalline_index::detect`] once per domain and
    /// shapes the merged result. Nothing is written and nothing is remembered,
    /// so "what is left" is re-derived by calling again with the same scope.
    ///
    /// Seven details of the assembly are load-bearing, each guarding a class of
    /// silently wrong finding:
    ///
    /// - the resolved degrees are counted over the **merged** graph slices, so
    ///   chunking the `neighbors` seed list never turns a linked engram into a
    ///   `V104` orphan. The merge dedupes edges on the same key the backends
    ///   use, because an edge whose ends land in two different chunks comes
    ///   back from both calls;
    /// - `stale_on` and `verified_on` come from the [`Frontmatter`] accessors,
    ///   never the raw keys, so the legacy `review_after` and `last_verified`
    ///   spellings fold in exactly as they do for search and verify;
    /// - the token budget is resolved the way verify's `Q002` resolves it - a
    ///   per-file override, then the domain default, then 2500 - so `V105` and
    ///   `Q002` never disagree about what oversized means;
    /// - `status` and `engram_type` arrive lowercased, because the status sets
    ///   the rules test against are exact matches;
    /// - `known_domains` is every registered domain, so `V102` can tell an
    ///   unregistered target domain apart from a target that does not exist,
    ///   and the graph is taken at depth 1 so cross-domain targets carry a
    ///   status for `V101` to read;
    /// - the attachment facts (`analyzes`, `analyzed_hash`, `asset_refs`) are
    ///   read off the **parsed engram** `FactAssembly` works on - the
    ///   file for a file domain, the stored source for a virtual one - and
    ///   never off the index's `content` column, which for a file domain holds
    ///   the body alone. A claim lives in the frontmatter, so counting it off
    ///   the index would make every file domain look as if it claimed nothing
    ///   and would report claimed attachments as orphans. This is the same
    ///   split `Engine::peer_engram_text` makes for the move's referent
    ///   count, and the two agree on what a reference is: an `assets/` link in
    ///   the body or the `analyzes` key, compared as exact paths;
    /// - the lead vectors reach `V301` only when a provider is installed, so
    ///   meaning is compared on exactly the machines that compute it. A machine
    ///   with an index full of embeddings and no provider says nothing about
    ///   meaning rather than scoring against whatever an older model left
    ///   behind.
    pub async fn evolve_detect(
        &self,
        p: &EvolveParams,
        scope: &crate::scope::Scope,
    ) -> Result<Value> {
        let SweptFindings {
            today,
            families,
            rules,
            class,
            swept_scope,
            read_only_left_out,
            findings,
            truncations,
            engrams_scanned,
            unparsed,
            acknowledged,
            p,
        } = self.evolve_findings(p, scope).await?;
        let p = &p;

        let total = findings.len();
        let limit = p
            .limit
            .unwrap_or(EVOLVE_DEFAULT_LIMIT)
            .clamp(1, EVOLVE_MAX_LIMIT);
        let page = p.page.unwrap_or(1).max(1);
        let offset = (page - 1).saturating_mul(limit);
        let shown: &[Finding] = match findings.get(offset..) {
            Some(rest) => &rest[..rest.len().min(limit)],
            None => &[],
        };

        // Family counts are over the whole filtered result, not the page, so a
        // reader on page 1 sees the shape of everything waiting.
        let family_counts: Vec<Value> = Family::ALL
            .iter()
            .filter_map(|family| {
                let count = findings.iter().filter(|f| f.family == *family).count();
                (count > 0).then(|| json!({ "family": family.as_str(), "findings": count }))
            })
            .collect();

        // Every row flat with scalar-only cells, so the queue renders as one
        // tabular block. `n` is the rank across the whole result, not within the
        // page, so an item keeps its number as the reader pages.
        let queue: Vec<Value> = shown
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let mut row = json!({
                    "n": offset + i + 1,
                    "priority": f.priority,
                    "rule": f.rule,
                    "class": f.class.as_str(),
                    "domain": f.domain,
                    "permalink": f.permalink,
                    "title": f.title,
                    "line": f.line,
                    "finding": f.finding,
                    "evidence": f.evidence,
                    "fix": f.fix,
                });
                // The pair a twin or line-pair row is about, which is the value
                // an acknowledgment for it is given for and the value the ack
                // route takes back. Only a pair-scoped rule carries it: those
                // are the rules that fire more than once on an engram, so they
                // are the ones whose rows a caller has to be able to tell apart.
                // Every other rule's acknowledgment is named by the engram and
                // the rule alone, and a column repeating what those two fields
                // already say would cost every queue tokens for nothing.
                if crystalline_index::is_pair_scoped(f.rule) && !f.scope.is_empty() {
                    row["scope"] = Value::String(f.scope.clone());
                }
                // A V302 row names its counterpart flat, so a renderer links
                // the other engram and shows the probability and the line
                // similarity without parsing the evidence. Both are already
                // rounded to the two decimals the text quotes, so the two
                // never disagree. The two line texts ride the row once, in
                // their own columns, never in the finding sentence.
                if let Some(c) = &f.counterpart {
                    row["counterpart"] = Value::String(c.permalink.clone());
                    row["counterpart_title"] = Value::String(c.title.clone());
                    row["counterpart_line"] = json!(c.line);
                    row["probability"] = json!(c.probability);
                    row["similarity"] = json!(c.similarity);
                    row["line_text"] = Value::String(c.anchor_text.clone());
                    row["counterpart_line_text"] = Value::String(c.text.clone());
                    if c.more_line_pairs > 0 {
                        row["more_line_pairs"] = json!(c.more_line_pairs);
                    }
                }
                // The acknowledgment columns ride along only when they say
                // something, so an ordinary queue row stays the flat shape every
                // renderer already knows.
                if f.acknowledged {
                    row["acknowledged"] = Value::Bool(true);
                }
                if f.ack_stale {
                    row["ack_stale"] = Value::Bool(true);
                }
                // The scope the acknowledgment was **given for**, which on a
                // stale row is deliberately not what the finding fires on now:
                // the row's own evidence and fix columns say that, and the pair
                // is what shows a reader why the acknowledgment stopped
                // matching. Named beside `ack_note` rather than sharing the
                // `scope` above it, because the two disagree on exactly the
                // rows that matter - and it is this one a withdrawal names,
                // since it is the entry the file holds.
                if let Some(scope) = f.ack_scope.as_deref().filter(|s| !s.is_empty()) {
                    row["ack_scope"] = Value::String(scope.to_string());
                }
                if let Some(note) = &f.ack_note {
                    row["ack_note"] = Value::String(note.clone());
                }
                row
            })
            .collect();

        // The prose instruction rides a per-rule legend rather than a column, so
        // a page of ten findings from one rule carries it once. Only the rules
        // on this page appear. The catalog's short `summary` rides beside it:
        // a renderer wants a few words for a heading and the instruction for
        // the body, and deriving one from the other is not a client's job.
        let actions: Vec<Value> = RULES
            .iter()
            .filter(|info| shown.iter().any(|f| f.rule == info.id))
            .map(|info| {
                json!({
                    "rule": info.id,
                    "summary": info.summary,
                    "instruction": info.instruction,
                })
            })
            .collect();

        let mut value = json!({
            "scope": {
                "domains": swept_scope,
                "families": families.iter().map(|f| f.as_str()).collect::<Vec<_>>(),
                "rules": rules,
                "min_priority": p.min_priority,
                "class": class.map(|c| c.as_str()),
                "today": today.ymd(),
            },
            "engrams_scanned": engrams_scanned,
            "unparsed": unparsed,
            "total": total,
            "page": page,
            "limit": limit,
            "count": queue.len(),
            "families": family_counts,
            "acknowledged": {
                "total": acknowledged.total,
                "by_family": {
                    "temporal": acknowledged.temporal,
                    "structure": acknowledged.structure,
                    "redundancy": acknowledged.redundancy,
                    "meaning": acknowledged.meaning,
                },
            },
            "queue": queue,
            "actions": actions,
            "guidance": EVOLVE_GUIDANCE,
            "truncations": truncations,
        });
        if !read_only_left_out.is_empty() {
            value["scope"]["read_only_left_out"] = json!(read_only_left_out);
        }
        Ok(value)
    }

    // --- acknowledgments -----------------------------------------------------

    /// What an `evolve_ack` assignment asks for, or `None` when this edit is
    /// not one. Pure and public, so a surface can put the act to a user before
    /// it happens without the engine having to guess at the wording.
    ///
    /// The value is the rule id optionally followed by a note, split at the
    /// first whitespace: `V101` or `V101 lineage citation, keep`. The rule has
    /// to be one the catalog knows, because an acknowledgment of a rule that
    /// does not exist can never suppress anything and silently storing it would
    /// read as work done. `remove V101` takes an entry back instead of
    /// recording one (see `parse_ack_value`).
    pub fn ack_intent(p: &EditParams) -> Result<Option<AckIntent>> {
        if p.operation != "set_frontmatter"
            || p.key.as_deref().map(str::trim) != Some(EVOLVE_ACK_KEY)
        {
            return Ok(None);
        }
        let raw = p.value.as_deref().map(str::trim).unwrap_or_default();
        parse_ack_value(raw).map(Some)
    }

    /// The acknowledgment an `evolve_ack` assignment is asking for, completed
    /// with the scope only the sweep can supply, or `None` when this edit is
    /// not one.
    ///
    /// The scope is the firing finding's, and its absence is meaningful: a rule
    /// that is not currently firing for this engram is acknowledged scope-less,
    /// which matches whatever it finds later. That is the honest reading of
    /// "acknowledge this before it appears". `V112` is the exception: its
    /// entry always carries a pair, resolved by [`Engine::folder_scope`] from
    /// the folder the engram sits in, because a `V112` entry without one
    /// would answer for whatever pair its folder is part of.
    ///
    /// **A caller that names the pair gets that pair**, which is what
    /// [`EditParams::ack_scope`] carries. It is honoured for a
    /// [pair-scoped](crystalline_index::is_pair_scoped) rule and ignored for
    /// every other, whose acknowledgment answers for the engram and so has
    /// nothing to choose between; and it is checked rather than trusted, by
    /// [`Engine::named_scope`]. So detection still runs on this path - it just
    /// validates a request instead of resolving one.
    ///
    /// A removal needs none of that: it names an entry that is already on the
    /// engram, so it travels to the text edit as the rule id alone and the
    /// filtering happens there, under the lock, against what the file holds.
    pub(super) async fn ack_draft(
        &self,
        p: &EditParams,
        desc: &EngramDescriptor,
        actor: &str,
        scope: &crate::scope::Scope,
    ) -> Result<Option<AckDraft>> {
        Ok(match Self::ack_intent(p)? {
            None => None,
            Some(AckIntent::Remove { rule }) => Some(AckDraft::Remove(rule)),
            Some(AckIntent::Record { rule, note }) => {
                let named = p
                    .ack_scope
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && crystalline_index::is_pair_scoped(&rule));
                let scope = match named {
                    Some(named) => Some(
                        self.named_scope(&desc.domain, &desc.permalink, &rule, named, scope)
                            .await?,
                    ),
                    None if rule.eq_ignore_ascii_case(FOLDER_PAIR_RULE) => {
                        Some(self.folder_scope(desc, scope).await?)
                    }
                    None => {
                        self.firing_scope(&desc.domain, &desc.permalink, &rule, scope)
                            .await?
                    }
                };
                Some(AckDraft::Record(EvolveAck {
                    scope,
                    rule,
                    note,
                    by: actor.to_string(),
                    at: Some(crystalline_core::time::now().to_offset_utc()),
                }))
            }
        })
    }

    /// `named` back, once detection confirms `rule` is really firing on
    /// `permalink` for it. The refusal is the point: an acknowledgment is a
    /// record that somebody read a finding and ruled it intentional, so one
    /// given for evidence no sweep can see is a claim about nothing.
    ///
    /// What it protects against is a queue read too long ago. Two twin
    /// findings on one engram differ only by their pair, so a page still
    /// showing yesterday's rows would otherwise silence a pair its reader
    /// never saw, with their note on it - the exact confusion the pair is
    /// carried to prevent.
    ///
    /// Compared as the whole string, because a scope **is** one value: the
    /// sweep sorts and joins its parts before it renders one, so two callers
    /// naming the same pair send the same bytes, and a pair that gained a
    /// member is a different scope rather than a near miss.
    async fn named_scope(
        &self,
        domain: &str,
        permalink: &str,
        rule: &str,
        named: &str,
        scope: &crate::scope::Scope,
    ) -> Result<String> {
        let firing = self.firing_findings(domain, permalink, rule, scope).await?;
        if firing.iter().any(|f| f.scope == named) {
            return Ok(named.to_string());
        }
        Err(EngineError::Invalid(format!(
            "no {rule} finding on '{permalink}' for '{named}'; re-read the queue and acknowledge a row it still shows"
        )))
    }

    /// What `rule` is currently firing on `permalink` for, as the scope an
    /// acknowledgment is matched against later. `None` when the rule is not
    /// firing, or when it fires with an empty scope because its identity is
    /// just the engram and the rule.
    ///
    /// Detection runs with the suppressed findings included, so
    /// re-acknowledging a finding an older entry already silences still sees
    /// the evidence it fires on and records the current scope rather than
    /// dropping to a scope-less entry.
    ///
    /// **The unacknowledged finding wins when the rule fires more than once
    /// here**, which only the pair-scoped rules do
    /// ([`crystalline_index::is_pair_scoped`]): an engram that twins two others
    /// carries two `V301` findings, one whose lines read as contradicting the
    /// lines of two other engrams carries two `V302` findings, and an engram
    /// pair with acknowledged line pairs carries those as suppressed `V302`
    /// findings beside its one open line pair. None of them is "the" finding.
    /// Taking the first row every time made the second acknowledgment
    /// re-record the pair the first already covered, so the other pair could
    /// never be acknowledged at all. With every pair acknowledged the first row wins
    /// again, which is what makes a re-acknowledgment update a note in place.
    async fn firing_scope(
        &self,
        domain: &str,
        permalink: &str,
        rule: &str,
        scope: &crate::scope::Scope,
    ) -> Result<Option<String>> {
        let firing = self.firing_findings(domain, permalink, rule, scope).await?;
        Ok(firing
            .iter()
            .find(|f| !f.acknowledged)
            .or(firing.first())
            .map(|f| f.scope.clone())
            .filter(|scope| !scope.is_empty()))
    }

    /// The pair a `V112` acknowledgment on `desc` is for, when the caller
    /// named none. Never `None`: a `V112` entry without a pair would be read
    /// as an answer for whatever pair its folder is in, now or later, so the
    /// write path never records one.
    ///
    /// The anchor's own findings come first, picked the way
    /// [`Engine::firing_scope`] picks between twin findings: the queue row an
    /// agent works names the anchor, and a folder close to two siblings
    /// anchors both pairs there, which the agent's value form cannot tell
    /// apart. Any other engram of a pair's two folders is resolved by the
    /// folder it sits in, with the sweep's own test
    /// ([`crystalline_index::in_scoped_folder`]): exactly one firing pair
    /// holds it, and that pair is recorded. Several is refused with the
    /// anchors to acknowledge on instead, because which pair the caller read
    /// is not something the server can guess, and none is refused because
    /// there is no close-folder finding to answer.
    async fn folder_scope(
        &self,
        desc: &EngramDescriptor,
        scope: &crate::scope::Scope,
    ) -> Result<String> {
        let firing = self
            .domain_findings(&desc.domain, FOLDER_PAIR_RULE, scope)
            .await?;
        let anchored: Vec<&Finding> = firing
            .iter()
            .filter(|f| f.permalink == desc.permalink && !f.scope.is_empty())
            .collect();
        if let Some(own) = anchored
            .iter()
            .find(|f| !f.acknowledged)
            .or(anchored.first())
        {
            return Ok(own.scope.clone());
        }
        let mut holding: Vec<&Finding> = firing
            .iter()
            .filter(|f| {
                !f.scope.is_empty() && crystalline_index::in_scoped_folder(&desc.path, &f.scope)
            })
            .collect();
        holding.sort_by(|a, b| a.scope.cmp(&b.scope));
        holding.dedup_by(|a, b| a.scope == b.scope);
        match holding.as_slice() {
            [] => Err(EngineError::Invalid(format!(
                "{FOLDER_PAIR_RULE} is not firing for '{}': no pair of close sibling folders holds it, so there is nothing to acknowledge",
                desc.permalink
            ))),
            [one] => Ok(one.scope.clone()),
            several => {
                let named: Vec<String> = several
                    .iter()
                    .map(|f| format!("'{}' on '{}'", f.scope, f.permalink))
                    .collect();
                Err(EngineError::Invalid(format!(
                    "'{}' sits in more than one pair of close folders ({}); name the pair: acknowledge {FOLDER_PAIR_RULE} on the engram its queue row names, or pass the row's scope",
                    desc.permalink,
                    named.join(", ")
                )))
            }
        }
    }

    /// Every finding `rule` is raising on `permalink` right now, in queue
    /// order and with the suppressed ones included, which is what both readers
    /// need: [`Engine::firing_scope`] to resolve a scope and
    /// [`Engine::named_scope`] to check one. A domain that sweeps to nothing
    /// answers with no findings rather than an error - there is no evidence
    /// there to name.
    async fn firing_findings(
        &self,
        domain: &str,
        permalink: &str,
        rule: &str,
        scope: &crate::scope::Scope,
    ) -> Result<Vec<Finding>> {
        Ok(self
            .domain_findings(domain, rule, scope)
            .await?
            .into_iter()
            .filter(|f| f.permalink == permalink)
            .collect())
    }

    /// Every finding `rule` is raising anywhere in `domain` right now, in
    /// queue order and with the suppressed ones included.
    async fn domain_findings(
        &self,
        domain: &str,
        rule: &str,
        scope: &crate::scope::Scope,
    ) -> Result<Vec<Finding>> {
        let hidden = self.hidden_for(scope).await?;
        let names = self.sweep_domain_names(&hidden).await;
        let today = time::today_utc();
        let Some(swept) = self
            .sweep_domain(domain, today, &names, true, false, scope, &hidden)
            .await?
        else {
            return Ok(Vec::new());
        };
        Ok(swept
            .report
            .findings
            .into_iter()
            .filter(|f| f.rule == rule)
            .collect())
    }

    /// Every spelling of every domain this caller may see, and, among those,
    /// the `(spelling, canonical name)` pairs `V110` reads: the ones the
    /// name table would rewrite on write
    /// ([`crystalline_core::names::NameTable::normalize`] answers `Some` for
    /// them).
    ///
    /// Filtered by `hidden` the same way a write's own normalization is
    /// ([`Engine::normalize_domain_spellings`]): a spelling that resolves to
    /// a domain in `hidden` is left out of both lists, so neither a `V102`
    /// nor a `V110` finding ever names a domain this caller may not see.
    /// Every registered domain's own local name is a spelling of itself, so
    /// the first list is always a superset of
    /// [`Engine::known_domain_names`] - which is the whole of what makes
    /// `V102` stop calling a target spelled by a canonical name or a
    /// machine-local alias unregistered.
    ///
    /// A domain whose MANIFEST rename waits for a person's answer here
    /// (Part B) is that person's to finish: its old spellings stay in
    /// `respell` but are named in `asked` too, so `V110` speaks about them as
    /// judgment and an agent never answers the question by respelling the
    /// links itself. Once the person chose to keep the links as they are,
    /// the old names are labels on purpose and leave `respell` altogether.
    async fn sweep_domain_names(&self, hidden: &HashSet<String>) -> SweepNames {
        let table = self.name_table_now().await;
        let (mut asked, kept) = self.rename_spellings_by_answer(&table);
        let mut known: Vec<String> = Vec::new();
        let mut respell: Vec<(String, String)> = Vec::new();
        for (spelling, local) in table.spellings() {
            if hidden.contains(&local) {
                continue;
            }
            known.push(spelling.clone());
            if let Some(canonical) = table.normalize(&spelling)
                && !kept.contains(&spelling)
            {
                respell.push((spelling, canonical.to_string()));
            }
        }
        known.sort();
        known.dedup();
        asked.retain(|spelling| respell.iter().any(|(s, _)| s == spelling));
        asked.sort();
        asked.dedup();
        SweepNames {
            known,
            respell,
            asked,
        }
    }

    /// Acknowledge a finding: record on the engram that this rule's finding was
    /// read and ruled intentional, so future sweeps count it rather than
    /// raising it. The Fluid half of the same act
    /// [`Engine::edit_engram_as`]'s `set_frontmatter` performs for an agent,
    /// through the one edit path, with the scope computed the one way.
    ///
    /// The rule is screened here as well as inside the edit, because this
    /// surface carries the rule and the note as separate fields and joins them
    /// into one value: the screen is what keeps a rule field that happens to
    /// read `remove` an unknown-rule refusal rather than a value the parser
    /// would take for a removal.
    ///
    /// **The screen runs before resolution by design, so an unknown rule
    /// answers before a missing engram does**: a request that gets both halves
    /// wrong is refused for the rule (a 422 on the REST surface) rather than
    /// for the permalink (a 404). The rule is the half the caller can fix
    /// without another lookup - the catalog is right there in the message - and
    /// an acknowledgment of a rule nobody has could not be recorded even on an
    /// engram that does exist.
    ///
    /// `scope` names the pair the acknowledgment is for, which only a
    /// [pair-scoped](crystalline_index::is_pair_scoped) rule has more than one
    /// of; it is ignored for every other rule and checked rather than trusted
    /// for that one (see `Engine::named_scope`). `None` leaves the choice to
    /// the server, which is what an agent's `set_frontmatter` does.
    ///
    /// `acting` is who is asking, and it is a different thing entirely from
    /// the `scope` above: this recording is an [`Engine::edit_engram_as`] in
    /// the end, and every write verb takes the acting scope (see
    /// [`Engine::write_engram_as`]), so the surface's answer is passed through
    /// rather than a stand-in invented here.
    // Eight, and the eighth is the acting scope every write verb now takes.
    // Bundling the six the caller supplies into a struct would put a type
    // between the REST handler and its one call for no reader's benefit.
    #[allow(clippy::too_many_arguments)]
    pub async fn acknowledge_finding_as(
        &self,
        domain: &str,
        identifier: &str,
        rule: &str,
        note: Option<&str>,
        scope: Option<&str>,
        client: Option<&str>,
        acting: &crate::scope::Scope,
    ) -> Result<Value> {
        let screened = rule.trim().to_ascii_uppercase();
        if rule_info(&screened).is_none() {
            return Err(EngineError::Invalid(unknown_rule_message(&screened)));
        }
        let value = match note.map(str::trim).filter(|n| !n.is_empty()) {
            Some(note) => format!("{} {note}", rule.trim()),
            None => rule.trim().to_string(),
        };
        let params = EditParams {
            identifier: identifier.to_string(),
            domain: domain.to_string(),
            operation: "set_frontmatter".to_string(),
            key: Some(EVOLVE_ACK_KEY.to_string()),
            value: Some(value),
            ack_scope: scope.map(str::to_string),
            ..EditParams::default()
        };
        let result = self.edit_engram_as(&params, client, acting).await?;
        Ok(result.get("evolve_ack").cloned().unwrap_or(Value::Null))
    }

    /// Withdraw an acknowledgment, leaving the engram's other entries alone.
    /// The answer says which engrams' entries went and which stayed; an empty
    /// one means nothing this names was there to take back, which the surface
    /// answers as a 404 rather than pretending a removal happened.
    ///
    /// A `V112` withdrawal reaches past the engram: the pair's entries on every
    /// other engram of its two folders go too (see
    /// `Engine::folder_pair_holders`), since any one of them would keep the
    /// finding silenced. One that cannot be rewritten (a draft shared with the
    /// caller to read and not joined, or a rewrite that failed) is named in
    /// [`Withdrawal::not_removed_from`] with the reason, and the others are
    /// still taken back, so the surface can say the row stays silenced and why.
    ///
    /// `scope` narrows the withdrawal to the one entry given for that pair,
    /// and like the recording half it speaks only for a
    /// [pair-scoped](crystalline_index::is_pair_scoped) rule: every other rule
    /// keeps one entry, so there is nothing to narrow. `None` takes every
    /// entry the rule has, which is the whole of it for a rule acknowledged
    /// per engram and all pairs at once for `V112`, `V301` and `V302`.
    ///
    /// Fluid's half of the take-back an agent asks for with the `remove
    /// <rule-id>` value form; both filter through `without_ack`. They differ
    /// in how an entry that is not there is reported, and in that the agent's
    /// form names a rule and never a pair.
    pub async fn unacknowledge_finding_as(
        &self,
        domain: &str,
        identifier: &str,
        rule: &str,
        scope: Option<&str>,
        client: Option<&str>,
        acting: &crate::scope::Scope,
    ) -> Result<Withdrawal> {
        if self.read_only {
            return Err(EngineError::ReadOnly);
        }
        let rule = rule.trim().to_ascii_uppercase();
        if rule_info(&rule).is_none() {
            return Err(EngineError::Invalid(unknown_rule_message(&rule)));
        }
        let view = DomainView::for_write(self, domain, acting).await?;
        let overlay = view.actor();
        let actor = self.actor_for(client, overlay);
        let scope = scope
            .map(str::trim)
            .filter(|s| !s.is_empty() && crystalline_index::is_pair_scoped(&rule));
        let (desc, source) = view.resolve(identifier).await?;
        // Checked before the write so an engram carrying no such entry answers
        // "nothing to withdraw" without a rewrite, a reindex or a touched
        // generated block. Read through the overlay, so an acknowledgment a
        // draft carries is what a withdrawal in review mode looks at.
        let current = match overlay {
            Some(_) => view.text_at(&source, &desc).await?.ok_or_else(|| {
                EngineError::NotFound(format!("no engram '{identifier}' in domain '{domain}'"))
            })?,
            None => self.load_source(&source, &desc).await?,
        };
        // A `V112` pair's acknowledgment can sit on any engram of its two
        // folders, so the withdrawal reaches all of them: otherwise an entry
        // left on another engram keeps the finding silenced, and an anchor that
        // moved away from the entry would answer "nothing to withdraw".
        let folder_rule = rule == FOLDER_PAIR_RULE;
        let pairs = if folder_rule {
            self.folder_pairs_to_withdraw(&desc, &current, scope, acting)
                .await?
        } else {
            Vec::new()
        };
        let holders = self
            .folder_pair_holders(&view, &desc, &pairs, acting)
            .await?;
        // A named pair also takes back an entry here that names no pair when
        // this engram's own folder is one of the pair's: the sweep reads that
        // entry as this pair's answer, so leaving it would leave the row
        // silenced.
        let pairless_here = folder_rule
            && scope.is_some_and(|pair| crystalline_index::in_own_folder(&desc.path, pair))
            && holds_pairless_folder_ack(&current);
        let here = has_ack(&current, &rule, scope) || pairless_here;
        let mut withdrawal = Withdrawal::default();
        if here {
            // A mirror warning has nowhere to ride out on this answer;
            // `write_overlay_entry` has already logged it.
            self.apply_source_edit(
                &desc,
                &source,
                &view,
                None,
                &actor,
                None,
                acting,
                |current| {
                    let text = without_ack(current, &rule, scope);
                    Ok(if pairless_here {
                        without_pairless_folder_ack(&text)
                    } else {
                        text
                    })
                },
            )
            .await?;
            withdrawal.removed_from.push(desc.permalink.clone());
        }
        let done = self
            .take_back_folder_pairs(&view, holders, &actor, acting)
            .await;
        withdrawal.removed_from.extend(done.removed);
        withdrawal.not_removed_from = done.not_removed;
        Ok(withdrawal)
    }

    /// The `V112` pairs a take-back on `desc` answers for: the one `named`
    /// when the caller named a pair, else every pair an entry on the engram
    /// carries plus every pair a `V112` finding anchored on it fires for. The
    /// second half is what reaches an acknowledgment that stayed behind on
    /// another engram of the two folders when the anchor moved.
    pub(super) async fn folder_pairs_to_withdraw(
        &self,
        desc: &EngramDescriptor,
        current: &str,
        named: Option<&str>,
        acting: &crate::scope::Scope,
    ) -> Result<Vec<String>> {
        if let Some(named) = named {
            return Ok(vec![named.to_string()]);
        }
        let mut pairs: Vec<String> = acks_of(current)
            .into_iter()
            .filter(|a| a.rule.eq_ignore_ascii_case(FOLDER_PAIR_RULE))
            .filter_map(|a| a.scope)
            .collect();
        pairs.extend(
            self.firing_findings(&desc.domain, &desc.permalink, FOLDER_PAIR_RULE, acting)
                .await?
                .into_iter()
                .map(|f| f.scope)
                .filter(|scope| !scope.is_empty()),
        );
        pairs.sort();
        pairs.dedup();
        Ok(pairs)
    }

    /// Every engram other than `desc` that holds a `V112` entry for one of
    /// `pairs`, as the caller's view reads the domain (their drafts included
    /// in review mode), with the pairs it holds. Read only: nothing is written
    /// here, so a caller finds the holders before its own write lands and an
    /// error here stops the whole take-back before anything changed.
    ///
    /// The folder test is the sweep's own
    /// ([`crystalline_index::in_scoped_folder`]), so the take-back reaches
    /// exactly the engrams whose entries the suppression reads. An entry with
    /// no pair holds for every pair of its engram's own folder (that is how the
    /// sweep reads it, [`crystalline_index::in_own_folder`]), so an engram
    /// carrying one in a folder a pair names is a holder of that pair too, and
    /// the take-back drops the entry: left alone it would keep the pair
    /// silenced with nothing on any surface pointing at it.
    ///
    /// A holder this caller may not edit - a page another account shared with
    /// them to read and they have not joined - is kept with the reason, so the
    /// receipt can name it, and is never written. Any other failure of that
    /// screen is an error.
    pub(super) async fn folder_pair_holders(
        &self,
        view: &DomainView<'_>,
        desc: &EngramDescriptor,
        pairs: &[String],
        acting: &crate::scope::Scope,
    ) -> Result<Vec<PairHolder>> {
        if pairs.is_empty() {
            return Ok(Vec::new());
        }
        let base = {
            let store = self.store.lock().await;
            store.list_engrams(&desc.domain, None, None).await?
        };
        let mut holders = Vec::new();
        for listed in view.list_over(base).await? {
            if listed.path == desc.path
                || !pairs
                    .iter()
                    .any(|pair| crystalline_index::in_scoped_folder(&listed.path, pair))
            {
                continue;
            }
            let (other, source) = view.resolve(&listed.permalink).await?;
            let Some(text) = view.text_at(&source, &other).await? else {
                continue;
            };
            let held: Vec<String> = pairs
                .iter()
                .filter(|pair| {
                    crystalline_index::in_scoped_folder(&other.path, pair)
                        && has_ack(&text, FOLDER_PAIR_RULE, Some(pair))
                })
                .cloned()
                .collect();
            let pairless = holds_pairless_folder_ack(&text)
                && pairs
                    .iter()
                    .any(|pair| crystalline_index::in_own_folder(&other.path, pair));
            if held.is_empty() && !pairless {
                continue;
            }
            // The screen every edit passes: a page somebody shared with this
            // caller is theirs to edit only once joined.
            let refused = match self
                .screen_granted_path(&desc.domain, &other.path, acting, None)
                .await
            {
                Ok(()) => None,
                Err(EngineError::Refused(_)) => Some(SHARED_NOT_JOINED.to_string()),
                Err(e) => return Err(e),
            };
            holders.push(PairHolder {
                desc: other,
                source,
                pairs: held,
                pairless,
                refused,
            });
        }
        holders.sort_by(|a, b| a.desc.permalink.cmp(&b.desc.permalink));
        Ok(holders)
    }

    /// Take the pairs' entries back on each of `holders`, one edit each and
    /// best effort: a holder that cannot be rewritten is reported with the
    /// reason and the others still are, because the caller's own write has
    /// usually landed already and an entry left behind only keeps one finding
    /// silenced. A refused holder is reported without a write.
    pub(super) async fn take_back_folder_pairs(
        &self,
        view: &DomainView<'_>,
        holders: Vec<PairHolder>,
        actor: &str,
        acting: &crate::scope::Scope,
    ) -> PairTakeBack {
        let mut done = PairTakeBack::default();
        for holder in holders {
            if let Some(reason) = holder.refused {
                done.not_removed.push((holder.desc.permalink, reason));
                continue;
            }
            let written = self
                .apply_source_edit_staged(
                    &holder.desc,
                    &holder.source,
                    view,
                    None,
                    actor,
                    None,
                    acting,
                    None,
                    false,
                    false,
                    |current| {
                        let text = holder.pairs.iter().fold(current.to_string(), |text, pair| {
                            without_ack(&text, FOLDER_PAIR_RULE, Some(pair))
                        });
                        Ok(if holder.pairless {
                            without_pairless_folder_ack(&text)
                        } else {
                            text
                        })
                    },
                )
                .await;
            match written {
                Ok(_) => done.removed.push(holder.desc.permalink),
                // A failure after the bytes went down (a file written, then a
                // reindex that failed) may well have taken the entry back, so
                // the reason says that instead of claiming it is still there.
                Err(failure) if failure.wrote => done.not_removed.push((
                    holder.desc.permalink,
                    format!(
                        "the rewrite reported an error after the file was written: {}; it may already be taken back",
                        failure.error
                    ),
                )),
                Err(failure) => done
                    .not_removed
                    .push((holder.desc.permalink, failure.error.to_string())),
            }
        }
        done
    }

    /// An engram's markdown as its domain holds it, whichever kind that is.
    async fn load_source(&self, source: &ContentSource, desc: &EngramDescriptor) -> Result<String> {
        match source {
            ContentSource::File { root } => {
                let abs = join_rel(root, &desc.path);
                std::fs::read_to_string(&abs).map_err(|source| EngineError::Io {
                    path: abs.display().to_string(),
                    source,
                })
            }
            ContentSource::Virtual => self
                .reader()
                .engram_content(desc.domain_id, &desc.path)
                .await?
                .ok_or_else(|| {
                    EngineError::NotFound(format!(
                        "no content stored for '{}' in domain '{}'",
                        desc.permalink, desc.domain
                    ))
                }),
        }
    }

    /// One domain's assembled facts, detected: the sweep's whole per-domain
    /// half, shared by [`Engine::evolve_detect`] and the acknowledgment write
    /// path, which needs the same verdict about one engram before it can record
    /// what a finding was acknowledged for.
    ///
    /// **Run in the caller's own dimension**, which is what makes a draft's
    /// findings its author's: on a domain that reviews changes, the listing,
    /// the text behind each fact, the graph the degrees are counted over, the
    /// lead vectors and the dangling references are all taken as that actor
    /// reads them, and the acknowledgments a fact carries are the ones written
    /// into the document they are reading. Base findings stay everybody's,
    /// because a base row nobody has redrafted is in everybody's listing.
    /// Outside review mode - and for a caller with no identity - every one of
    /// those is the base answer, unchanged.
    ///
    /// What is deliberately NOT per actor is the run recorder in
    /// [`Engine::evolve_engrams`]: a sweep having run is a fact about the
    /// machine's maintenance backlog, whoever asked for it.
    ///
    /// `Ok(None)` for a domain with no engrams: no domain row to query against
    /// and nothing to detect. An empty domain is quiet, not an error.
    ///
    /// `count_pending` asks for `V302`'s truncation counts, which only a sweep
    /// that renders a queue needs; the acknowledgment path passes `false`.
    ///
    /// `hidden` is the set of domains this caller may not see. Every node from
    /// one of them, and every edge with an end on one, leaves the graph before
    /// any detector reads it.
    ///
    /// **The CPU and file work runs on the blocking pool, one sweep at a
    /// time** (see [`sweep_gate::SweepGate`]). The order is fixed: the walk
    /// over the unshared files, which waits for the origin lock, then the
    /// permit, then every read of the domain, the listing included. So a
    /// sweep never waits for the permit with an origin lock in hand, never
    /// waits for an origin lock with the permit in hand. All that a sweep holds
    /// of the domain while it waits for the permit is what its walk found (how
    /// many files are unshared and since when), which can be a moment old when
    /// `V009` reads it.
    // Nine, and the two flags are read by different halves of the sweep; a
    // struct around them would sit between two private callers for no reader.
    #[allow(clippy::too_many_arguments)]
    async fn sweep_domain(
        &self,
        name: &str,
        today: Day,
        names: &SweepNames,
        include_acknowledged: bool,
        count_pending: bool,
        scope: &crate::scope::Scope,
        hidden: &HashSet<String>,
    ) -> Result<Option<DomainSweep>> {
        // An unknown name is refused before it gets an origin lock of its own.
        self.domain_entry(name)?;
        // Before the permit: it waits for the origin lock, which a pull or a
        // share holds across the network, and no other sweep may wait for that.
        let share = self.share_facts(name).await?;
        let permit = self.sweep_gate.enter().await?;

        // Both waits can be long, and a pull rewrites the very domain. So all
        // that says what the domain holds is read from here on, the listing
        // first: an old listing over new files would count a moved engram as
        // unparsed and miss a new one.
        let source = self.content_source(name)?;
        // One view, built once and asked for everything below that differs per
        // caller - the listing, the entries, the draft references and the
        // actor key the lead vectors are read in - where each of those used to
        // derive the same actor for itself. The caller has already screened the
        // domain (`evolve_detect` resolves every name through
        // `domain_entry_scoped` before it gets here), so this pass screens
        // nothing further.
        let view = DomainView::for_read(self, name, &HashSet::new(), scope)?;
        let overlay = view.actor();
        // Every read of the sweep goes through the read connections: the
        // automation status sweeps on every poll, and nothing here decides a
        // write under the writer.
        let base = self.reader().list_engrams(name, None, None).await?;
        // The sweep looks at exactly what its caller reads, through the same
        // helper every read verb shadows a listing with: a path this caller is
        // drafting is their own row, a path they have deleted is absent, and a
        // draft at a path no file holds is a row like any other. `None` - a
        // domain that takes changes directly, or a caller with no identity -
        // hands the base listing straight back, so a sweep outside review mode
        // is byte for byte the one that was there before.
        //
        // Shadowed rather than additive, and that is the whole ruling: a
        // finding about a base row its author has already redrafted is a
        // finding about text they no longer see.
        let descs = view.list_over(base).await?;
        // No engrams means no domain row to query against and nothing to
        // detect. An empty domain is quiet, not an error. Read off the listing
        // rather than the registration, so a domain whose only rows are one
        // actor's drafts still sweeps for that actor.
        let Some(domain_id) = descs.first().map(|d| d.domain_id) else {
            return Ok(None);
        };

        let held = view.entries(domain_id).await?;

        // Traversed in the caller's dimension too, or every draft would come
        // back with no edges at all and `V104` would report the engrams
        // somebody is working on hardest as orphans.
        let mut graph = self.sweep_graph(&descs, overlay).await?;
        // The depth-1 ring reaches into every domain an edge crosses, the ones
        // this caller may not see included. Dropped here, before the degrees
        // below and before any detector reads the graph, so no rule that walks
        // an edge (`V005`, `V103`, `V111` and whatever comes next) can name a
        // hidden engram or reveal that something hidden links this one.
        super::retain_visible(&mut graph, hidden);
        let mut inbound: HashMap<i64, usize> = HashMap::new();
        let mut outbound: HashMap<i64, usize> = HashMap::new();
        for edge in &graph.edges {
            *outbound.entry(edge.from.0).or_default() += 1;
            *inbound.entry(edge.to.0).or_default() += 1;
        }

        // Read before the store lock is taken: the provider lives behind its
        // own guard and the sweep has no reason to hold both.
        let embedded = self.provider().is_some();

        // One query in this caller's own dimension: the base rows their drafts
        // do not shadow and their own drafts together, each judged against what
        // they hold at the target's address. It replaced a pass that assembled
        // the draft half in Rust beside this one - which could not see the
        // colon-prefixed title form and could not be asked about a base row at
        // all, so a base link a reader's own draft had already answered was
        // still raised at them.
        let unresolved = view.unresolved(domain_id).await?;
        // The `vocabulary` TOOL stays shared and the V203 FINDING moved, which
        // is the half of the Task 9 ruling that held and the half that did not.
        // What a person is shown is still the domain's agreement - a word one
        // author is trying out in a draft is not the team's vocabulary - but a
        // drift finding is about what THAT author wrote, and reading it off the
        // team's list told them their own new word was already established, or
        // said nothing at all about the one beside it.
        let vocab = view.vocabulary().await?;
        // The attachment set in the caller's own dimension, like every other
        // input on this path. A file this caller drafted is one they can see, so
        // `V107` must not call their own reference to it dangling; a file they
        // have deleted reads absent for them. On a domain that takes changes
        // directly the view has no actor and this is the base listing, byte for
        // byte the query that was here before.
        //
        // **This is also `V108`'s input**, so the orphan rule reads the actor
        // view from here on: a file only this actor holds is theirs to be
        // orphaned or referenced. The union rule that keeps a reference dropped
        // in a draft from orphaning a shared file is
        // [`ShadowedFacts`]' and is untouched by this.
        //
        // The same answer as [`DomainView::attachments`], with the caller's own
        // files read and hashed on the blocking pool.
        let shared = self.attachment_list(name).await?;
        let attachments = match view.draft_files()? {
            None => shared,
            Some(files) => {
                self.sweep_gate
                    .run("files", name, Arc::clone(&permit), move || {
                        files.over(shared)
                    })
                    .await??
            }
        };
        let store = self.reader();
        // Lead vectors for V301, only with a provider installed: without one
        // the rule stays silent whatever a previous run left embedded, so a
        // sweep on a machine that never embeds never speaks about meaning.
        //
        // Asked in the caller's own dimension. On a domain that does not review
        // changes this is `None` and the answer is the base rows, byte for byte
        // what it always was. On one that does, a path this caller is drafting
        // contributes THEIR row's vector rather than the reviewed file's - so
        // `V301` never tells an author their own rewrite is a twin of the
        // version they are rewriting, and never speaks about a version they are
        // not reading. The listing above is shadowed with the same rows, so the
        // vector and the fact it attaches to are one engram's.
        let lead_vectors: HashMap<i64, Vec<f32>> = if embedded {
            store
                .lead_vectors(domain_id, &self.model_id, overlay)
                .await?
                .into_iter()
                .map(|lv| (lv.engram_id.0, lv.vector))
                .collect()
        } else {
            HashMap::new()
        };
        // `V110`'s whole input: this domain's own base references whose
        // written prefix is one of `respell`'s spellings. Base rows only,
        // like the store call it reuses; empty when `respell` is empty,
        // which costs no read at all.
        let spellings: Vec<String> = names
            .respell
            .iter()
            .map(|(spelling, _)| spelling.clone())
            .collect();
        let spelled_refs = if spellings.is_empty() {
            Vec::new()
        } else {
            store.spelled_references(domain_id, &spellings).await?
        };

        // Reading and parsing leave the worker: files and the caller's drafts
        // as much as the stored texts, which only the store can hand over and
        // so are read here first.
        let texts = match &source {
            ContentSource::File { .. } => HashMap::new(),
            ContentSource::Virtual => self.stored_texts(domain_id).await?,
        };
        let assembly = FactAssembly {
            source,
            descs,
            held,
            texts,
            actor: overlay.unwrap_or_default().to_string(),
            inbound,
            outbound,
            lead_vectors,
        };
        let DomainFacts {
            facts,
            unparsed,
            shadowed,
        } = self
            .sweep_gate
            .run("parse", name, Arc::clone(&permit), move || {
                assembly.assemble()
            })
            .await?;

        // `V302`'s input, only with the check on: the stored rows for the
        // configured model and, on a sweep that renders a queue, what the
        // daemon's last walk counted for the domain (or "not counted" when it
        // changed since). Read, never scored or walked, and an off check
        // reads nothing. The acknowledgment path passes
        // `count_pending: false`, since it only needs the findings.
        let meaning = self
            .sweep_contradictions(domain_id, name, count_pending)
            .await?;

        let input = SweepInput {
            domain: name.to_string(),
            today,
            engrams: facts,
            graph,
            unresolved,
            tags: vocab.tags,
            tag_aliases: vocab.aliases,
            known_domains: names.known.clone(),
            respell: names.respell.clone(),
            renames_asked: names.asked.clone(),
            spelled_refs,
            attachments,
            shadowed_asset_refs: shadowed.asset_refs,
            shadowed_skill_names: shadowed.skill_names,
            share,
            contradictions: meaning.rows,
            contradiction_model: meaning.model.map(|m| m.id.to_string()).unwrap_or_default(),
            contradictions_uncounted: meaning.uncounted,
            contradiction_model_unavailable: meaning.model_unavailable,
            contradiction_read_only: meaning.read_only,
            contradictions_pending: meaning.pending,
            reflection_pending: self.reflection_switch(name)
                == crystalline_core::ReflectionSwitch::On,
            contradiction_candidates_capped: meaning.capped,
            contradiction_unembedded: meaning.unembedded,
            contradiction_vectors_capped: meaning.vectors_capped,
            contradiction_no_line_floor: meaning.no_line_floor,
            include_acknowledged,
            // The sweep module's own constants, never literals repeated here:
            // the thresholds and the twin caps are one place, and nothing
            // configures them yet. The twin caps hold an invariant the defaults
            // satisfy and a future settings surface has to keep - the pairs
            // retained bound the findings emitted, so `max_twin_pairs` stays
            // above `max_twin_findings` or the cap on findings is unreachable.
            options: SweepOptions {
                // The `V302` finding line is per model: score distributions
                // differ.
                contradiction_threshold: meaning
                    .model
                    .map_or(SweepOptions::default().contradiction_threshold, |m| {
                        m.threshold
                    }),
                ..SweepOptions::default()
            },
        };
        // The input moves in, so its many small texts are freed there too, and
        // so does the permit: the next sweep starts when this piece ended.
        let report = self
            .sweep_gate
            .run("detect", name, permit, move || detect(&input))
            .await?;
        Ok(Some(DomainSweep { report, unparsed }))
    }

    /// The stored texts [`FactAssembly`] parses for a virtual domain, by path:
    /// the shared text of every engram, those behind the caller's drafts and
    /// deletions included. One read, however many engrams the domain holds.
    ///
    /// Shared rows only. The caller's own drafts come with their overlay rows,
    /// and nobody else's draft may get in here.
    ///
    /// A text that is gone since the listing is not in the map, and the
    /// assembly counts its engram as unparsed. A read that fails is an error:
    /// it would leave the whole domain without a finding, which reads as a
    /// clean one.
    async fn stored_texts(&self, domain_id: DomainId) -> Result<HashMap<String, String>> {
        let rows = self.reader().all_engram_contents(domain_id).await?;
        Ok(rows
            .into_iter()
            .filter(|row| row.actor.is_empty())
            .map(|row| (row.path, row.content))
            .collect())
    }

    /// What a domain owes its team origin, for `V009`, or `None` for a domain
    /// with no origin, no recorded origin state or no readable working tree.
    ///
    /// Offline by construction: [`crate::origin::unshared_work_by`] walks the tree
    /// against the base snapshot and never probes the forge, so a sweep costs
    /// the same whether the machine is connected or on a train. The rule reads
    /// substantive changes only, which is the filter that helper applies.
    ///
    /// Under the domain's [`Engine::origin_lock`], like every other origin
    /// read: the tree and `state.json` are compared against each other, and a
    /// share or a pull rewrites both. Unlocked, a sweep landing mid-share reads
    /// one of them from before the write and the other from after, and answers
    /// a count for a delta that never existed.
    ///
    /// The walk stats every file of the domain and hashes the ones that changed
    /// since the last one, at first also those the index has no digest of, so
    /// it runs on the blocking pool and the owned guard goes with it: a request
    /// that is dropped meanwhile leaves the lock taken until the walk ended.
    /// Never called with the sweep permit in hand, since this waits for the
    /// lock. A walk that panicked is an error, not a domain that owes nothing.
    async fn share_facts(&self, name: &str) -> Result<Option<ShareFacts>> {
        let guard = self.origin_lock(name).lock_owned().await;
        let Ok((_spec, root, state_dir)) = self.origin_spec_for_domain(name) else {
            return Ok(None);
        };
        let walks = self.report_walks_of(name, &root, None).await;
        self.sweep_gate
            .run("walk", name, guard, move || {
                walks
                    .run(|| origin::unshared_work_by(&root, &state_dir, Digests::Remembered))
                    .map(|work| ShareFacts {
                        unshared: work.count(),
                        oldest_change: work.oldest_change_date(),
                    })
            })
            .await
    }

    /// How many substantive changes one team domain holds that the team has
    /// not seen, for the share ask a write receipt carries
    /// ([`crate::nudge::write_verb_trailer`]).
    ///
    /// [`Engine::share_facts`] narrowed to its count, which is what keeps the
    /// receipt's answer and the sweep's `V009` one reading: the same offline
    /// walk ([`crate::origin::unshared_work_by`]) and the same
    /// substantive-changes-only filter.
    ///
    /// Two things separate it from the sweep's version, and both are about
    /// where it runs: on the path of a write that has already succeeded.
    ///
    /// **It never waits for the origin lock.** That lock is held across the
    /// network by a pull, a share and a connect, and the poller takes it on a
    /// timer, so waiting for it here would hold a receipt until somebody else's
    /// forge call came back. A domain whose origin is mid-operation therefore
    /// contributes nothing, on the same terms as a domain whose tree cannot be
    /// walked: nothing is KNOWN to be unshared, and a delta that cannot be read
    /// is no reason to speak. Taking the lock at all is what keeps the walk off
    /// a half-written pair (see [`Engine::share_facts`]).
    ///
    /// **And it never runs on a runtime thread.** The walk lists
    /// every file in the domain root and hashes what changed, which is blocking
    /// I/O measured in hundreds of milliseconds on a large or networked tree,
    /// and far more the first time; run inline it
    /// would occupy a tokio worker and, with the guard held across it, queue a
    /// real share or the poller's pull behind a question about one sentence.
    /// The owned guard travels into the blocking task and is released with it,
    /// so the lock is held for exactly the walk and not a moment of scheduling
    /// either side of it.
    ///
    /// The caller memoizes this per domain
    /// ([`crate::nudge`]), so a machine whose team domains are fully
    /// shared pays for the walk once a minute rather than once a write.
    ///
    /// `None` for a domain with no origin, no recorded origin state, no
    /// readable working tree, an origin operation in flight, or a blocking task
    /// that panicked.
    pub(crate) async fn unshared_change_count(&self, name: &str) -> Option<u64> {
        let guard = self.origin_lock(name).try_lock_owned().ok()?;
        let (_spec, root, state_dir) = self.origin_spec_for_domain(name).ok()?;
        let walks = self.report_walks_of(name, &root, None).await;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            walks
                .run(|| origin::unshared_work_by(&root, &state_dir, Digests::Remembered))
                .map(|work| work.count() as u64)
        })
        .await
        .ok()?
    }

    /// The resolved graph around a whole domain, at depth 1 so every
    /// cross-domain target carries a status.
    ///
    /// In one caller's dimension, the same one their engram list was shadowed
    /// in: `None` for a domain that takes changes directly, and that actor's
    /// key for one that reviews them. The two have to agree or the degrees are
    /// counted against nodes that are not in the fact list - a draft seeded
    /// into a base-only traversal comes back with no edges at all, which reads
    /// as an orphan on exactly the engram somebody is working on.
    async fn sweep_graph(
        &self,
        descs: &[EngramDescriptor],
        actor: Option<&str>,
    ) -> Result<GraphSlice> {
        let ids: Vec<EngramId> = descs.iter().map(|d| d.id).collect();
        self.sweep_neighbors(&ids, 1, actor).await
    }

    /// [`ReadStore::neighbors`] over a seed list of any size, merged into one slice.
    ///
    /// The seed list is chunked because both backends inline it into an SQL
    /// `IN (...)`, so a whole domain in one call would build a statement
    /// proportional to its size. Merging is exact rather than approximate at
    /// every depth the callers use: the traversal collects an edge whenever one
    /// of its ends lies within `depth - 1` hops of a seed, and a node whenever it
    /// lies within `depth` hops, and hop distance from the whole seed set is the
    /// smallest hop distance from any one chunk. The union over the chunks is
    /// therefore exactly what one unchunked call would have returned.
    ///
    /// Nodes and edges are deduped on the merge: a node reached from two chunks,
    /// and an edge whose two ends sit in different chunks, both come back more
    /// than once, and a double-counted edge would inflate the degrees the
    /// consolidation ranking and the orphan rule read. The merged nodes are
    /// sorted by id, so a chunked sweep answers in the same ascending order a
    /// single-chunk one does and every caller's ordering holds either way.
    pub(super) async fn sweep_neighbors(
        &self,
        ids: &[EngramId],
        depth: u8,
        actor: Option<&str>,
    ) -> Result<GraphSlice> {
        let mut graph = GraphSlice::default();
        let mut seen_nodes: HashSet<i64> = HashSet::new();
        let mut seen_edges: HashSet<(i64, i64, String, u8)> = HashSet::new();
        for chunk in ids.chunks(NEIGHBOR_CHUNK) {
            let slice = self.reader().neighbors(chunk, depth, actor).await?;
            for node in slice.nodes {
                if seen_nodes.insert(node.id.0) {
                    graph.nodes.push(node);
                }
            }
            for edge in slice.edges {
                let kind = match edge.kind {
                    EdgeKind::Relation => 0u8,
                    EdgeKind::Link => 1u8,
                };
                if seen_edges.insert((edge.from.0, edge.to.0, edge.rel_type.clone(), kind)) {
                    graph.edges.push(edge);
                }
            }
        }
        graph.nodes.sort_by_key(|n| n.id.0);
        Ok(graph)
    }
}

/// Everything the per-engram facts of one domain are assembled from, owned, so
/// the assembly can run on the blocking pool.
struct FactAssembly {
    source: ContentSource,
    /// The listing as the caller reads it, their drafts included.
    descs: Vec<EngramDescriptor>,
    /// The caller's own overlay rows, deletions included.
    held: Vec<crystalline_index::StoredEngram>,
    /// The shared texts of a virtual domain by path; empty for a file domain,
    /// whose files the assembly reads itself.
    texts: HashMap<String, String>,
    /// The caller's actor key, empty for the base view.
    actor: String,
    inbound: HashMap<i64, usize>,
    outbound: HashMap<i64, usize>,
    lead_vectors: HashMap<i64, Vec<f32>>,
}

/// What [`FactAssembly::assemble`] made of a domain.
struct DomainFacts {
    facts: Vec<EngramFacts>,
    /// Engrams that no longer parse, or whose text was gone.
    unparsed: usize,
    shadowed: ShadowedFacts,
}

impl FactAssembly {
    /// Read, parse and scan every engram of the domain. Blocking: seconds for
    /// a large domain, so never on a runtime worker.
    fn assemble(self) -> DomainFacts {
        let FactAssembly {
            source,
            descs,
            held,
            mut texts,
            actor,
            inbound,
            outbound,
            mut lead_vectors,
        } = self;
        let drafts = DomainView::held_text(&held);
        // The domain's own document at a path: the file for a file domain, the
        // stored text for a virtual one, which is freed once it is parsed. No
        // path is asked for twice: the listing asks where no draft stands, the
        // shadowed facts below where one does.
        let mut base_engram = |path: &str| match &source {
            ContentSource::File { root } => read_engram_file(root, path),
            ContentSource::Virtual => {
                let text = texts.remove(path)?;
                parse_engram(&text).ok()
            }
        };
        let verify_config = domain_verify_config(&source);
        let mut unparsed = 0usize;
        let mut facts: Vec<EngramFacts> = Vec::with_capacity(descs.len());
        for d in &descs {
            // This caller's own draft of the path when they hold one, and
            // otherwise files-are-truth for a file domain, the stored content
            // for a virtual one. Assembling the reviewed file's text under a
            // draft's row would be the quietest way to get this wrong: every
            // rule would then speak about text its author is not reading.
            //
            // An engram that no longer parses is counted and skipped rather
            // than failing the whole sweep, since one broken file must not hide
            // every finding behind it.
            let draft = drafts.get(&d.path);
            let parsed = match draft {
                Some(text) => parse_engram(text).ok(),
                None => base_engram(&d.path),
            };
            let Some(engram) = parsed else {
                unparsed += 1;
                continue;
            };
            let fm = &engram.frontmatter;
            let status = match fm
                .status
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(s) => s.to_ascii_lowercase(),
                None => d.status.trim().to_ascii_lowercase(),
            };
            let title = if fm.title.trim().is_empty() {
                d.title.clone()
            } else {
                fm.title.clone()
            };
            let tokens = engram.body.chars().count() / 4;
            facts.push(EngramFacts {
                id: d.id,
                domain: d.domain.clone(),
                permalink: d.permalink.clone(),
                title,
                path: d.path.clone(),
                // Which dimension this fact came out of: the empty string for a
                // row the domain's files or its database hold, and the caller's
                // own actor key for their draft standing at that path. What
                // `V301`'s path skip reads the dimension out of.
                actor: match draft {
                    Some(_) => actor.clone(),
                    None => String::new(),
                },
                status,
                engram_type: fm.engram_type.trim().to_ascii_lowercase(),
                skill_name: crate::domain_view::skill_name_of(fm),
                tags: fm.tags.clone(),
                salience: yaml_number(fm.extra.get("salience")),
                recorded_at: fm.recorded_at,
                valid_from: fm.valid_from,
                valid_to: fm.valid_to,
                stale_on: fm.stale_on(),
                verified_on: fm.latest_verified().map(|v| v.at.day()),
                tokens,
                token_budget: resolve_token_budget(verify_config.as_ref(), &d.path),
                inbound: inbound.get(&d.id.0).copied().unwrap_or(0),
                outbound: outbound.get(&d.id.0).copied().unwrap_or(0),
                generated_by: fm.generated.as_ref().map(|g| g.by.clone()),
                analyzes: asset_claim(fm),
                analyzed_hash: fm
                    .extra
                    .get("analyzed_hash")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|h| !h.is_empty())
                    .map(str::to_string),
                resource: fm
                    .resource
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(str::to_string),
                asset_refs: crystalline_core::find_asset_refs(&engram.body),
                acks: ack_entries(fm),
                // Filled in by the caller that has the store: the sweep is
                // pure, so the lead embeddings are handed to it, never fetched
                // from inside it. Removed rather than cloned - one engram is
                // assembled once, and the vector is the largest field here.
                lead_vector: lead_vectors.remove(&d.id.0),
                // The parser's own bullets, so `V010` compares what an
                // observation asserts rather than re-deriving it from the body.
                observations: engram
                    .observations
                    .iter()
                    .map(|o| FactObservation {
                        line: o.line,
                        text: o.content.clone(),
                    })
                    .collect(),
                body: engram.body,
            });
        }
        // What the domain's own rows reference at the paths this caller's view
        // replaced or removed, which is the other half of the union `V108` asks
        // its question of. Read from the base text, never from the draft.
        let shadowed = ShadowedFacts::of(held.iter().filter_map(|entry| base_engram(&entry.path)));
        DomainFacts {
            facts,
            unparsed,
            shadowed,
        }
    }
}

/// Whether a truncation line passes the family and rule filters. Every line
/// the sweep writes opens with its rule id (`V302: ...`, `V201 skipped ...`);
/// a line that names no known rule is kept, so a filter never hides a note it
/// cannot place.
fn truncation_in_scope(line: &str, families: &[Family], rules: &[&str]) -> bool {
    let id: String = line
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    match rule_info(&id) {
        Some(info) => {
            (families.is_empty() || families.contains(&info.family))
                && (rules.is_empty() || rules.contains(&info.id))
        }
        None => true,
    }
}

#[cfg(test)]
mod job_tests {
    use super::*;
    use crystalline_core::config::DomainEntry;
    use crystalline_core::metrics;
    use crystalline_index::TursoStore;

    /// Sweep for each list of domains in turn over an engine that knows
    /// `one` and `two`, and give the tags of every sweep measured.
    async fn swept(domains: bool, asked: &[&[&str]]) -> Vec<Vec<(&'static str, String)>> {
        let recording = metrics::testing::record_all(metrics::Options { domains });
        let root = tempfile::tempdir().unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        let mut config = GlobalConfig::default();
        for name in ["one", "two"] {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            config
                .domains
                .insert(name.to_string(), DomainEntry::file(dir));
        }
        let engine = Engine::new(Arc::new(StoreLock::new(store)), config, None, None);
        for names in asked {
            let params = EvolveParams {
                domains: names.iter().map(|n| n.to_string()).collect(),
                ..EvolveParams::default()
            };
            // An unknown name is an error, and no sweep.
            let _ = engine
                .evolve_findings(&params, &crate::scope::Scope::Unrestricted)
                .await;
        }
        recording
            .points("crystalline.job.duration")
            .iter()
            .map(|point| point.tags.clone())
            .collect()
    }

    fn sweep(domain: Option<&str>) -> Vec<(&'static str, String)> {
        let mut tags = vec![("job", "evolve sweep".to_string())];
        tags.extend(domain.map(|name| ("domain", name.to_string())));
        tags
    }

    #[tokio::test]
    async fn evolve_findings_names_the_domain_only_when_one_was_asked_for() {
        assert_eq!(
            swept(
                true,
                &[&["two"], &["two", "two"], &["one", "two"], &[], &["nobody"]]
            )
            .await,
            [
                sweep(Some("two")),
                sweep(Some("two")),
                sweep(None),
                sweep(None)
            ]
        );
    }

    #[tokio::test]
    async fn evolve_findings_keeps_the_domain_to_itself_without_the_option() {
        assert_eq!(swept(false, &[&["two"]]).await, [sweep(None)]);
    }
}
