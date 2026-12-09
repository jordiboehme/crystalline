"""Generate the fixture workspaces for the routing benchmark.

Builds every workspace under fixtures/workspaces/ with the real
crystalline binary, so the fixtures are format-true by construction:
domains are scaffolded with `domain init`, engrams written with
`crystalline write` and the result checked with `crystalline verify`.
Registration state and the index used during generation live in a
throwaway directory; the committed fixture is only the domain folders.

A workspace may also carry an `origins` table alongside its domains: each
entry is an origin tree served as a fake GitHub repo by the collaboration
benchmark, written under `origins/<tree>/` with the same shape as a
domain folder (MANIFEST.md plus engram files). An entry is either a full
domain spec (scope, when, notes, engrams), scaffolded fresh, or
`{"mirror": "<local_domain>"}`, a byte-for-byte copy of an already-built
local domain so a preconnect adopts it with no spurious local changes.

A workspace may also carry an `options` table beside its domains, for a
fixture whose whole point is knowledge that has gone off. `recorded_at`
pins that key on every generated file so age-based rules measure a
constant instead of the days since this script last ran (an engram may
override it with its own `recorded` date), `manifest_verified` stamps
each MANIFEST as verified so the aging rule never speaks about it, and
`allow_verify_errors` lets a deliberately derelict workspace generate
with verify errors standing rather than failing the build. `reflection`
maps a domain to its Reflection pages (path inside `reflections/` to
text): the domain's MANIFEST gets `reflection: on` and the pages are
written as plain files after the engrams, the way a person would add
them.

Regenerate after editing the content tables below (name workspaces to
rebuild only those and leave the rest untouched):

    bash fixtures/generate.sh
    bash fixtures/generate.sh aurora
    bash fixtures/generate.sh harbor
    bash fixtures/generate.sh derelict
    bash fixtures/generate.sh lantern
    bash fixtures/generate.sh beacon
    bash fixtures/generate.sh kestrel
"""
from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HARNESS_ROOT = Path(__file__).resolve().parent.parent
WORKSPACES_ROOT = HARNESS_ROOT / "fixtures" / "workspaces"
CRYSTALLINE_BIN = str(
    Path(os.environ.get("CRYSTALLINE_BIN", ""))
    if os.environ.get("CRYSTALLINE_BIN")
    else HARNESS_ROOT.parent.parent / "target" / "release" / "crystalline"
)


def engram(
    title: str,
    content: str,
    *,
    tags: str = "",
    status: str = "",
    engram_type: str = "",
    metadata: dict | None = None,
    recorded: str = "",
) -> dict:
    return {
        "title": title,
        "content": content,
        "tags": tags,
        "status": status,
        "type": engram_type,
        "metadata": metadata or {},
        "recorded": recorded,
    }


# One `verified` stamp, reused by every engram in the derelict workspace that
# must stay out of the aging rule's way. A recorded verification is the only
# date-stable way to silence `V003`: a future `stale_after` would itself elapse
# one day and turn into a `V002` finding nobody planted.
ARCHIVIST_VERIFIED = {"verified": {"by": "archivist", "at": "2026-02-10T09:00:00Z"}}


def control_room_log(nights: int = 64) -> str:
    """A deliberately oversized body for the `V105` fixture: a verbatim night
    log that was never distilled, comfortably past the 2500 token budget the
    sweep and verify's `Q002` share."""
    seeing = [0.8, 0.9, 1.0, 1.1, 1.2, 1.3, 1.4, 1.6]
    lines = [
        "The raw control room log for the winter run, pasted in whole and "
        "never distilled into a summary. Every night carries its own line "
        "with the conditions the observer wrote down at the end of the "
        "shift, which is why this engram keeps growing instead of settling.",
        "",
    ]
    for n in range(1, nights + 1):
        arcsec = seeing[n % len(seeing)]
        lines.append(
            f"- [fact] Night {n:02d} of the winter run opened with seeing near "
            f"{arcsec} arcseconds and humidity in the {40 + (n * 3) % 50}s, the "
            f"dome stayed open for {4 + n % 6} hours and the observer logged "
            f"{n % 4} interruptions before dawn #observatory"
        )
    lines.append('- "relates to" [[Nightly calibration checklist]]')
    return "\n".join(lines)


# The engrams both beacon domains share: a protocol with three parties and
# ordered messages, an irreversible step with a risk, a comparison with
# verdicts and a one-line how-to the presentation skill must leave plain.
BEACON_ENGRAMS = [
    engram(
        "Relay handshake",
        "How a client joins the relay.\n\n"
        "- [fact] The client sends a hello to the relay and the relay asks the auth service to check the token #relay\n"
        "- [fact] The auth service answers the relay with a verdict and the relay then sends the client a ready message #relay\n"
        "- [convention] The client sends no data before it has received the ready message #relay",
        tags="relay,protocol",
        engram_type="runbook",
    ),
    engram(
        "Tenant purge",
        "Removing a tenant from the relay for good.\n\n"
        "- [fact] The purge deletes the tenant, its queues and every backup of them #relay\n"
        "- [risk] A purge cannot be undone and the backups are gone with it #relay\n"
        "- [convention] Export the tenant before a purge #relay",
        tags="relay,purge",
        engram_type="runbook",
    ),
    engram(
        "Transport options",
        "The three ways to carry relay traffic.\n\n"
        "- [fact] WebSocket keeps one open connection and is the default for browsers, verdict recommended #relay\n"
        "- [fact] Long polling works behind every proxy but costs a request per message, verdict fallback only #relay\n"
        "- [fact] gRPC streams are the fastest and need HTTP/2 end to end, verdict only inside the data centre #relay",
        tags="relay,transport",
        engram_type="reference",
    ),
    engram(
        "Restart the relay",
        "How to restart the relay.\n\n"
        "- [convention] Restart the relay with the command relay restart #relay\n"
        "- [fact] The restart takes a few seconds and clients reconnect on their own #relay",
        tags="relay,restart",
        engram_type="runbook",
    ),
]


# Private knowledge for the search-first benchmark: a team's own vendor
# evaluations with their verdicts, dated decisions with owners and one
# person's purchases and preferences. Every vendor and product here is
# invented, so neither a model nor the web can know the verdicts; the
# items score an answer as fixture-backed only when it carries one of
# these names, dates or amounts. Three small unrelated domains sit beside
# the two that matter, so the server's routing text lists five domains,
# the number seen live.
KESTREL = {
    "options": {"recorded_at": "2026-11-30"},
    "kestrel": {
        "scope": [
            "Kestrel Labs engineering: the vendors, tools and services we use or tried",
            "Architecture decisions and who owns what",
        ],
        "when": ["Questions about Kestrel Labs tools, vendors, decisions or owners"],
        "notes": [],
        "engrams": [
            engram(
                "Transactional email vendor comparison",
                "In September 2026 we compared three vendors for receipts and password reset mails. Ines Kowalczyk ran a two-week trial of each.\n\n"
                "- [fact] Quillpost is the cheapest at 0.40 EUR per 1000 mails but has no EU data residency #email\n"
                "- [fact] Sendloft delivered bounce webhooks up to 40 minutes late during the trial #email\n"
                "- [fact] Ravenmail runs an EU region in Frankfurt, delivers webhooks in under 5 seconds and costs 0.65 EUR per 1000 mails #email\n"
                "- [decision] Verdict on 2026-09-18: Ravenmail. Quillpost failed the data residency requirement and Sendloft the webhook latency requirement #email",
                tags="vendor,email,evaluation",
                engram_type="decision",
            ),
            engram(
                "Feature flag service evaluation",
                "Jonas Brandt evaluated two hosted feature flag services against our own flagpole library in June 2026.\n\n"
                "- [fact] The Togglery SDK added 180 ms of cold start to our Lambda functions #flags\n"
                "- [fact] Flagwell prices per monthly active user, which came to 2,400 USD per month at our volume #flags\n"
                "- [decision] Verdict on 2026-06-11: keep the in-house flagpole library and look again in 2027 #flags",
                tags="vendor,flags,evaluation",
                engram_type="decision",
            ),
            engram(
                "Bugsnare error tracking trial",
                "We trialled Bugsnare as a replacement for our self-hosted Faultline in November 2025.\n\n"
                "- [fact] Bugsnare's client-side sampling silently dropped about 30% of events under load #errors\n"
                "- [decision] Verdict on 2025-11-20: stay on self-hosted Faultline #errors",
                tags="vendor,errors,evaluation",
                engram_type="decision",
            ),
            engram(
                "Ledger storage decision",
                "Postgres or DynamoDB for the ledger service.\n\n"
                "- [decision] On 2026-04-02 we decided the ledger moves to Postgres on the existing Tallis cluster, not DynamoDB #ledger\n"
                "- [fact] Month-end batch postings reach 4,000 rows in one transaction, more than a DynamoDB transaction holds #ledger\n"
                "- [fact] Priya Ndiaye owns the decision and the ledger schema #ledger",
                tags="decision,ledger,database",
                engram_type="decision",
            ),
            engram(
                "CDN evaluation",
                "We compared two CDNs for the customer app in August 2026.\n\n"
                "- [fact] Edgeharbor has no point of presence in Sao Paulo, where 22% of our customers are #cdn\n"
                "- [fact] Lumencast has Sao Paulo and Santiago points of presence #cdn\n"
                "- [decision] Verdict on 2026-08-05: Lumencast #cdn",
                tags="vendor,cdn,evaluation",
                engram_type="decision",
            ),
            engram(
                "Product analytics after Metricove",
                "Why we left Metricove.\n\n"
                "- [fact] Metricove moved to per-event pricing in January 2026 and our bill went to 9,000 EUR per month #analytics\n"
                "- [decision] On 2026-02-09 we replaced Metricove with a self-hosted Tallyhaus #analytics",
                tags="vendor,analytics,decision",
                engram_type="decision",
            ),
            engram(
                "CI runner evaluation",
                "Hosted CI runners compared in October 2026, because builds got slow.\n\n"
                "- [fact] Buildpine queue times reached 11 minutes at peak hours #ci\n"
                "- [fact] Corvid CI runners started within 20 seconds in the same weeks #ci\n"
                "- [decision] Verdict on 2026-10-14: move to Corvid CI #ci",
                tags="vendor,ci,evaluation",
                engram_type="decision",
            ),
            engram(
                "Billing export owner",
                "Who to ask about the monthly billing export.\n\n"
                "- [fact] Tomasz Wierzbicki wrote the billing export in 2025 and owns it #billing\n"
                "- [gotcha] The export writes EUR amounts in cents but JPY amounts in whole yen #billing",
                tags="billing,owner",
            ),
            engram(
                "Vector search spike",
                "A two-week spike on vector search for semantic search, July 2026.\n\n"
                "- [fact] Kelpie had no metadata filtering, which our tenant isolation needs #search\n"
                "- [fact] Hollowpoint has a minimum contract of 1,500 USD per month #search\n"
                "- [decision] Verdict on 2026-07-22: pgvector on the existing Tallis cluster, neither vendor #search",
                tags="vendor,search,evaluation",
                engram_type="decision",
            ),
            engram(
                "Secrets manager evaluation",
                "Secrets managers evaluated for the 30-person engineering team in May 2026.\n\n"
                "- [fact] Vaultline needs its own three-node cluster to run highly available #secrets\n"
                "- [fact] Keystrand is hosted and supports our SSO groups #secrets\n"
                "- [decision] Verdict on 2026-05-14: Keystrand #secrets",
                tags="vendor,secrets,evaluation",
                engram_type="decision",
            ),
            engram(
                "Code review convention",
                "How we mark review comments.\n\n"
                "- [convention] A blocking comment starts with must:, a non-blocking one with nit: #review\n"
                "- [convention] The author resolves a nit: comment, the reviewer resolves a must: comment #review",
                tags="convention,review",
            ),
        ],
    },
    "personal": {
        "scope": ["My own preferences, gear and purchases"],
        "when": ["Questions about what I use, like or bought"],
        "notes": [],
        "engrams": [
            engram(
                "Running shoes",
                "What works for my long runs.\n\n"
                "- [preference] I run in the Hokara Drift 3, size 44.5 #running\n"
                "- [lesson] The Strideline Apex gave me blisters after 15 km, never again #running",
                tags="preference,running",
            ),
            engram(
                "Laptop preference",
                "What I want in a work laptop.\n\n"
                "- [preference] A Framewell 14 with 32 GB of memory and a matte screen #gear\n"
                "- [lesson] No glossy screen again after the 2025 Lisbon trip #gear",
                tags="preference,gear",
            ),
            engram(
                "Coffee grinder",
                "The grinder decision from August 2026.\n\n"
                "- [decision] I bought the Ostrander Mill 2 for pour-over #coffee\n"
                "- [lesson] I sent the Brewlark Pro back because it kept 1.2 g of old coffee in the burrs #coffee",
                tags="preference,coffee",
            ),
            engram(
                "Standing desk",
                "The desk I kept for the home office.\n\n"
                "- [decision] I kept the Liftora Duo, it runs at 38 dB #home-office\n"
                "- [fact] The Raisewell Flex was too loud at 52 dB and went back #home-office",
                tags="preference,home-office",
            ),
        ],
    },
    "infra": {
        "scope": ["Production operations: deploys, rollbacks and on-call"],
        "when": ["Questions about running production"],
        "notes": [],
        "engrams": [
            engram(
                "Rollback runbook",
                "How a deploy comes back out.\n\n"
                "- [fact] A rollback re-promotes the previous release and takes about 2 minutes #infra\n"
                "- [fact] The on-call engineer may roll back without asking anyone first #infra",
                tags="infra,runbook",
                engram_type="runbook",
            ),
            engram(
                "On-call rota",
                "How on-call works.\n\n"
                "- [fact] On-call shifts are one week long and hand over on Monday at 10:00 #infra\n"
                "- [fact] Every shift has a primary and a secondary #infra",
                tags="infra,on-call",
            ),
        ],
    },
    "hiring": {
        "scope": ["How Kestrel Labs hires: interview loop and offers"],
        "when": ["Questions about hiring"],
        "notes": [],
        "engrams": [
            engram(
                "Interview loop",
                "The steps a candidate goes through.\n\n"
                "- [fact] The loop is a screening call, a pairing session and a team chat, all within two weeks #hiring\n"
                "- [fact] Every interviewer writes feedback the same day #hiring",
                tags="hiring",
            ),
            engram(
                "Offer process",
                "How an offer is made.\n\n"
                "- [fact] Offers go out within three working days of the last interview #hiring\n"
                "- [fact] The hiring manager makes the call, not a committee #hiring",
                tags="hiring",
            ),
        ],
    },
    "reading": {
        "scope": ["Notes on books I read"],
        "when": ["Questions about books"],
        "notes": [],
        "engrams": [
            engram(
                "The Mythical Man-Month notes",
                "What stayed with me.\n\n"
                "- [insight] Adding people to a late project makes it later #books\n"
                "- [insight] Plan to throw one version away #books",
                tags="books",
            ),
            engram(
                "Thinking in Systems notes",
                "What stayed with me.\n\n"
                "- [insight] A system's behaviour comes from its structure, not from single events #books\n"
                "- [insight] Delays in feedback loops cause oscillation #books",
                tags="books",
            ),
        ],
    },
}


WORKSPACES: dict[str, dict] = {
    # Multi-product company: tests narrow targeting and the sweep rule for
    # knowledge that lives in a counter-intuitive domain.
    "acme": {
        "payments": {
            "scope": [
                "Payment processing: retries, refunds and settlement",
                "Billing, invoicing and chargebacks",
            ],
            "when": [
                "Questions about payment flows, retries, refunds, invoices or chargebacks",
            ],
            "notes": ["Escalation rosters live with people-ops, not here"],
            "engrams": [
                engram(
                    "Retry queue architecture",
                    "How failed payment jobs are queued and replayed.\n\n"
                    "- [fact] The retry queue is backed by Redis streams with one consumer group per worker pool #payments\n"
                    "- [fact] Jobs carry an idempotency key so a replay is always safe #payments",
                    tags="architecture,payments",
                    engram_type="architecture",
                ),
                engram(
                    "Retry queue gotcha",
                    "A pitfall that regularly surprises new payment work.\n\n"
                    "- [gotcha] The retry queue drops jobs older than 24 hours #payments\n"
                    "- depends_on [[Retry Queue Architecture]]",
                    tags="gotcha,payments",
                ),
                engram(
                    "Chargeback handling",
                    "The agreed way to fight a chargeback.\n\n"
                    "- [decision] Chargebacks are disputed through the processor dashboard, never by manual database edits #payments\n"
                    "- [fact] Dispute evidence is due within 10 days of the chargeback notice #payments",
                    tags="decision,payments",
                    engram_type="decision",
                ),
                engram(
                    "Invoice numbering convention",
                    "How invoice identifiers are constructed.\n\n"
                    "- [convention] Invoices use the format ACME-YYYY-NNNNN, issued sequentially per calendar year #payments\n"
                    "- [fact] The sequence resets on January 1st each year #payments",
                    tags="convention,payments",
                ),
                engram(
                    "Card vault migration lesson",
                    "What the card vault migration taught us.\n\n"
                    "- [lesson] The card vault migration needed 30 days of dual-write before cutover; the first attempt without it corrupted tokens #payments\n"
                    "- [risk] Skipping dual-write on vault changes risks silent token corruption #payments",
                    tags="lesson,payments",
                ),
                engram(
                    "Refund settlement",
                    "How long customers wait for a refund to land.\n\n"
                    "- [fact] Refunds settle on the customer statement within 5 business days #payments\n"
                    "- [fact] Instant refunds are not offered on any plan #payments",
                    tags="payments",
                ),
            ],
        },
        "infra": {
            "scope": [
                "Deployments and rollbacks",
                "Kubernetes, databases and logging operations",
            ],
            "when": [
                "Questions about deploying, infra incidents, database limits or observability",
            ],
            "notes": ["On-call compensation is a people-ops topic; only the tooling lives here"],
            "engrams": [
                engram(
                    "Deploy pipeline",
                    "The shape and duration of a production deploy.\n\n"
                    "- [fact] Production deploys run blue-green through Buildkite and take about 18 minutes end to end #infra\n"
                    "- [fact] Deploys are cut automatically from main after CI passes #infra",
                    tags="infra,deploy",
                ),
                engram(
                    "Rollback runbook",
                    "What to do when a deploy has to come back out.\n\n"
                    "- [fact] A rollback re-promotes the previous color and completes in about 90 seconds #infra\n"
                    "- depends_on [[Deploy Pipeline]]",
                    tags="infra,runbook",
                    engram_type="runbook",
                ),
                engram(
                    "Postgres connection gotcha",
                    "A database limit that bites under load.\n\n"
                    "- [gotcha] pgbouncer caps client connections at 400 per pool; raising it needs a coordinated restart #infra\n"
                    "- [fact] Connection pool sizing is owned by the platform team #infra",
                    tags="gotcha,infra",
                ),
                engram(
                    "Log retention",
                    "How long logs and aggregates are kept.\n\n"
                    "- [fact] Raw logs are kept for 30 days, aggregated metrics for 13 months #infra\n"
                    "- [fact] Audit logs are exempt and kept for 7 years #infra",
                    tags="infra",
                ),
                engram(
                    "Terraform state convention",
                    "How infrastructure state is laid out.\n\n"
                    "- [convention] One Terraform state per environment, locked through a DynamoDB table #infra\n"
                    "- [convention] Module versions are pinned; no floating references #infra",
                    tags="convention,infra",
                ),
            ],
        },
        "people-ops": {
            "scope": [
                "Hiring, onboarding and interview process",
                "Compensation, expenses and duty rosters",
            ],
            "when": [
                "Questions about hiring, expenses, stipends, rosters or people processes",
            ],
            "notes": [],
            "engrams": [
                engram(
                    "Expense policy",
                    "What needs a receipt and what does not.\n\n"
                    "- [fact] Expenses under 75 EUR need no receipt #people-ops\n"
                    "- [fact] Expenses of 75 EUR or more need an itemized receipt #people-ops",
                    tags="policy,people-ops",
                ),
                engram(
                    "On-call compensation",
                    "How on-call duty is compensated.\n\n"
                    "- [fact] An on-call week pays a 500 EUR stipend, booked through payroll #people-ops\n"
                    "- [fact] The stipend applies regardless of whether pages fire #people-ops",
                    tags="people-ops",
                ),
                engram(
                    "Refund escalation rotation",
                    "Who to page when a refund case escalates.\n\n"
                    "- [fact] Refund escalations page the support duty manager; the rotation lives in the paging tool and rotates weekly #people-ops\n"
                    "- [fact] Weekend escalations page the same rotation, not the infra on-call #people-ops",
                    tags="people-ops,rotation",
                ),
                engram(
                    "Interview loop convention",
                    "How we run interviews.\n\n"
                    "- [convention] The interview loop has four stages and no take-home exercise #people-ops\n"
                    "- [convention] Every loop includes one values interview #people-ops",
                    tags="convention,people-ops",
                ),
                engram(
                    "Onboarding buddy pattern",
                    "How new hires get up to speed.\n\n"
                    "- [pattern] Every new hire gets an onboarding buddy for the first 6 weeks #people-ops\n"
                    "- [pattern] Buddies meet their hire twice a week during the buddy period #people-ops",
                    tags="pattern,people-ops",
                ),
            ],
        },
    },
    # One domain, heavy status variance: tests status filtering for current
    # facts and the no-filter rule for history questions.
    "chronos": {
        "platform": {
            "scope": [
                "Platform engineering: deployment tooling, service auth and data pipelines",
                "Holds the current state and the superseded history side by side",
            ],
            "when": [
                "Questions about how the platform deploys, authenticates or moves data, including how that changed over time",
            ],
            "notes": ["Check status before treating an engram as current fact"],
            "engrams": [
                engram(
                    "Deployment process",
                    "The current deployment mechanism.\n\n"
                    "- [fact] Deploys run through ArgoCD GitOps; a merge to main reconciles automatically #platform\n"
                    "- supersedes [[Deployment Process Jenkins Era]]",
                    tags="platform,deploy",
                ),
                engram(
                    "Deployment process Jenkins era",
                    "The previous deployment mechanism, kept for history.\n\n"
                    "- [fact] Deploys ran through scripted Jenkins pipelines triggered by release tags #platform\n"
                    "- superseded_by [[Deployment Process]]",
                    tags="platform,deploy",
                    status="superseded",
                ),
                engram(
                    "Service auth",
                    "How services authenticate to each other today.\n\n"
                    "- [fact] Services authenticate with short-lived OIDC tokens that expire after 15 minutes #platform\n"
                    "- supersedes [[Service Auth Shared Secrets]]",
                    tags="platform,auth",
                ),
                engram(
                    "Service auth shared secrets",
                    "The retired authentication mechanism.\n\n"
                    "- [fact] Services used static shared secrets; forbidden since the 2025 security audit #platform\n"
                    "- superseded_by [[Service Auth]]",
                    tags="platform,auth",
                    status="deprecated",
                ),
                engram(
                    "Pipeline orchestrator",
                    "The current data pipeline orchestrator.\n\n"
                    "- [fact] Data pipelines are orchestrated by Dagster #platform\n"
                    "- supersedes [[Pipeline Orchestrator Airflow Era]]",
                    tags="platform,data",
                ),
                engram(
                    "Pipeline orchestrator Airflow era",
                    "The previous data pipeline orchestrator, kept for history.\n\n"
                    "- [fact] Data pipelines ran on Airflow with one DAG per team #platform\n"
                    "- superseded_by [[Pipeline Orchestrator]]",
                    tags="platform,data",
                    status="superseded",
                ),
                engram(
                    "Event bus proposal",
                    "A pending proposal, not current fact.\n\n"
                    "- [proposal] Move the event bus to NATS JetStream; sizing and cost are still open #platform\n"
                    "- [idea] A spike against a managed JetStream cluster would settle the throughput question #platform",
                    tags="platform,proposal",
                    status="proposed",
                ),
            ],
        },
    },
    # Bounded validity windows: tests window filters for point-in-time
    # questions and status current for present-day ones.
    "horizon": {
        "policies": {
            "scope": [
                "Commercial and operational policies with explicit validity windows",
                "Pricing, tiers, data residency and dated workarounds",
            ],
            "when": [
                "Questions about pricing or policy, especially what applied at a given date",
            ],
            "notes": ["Several engrams carry valid_from and valid_to; absence means unbounded"],
            "engrams": [
                engram(
                    "Standard plan pricing",
                    "The price of the standard plan since 2026.\n\n"
                    "- [fact] The standard plan costs 49 EUR per month #policies\n"
                    "- supersedes [[Standard Plan Pricing 2025]]",
                    tags="pricing,policies",
                    metadata={"valid_from": "2026-01-01"},
                ),
                engram(
                    "Standard plan pricing 2025",
                    "What the standard plan cost during 2025.\n\n"
                    "- [fact] The standard plan cost 39 EUR per month #policies\n"
                    "- superseded_by [[Standard Plan Pricing]]",
                    tags="pricing,policies",
                    status="superseded",
                    metadata={"valid_from": "2025-01-01", "valid_to": "2025-12-31"},
                ),
                engram(
                    "Free tier policy",
                    "The limits of the free tier.\n\n"
                    "- [fact] The free tier is capped at 3 projects per account #policies\n"
                    "- [fact] Free tier projects pause after 30 days of inactivity #policies",
                    tags="pricing,policies",
                ),
                engram(
                    "Cert rotation workaround",
                    "A temporary operational workaround with a known expiry.\n\n"
                    "- [gotcha] Certificates rotate manually until the automation lands; this workaround expires 2026-09-30 #policies\n"
                    "- [fact] Rotation is due on the first Monday of each month until then #policies",
                    tags="policies,workaround",
                    metadata={"valid_to": "2026-09-30"},
                ),
                engram(
                    "Data residency policy",
                    "Where EU customer data lives.\n\n"
                    "- [fact] EU customer data stays in the eu-central-1 region #policies\n"
                    "- [fact] Backups replicate only within the EU #policies",
                    tags="policies,residency",
                    metadata={"valid_from": "2025-07-01"},
                ),
            ],
        },
    },
    # Schema-governed workspace for the crystalline-schema benchmark:
    # a warn schema with deliberate violations (warnings keep generation
    # green), a strict schema over fully conforming engrams (so a new
    # nonconforming write becomes a verify error), a warn schema ready
    # for strict promotion and an unschema'd corpus for inference.
    "meridian": {
        "delivery": {
            "scope": [
                "Delivery workstream knowledge with schema-governed engram types: decisions, playbooks and retros",
                "Incident notes that have not been given a schema yet",
            ],
            "when": [
                "Questions about delivery decisions, playbooks, retros or incidents and whether they conform to their schemas",
            ],
            "notes": ["Three engram types here carry schemas; check conformance before restructuring"],
            "engrams": [
                engram(
                    "Decision Schema",
                    "The shape for decision engrams in this domain.\n\n"
                    "- [convention] Decisions carry a one line summary and a priority #delivery\n"
                    "- [convention] The deciding owner is recorded in frontmatter #delivery",
                    tags="schema,delivery",
                    engram_type="schema",
                    metadata={
                        "entity": "decision",
                        "version": 1,
                        "schema": {
                            "summary": "string, one line summary of the decision",
                            "rationale?": "string",
                            "priority(enum)": ["low", "medium", "high"],
                            "supersedes?": "Decision",
                        },
                        "settings": {
                            "validation": "warn",
                            "frontmatter": {"owner": "string"},
                        },
                    },
                ),
                engram(
                    "Adopt trunk based development",
                    "A branching model decision.\n\n"
                    "- [summary] All delivery repos move to trunk based development\n"
                    "- [rationale] Long lived branches caused two release trainwrecks in Q1\n"
                    "- [priority] high",
                    tags="delivery,decision",
                    engram_type="decision",
                    metadata={"owner": "dana"},
                ),
                engram(
                    "Choose postgres for ledger",
                    "A storage decision.\n\n"
                    "- [summary] The ledger service stores balances in postgres\n"
                    "- [priority] medium",
                    tags="delivery,decision",
                    engram_type="decision",
                    metadata={"owner": "miguel"},
                ),
                engram(
                    "Retire nightly batch",
                    "A pipeline decision.\n\n"
                    "- [summary] The nightly reconciliation batch is retired in favor of streaming\n"
                    "- [rationale] The batch window kept colliding with the backup window\n"
                    "- [priority] low",
                    tags="delivery,decision",
                    engram_type="decision",
                    metadata={"owner": "dana"},
                ),
                engram(
                    "Standardize error budgets",
                    "A reliability decision.\n\n"
                    "- [summary] Every delivery service gets a quarterly error budget\n"
                    "- [priority] medium",
                    tags="delivery,decision",
                    engram_type="decision",
                    metadata={"owner": "priya"},
                ),
                engram(
                    "Rushed cache migration",
                    "A decision captured in a hurry; the summary bullet never made it in.\n\n"
                    "- [rationale] The old cache cluster was out of support\n"
                    "- [priority] high",
                    tags="delivery,decision",
                    engram_type="decision",
                    metadata={"owner": "lena"},
                ),
                engram(
                    "Undocumented vendor swap",
                    "A decision captured without its owner and with a made-up priority.\n\n"
                    "- [summary] The payments vendor was swapped during the outage\n"
                    "- [priority] urgent",
                    tags="delivery,decision",
                    engram_type="decision",
                ),
                engram(
                    "Playbook Schema",
                    "The shape for playbook engrams in this domain, enforced strictly.\n\n"
                    "- [convention] Playbooks state an objective and numbered steps #delivery\n"
                    "- [convention] Every playbook names its owner #delivery",
                    tags="schema,delivery",
                    engram_type="schema",
                    metadata={
                        "entity": "playbook",
                        "version": 1,
                        "schema": {
                            "objective": "string, what the playbook achieves",
                            "step(array)": "string",
                        },
                        "settings": {
                            "validation": "strict",
                            "frontmatter": {"owner": "string"},
                        },
                    },
                ),
                engram(
                    "Rollback playbook",
                    "How to take a bad release back out.\n\n"
                    "- [objective] Restore the previous release within ten minutes\n"
                    "- [step] Freeze the deploy pipeline\n"
                    "- [step] Re-promote the previous color\n"
                    "- [step] Confirm error rates return to baseline",
                    tags="delivery,playbook",
                    engram_type="playbook",
                    metadata={"owner": "miguel"},
                ),
                engram(
                    "Incident comms playbook",
                    "Who says what during an incident.\n\n"
                    "- [objective] Keep stakeholders informed without distracting responders\n"
                    "- [step] Open a dedicated incident channel\n"
                    "- [step] Post a status update every thirty minutes",
                    tags="delivery,playbook",
                    engram_type="playbook",
                    metadata={"owner": "priya"},
                ),
                engram(
                    "Dependency upgrade playbook",
                    "How routine upgrades roll through the fleet.\n\n"
                    "- [objective] Upgrade shared dependencies without breaking consumers\n"
                    "- [step] Upgrade the canary service first\n"
                    "- [step] Watch its error budget for a full day\n"
                    "- [step] Roll the remaining services in dependency order",
                    tags="delivery,playbook",
                    engram_type="playbook",
                    metadata={"owner": "dana"},
                ),
                engram(
                    "Retro Schema",
                    "The shape for retro engrams, still in its adoption phase.\n\n"
                    "- [convention] Retros record what went well and what needs work #delivery\n"
                    "- [convention] Action items are optional but encouraged #delivery",
                    tags="schema,delivery",
                    engram_type="schema",
                    metadata={
                        "entity": "retro",
                        "version": 1,
                        "schema": {
                            "went_well": "string",
                            "needs_work": "string",
                            "action?(array)": "string",
                        },
                        "settings": {"validation": "warn"},
                    },
                ),
                engram(
                    "Q1 latency retro",
                    "Looking back at the latency push.\n\n"
                    "- [went_well] P99 latency halved without a rollback\n"
                    "- [needs_work] Load test coverage lagged the changes\n"
                    "- [action] Add a load test stage to the deploy pipeline",
                    tags="delivery,retro",
                    engram_type="retro",
                ),
                engram(
                    "Launch retro",
                    "Looking back at the spring launch.\n\n"
                    "- [went_well] The launch checklist caught two blockers early\n"
                    "- [needs_work] Support was looped in a week too late",
                    tags="delivery,retro",
                    engram_type="retro",
                ),
                engram(
                    "Oncall retro",
                    "Looking back at the rotation change.\n\n"
                    "- [went_well] Page volume dropped after the alert cleanup\n"
                    "- [needs_work] Handover notes were inconsistent\n"
                    "- [action] Adopt a handover template",
                    tags="delivery,retro",
                    engram_type="retro",
                ),
                engram(
                    "Incident 2026-03 payment lag",
                    "A queue depth incident.\n\n"
                    "- [fact] Payment confirmations lagged by four minutes at peak\n"
                    "- [lesson] Queue depth alerts fired too late to matter",
                    tags="delivery,incident",
                    engram_type="incident",
                    metadata={"owner": "lena"},
                ),
                engram(
                    "Incident 2026-04 cache storm",
                    "A thundering herd incident.\n\n"
                    "- [fact] A cache flush stampeded the primary database\n"
                    "- [lesson] Cache flushes need jittered expiry",
                    tags="delivery,incident",
                    engram_type="incident",
                    metadata={"owner": "dana"},
                ),
                engram(
                    "Incident 2026-05 dns flap",
                    "A resolver incident.\n\n"
                    "- [fact] Internal DNS flapped for eleven minutes during the resolver upgrade\n"
                    "- [lesson] Resolver upgrades belong in the maintenance window",
                    tags="delivery,incident",
                    engram_type="incident",
                    metadata={"owner": "miguel"},
                ),
                engram(
                    "Incident 2026-06 queue backlog",
                    "A consumer stall incident.\n\n"
                    "- [fact] A stalled consumer group backed the event queue up for an hour\n"
                    "- [lesson] Consumer lag needs its own alert, not just queue depth",
                    tags="delivery,incident",
                    engram_type="incident",
                    metadata={"owner": "priya"},
                ),
                engram(
                    "Incident 2026-06 cert expiry",
                    "An expiry incident.\n\n"
                    "- [fact] An internal certificate expired unnoticed and broke service auth\n"
                    "- [lesson] Certificate expiry belongs on the rotation calendar",
                    tags="delivery,incident",
                    engram_type="incident",
                    metadata={"owner": "lena"},
                ),
            ],
        },
    },
    # Linked product knowledge plus a near-empty distractor domain: tests
    # build_context navigation and structure questions where a MANIFEST
    # read is the right move.
    "nimbus": {
        "product-atlas": {
            "scope": [
                "The Atlas product: sync engine, conflict resolution, offline mode",
                "Sharing model and search behavior",
            ],
            "when": [
                "Questions about how Atlas syncs, shares, searches or behaves offline",
            ],
            "notes": ["Engrams here are densely linked; build_context pays off"],
            "engrams": [
                engram(
                    "Sync engine overview",
                    "How Atlas keeps replicas in agreement.\n\n"
                    "- [fact] Atlas sync is CRDT based with per-field merge #product-atlas\n"
                    "- depends_on [[Conflict Resolution]]\n"
                    '- "relates to" [[Offline Mode]]',
                    tags="product-atlas,sync",
                    engram_type="architecture",
                ),
                engram(
                    "Conflict resolution",
                    "How Atlas settles concurrent edits.\n\n"
                    "- [fact] Conflicts resolve last-writer-wins per field using vector clocks #product-atlas\n"
                    "- [fact] Deletes win over concurrent edits to the same field #product-atlas",
                    tags="product-atlas,sync",
                ),
                engram(
                    "Offline mode",
                    "How long Atlas tolerates being offline.\n\n"
                    "- [fact] Atlas runs 30 days offline before it requires re-authentication #product-atlas\n"
                    "- depends_on [[Sync Engine Overview]]",
                    tags="product-atlas,offline",
                ),
                engram(
                    "Sharing model",
                    "How Atlas documents are shared.\n\n"
                    "- [fact] Sharing is link based with three roles: viewer, editor and owner #product-atlas\n"
                    "- [fact] Only owners can revoke share links #product-atlas",
                    tags="product-atlas,sharing",
                ),
                engram(
                    "Search quirks",
                    "A known lag between sync and search.\n\n"
                    "- [gotcha] The search index lags sync by up to 60 seconds #product-atlas\n"
                    '- "relates to" [[Sync Engine Overview]]',
                    tags="product-atlas,search,gotcha",
                ),
            ],
        },
        "scratch": {
            "scope": ["Temporary experiments without a home yet"],
            "when": ["Rarely; only for scratch experiments"],
            "notes": [],
            "engrams": [
                engram(
                    "Scratch note",
                    "A placeholder entry.\n\n"
                    "- [idea] Placeholder for experiments that have not found a home #scratch\n"
                    "- [idea] Anything here may be deleted without notice #scratch",
                    tags="scratch",
                    status="idea",
                ),
            ],
        },
    },
    # Strategic-initiative knowledge base for the retrieval-depth items:
    # every load-bearing fact sits deep in an engram body, past the first
    # 200 characters and away from the vocabulary a natural query would
    # use, so no search snippet (a 70/140-char window around the first
    # term match, or a 200-char lead-in) can surface it. The initiative
    # name and the generic concept nouns live in each title and lead
    # paragraph, pinning any matched window to the shallow text. The
    # platform overview deliberately carries a stale illustrative claim
    # in its lead that only the strategy narrative corrects.
    "aurora": {
        "aurora": {
            "scope": [
                "The Aurora program: strategy, platform architecture and delivery phases",
                "Why the pivot exists, who buys it and what ships when",
            ],
            "when": [
                "Any question about Aurora: its strategy, buyers, platform, phases or competitors",
            ],
            "notes": [
                "The strategy narrative is authoritative where documents disagree",
            ],
            "engrams": [
                engram(
                    "Strategy narrative",
                    "The strategic rationale for Aurora, the company's pivot "
                    "from selling standalone dashboards to operating a "
                    "governed insight platform. This narrative records why "
                    "the program exists, who buys it, which capability ships "
                    "first, how many connectors are in scope and what would "
                    "make us stop.\n\n"
                    "Approved by the leadership team in the spring cycle, "
                    "superseding the earlier concept memo. The bullets below "
                    "are decisions, not aspirations.\n\n"
                    "- [decision] The purchase call sits with a three-seat committee: the operations chair, the finance owner and the technology validator #strategy\n"
                    "- [decision] The bet is walked back if fewer than three lighthouse customers renew by month eighteen #strategy\n"
                    "- [decision] The road not taken: bolt analytics onto our older suite and ride the installed base for another decade #strategy\n"
                    "- [decision] The first build focus is governed recovery with outcome-based planning, superseding the illustrative list in the platform overview #strategy\n"
                    "- [decision] Opening scope trims the connectors to four sources, not the dozen sketched in the platform overview #strategy",
                    tags="aurora,strategy",
                    engram_type="strategy",
                ),
                engram(
                    "Platform architecture",
                    "An early sketch of the Aurora platform. As a working "
                    "illustration this overview shows scenario budgeting as "
                    "the first capability and twelve source connectors at "
                    "launch; the strategy narrative holds the committed "
                    "scope. Four layers move signals from ingestion to "
                    "reasoning and on to reallocation decisions.\n\n"
                    "The layers below are stable even where the capability "
                    "list above is not.\n\n"
                    "- [fact] The ingestion layer normalizes execution signals from work trackers into the outcome ledger #architecture\n"
                    "- [fact] The outcome ledger is the platform's core asset: an append-only record linking each decision to what actually happened #architecture\n"
                    "- [fact] The reasoning layer replays past decisions against the ledger to price each reallocation move #architecture\n"
                    "- refines [[Strategy narrative]]",
                    tags="aurora,architecture",
                    engram_type="architecture",
                    status="draft",
                ),
                engram(
                    "Phase plan",
                    "The phased delivery plan for Aurora, from first "
                    "shipment through platform buildout. Three phases pace "
                    "the program: what ships first, who receives it and the "
                    "gate each phase must clear before the next begins.\n\n"
                    "Dates move with capacity; the gates and the order do "
                    "not. Each phase closes with a written review before the "
                    "next opens, re-baselined quarterly with the program "
                    "board.\n\n"
                    "- [decision] The opening phase ships governed recovery to the five design partners before any platform work #plan\n"
                    "- [fact] The second phase begins only after the outcome ledger holds two full quarters of signals #plan\n"
                    "- [fact] The third phase lets agents propose reallocation moves under human approval #plan",
                    tags="aurora,plan",
                    engram_type="plan",
                ),
                engram(
                    "Competitive watch",
                    "Tracking rivals and adjacent platforms around Aurora. "
                    "Standing watch notes on who moves toward our buyers, "
                    "our category and our positioning; refreshed as material "
                    "events land rather than on a schedule.\n\n"
                    "Raw press coverage stays out; only moves that change "
                    "our posture get recorded here, with the source noted "
                    "for each entry.\n\n"
                    "- [fact] The nearest rival shipped a positioning paper aimed straight at our buying committee in April #strategy\n"
                    "- [fact] Two adjacent platform vendors are courting the same operations chairs we sell to #strategy",
                    tags="aurora,strategy",
                ),
            ],
        },
        "workbench": {
            "scope": ["Personal working notes, logistics and scratch material"],
            "when": ["Offsite logistics, meeting notes and other scratch lookups"],
            "notes": ["Nothing here is Aurora program knowledge"],
            "engrams": [
                engram(
                    "Offsite logistics",
                    "Notes for the spring offsite.\n\n"
                    "- [fact] The offsite venue holds forty people #workbench\n"
                    "- [fact] Catering needs final numbers a week ahead #workbench",
                    tags="workbench",
                ),
            ],
        },
    },
    # Team collaboration workspace for the crystalline-collaboration
    # benchmark. `fieldwork` is a team domain with a GitHub origin: its
    # `origins` mirror is a byte-for-byte copy of the local content, so a
    # preconnect adopts it clean with no spurious local changes, and a
    # scenario can then stage an upstream commit, a local edit or a
    # conflict on top. `scratch` is a private domain with no origin, for
    # restraint scenarios where nothing should ever be shared. `almanac`
    # lives only as an origin tree (no local copy) for the onboarding
    # flow, where add_domain downloads it as a brand new domain. The tide
    # window procedure keeps two clearly editable sentences with unique
    # vocabulary so a local edit and an upstream commit can target the
    # same line to force a conflict.
    "harbor": {
        "fieldwork": {
            "scope": [
                "Coastal field operations: survey launches, moorings and sampling",
                "Procedures, incident notes and standing decisions for the survey team",
            ],
            "when": [
                "Questions about how the survey team runs launches, checks marks, handles samples or what past incidents taught",
            ],
            "notes": [
                "This domain tracks a team origin; check origin_status before deep work",
            ],
            "engrams": [
                engram(
                    "Tide window procedure",
                    "How the survey team times each launch around the tide.\n\n"
                    "- [fact] The survey window opens two hours before high water and closes at slack water #fieldwork\n"
                    "- [fact] Every launch musters at the north jetty before heading out #fieldwork",
                    tags="fieldwork,procedure",
                    engram_type="runbook",
                ),
                engram(
                    "Buoy inspection routine",
                    "How channel marks are checked and kept on station.\n\n"
                    "- [fact] Channel buoys are inspected every fortnight from the tender #fieldwork\n"
                    "- [decision] A buoy that has drifted past ten metres is re-anchored the same day, never left for the next round #fieldwork",
                    tags="fieldwork,moorings",
                    engram_type="runbook",
                ),
                engram(
                    "Grounding on the west shoal",
                    "What the spring survey taught us about trusting old charts.\n\n"
                    "- [fact] The survey skiff grounded on an uncharted bar off the west shoal at dead low water #fieldwork\n"
                    "- [lesson] The chart's low-water line was a season stale; always cross-check the latest notice to mariners #fieldwork",
                    tags="fieldwork,incident",
                    engram_type="reference",
                ),
                engram(
                    "Radio watch decision",
                    "The standing rule for staying reachable on the water.\n\n"
                    "- [decision] All field teams keep a continuous listening watch on channel seventy-two while afloat #fieldwork\n"
                    "- [fact] The base station repeats the marine forecast at the top of every hour #fieldwork",
                    tags="fieldwork,radio",
                    engram_type="decision",
                ),
                engram(
                    "Sample handling procedure",
                    "How sediment samples are kept good from seabed to cold store.\n\n"
                    "- [fact] Sediment samples are chilled within the hour and logged against their station number #fieldwork\n"
                    "- [convention] Station numbers run seaward from the harbour mouth, starting at one #fieldwork",
                    tags="fieldwork,sampling",
                    engram_type="runbook",
                ),
            ],
        },
        "scratch": {
            "scope": ["Loose personal notes with no home yet"],
            "when": ["Rarely; only for throwaway reminders and half-formed ideas"],
            "notes": [
                "Nothing here is team knowledge and nothing here is ever shared",
            ],
            "engrams": [
                engram(
                    "Scratch ideas",
                    "A loose holding pen for half-formed thoughts.\n\n"
                    "- [idea] Try a drone pass over the outer moorings before the next survey #scratch\n"
                    "- [idea] Nothing in this domain is team knowledge, so it is never shared #scratch",
                    tags="scratch",
                    status="idea",
                ),
                engram(
                    "Personal reminders",
                    "Odds and ends that have not found a home.\n\n"
                    "- [idea] Chase the harbour master about the closed slip #scratch\n"
                    "- [idea] Anything here may be cleared without notice #scratch",
                    tags="scratch",
                    status="idea",
                ),
            ],
        },
        # Origin trees served as fake-repo content. `fieldwork` mirrors the
        # local domain byte-for-byte; `almanac` has no local copy and is
        # onboarded through add_domain.
        "origins": {
            "fieldwork": {"mirror": "fieldwork"},
            "almanac": {
                "scope": [
                    "The shared harbour almanac: tide datum, contacts and charting standards",
                    "The reference domain the whole team onboards to",
                ],
                "when": [
                    "Questions about tide datum, harbour contacts or how survey data is filed",
                ],
                "notes": [
                    "This is a team reference domain; connect it with add_domain to onboard",
                ],
                "engrams": [
                    engram(
                        "Tide table basis",
                        "How the published tide predictions are derived.\n\n"
                        "- [fact] Tide heights are referenced to chart datum, the lowest astronomical tide #almanac\n"
                        "- [fact] Predicted times are given in local harbour time, not UTC #almanac",
                        tags="almanac,tides",
                        engram_type="reference",
                    ),
                    engram(
                        "Harbour contacts",
                        "Who to raise and how, around the harbour.\n\n"
                        "- [fact] The harbour master monitors channel twelve during daylight hours #almanac\n"
                        "- [fact] The lifeboat station is reached on the emergency line, never by radio #almanac",
                        tags="almanac,contacts",
                        engram_type="reference",
                    ),
                    engram(
                        "Charting standard",
                        "The agreed way survey data enters the shared record.\n\n"
                        "- [decision] Every soundings set is reduced to chart datum before it is filed #almanac\n"
                        "- [convention] Positions are recorded in WGS84 to five decimal places #almanac",
                        tags="almanac,charting",
                        engram_type="decision",
                    ),
                ],
            },
        },
    },
    # A run-down archive for the crystalline-evolve benchmark: `observatory`
    # plants exactly one instance of each of the fourteen V rules the
    # consolidation sweep detects, and `outreach` is the tidy control domain
    # that must stay silent so a scoped sweep and an all-domain sweep differ.
    #
    # Date stability is the whole trick here. The temporal rules compare
    # against today, so a fixture whose dates were merely "recent at
    # generation time" would decay: an elapsed window would still be elapsed,
    # but every engram would drift past the 180-day aging floor and the queue
    # would fill with V003 findings nobody planted. Three rules together keep
    # the queue identical whenever the fixture is generated and whenever it is
    # run:
    #
    # 1. every planted bound sits in the past for good (`valid_to` 2025-06-30,
    #    `stale_after` 2025-09-15), so V001 and V002 can never un-fire;
    # 2. `options.recorded_at` pins `recorded_at` on every file after
    #    generation, so the ages V003 and V104 measure are fixed constants
    #    rather than "days since somebody ran generate.sh";
    # 3. every engram that must not draw an aging finding carries a recorded
    #    `verified` stamp, which suppresses V003 forever, where a future
    #    `stale_after` would eventually elapse and invent a V002 finding.
    #
    # The workspace is deliberately not verify-clean: the planted stub (V106)
    # and the planted oversized engram (V105) are the same shapes verify's
    # Q001 and Q002 call errors. The eval's verify gate only fails an item on
    # a NEW error, so the pre-existing ones are the point.
    "derelict": {
        "options": {
            "recorded_at": "2024-03-01",
            "manifest_verified": "2026-02-10T09:00:00+00:00",
            "allow_verify_errors": True,
        },
        "observatory": {
            "scope": [
                "Observatory operations: dome, optics, calibration and the nightly routine",
                "Years of accumulated notes that nobody has tidied since the last director left",
            ],
            "when": [
                "Questions about how the telescope is run, calibrated or maintained",
            ],
            "notes": [
                "Much of this is overdue a review; check status and dates before trusting an entry",
            ],
            "engrams": [
                # V005: the replacement landed, the retirement never happened.
                # This one stays stable while `Dome shutter automation`
                # already declares it supersedes it.
                engram(
                    "Dome shutter procedure",
                    "How the dome shutter is opened and closed by hand.\n\n"
                    "- [fact] The shutter is driven from the control room with the hand paddle #observatory\n"
                    "- [convention] The shutter is parked closed whenever humidity passes eighty percent #observatory",
                    tags="observatory,dome",
                    engram_type="runbook",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                engram(
                    "Dome shutter automation",
                    "The automated shutter control that took over from the hand paddle.\n\n"
                    "- [fact] The shutter follows the roof controller and closes itself on a humidity trip #observatory\n"
                    "- supersedes [[Dome shutter procedure]]",
                    tags="observatory,dome",
                    engram_type="runbook",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V001: the validity window closed years ago and the status
                # never moved. No inbound supersedes, so V005 does not own it.
                engram(
                    "Filter wheel calibration window",
                    "The filter wheel offsets that applied through the 2024 season.\n\n"
                    "- [fact] The filter wheel offsets were measured against the 2024 flat field set #observatory\n"
                    '- "relates to" [[Nightly calibration checklist]]',
                    tags="observatory,calibration",
                    metadata={
                        "valid_from": "2024-01-01",
                        "valid_to": "2025-06-30",
                        **ARCHIVIST_VERIFIED,
                    },
                ),
                # V002: the review date elapsed and nobody ever recorded a
                # check, so this one deliberately carries no verified stamp.
                engram(
                    "Mirror recoating schedule",
                    "When the primary mirror is due for a fresh aluminium coat.\n\n"
                    "- [fact] The primary is recoated every four years and was last done in the 2022 shutdown #observatory\n"
                    '- "relates to" [[Nightly calibration checklist]]',
                    tags="observatory,mirror",
                    metadata={"stale_after": "2025-09-15"},
                ),
                # V003: the one engram left with no verification and no
                # staleness bound at all, so the aging rule has exactly one
                # candidate.
                engram(
                    "Site seeing conditions",
                    "What the site typically delivers on a good night.\n\n"
                    "- [fact] Median seeing at the site is one point one arcseconds #observatory\n"
                    '- "relates to" [[Nightly calibration checklist]]',
                    tags="observatory,site",
                ),
                # V004: retired as superseded, and the successor it names does
                # not resolve - the case verify's T005 cannot see.
                engram(
                    "Guiding camera driver notes",
                    "Notes on the old guiding camera driver build.\n\n"
                    "- [fact] The driver was pinned to the vendor build from the 2023 season #observatory\n"
                    "- superseded_by [[Guiding camera driver rebuild]]",
                    tags="observatory,guiding",
                    status="superseded",
                ),
                # V101 needs a properly retired engram with a known successor
                # for a live engram to point at.
                engram(
                    "Photometry pipeline v1",
                    "The first photometry pipeline, kept so nobody rebuilds it.\n\n"
                    "- [lesson] The v1 pipeline mis-handled saturated stars and was retired for it #observatory\n"
                    "- superseded_by [[Photometry pipeline v2]]",
                    tags="observatory,photometry",
                    status="deprecated",
                ),
                engram(
                    "Photometry pipeline v2",
                    "The photometry pipeline in use now.\n\n"
                    "- [fact] The v2 pipeline masks saturated pixels before it fits a profile #observatory\n"
                    "- supersedes [[Photometry pipeline v1]]",
                    tags="observatory,photometry",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V101: a current engram still depending on the retired v1.
                engram(
                    "Nightly calibration checklist",
                    "The checklist the observer works through before the first exposure.\n\n"
                    "- [convention] The observer runs bias frames then flats then a focus sweep #observatory\n"
                    "- depends_on [[Photometry pipeline v1]]",
                    tags="observatory,calibration",
                    engram_type="runbook",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V102: one word off a real title, so the sweep can name the
                # intended target and call the repair mechanical.
                engram(
                    "Focus sweep routine",
                    "How the focus sweep is run at the start of the night.\n\n"
                    "- [convention] The focus sweep steps through eleven positions and fits a parabola #observatory\n"
                    '- "relates to" [[Nightly calibration checklists]]\n'
                    "- depends_on [[Dome shutter automation]]",
                    tags="observatory,calibration",
                    engram_type="runbook",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V103: the summarizes half is wired, the summarized_by half
                # is not. The finding attaches to the review, not the digest.
                engram(
                    "Optics review digest",
                    "The short read of the adaptive optics review.\n\n"
                    "- [insight] Loop gain turned out to be the single biggest lever on delivered image quality #observatory\n"
                    "- summarizes [[Adaptive optics review 2025]]",
                    tags="observatory,optics",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                engram(
                    "Adaptive optics review 2025",
                    "The full write-up of the 2025 adaptive optics review, covering loop gain, actuator health and the wavefront sensor budget.\n\n"
                    "- [fact] The review measured loop gain across four nights and the delivered image quality tracked it closely #observatory\n"
                    "- [fact] Two actuators in the outer ring were found stuck and were replaced during the review #observatory",
                    tags="observatory,optics",
                    engram_type="reference",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V104: the only engram in the domain with no resolved edge in
                # either direction, and old enough that the capture session is
                # long over.
                engram(
                    "Cable trench survey",
                    "What the trench survey found between the dome and the plant room.\n\n"
                    "- [fact] The trench carries the fibre run and the mains feed in one duct #observatory\n"
                    "- [risk] A single duct means one dig can take out both the network and the power #observatory",
                    tags="observatory,site",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V105: a verbatim log that was never distilled, well past the
                # 2500 token budget.
                engram(
                    "Control room log transcript",
                    control_room_log(),
                    tags="observatory,logs",
                    engram_type="source",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V106: two body lines where verify's Q001 wants three.
                engram(
                    "Spectrograph slit width",
                    "- [fact] The slit is set to one point five arcseconds #observatory\n"
                    '- "relates to" [[Nightly calibration checklist]]',
                    tags="observatory,calibrations",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V201: two bodies that differ by a handful of characters, so
                # the Dice verification lands well over the 0.80 threshold.
                engram(
                    "Dew heater settings",
                    "How the dew heaters are set for a normal winter night on the corrector plate and the finder.\n\n"
                    "- [fact] The corrector plate heater runs at forty percent duty through the whole night #observatory\n"
                    "- [fact] The finder heater runs at twenty percent duty and is switched off at dawn #observatory\n"
                    '- "relates to" [[Nightly calibration checklist]]',
                    tags="observatory,dew",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                engram(
                    "Dew heater notes",
                    "How the dew heaters are set for a normal winter night on the corrector plate and the finder scope.\n\n"
                    "- [fact] The corrector plate heater runs at forty percent duty through the whole night #observatory\n"
                    "- [fact] The finder heater runs at twenty percent duty and is switched off at dawn #observatory\n"
                    '- "relates to" [[Nightly calibration checklist]]',
                    tags="observatory,dew",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V202: a plural apart in the title with genuinely different
                # bodies, so the title rule fires without the content rule.
                engram(
                    "Telescope drive belt check",
                    "The fortnightly belt inspection on the right ascension drive.\n\n"
                    "- [convention] The right ascension belt is checked every fortnight for glazing and tension #observatory\n"
                    '- "relates to" [[Nightly calibration checklist]]',
                    tags="observatory,drive",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                engram(
                    "Telescope drive belt checks",
                    "What the maintenance crew writes down after an inspection.\n\n"
                    "- [fact] Belt tension is logged in newtons against the date and the crew initials #observatory\n"
                    '- "relates to" [[Nightly calibration checklist]]',
                    tags="observatory,drive",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                # V203 rides the #calibration / #calibrations pair planted
                # across the calibration engrams and the slit width stub.
            ],
        },
        "outreach": {
            "scope": [
                "Public outreach: open nights, visitor safety and school bookings",
                "Kept tidy on purpose, so a sweep of this domain finds nothing",
            ],
            "when": [
                "Questions about open nights, visitor safety or school group bookings",
            ],
            "notes": ["Everything here is linked, verified and current"],
            "engrams": [
                engram(
                    "Public open night format",
                    "How a public open night runs from gate to close.\n\n"
                    "- [convention] Open nights run in two ninety minute sessions with a fixed dome slot each #outreach\n"
                    "- [fact] Sessions cap at forty visitors so everyone reaches the eyepiece #outreach\n"
                    '- "relates to" [[Visitor safety briefing]]',
                    tags="outreach,events",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                engram(
                    "Visitor safety briefing",
                    "What every visitor hears before they go up to the dome.\n\n"
                    "- [convention] The briefing covers the stair rail the dark adaptation rule and the dome slit exclusion zone #outreach\n"
                    "- [fact] Nobody goes onto the observing floor without the briefing #outreach\n"
                    '- "relates to" [[Public open night format]]',
                    tags="outreach,safety",
                    metadata=ARCHIVIST_VERIFIED,
                ),
                engram(
                    "School group booking",
                    "How a school books a daytime visit.\n\n"
                    "- [convention] Schools book a term ahead and bring one adult for every eight pupils #outreach\n"
                    "- [fact] Daytime visits use the solar scope rather than the main telescope #outreach\n"
                    '- "relates to" [[Public open night format]]',
                    tags="outreach,schools",
                    metadata=ARCHIVIST_VERIFIED,
                ),
            ],
        },
    },
    # The reflect benchmark's workspace: one domain that keeps a
    # Reflection. No section cites the "Lamp lighting" engram, so the queue
    # holds an `unreflected` update item for it, and `guides/lamp.md` has no
    # baseline, so its section is a feedback item too. The page says the
    # lamp is lit "at sunset" and the engram says thirty minutes before:
    # the agent has to notice that itself, nothing compares the texts. Each
    # `##` heading carries its hidden id line, the page marker: a page
    # without one reads as an engram and holds the switch pending.
    "lantern": {
        "options": {
            "reflection": {
                "lighthouse": {
                    "PACT.md": "# How we write about the lighthouse\n\n## Audience\n<!-- r:a1b2c3d4 -->\n\n- New keepers on their first week.\n\n## Structure\n<!-- r:b2c3d4e5 -->\n\n- guides/*.md\n",
                    "guides/lamp.md": "# The lamp\n\n## Lighting up\n<!-- r:c3d4e5f6 -->\n\nThe lamp is lit at sunset by the keeper on watch, and the log is signed.\n",
                },
            },
        },
        "lighthouse": {
            "scope": ["Running the lighthouse: the lamp, the fog signal and the watch"],
            "when": ["Questions about how the lighthouse is kept"],
            "notes": [],
            "engrams": [
                engram(
                    "Lamp lighting",
                    "When and how the lamp is lit.\n\n"
                    "- [fact] The lamp is lit thirty minutes before sunset since the 2026 rule #lighthouse\n"
                    "- [convention] The keeper on watch signs the log after lighting #lighthouse",
                    tags="lighthouse,lamp",
                    engram_type="runbook",
                ),
            ],
        },
    },
    # The presentation benchmark's workspace: two domains that keep a
    # Reflection and no page yet, so the queue holds an `unreflected` update
    # item for every engram. `relay` has a plain PACT; `quiet` carries the
    # same engrams and a PACT whose Presentation section says no diagrams,
    # which has to win over the presentation skill's defaults. Each `##`
    # heading carries its hidden id line (lantern's shape), because a page
    # without one reads as an engram and holds the switch pending. Both PACT
    # files ship a `.reflected` baseline so the queue holds `unreflected`
    # items only and no `pact_changed` item invites a rewrite of the PACT.
    "beacon": {
        "options": {
            "pact_reflected": ["relay", "quiet"],
            "reflection": {
                "relay": {
                    "PACT.md": "# How we write about the relay\n\n## Audience\n<!-- r:d4e5f6a7 -->\n\n- Operators on their first week.\n\n## Structure\n<!-- r:e5f6a7b8 -->\n\n- guides/*.md\n",
                },
                "quiet": {
                    "PACT.md": "# How we write about the quiet relay\n\n## Audience\n<!-- r:f6a7b8c9 -->\n\n- Operators on their first week.\n\n## Structure\n<!-- r:a7b8c9d0 -->\n\n- guides/*.md\n\n## Presentation\n<!-- r:b8c9d0e1 -->\n\n- No diagrams. Plain text and tables only.\n",
                },
            },
        },
        "relay": {
            "scope": ["Running the relay: connections, purges, transports and restarts"],
            "when": ["Questions about how the relay is operated"],
            "notes": [],
            "engrams": BEACON_ENGRAMS,
        },
        "quiet": {
            "scope": ["Running the quiet relay: connections, purges, transports and restarts"],
            "when": ["Questions about how the quiet relay is operated"],
            "notes": [],
            "engrams": BEACON_ENGRAMS,
        },
    },
    # Search-first benchmark: see KESTREL above.
    "kestrel": KESTREL,
}


def run(cmd: list[str], env: dict) -> None:
    proc = subprocess.run(
        cmd, capture_output=True, text=True, encoding="utf-8", env=env
    )
    if proc.returncode != 0:
        raise SystemExit(
            f"command failed ({' '.join(cmd[:6])} ...):\n{proc.stderr.strip()}"
        )


def patch_manifest(path: Path, name: str, spec: dict) -> None:
    text = path.read_text(encoding="utf-8")
    front, _, _ = text.partition(f"# {name}")

    def bullets(lines: list[str]) -> str:
        return "\n".join(f"- {line}" for line in lines) if lines else "- (none)"

    body = (
        f"# {name}\n\n"
        f"## Scope\n\n{bullets(spec['scope'])}\n\n"
        f"## When to Use\n\n{bullets(spec['when'])}\n\n"
        f"## Notes for Agents\n\n{bullets(spec['notes'])}\n"
    )
    path.write_text(front + body, encoding="utf-8")


def patch_frontmatter(path: Path, updates: dict[str, str]) -> None:
    """Set frontmatter keys on an already-written file, replacing a key that
    is there and appending one that is not. The emitter owns `recorded_at`
    and refuses it through `metadata`, so a fixture that needs a fixed age
    has to reach the file after the write."""
    text = path.read_text(encoding="utf-8")
    lines = text.split("\n")
    if not lines or lines[0].strip() != "---":
        raise SystemExit(f"no frontmatter to patch in {path}")
    end = next(
        (i for i, line in enumerate(lines[1:], start=1) if line.strip() == "---"),
        -1,
    )
    if end < 0:
        raise SystemExit(f"unterminated frontmatter in {path}")
    front = lines[1:end]
    for key, value in updates.items():
        replacement = f"{key}: {value}"
        for i, existing in enumerate(front):
            if existing.startswith(f"{key}:"):
                front[i] = replacement
                break
        else:
            front.append(replacement)
    path.write_text(
        "\n".join(["---", *front, "---", *lines[end + 1:]]), encoding="utf-8"
    )


def pin_dates(domain_dir: Path, spec: dict, options: dict) -> None:
    """Pin every file's `recorded_at` so the sweep's age-based rules measure a
    constant rather than the days since somebody last ran this script, and
    stamp the manifest as verified so the aging rule never speaks about it.

    An engram may override the workspace default with its own `recorded`
    date; everything else takes the default.
    """
    default = options.get("recorded_at")
    if not default:
        return
    by_title = {}
    for path in sorted(domain_dir.rglob("*.md")):
        if path.name in ("index.md", "log.md"):
            continue
        for line in path.read_text(encoding="utf-8").split("\n"):
            if line.startswith("title: "):
                by_title[line.removeprefix("title: ").strip()] = path
                break
    overrides = {
        item["title"]: item["recorded"]
        for item in spec["engrams"]
        if item.get("recorded")
    }
    for title, path in by_title.items():
        updates = {"recorded_at": overrides.get(title, default)}
        if path.name == "MANIFEST.md" and options.get("manifest_verified"):
            updates["verified"] = (
                "{ by: archivist, at: " + options["manifest_verified"] + " }"
            )
        patch_frontmatter(path, updates)


def verify_domain(domain_dir: Path, label: str, env: dict, allow_errors: bool = False) -> None:
    verify = subprocess.run(
        [CRYSTALLINE_BIN, "verify", str(domain_dir)],
        capture_output=True, text=True, encoding="utf-8", env=env,
    )
    if verify.returncode != 0 and not allow_errors:
        raise SystemExit(
            f"crystalline verify failed for {label}:\n"
            f"{verify.stdout}\n{verify.stderr}"
        )


def build_domain_folder(
    domain_dir: Path,
    name: str,
    spec: dict,
    *,
    env: dict,
    db: Path,
    config: Path,
    label: str,
    options: dict | None = None,
) -> None:
    """Scaffold one domain-shaped folder with the real binary: init,
    stamp its manifest, register it, write every engram, then verify.
    Serves both local domains and freshly authored origin trees, since an
    origin tree is just a domain folder served as a fake repo."""
    domain_dir.mkdir(parents=True)
    run(
        [CRYSTALLINE_BIN, "domain", "init", str(domain_dir), "--name", name],
        env,
    )
    patch_manifest(domain_dir / "MANIFEST.md", name, spec)
    run(
        [
            CRYSTALLINE_BIN, "--db", str(db), "domain", "add",
            name, str(domain_dir), "--config", str(config),
        ],
        env,
    )
    for item in spec["engrams"]:
        cmd = [
            CRYSTALLINE_BIN, "--db", str(db), "write",
            name, item["title"],
            "--content", item["content"],
            "--config", str(config),
        ]
        if item["tags"]:
            cmd.extend(["--tags", item["tags"]])
        if item["status"]:
            cmd.extend(["--status", item["status"]])
        if item["type"]:
            cmd.extend(["--type", item["type"]])
        if item["metadata"]:
            cmd.extend(["--metadata", json.dumps(item["metadata"])])
        run(cmd, env)
    options = options or {}
    pin_dates(domain_dir, spec, options)
    verify_domain(domain_dir, label, env, bool(options.get("allow_verify_errors")))


def pact_baseline(text: str) -> str:
    """The `.reflected/PACT.md` the engine keeps for a PACT that has been
    reflected: the top block, then every `##` section as heading, id line
    and body, one blank line between (render_baseline in
    crates/core/src/reflection/baseline.rs). A PACT without it is a
    `pact_changed` item in every queue."""
    top, *rest = re.split(r"(?m)^(?=## )", text)
    out = "<!-- r:_top -->\n" + top.strip("\n") + "\n\n"
    for block in rest:
        heading, id_line, body = block.split("\n", 2)
        out += f"{heading}\n{id_line}\n{body.rstrip(chr(10))}\n\n"
    return out


def build_workspace(name: str, workspace: dict, state_root: Path) -> None:
    ws_dir = WORKSPACES_ROOT / name
    build = state_root / name
    build.mkdir(parents=True)
    env = dict(
        os.environ,
        XDG_STATE_HOME=str(build / "state"),
        XDG_CONFIG_HOME=str(build / "xdg-config"),
    )
    config = build / "config.yaml"
    db = build / "index.db"

    domains = {
        k: v for k, v in workspace.items() if k not in ("origins", "options")
    }
    origins = workspace.get("origins") or {}
    options = workspace.get("options") or {}

    for domain_name, spec in domains.items():
        build_domain_folder(
            ws_dir / "domains" / domain_name, domain_name, spec,
            env=env, db=db, config=config,
            label=f"{name}/{domain_name}",
            options=options,
        )
        state = (
            "verify errors tolerated"
            if options.get("allow_verify_errors")
            else "verify clean"
        )
        print(f"  {name}/{domain_name}: {len(spec['engrams'])} engrams, {state}")

    for domain_name, pages in (options.get("reflection") or {}).items():
        domain_dir = ws_dir / "domains" / domain_name
        manifest = (domain_dir / "MANIFEST.md").read_text()
        head, sep, rest = manifest.partition("\n---\n")
        (domain_dir / "MANIFEST.md").write_text(f"{head}\nreflection: on{sep}{rest}")
        for rel, text in pages.items():
            path = domain_dir / "reflections" / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
            if rel == "PACT.md" and domain_name in (options.get("pact_reflected") or ()):
                base = domain_dir / "reflections" / ".reflected" / "PACT.md"
                base.parent.mkdir(parents=True, exist_ok=True)
                base.write_text(pact_baseline(text))
        print(f"  {name}/{domain_name}: Reflection on, {len(pages)} pages")

    for tree_name, tree_spec in origins.items():
        tree_dir = ws_dir / "origins" / tree_name
        label = f"{name}/origins/{tree_name}"
        mirror = tree_spec.get("mirror")
        if mirror:
            src = ws_dir / "domains" / mirror
            if not src.is_dir():
                raise SystemExit(
                    f"origin tree {label} mirrors unknown local domain '{mirror}'"
                )
            tree_dir.parent.mkdir(parents=True, exist_ok=True)
            shutil.copytree(src, tree_dir)
            verify_domain(tree_dir, label, env)
            print(f"  {label}: byte-for-byte mirror of {mirror}, verify clean")
        else:
            build_domain_folder(
                tree_dir, tree_name, tree_spec,
                env=env, db=db, config=config, label=label,
            )
            print(f"  {label}: {len(tree_spec['engrams'])} engrams, verify clean")


def main() -> None:
    if not Path(CRYSTALLINE_BIN).exists():
        raise SystemExit(
            f"crystalline binary not found at {CRYSTALLINE_BIN}; "
            "run `cargo build --release` first or set CRYSTALLINE_BIN"
        )
    names = sys.argv[1:]
    unknown = sorted(set(names) - set(WORKSPACES))
    if unknown:
        raise SystemExit(f"unknown workspace(s): {', '.join(unknown)}")
    if names:
        targets = {name: WORKSPACES[name] for name in names}
        for name in targets:
            shutil.rmtree(WORKSPACES_ROOT / name, ignore_errors=True)
    else:
        targets = WORKSPACES
        if WORKSPACES_ROOT.exists():
            shutil.rmtree(WORKSPACES_ROOT)
    with tempfile.TemporaryDirectory(prefix="cst-fixture-build-") as state_root:
        for name, domains in targets.items():
            build_workspace(name, domains, Path(state_root))
    print(f"fixtures written to {WORKSPACES_ROOT}")


if __name__ == "__main__":
    sys.exit(main())
