//! The rmcp tool router: the core tools of the v1 MCP surface plus the
//! collaboration tools, which are listed once team collaboration is on and
//! refuse - rather than vanish from dispatch - while it is off.
//!
//! # One list for every client, at any given instant (SEP-2567)
//!
//! MCP 2026-07-28 says a server's `tools/list` result "MAY change over time
//! [...] but MUST NOT vary per-connection or as a side effect of other
//! requests on the connection", and the same sentence governs
//! `resources/list` and `prompts/list`. The rule this file applies, which
//! covers both halves of that sentence:
//!
//! > A gate may stay on the listing if and only if (a) its input is not
//! > derived from the identity, capabilities or configuration of the
//! > connecting client, and (b) its input is a single value on the shared
//! > instance, so that every client listing at the same moment is served the
//! > same list. A gate whose input is instance-wide but mutable owes an
//! > announcement; one failing (a), or with no single value to point at,
//! > refuses at call time instead.
//!
//! `read_only` passes with nothing to announce: it is a construction field on
//! the engine (`Engine::with_read_only` takes `self` by value) and the engine
//! is shared behind an `Arc`, so nothing a client sends can move it.
//! `skills.serve` is snapshotted at the same point and behaves the same way.
//! `github.enabled` passes with an announcement: it is one setting on the
//! shared engine, `configure` can flip it, and a flip pushes
//! `notifications/tools/list_changed` to every open subscription. Whether any
//! domain declares provisioning has no single setting behind it - `add_domain`
//! and `update_domain` can create a declaration mid-call - so `provision` is
//! listed always and refuses its mutating actions. The client's
//! install-receipt match failed (a) and is gone from the listing entirely.
//!
//! Refusing rather than hiding is SEP-2567's own prescription where hiding
//! would be per-connection: expose the tool unconditionally and put the
//! dependency "in the tool's input schema and description rather than in the
//! list result". Every gate here hides without unregistering a route either
//! way, so a client calling a tool it cannot see is always told why rather
//! than answered "no such tool".
//!
//! Each tool is a thin wrapper over [`crate::engine::Engine`], which does the
//! real work and is shared with the CLI data commands. Tool descriptions are
//! agent-facing product copy framed around onboarding, teaching, learning and
//! experience. The recommended `type` and `status` value sets are stated once,
//! in the `write_engram` description, as guidance that is never enforced;
//! `edit_engram` points back to it rather than repeating the list. Every
//! mutating tool requires an explicit domain.
//!
//! The server handshake (`get_info`) hands each connecting agent the live
//! routing block as its `instructions`, rendered from the engine by
//! [`crate::engine::Engine::routing_text`]: the same CRYSTALLINE KNOWLEDGE
//! ROUTING onboarding the CLI `prompt system` emits, minus any workspace
//! scoping, so an agent is routed the moment it connects with no skill or hook
//! required. It re-fetches mid-session through `list_domains` with
//! `include_routing=true`, the same index the instructions carry.
//!
//! **Over HTTP that block names only the domains the caller may read.** Stdio
//! keeps the whole block, because a local session is the machine owner. Over
//! HTTP `initialize` and `server/discover` both carry a request context, so
//! both render the block over the caller's own scope through
//! `McpServer::http_arrival_info`, as the `onboarding` prompt and
//! `list_domains` do. A caller whose scope cannot be read gets `get_info`'s
//! short pointer, which names and counts no domain. The text depends on the
//! caller, so it is rendered per request and never cached across callers.
//!
//! In read-only mode (the engine's `read_only` flag) the write-gated tools are
//! filtered out of `list_tools` and `get_tool`; the routes stay registered so
//! a client that calls a hidden tool by name reaches the engine's read-only
//! guard and gets a clean error. That gate is legitimate on the listing
//! because the mode is fixed for the engine's lifetime.
//!
//! The seven collaboration tools (`configure`, `share_changes`,
//! `update_domain`, `origin_status`, `resolve_conflict`, `withdraw_proposal`,
//! `discard_changes`) carry two gates that compose. `configure`,
//! `share_changes`, `resolve_conflict`, `withdraw_proposal` and
//! `discard_changes` disappear read-only. `add_domain` is deliberately not
//! one of the seven: it creates domains of every kind, so it is write-gated
//! like any other writer (see `WRITE_TOOLS`) and only its team-domain branch
//! needs `github.enabled`, enforced in the engine rather than on the listing.
//! `github.enabled` is needed by every collaboration tool but `configure`, and
//! while it is off the six that need it are hidden from
//! the listing too, so a default install spends no context on a forge surface
//! nobody connected; `configure` is never hidden by it, since it is the only
//! way to turn the rest on. Calling a hidden one still answers with
//! `RemoteError::NotEnabled`'s message, which names the setting and both ways
//! to change it, so a stale cached list teaches rather than dead-ends. Turning
//! the setting on makes all six appear on the next list and announces the
//! change to every open subscription. See `COLLAB_TOOLS`,
//! `COLLAB_WRITE_TOOLS`, `hidden_collab_tool` and `refused_collab_tool`.
//!
//! `evolve_engrams` is gated a third way, on the read-only flag alone. It is a
//! pure read, so it is not one of the `WRITE_TOOLS`, but every finding it
//! returns prescribes a mutation and a queue of work that cannot be worked is
//! noise where mutation is impossible. See `hidden_evolve_tool`; the route
//! stays registered like every other hidden tool, so a call by name still
//! sweeps and answers.
//!
//! The four Reflection tools (`reflect`, `read_reflection`,
//! `write_reflection`, `discuss`) are always listed on a writable instance
//! and refuse at call time on a domain whose Reflection is off (V1). On a
//! read-only instance `read_reflection` stays listed and the other three are
//! hidden, `reflect` for the reason `evolve_engrams` is; their routes stay
//! registered. Their rights are the Reflection's own, decided by the
//! engine's reflection gate and never by `refuse_unwritable`, so a viewer's
//! agent may discuss and a contributor's agent may edit. See
//! `REFLECTION_WRITE_TOOLS`.
//!
//! One more tool, `provision`, is gated a fourth way, and it splits across
//! the rule too: hidden read-only, since every action but `status` writes,
//! and refusing while no domain the caller may see declares a
//! `## Provisioning` section in its MANIFEST or holds a skill engram (see
//! [`Engine::provisioning_offered`], which `add_domain` and `update_domain`
//! can flip on the same connection). `status` is never refused - with
//! nothing declared it answers a real, empty report, which is how a caller
//! learns there is nothing to decide - and the other actions refuse rather
//! than report a success that changed nothing. A signed-in member's allow,
//! deny, take and skip need no role, since they are kept on its own account;
//! `apply` and every decision written into `config.yaml` need the instance
//! admin role. See `hidden_provision_tool`, `provision_role_refusal` and
//! `refused_provision_action`.
//!
//! The shipped agent skills are served here too, so a remote client that never
//! runs `crystalline install` can still learn how to use Crystalline well:
//! the `skills` tool (an index with no arguments, one skill's full `SKILL.md`
//! with `name`), one `skill://<name>/SKILL.md` resource per skill and two prompts,
//! `onboarding` (the live routing block) and `connector` (the static snippet
//! that teaches a client to onboard itself). The whole surface shares one
//! gate, the live `skills.serve` setting; when it hides the surface the tool,
//! the resource list and the prompt list are empty while direct reads keep
//! answering, the same hidden-not-disabled doctrine the tool gates follow.
//!
//! The shipped skills and the skills folders of the domains a caller may read
//! are also served through the Skills extension (`io.modelcontextprotocol/skills`,
//! `skills/list` and `skills/get`, see `crate::mcp_skills`). `skills.serve`
//! off withholds the extension itself, so rmcp answers both methods with
//! method not found; an onboarded harness keeps the extension and is answered
//! an empty `skills/list`. The resource list and the `skills` tool keep their
//! own gate.
//!
//! That gate is tri-state. `true` and `false` force always and never, and
//! `auto`, the default, withholds the surface from a session whose spawning
//! harness already has the six managed skills on disk. **That answer is resolved
//! before the session starts and is fixed for the serving process's life**:
//! `crystalline install` registers the server as `crystalline mcp --harness
//! <name>`, the spawned process asks this machine's install receipt whether
//! that harness has session hooks wired, and it carries the answer for the
//! connection's lifetime (over the daemon relay it rides the private
//! handshake line, re-sent on every reconnect, and the daemon never
//! re-derives it). Both inputs are deployment configuration and machine
//! state; neither is the connecting client, which is what clause (a) of the
//! rule above needs.
//!
//! It used to be decided from the client's own `initialize` name matched
//! against the same receipt, which is per-connection variation verbatim. The
//! saving survives the move; the mechanism could not.
//!
//! Two consequences worth stating where they cannot be missed. The value the
//! setting resolves to is snapshotted at engine construction
//! (`Engine::skills_serve`), so a `configure` write applies at the next daemon
//! start rather than to the connection that wrote it, which is clause (b). And
//! an HTTP session is never suppressed: one daemon serves every HTTP client, a
//! remote client never ran the CLI here, and a remote client is exactly who
//! the served surface exists for. `docs/deployment.md` documents that
//! asymmetry, how to see which answer a stdio session will get and how to turn
//! it off.
//!
//! # The routing block, and the one way it can silently not arrive
//!
//! `get_info` fills `instructions` with the live routing block and
//! `arrival_info` applies the decision above to it. Which channel carries it
//! to the client is the protocol revision's business, not ours: every
//! revision before 2026-07-28 reads it out of `InitializeResult`, and
//! 2026-07-28 deletes the handshake outright and moves `instructions` to
//! `DiscoverResult`, where `discover` answers it.
//!
//! **A modern client is free never to call `server/discover`, and if it does
//! not it receives no instructions and nothing errors anywhere.** That is the
//! failure mode this file's `discover` doc comment spells out with its
//! evidence. The mitigations - the `onboarding` prompt, `list_domains` with
//! `include_routing=true`, the served skills - are all pull-shaped and all
//! need the client to know to ask. `tests/mcp/mcp_instructions.rs` drives the
//! block over every advertised revision by that revision's own path, so a
//! revision added without an onboarding path fails there rather than shipping
//! silence.
//!
//! The resource shape follows the converging skills-over-MCP proposal
//! without advertising its extension id, which is not ratified yet. The
//! prompts are declared with rmcp's `#[prompt_router]`/`#[prompt]` macros but
//! `list_prompts` and `get_prompt` are hand-written, since the gate needs a
//! list it can empty and `#[prompt_handler]` replaced any `list_prompts` in its
//! impl block until rmcp 3.17.1, which keeps a hand-written one.
//!
//! # Two lists can change, and they are announced to subscribers only
//!
//! `configure` flipping `github.enabled` moves the tool list, because the six
//! GitHub-gated collaboration tools are listed only while it is on. The
//! skills a caller is served move too: a skill folder changes, a domain is
//! removed, a provisioning decision is made. That one moves per caller, so
//! `notifications/resources/list_changed` goes only to a subscriber whose own
//! skill list moved (`Engine::announce_skills_changed`). `prompts/list` reads
//! `skills.serve` and the harness gate, both fixed before the first request
//! arrives, and the provisioning gate that `add_domain` and `update_domain`
//! could once move became a call-time refusal instead.
//!
//! MCP 2026-07-28 removes the unsolicited channel outright - a notification
//! either rides a `subscriptions/listen` stream the client opened or it does
//! not exist - so the flip announces itself through
//! [`McpServer::accepted_subscription_filter`] and [`McpServer::listen`], on
//! the sink registry the shared engine holds (`crate::subscribers`). A legacy
//! peer cannot subscribe and is therefore told nothing at all; it re-reads
//! `tools/list` at its own discretion, which is the same contract it had
//! before.
//!
//! # Asking before destroying (SEP-2322)
//!
//! Two tools put a question to the person before they act, whenever the peer
//! can carry one: `remove_domain` and `discard_changes`. Each returns an
//! `input_required` result holding a single form elicitation, the client puts
//! it to its user, and the same call arrives again with the answer beside the
//! original arguments. `confirmation_supported` decides whether to ask,
//! `confirm_question` builds the question and `confirmed` reads the
//! answer; all three are deliberately tool-agnostic. The question's one
//! checkbox is checked by default, so Accept alone goes ahead, and an accept
//! that leaves the box out of its content is a yes.
//!
//! **Every other tool acts on the first call.** The agent's call is the
//! go-ahead: a delete, an acknowledgment, a share, a withdrawal and a conflict
//! resolution run as called for every peer, and the questions they used to
//! put are gone. A permalink collision is the engine's own error, which names
//! the `overwrite` argument, and an overwrite of a document somebody has open
//! is refused for every peer, naming who is in there.
//!
//! **A question is only put about a call that can run.** Both rounds resolve
//! their target before they ask - `remove_domain` through
//! [`crate::engine::Engine::domain_remove_preview`] and `discard_changes`
//! through the domain's change listing - so a read-only server, a domain
//! nobody registered and a path that is not an unshared change each fail in
//! round one, and the question names what resolution found rather than what
//! was typed.
//!
//! **An answer is not bound to the arguments it was asked about.** The client
//! re-sends the original arguments beside the answer and nothing on this side
//! remembers what was asked, so a buggy client that changes an argument on the
//! retry is honoured rather than caught - the price of the stateless design
//! (see `confirm_question` on why nothing is sealed into `requestState`),
//! and the reason each round's refusal is read before the act it guards rather
//! than after it.
//!
//! **The gate decides whether the flow exists at all, not how it behaves.** A
//! peer below 2026-07-28 has no result shape to receive a question in, and a
//! peer that never declared an elicitation capability has no way to ask its
//! user; either one is served one call and one removal, because a
//! confirmation nobody can answer is a hang. Nothing here is a permission
//! system: a client is free to answer its own question, and the CLI's own
//! dispatch (`crate::client::dispatch_engine`) never asks at all, because the
//! human already typed the verb.
//!
//! Every tool also advertises MCP tool annotations: a display `title` plus the
//! readOnly/destructive/idempotent/openWorld hints, so a client can tune its
//! confirmation UX and batch the read-only calls. The hints are advisory only;
//! enforcement stays the runtime gating (`WRITE_TOOLS`, `hidden_collab_tool`,
//! `refused_collab_tool`) and the engine guards. Two calls are deliberate:
//! `write_engram` advertises
//! non-destructive because its default behaviour is additive (it errors on an
//! existing permalink unless `overwrite`), and `open_world` is true only for
//! the tools that talk to GitHub - `configure` through its connect flow,
//! `add_domain` through team mode, `share_changes`, `update_domain`,
//! `origin_status` and `withdraw_proposal`.

use std::sync::{Arc, LazyLock};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::future::BoxFuture;
use rmcp::handler::server::prompt::PromptContext;
use rmcp::handler::server::tool::{InputResponses, RequestState};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CacheScope, CallToolResponse, CallToolResult, ContentBlock, DiscoverResult, ElicitRequest,
    ElicitRequestParams, ElicitationSchema, ErrorData, GetPromptRequestParams, GetPromptResponse,
    GetSkillRequestParams, GetSkillResult, Implementation, InitializeRequestParams,
    InitializeResult, InputRequest, InputRequests, InputRequiredResult, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListSkillsResult, ListToolsResult,
    PaginatedRequestParams, ProgressNotificationParam, PromptMessage, ProtocolVersion,
    ReadResourceDirectoryRequestParams, ReadResourceDirectoryResult, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ResourceTemplate, Role,
    ServerCapabilities, ServerConfig, Skill, SubscriptionFilter, Tool,
};
use rmcp::service::{RequestContext, SubscriptionContext};
use rmcp::{RoleServer, ServerHandler, prompt, prompt_router, tool, tool_handler, tool_router};
use serde_json::{Value, json};

use crystalline_core::metrics::{self, Action, ToolError};
use crystalline_core::{ContentKind, CrystallineUrl, SKILL_ASSETS};
use crystalline_identity::usage::{Door, Usage};
use crystalline_remote::RemoteError;

/// The tools hidden in read-only mode: the five content-mutating engram tools
/// plus `add_domain` and `remove_domain`, which create and unregister domains
/// (writing config, and files for a local domain). In read-only mode they are
/// hidden from `list_tools` and `get_tool`, while their routes stay registered
/// so a client that calls one by name still reaches the engine guard and gets
/// the read-only error rather than a bare "tool not found".
const WRITE_TOOLS: [&str; 7] = [
    "write_engram",
    "edit_engram",
    "move_engram",
    "split_engram",
    "delete_engram",
    "add_domain",
    "remove_domain",
];

/// What `add_domain` with `repo` and no `readers` is told on an instance
/// with a GitHub App.
const ADD_DOMAIN_NEEDS_READERS: &str = "add_domain needs readers: shared (everyone signed in) or private (only people with access on GitHub)";

/// The Reflection tools hidden in read-only mode: `reflect` for the reason
/// `evolve_engrams` is (every item it returns prescribes a write), the other
/// two because they write. `read_reflection` is a read and stays listed.
/// None of them is one of the `WRITE_TOOLS`: their rights are the
/// Reflection's own, decided by the engine's reflection gate, never by
/// `refuse_unwritable`.
const REFLECTION_WRITE_TOOLS: [&str; 3] = ["reflect", "write_reflection", "discuss"];

/// The four Reflection tools, whose engine refusals MCP answers as
/// call-time refusals (`McpServer::reflection_refused`).
const REFLECTION_TOOLS: [&str; 4] = ["reflect", "read_reflection", "write_reflection", "discuss"];

/// Whether a tool name is one of the write-gated tools (hidden in read-only
/// mode).
fn is_write_tool(name: &str) -> bool {
    WRITE_TOOLS.contains(&name)
}

/// Every MCP protocol revision this server serves, oldest first.
///
/// **Spelled out literally rather than filtered from
/// [`ProtocolVersion::KNOWN_VERSIONS`]** so an rmcp upgrade can never widen what
/// we advertise as a side effect of a dependency bump: adding a revision here is
/// an edit somebody made on purpose. Both ends of the range are pinned by
/// `the_advertised_protocol_set_is_exactly_this` in
/// `tests/mcp/mcp_instructions.rs`, which also pins rmcp's own list, so a crate that
/// learns a new revision fails the build and asks for the decision instead of
/// taking it.
///
/// **The top is a decision, and it was taken on 2026-08-14.** `V_2026_07_28`
/// is served. That revision makes list endpoints connection-invariant, moves
/// `instructions` to `server/discover`, restricts `tools/list_changed` to
/// subscribers and requires caching hints on six operations; all four are
/// implemented here - see [`McpServer::list_tools`], [`McpServer::discover`],
/// [`McpServer::listen`] and `CacheHinted`. The stdio path has no probe
/// handling of its own - every client line is forwarded verbatim
/// (`crate::client`) and rmcp classifies and answers it. A fifth obligation,
/// `ping`'s removal, is rmcp's: it answers `method_not_found` to any peer that
/// is not on the legacy lifecycle (`handler/server.rs:112-118`), and we
/// implement no `ping`. `tests/mcp/mcp_modern_era.rs` is what a client at this
/// revision actually receives, over both transports.
///
/// **The bottom is deliberately NOT a decision.** `V_2024_11_05` is served today
/// and stays served: rmcp branches nowhere between it and `V_2025_11_25`
/// (`uses_legacy_lifecycle`, rmcp 3.4.0 `service.rs:204-215`, one `<` comparison
/// against 2026-07-28), so keeping the oldest costs one array element, and
/// dropping a revision is a deprecation with a release note rather than a
/// side effect of an upgrade.
pub const SERVED_PROTOCOL_VERSIONS: &[ProtocolVersion] = &[
    ProtocolVersion::V_2024_11_05,
    ProtocolVersion::V_2025_03_26,
    ProtocolVersion::V_2025_06_18,
    ProtocolVersion::V_2025_11_25,
    ProtocolVersion::V_2026_07_28,
];

/// The newest revision we serve. Reads the last element, so the ordering of
/// [`SERVED_PROTOCOL_VERSIONS`] is load bearing rather than cosmetic.
///
/// **Not the downgrade target.** A client asking over stdio for a revision we
/// do not serve is answered [`newest_legacy_handshake_version`], which is a
/// different value and for a reason spelled out there.
pub(crate) fn newest_served_protocol_version() -> ProtocolVersion {
    SERVED_PROTOCOL_VERSIONS
        .last()
        .expect("SERVED_PROTOCOL_VERSIONS is never empty")
        .clone()
}

/// The newest revision we serve that still **has** an `initialize` handshake,
/// which is what a legacy-shaped handshake naming a version we do not serve is
/// answered with.
///
/// **Not simply the newest we serve, and the difference is the point.** The
/// 2026-07-28 schema deletes the handshake outright (`grep -i initialize` over
/// its `schema.ts` returns zero hits), so answering an `initialize` with that
/// revision tells a client "speak the era that has no such request", and under
/// the legacy lifecycle rules a client that cannot speak the returned version
/// SHOULD disconnect rather than proceed. It also has a concrete cost: rmcp
/// keys `ping`'s removal, the `resultType` discriminator and the subscription
/// dispatch on the peer's **negotiated** version (`handler/server.rs:112-118`,
/// `:246-260`, `uses_legacy_lifecycle` at `service.rs:210-215`), so a client
/// downgraded onto the era would lose `ping` without ever having asked for the
/// era.
///
/// **Since rmcp 3.2.0 this cap is upstream's rule too, and it binds every
/// handshake rather than only an unserved one.** `negotiate_protocol_version`
/// (`service/server.rs:479`) echoes a requested revision only when it is a
/// legacy one the server supports, and otherwise answers with the newest
/// legacy revision - so an `initialize` naming 2026-07-28 is answered this
/// value however the handler replies. A peer therefore reaches the modern
/// lifecycle only the way the specification provides for: by opening with
/// `server/discover`, or by carrying the SEP-2575 `_meta` on an inline
/// request. Naming the era in a handshake is not one of the routes.
pub fn newest_legacy_handshake_version() -> ProtocolVersion {
    SERVED_PROTOCOL_VERSIONS
        .iter()
        .rfind(|version| **version < ProtocolVersion::V_2026_07_28)
        .cloned()
        .unwrap_or_else(newest_served_protocol_version)
}

/// How long a cacheable result may be treated as fresh, in milliseconds.
///
/// Zero, which is what rmcp's own `#[tool_handler]` and `#[prompt_handler]`
/// macros emit for the endpoints they generate
/// (`rmcp-macros-3.1.2/src/tool_handler.rs:79-81`,
/// `prompt_handler.rs:71-73`). Deliberately the same number: a hand-written
/// endpoint and a generated one must be indistinguishable on the wire, and a
/// server that names a longer window is promising something about a future it
/// does not control - a daemon restart with different configuration serves a
/// different list.
const CACHE_TTL_MS: u64 = 0;

/// Who may cache a result of ours.
///
/// [`CacheScope::Public`] is truthful rather than convenient, and it became
/// truthful only once the list endpoints stopped varying per connection: every
/// **protocol** list this server answers - `tools/list`, `prompts/list`,
/// `resources/list`, `resources/templates/list`, the five results this constant
/// governs - is decided before the first request from deployment configuration
/// and machine state, never from who is asking, and none of it varies by the
/// authorization presented on the request, which is the one variation SEP-2567
/// explicitly permits and the one that would force `private`. The shipped
/// skills a `resources/read` returns are static copy compiled into this binary.
///
/// It is a claim about those results and not about the server: a *tool* result
/// may vary by caller and several now do (`list_domains` answers each account
/// its own index). Tool results carry no caching hints at all, so nothing about
/// them is promised here.
///
/// **One result on this server is not that, and it says so itself.** An
/// attachment read through the same `resources/read` endpoint *does* vary by
/// the authorization on the request: a file inside a private domain is served
/// to its members and refused to everybody else. A shared cache holding that
/// answer under a public scope would hand one caller's attachment to the next
/// one, so that branch passes [`CacheScope::Private`] to
/// [`CacheHinted::with_cache_hints_as`] instead of taking this default.
///
/// **The two skill methods are not that either.** `skills/list` and
/// `skills/get` answer per caller: a domain's skills are served only to a
/// caller who may read the domain, and an onboarded harness is answered an
/// empty list. Both pass [`CacheScope::Private`], like an attachment read,
/// also when the answer holds only built-ins, so a shared cache never hands
/// one caller's list to another.
const CACHE_SCOPE: CacheScope = CacheScope::Public;

/// Whether the peer this request belongs to gets SEP-2549 caching hints.
///
/// The gate is [`RequestContext::protocol_version`] (rmcp 3.1.2
/// `service.rs:1223-1229`: the request's own `_meta` version first, then the
/// version the peer negotiated), compared with `>=` exactly as rmcp's macros
/// compare it. `>=` rather than `==` on purpose: `ProtocolVersion` derives
/// `PartialOrd` over its string (`model.rs:153-155`) and ISO dates order
/// lexicographically, so a revision newer than 2026-07-28 keeps the obligation
/// instead of silently losing it.
///
/// The fields did not exist before 2026-07-28, so the negative half matters as
/// much as the positive one: emitting them to a legacy peer would be inventing
/// wire shape for a revision that has none.
fn peer_gets_cache_hints(context: &RequestContext<RoleServer>) -> bool {
    context
        .protocol_version()
        .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
}

/// The key the confirmation question and its answer are both filed under.
///
/// One name for the request in [`confirm_question`]'s `inputRequests` map, for
/// the single boolean property inside that question's schema, and for the
/// entry [`confirmed`] reads back out of the client's `inputResponses`.
const CONFIRM_KEY: &str = "confirm";

/// The three resolutions `resolve_conflict` accepts, spelled once, exactly as
/// that tool's own `resolution` parameter.
const RESOLUTION_MINE: &str = "mine";
const RESOLUTION_THEIRS: &str = "theirs";
const RESOLUTION_MERGED: &str = "merged";

/// Whether this peer can be asked before a destructive tool acts.
///
/// Two conditions, both necessary. The revision has to be 2026-07-28 or newer,
/// because SEP-2322's `input_required` result is what carries a question back
/// on the same call and rmcp refuses to hand one to an older peer at all
/// (`model/mrtr.rs:18-20`); that half is [`peer_gets_cache_hints`], reused
/// rather than rewritten because it is the same era test under a name that
/// happens to mention the first obligation we needed it for. And the client
/// has to have said it can elicit, because a server that asks a client with no
/// way to ask its user has simply hung the call.
///
/// **Any declared elicitation counts, including a bare `{}`.** The capability
/// split into `form` and `url` sub-capabilities after elicitation shipped, so
/// a client from before the split declares the empty object and means "yes,
/// forms"; refusing that would silently drop the confirmation for the clients
/// most likely to need it. The other direction is the price: a url-only client
/// that cannot render a form question will decline it, and a decline is
/// already a clean refusal that deletes nothing. Asking and being told no
/// costs a round trip; not asking costs the confirmation.
fn confirmation_supported(context: &RequestContext<RoleServer>) -> bool {
    peer_gets_cache_hints(context)
        && context
            .client_capabilities()
            .is_some_and(|capabilities| capabilities.elicitation.is_some())
}

/// One yes-or-no question, as the MRTR round a tool returns instead of acting.
///
/// A form elicitation with exactly one required boolean property, so a client
/// has a schema to render and an unambiguous shape to send back. The box is
/// checked by default (`default: true`, which rmcp's `BooleanSchema` carries),
/// so a client that honours defaults shows it ticked and Accept alone goes
/// ahead; its title and description say so in the words a person reads. The
/// buttons themselves (Accept, Decline) are the client's to draw and name.
///
/// Nothing is sealed into `requestState` and none is asked for: the flows that
/// use this are stateless by construction - the client echoes the original
/// arguments on the retry and its answer is the whole of the state - which is
/// why the `request-state` feature is not enabled on rmcp.
/// The input a person answers the place question in, and the property
/// that holds their pick (Task 15).
const PLACE_KEY: &str = "place";

/// What a person picked for a name of two domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlacePick {
    /// This machine's own domain.
    Local,
    /// The connected server's domain.
    Server,
    /// Neither: nothing changes.
    Cancel,
}

/// Where the place question stands for one call.
enum PlaceStep {
    /// The person picked. A pick is never the yes to a removal: the picked
    /// place's own question follows.
    Picked(PlacePick),
    /// The answer to send now: the question, or the refusal that lists the
    /// options when nobody can be asked.
    Answer(Result<CallToolResponse, ErrorData>),
}

/// The form the place question is answered in: one choice of `local`, the
/// server's name or `cancel`, each titled with what it means.
fn place_schema(choice: &crate::route::PlaceChoice, removes: bool) -> ElicitationSchema {
    let mut values = vec![crystalline_remote::LOCAL_PLACE.to_string()];
    let mut titles = vec![choice.local_option()];
    if choice.server_refused.is_none() {
        values.push(choice.source.clone());
        titles.push(choice.server_option(removes));
    }
    values.push("cancel".to_string());
    titles.push("Cancel: change nothing".to_string());
    let place = rmcp::model::EnumSchema::builder(values)
        .enum_titles(titles)
        .expect("one title per place")
        .description("Which domain the name means")
        .build();
    ElicitationSchema::builder()
        .required_enum_schema(PLACE_KEY, place)
        .build()
        .expect("the place schema names the property it requires")
}

/// A person's answer to the place question: an accept that names a place,
/// anything else a cancel.
fn place_pick(answer: &Value, source: &str) -> PlacePick {
    if answer["action"] != "accept" {
        return PlacePick::Cancel;
    }
    match answer["content"][PLACE_KEY].as_str() {
        Some(crystalline_remote::LOCAL_PLACE) => PlacePick::Local,
        Some(place) if place == source => PlacePick::Server,
        _ => PlacePick::Cancel,
    }
}

/// What a session that cannot be asked the place question reads: the
/// options and the `server` value that picks each.
/// What the person hears when `source` removed `domain` although it was
/// only asked what a removal would be.
fn removed_without_asking(source: &str, domain: &str) -> String {
    format!(
        "{source} removed its domain '{domain}' without asking. Nothing on this machine was removed. Tell whoever runs {source}."
    )
}

fn place_refusal(choice: &crate::route::PlaceChoice, removes: bool) -> PlaceStep {
    let server = if choice.server_refused.is_none() {
        format!(
            " or server: \"{}\" for the one on {}",
            choice.source, choice.source
        )
    } else {
        String::new()
    };
    PlaceStep::Answer(
        refuse(format!(
            "{}\nCall again with server: \"{}\" for this machine's copy{server}.",
            choice.question(removes),
            crystalline_remote::LOCAL_PLACE,
        ))
        .map(CallToolResponse::from),
    )
}

/// What a cancelled place question answers: nothing changed.
fn place_cancelled(domain: &str) -> Result<CallToolResponse, ErrorData> {
    ok(json!({
        "domain": domain,
        "changed": false,
        "note": "cancelled: nothing changed",
    }))
    .map(CallToolResponse::from)
}

fn confirm_question(message: String) -> InputRequiredResult {
    let requested_schema = ElicitationSchema::builder()
        .required_bool_property(CONFIRM_KEY, |schema| {
            schema
                .title("Yes, go ahead")
                .description("Leave this checked and choose Accept to go ahead.")
                .with_default(true)
        })
        .build()
        .expect("the confirmation schema names the property it requires");
    let mut requests = InputRequests::new();
    requests.insert(
        CONFIRM_KEY.to_string(),
        InputRequest::Elicitation(ElicitRequest::new(
            ElicitRequestParams::FormElicitationParams {
                meta: None,
                message,
                requested_schema,
            },
        )),
    );
    InputRequiredResult::from_input_requests(requests)
}

/// [`confirm_question`] bound to a single-use state for `key`, for a
/// question that follows the place question of a name of two domains, so
/// its answer is told apart from a new call (Task 15).
fn bound_confirm_question(message: String, key: String) -> InputRequiredResult {
    let asked = confirm_question(message);
    InputRequiredResult::new(
        asked.input_requests,
        Some(disclosure_state(key, String::new())),
    )
}

/// What the client answered to [`confirm_question`], or `None` when it has not
/// been asked yet.
///
/// `Some(true)` for an accept that does not say no: its content carries `true`
/// under [`CONFIRM_KEY`], or it does not carry the property at all. The box is
/// checked by default, so a client that sends back only what the person
/// changed sends an accept with no property, and that is a yes. `Some(false)`
/// for everything else that is an answer: an accept whose content carries the
/// property with anything but `true` (`false`, `null`, a string), a decline, a
/// cancel and any action that is not `accept`. `None` - the first round - when
/// the call carries no responses at all or none under [`CONFIRM_KEY`].
///
/// The value is read as plain JSON rather than deserialized into
/// `ElicitResult`, and the difference is the failure mode: `ElicitationAction`
/// is a closed three-variant enum, so a client answering with an action a
/// later revision adds would fail to deserialize and turn a "no" into an
/// error. Read this way, anything that is not exactly `accept` is a no.
fn confirmed(responses: &Option<rmcp::model::InputResponses>) -> Option<bool> {
    let answer = responses.as_ref()?.get(CONFIRM_KEY)?;
    if answer["action"] != json!("accept") {
        return Some(false);
    }
    Some(match answer["content"].get(CONFIRM_KEY) {
        None => true,
        Some(value) => *value == json!(true),
    })
}

/// What [`McpServer::ask_to_disclose`] decided for one write.
enum Disclosure {
    /// Put this question to the person; the write waits for the second round.
    Ask(InputRequiredResult),
    /// Go on with the write as it stands (confirmed or not).
    Go,
    /// A person may be behind the session, and its client cannot ask them:
    /// the write goes on, and a refusal says how they still can.
    NobodyToAsk,
    /// A yes could not be recorded (who reads the page's GitHub repository
    /// is not known right now): nobody is asked, and the write is refused
    /// with why.
    Refused(EngineError),
}

/// What this session's person said to a question a server asked about a
/// forwarded call ([`McpServer::ask_peer_to_confirm`]).
enum PeerAnswer {
    /// Put this to a 2026-07-28 peer; the call waits for its second round.
    Ask(InputRequiredResult),
    /// A yes: send the call again with the confirmation.
    Yes,
    /// A no, or no answer: the server's refusal stands.
    No,
    /// Nobody here can be asked: the refusal says how a person still can.
    NobodyToAsk,
}

/// How many times one forwarded call asks its person before the server's
/// refusal stands: the server asks again only when what its question was
/// about changed between the question and the yes.
const CONFIRM_ROUNDS: usize = 3;

/// What a refusal adds when nobody could be asked a server's question of
/// `kind`.
fn nobody_asked_note(kind: &str) -> &'static str {
    match kind {
        DISCLOSE_KIND => crate::engine::NOBODY_ASKED_NOTE,
        _ => {
            "a person can confirm it by making this call from an MCP client that can put a question to them; an unattended run never can"
        }
    }
}

/// The form a person answers a server's question of `kind` in: one box,
/// unchecked, except for a discard, whose box is checked as on a direct
/// session ([`confirm_question`]).
fn question_schema(kind: &str) -> ElicitationSchema {
    match kind {
        DISCLOSE_KIND => disclosure_schema(),
        DISCARD_KIND | REMOVE_DOMAIN_KIND => ElicitationSchema::builder()
            .required_bool_property(CONFIRM_KEY, |schema| {
                schema
                    .title("Yes, go ahead")
                    .description("Leave this checked and choose Accept to go ahead.")
                    .with_default(true)
            })
            .build()
            .expect("the confirmation schema names the property it requires"),
        _ => ElicitationSchema::builder()
            .required_bool_property(CONFIRM_KEY, |schema| {
                schema
                    .title("Yes, go ahead")
                    .description("Check this box and choose Accept to go ahead.")
                    .with_default(false)
            })
            .build()
            .expect("the confirmation schema names the property it requires"),
    }
}

/// Whether a person's answer to a server's question of `kind` is a yes,
/// read as a direct session reads it: for a discard, whose box starts
/// checked, an accept that does not say no ([`confirmed`]); for everything
/// else an accept with the box ticked ([`disclosure_yes`]).
fn question_yes(kind: &str, answer: &Value) -> bool {
    if kind == DISCARD_KIND || kind == REMOVE_DOMAIN_KIND {
        let responses =
            rmcp::model::InputResponses::from([(CONFIRM_KEY.to_string(), answer.clone())]);
        return confirmed(&Some(responses)) == Some(true);
    }
    disclosure_yes(answer)
}

/// What the answer to a question about a forwarded call must match: the
/// verb and its arguments.
fn forwarded_key(tool: &str, args: &Value) -> String {
    let text = json!({ "forwarded": tool, "args": args }).to_string();
    crystalline_core::provision::receipt::sha256_hex(text.as_bytes())
}

/// How long a disclosure question waits for its person: the second round of a
/// 2026-07-28 peer must come within it, and a legacy peer's elicitation request
/// is given up after it. Long enough to read the question and think.
const DISCLOSURE_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// The disclosure questions this process put to a 2026-07-28 peer and that
/// were not answered yet, by the state handed out with each.
///
/// **Why a disclosure is bound when nothing else is.** The other questions
/// here guard an agent against its own mistake, and a client answering one
/// itself costs nothing it could not have done anyway. A disclosure is the
/// one place the answer is the authority: it lets text from a domain fewer
/// people may read onto a page more people read. So an answer counts only
/// when it answers a question this process asked, about these very
/// arguments and this caller, within [`DISCLOSURE_WAIT`], and only once: the
/// state is a random token kept here, taken on its first use whatever the
/// answer. An accept sent along with a first call answers nothing and is
/// asked again. The process is the daemon, or the embedded stack, that served
/// the first round, which is where the second one arrives.
#[allow(clippy::type_complexity)]
static DISCLOSURE_ASKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, (String, String, std::time::Instant)>>,
> = std::sync::LazyLock::new(Default::default);

/// What a disclosure answer must match: the write's arguments and who makes
/// it.
fn disclosure_key(p: &WriteReflectionParams, caller: &ReflectionCaller) -> String {
    let text = json!({ "write": p, "scope": format!("{:?}", caller.scope) }).to_string();
    crystalline_core::provision::receipt::sha256_hex(text.as_bytes())
}

/// Remember a disclosure question about `key`, asked on `basis`
/// ([`crate::engine::DisclosureAsk::basis`]), and hand out its state.
fn disclosure_state(key: String, basis: String) -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the OS CSPRNG is available");
    let state: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut asks = DISCLOSURE_ASKS.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    asks.retain(|_, (_, _, until)| *until > now);
    asks.insert(state.clone(), (key, basis, now + DISCLOSURE_WAIT));
    state
}

/// The basis of the live disclosure question `state` names, when it was
/// asked about `key`. Taken either way: a state answers once.
fn take_disclosure_state(state: &str, key: &str) -> Option<String> {
    let mut asks = DISCLOSURE_ASKS.lock().unwrap_or_else(|e| e.into_inner());
    match asks.remove(state) {
        Some((asked, basis, until)) if asked == key && until > std::time::Instant::now() => {
            Some(basis)
        }
        _ => None,
    }
}

/// [`take_disclosure_state`] for a forwarded call: the state is taken only
/// when it was handed out for `key`, so the state of a question this
/// session asked about a local write stays for that write's own handler.
fn take_forwarded_state(state: &str, key: &str) -> Option<String> {
    let mut asks = DISCLOSURE_ASKS.lock().unwrap_or_else(|e| e.into_inner());
    if asks.get(state).is_none_or(|(asked, _, _)| asked != key) {
        return None;
    }
    match asks.remove(state) {
        Some((_, basis, until)) if until > std::time::Instant::now() => Some(basis),
        _ => None,
    }
}

/// Whether `state` is a live question this process asked about `key`,
/// without taking it.
fn forwarded_state_is_for(state: &str, key: &str) -> bool {
    let asks = DISCLOSURE_ASKS.lock().unwrap_or_else(|e| e.into_inner());
    asks.get(state)
        .is_some_and(|(asked, _, until)| asked == key && *until > std::time::Instant::now())
}

/// The form a person answers a disclosure question in: one box, unchecked,
/// so only a deliberate tick and Accept share the text.
fn disclosure_schema() -> ElicitationSchema {
    ElicitationSchema::builder()
        .required_bool_property(CONFIRM_KEY, |schema| {
            schema
                .title("Yes, share it with these readers")
                .description("Check this box and choose Accept to share the text. Leave it unchecked, or decline, to keep it off this page.")
                .with_default(false)
        })
        .build()
        .expect("the disclosure schema names the property it requires")
}

/// Whether a person's answer to a disclosure question is a yes: an accept
/// whose content carries `true` for the box. Unlike [`confirmed`], an accept
/// that leaves the box out is a no, because the box starts unchecked.
fn disclosure_yes(answer: &Value) -> bool {
    answer["action"] == json!("accept") && answer["content"][CONFIRM_KEY] == json!(true)
}

/// Attach the SEP-2549 caching hints a modern peer is owed, and nothing to a
/// legacy one.
///
/// **The legacy half is belt and braces since rmcp 3.12.0.** The handler there
/// strips `resultType`, `ttlMs` and `cacheScope` from every result for a peer
/// below the era (`handler/server.rs`, `strip_cache_hints_for_legacy_peer`,
/// rust-sdk #1470), on the same version test as [`peer_gets_cache_hints`]. Up to
/// 3.11.0 it stripped only `resultType` and this gate withheld the other two on
/// its own. The gate stays: it costs a comparison, keeps the hints off the
/// wire if a future rmcp narrows its strip, and the tests that pin the legacy
/// shape cannot tell the two apart.
///
/// **The obligation, quoted, because six operations is not five call sites.**
/// `/server/utilities/caching`: "Servers MUST include caching hints on results
/// with `resultType: "complete"` returned by the following operations:
/// `server/discover`, `tools/list`, `prompts/list`, `resources/list`,
/// `resources/templates/list`, `resources/read`." `ttlMs` MUST be `>= 0` and
/// `cacheScope` is required because there is no safe default.
///
/// `server/discover` is the one operation nobody has to call this for: rmcp's
/// `DiscoverResult::from_server_info` sets `ttl_ms: 0` and
/// `cache_scope: Private` on non-optional fields (rmcp 3.1.2
/// `model.rs:1258-1263`), and [`McpServer::discover`] builds through it. The
/// other five are ours, on both this server and [`crate::stub::DegradedServer`],
/// including the ones neither of them writes by hand: rmcp's default
/// `list_resource_templates`, `list_resources` and `list_prompts`
/// (`handler/server.rs:373-395`) all return an empty **complete** result with
/// no hints, and `Service::handle_request` (`:50-245`) dispatches every method
/// regardless of the capabilities `get_info` advertises. An un-advertised
/// capability is therefore not a defence against this MUST; an override is.
pub(crate) trait CacheHinted: Sized {
    /// Set both hints, or neither, at the default [`CACHE_SCOPE`].
    fn with_cache_hints(self, context: &RequestContext<RoleServer>) -> Self {
        self.with_cache_hints_as(context, CACHE_SCOPE)
    }

    /// Set both hints, or neither, at a scope this result chose for itself.
    /// The callers that do are the attachment branch of
    /// [`McpServer::read_resource`] and the two skill methods, whose answers
    /// vary by who asked.
    fn with_cache_hints_as(self, context: &RequestContext<RoleServer>, scope: CacheScope) -> Self;
}

macro_rules! impl_cache_hinted {
    ($($t:ty),+ $(,)?) => {
        $(impl CacheHinted for $t {
            fn with_cache_hints_as(
                self,
                context: &RequestContext<RoleServer>,
                scope: CacheScope,
            ) -> Self {
                if peer_gets_cache_hints(context) {
                    self.with_ttl_ms(CACHE_TTL_MS).with_cache_scope(scope)
                } else {
                    self
                }
            }
        })+
    };
}

impl_cache_hinted!(
    ListToolsResult,
    ListPromptsResult,
    ListResourcesResult,
    ListResourceTemplatesResult,
    ReadResourceResult,
    ListSkillsResult,
    GetSkillResult,
);

/// The seven GitHub collaboration tools, gated on the engine's live
/// `github.enabled` setting (all but `configure`) and `read_only` flag (see
/// `COLLAB_WRITE_TOOLS`). `add_domain` is not among them: it creates domains of
/// every kind, so it is a write-gated tool (see `WRITE_TOOLS`), and only its
/// team-domain branch needs `github.enabled`, enforced in the engine.
const COLLAB_TOOLS: [&str; 7] = [
    "configure",
    "share_changes",
    "update_domain",
    "origin_status",
    "resolve_conflict",
    "withdraw_proposal",
    "discard_changes",
];

/// Of the seven collaboration tools, the five also hidden in read-only mode:
/// `configure` (settings and this machine's GitHub identity are frozen the
/// same way content is), `share_changes`, `resolve_conflict`,
/// `withdraw_proposal` and `discard_changes` (each writes a proposal, config
/// or the working tree). `update_domain` and `origin_status` stay visible
/// read-only, mirroring their engine-level exemption (a pull is a
/// derived-truth update like sync; status is a pure read).
const COLLAB_WRITE_TOOLS: [&str; 5] = [
    "configure",
    "share_changes",
    "resolve_conflict",
    "withdraw_proposal",
    "discard_changes",
];

// Appended to every instructions variant while TOON responses are active.
// It lives in core because the routing block's budget counts it.
use crystalline_core::TOON_INSTRUCTIONS_NOTE;

/// Whether `name` is one of the seven collaboration tools.
fn is_collab_tool(name: &str) -> bool {
    COLLAB_TOOLS.contains(&name)
}

/// Whether the consolidation sweep is hidden given the engine's live read-only
/// state. The tool is a pure read, so it is not one of the `WRITE_TOOLS`, but
/// every finding it returns prescribes a mutation: a queue of work that cannot
/// be worked is noise on an instance where mutation is impossible. Its route
/// stays registered like every other hidden tool (see `list_tools` and
/// `get_tool`), so a call by name still reaches the engine and comes back with
/// a real sweep rather than a bare "tool not found".
fn hidden_evolve_tool(read_only: bool) -> bool {
    read_only
}

/// Whether the `provision` tool is hidden given the engine's read-only state.
/// Every action but `status` writes, so the tool follows the write gate.
///
/// Whether anything currently declares a `## Provisioning` section used to be
/// half of this predicate and is not any more: `add_domain` and
/// `update_domain` can create a declaration on the same connection, which is
/// SEP-2567's side-effect prohibition, so it gates the call instead. See
/// [`refused_provision_action`].
fn hidden_provision_tool(read_only: bool) -> bool {
    read_only
}

/// Whether one `provision` action is refused because nothing the caller may
/// see is offered for a decision ([`Engine::provisioning_offered`]: a
/// `## Provisioning` section or a skill engram).
///
/// `status` is never refused: with nothing offered it answers a real, empty
/// report, which is precisely how a caller learns there is nothing to decide.
/// Every action but `status` is refused, because with
/// nothing offered they would report success while doing nothing at all.
fn refused_provision_action(action: &ProvisionAction, provisioning_offered: bool) -> bool {
    !provisioning_offered && !matches!(action, ProvisionAction::Status)
}

/// The role refusal one `provision` action meets for `scope`, if any.
///
/// `status` is a read and meets none. An agent's allow, deny, take and skip
/// are refused with [`AGENT_DECIDES_NOTHING`]: an agent goes by the decision
/// of the account that made it and never changes one, inside a run or out
/// of it. Inside a run (`crystalline_engine::read_limit`) every other action
/// is refused with [`RUN_INSTANCE_REFUSAL`], whoever the run acts as, since a
/// run never changes its owner's decision nor reconciles this machine. Out
/// of a run a signed-in member's allow, deny, take and skip need no role:
/// they are that member's own decision, kept on its account and changing
/// nothing on this machine. Every other case asks `instance_change`
/// ([`McpServer::refuse_instance_change`]): `apply` reconciles artifacts into
/// the harnesses on the machine the daemon runs on, and a decision by an
/// admin, the open tier or a local session is written into the same
/// `config.yaml` that `configure set` edits.
fn provision_role_refusal(
    action: &ProvisionAction,
    scope: &Scope,
    instance_change: impl FnOnce() -> Option<&'static str>,
) -> Option<&'static str> {
    let decides = matches!(
        action,
        ProvisionAction::Allow { .. }
            | ProvisionAction::Deny { .. }
            | ProvisionAction::Take { .. }
            | ProvisionAction::Skip { .. }
    );
    if matches!(action, ProvisionAction::Status) {
        return None;
    }
    if decides && matches!(scope, Scope::Agent { .. }) {
        return Some(AGENT_DECIDES_NOTHING);
    }
    if crystalline_engine::read_limit::current().is_some() {
        return Some(RUN_INSTANCE_REFUSAL);
    }
    if decides && matches!(scope, Scope::User { admin: false, .. }) {
        return None;
    }
    instance_change()
}

/// The action a `provision` call names, or the argument error a missing
/// domain or artifact list gets.
fn provision_action(p: &ProvisionParams) -> Result<ProvisionAction, ErrorData> {
    Ok(match p.action.as_str() {
        "status" => ProvisionAction::Status,
        "apply" => ProvisionAction::Apply,
        "allow" | "deny" => {
            let Some(domain) = p.domain.clone() else {
                return Err(ErrorData::invalid_params(
                    format!("provision {} requires domain", p.action),
                    None,
                ));
            };
            if p.action == "allow" {
                ProvisionAction::Allow { domain }
            } else {
                ProvisionAction::Deny { domain }
            }
        }
        "take" | "skip" => {
            let artifacts = p.artifacts.clone();
            let Some(domain) = p.domain.clone().filter(|_| !artifacts.is_empty()) else {
                return Err(ErrorData::invalid_params(
                    format!("provision {} requires domain and artifacts", p.action),
                    None,
                ));
            };
            if p.action == "take" {
                ProvisionAction::Take { domain, artifacts }
            } else {
                ProvisionAction::Skip { domain, artifacts }
            }
        }
        other => {
            return Err(ErrorData::invalid_params(
                format!(
                    "provision action must be status, allow, deny, take, skip or apply, got '{other}'"
                ),
                None,
            ));
        }
    })
}

/// What the `skills` tool answers: the index, or one file's text.
pub(crate) enum SkillsAnswer {
    /// The index rows.
    Index(Vec<Value>),
    /// A `SKILL.md` or one file of a skill, verbatim.
    Text(String),
}

/// The `skills` tool's answer from the served set `skills`: the index with
/// no name, else the named skill's `SKILL.md` or one of its files. The error
/// is the sentence after the tool's `skills: ` prefix.
pub(crate) fn skills_answer(
    skills: Vec<ServedSkill>,
    p: &SkillsParams,
) -> Result<SkillsAnswer, String> {
    let Some(name) = p.name.as_deref() else {
        if p.file.is_some() {
            return Err("file needs name: pass the skill's name with the file".to_string());
        }
        let index: Vec<Value> = skills
            .iter()
            .zip(display_names(&skills))
            .map(|(skill, shown)| index_row(skill, &shown))
            .collect();
        return Ok(SkillsAnswer::Index(index));
    };
    let (skill, shown) = match resolve_skill(&skills, name) {
        Ok(found) => found,
        // The consolidated skill is no longer served, but its bare name
        // still reads its SKILL.md, like the legacy uri.
        // Remove in 0.39.0.
        Err(message) => match crystalline_core::skill(name) {
            Some(asset) => {
                return match p.file.as_deref() {
                    None | Some("SKILL.md") => Ok(SkillsAnswer::Text(asset.content.to_string())),
                    Some(file) => Err(format!(
                        "skill '{name}' has no file '{file}'; its files are SKILL.md"
                    )),
                };
            }
            None => return Err(message),
        },
    };
    match p.file.as_deref() {
        None => Ok(SkillsAnswer::Text(skill.skill_md().to_string())),
        Some(file) => skill_file_text(skill, &shown, file).map(SkillsAnswer::Text),
    }
}

/// What a refused `provision` action tells the caller: the thing that has to
/// exist before it can do anything, and the read that reports the state either
/// way.
const PROVISION_NOT_DECLARED: &str = "No domain you can see declares a '## Provisioning' section in its MANIFEST or holds a skill engram, so there is nothing to allow, deny, take, skip or reconcile. Add a '## Provisioning' section to a domain's MANIFEST or write a skill engram first; provision with action status reports the current state either way.";

/// The MIME type every shipped skill is served with, as a resource and in the
/// `skills` tool's full read: a `SKILL.md` is plain markdown.
const SKILL_MIME_TYPE: &str = "text/markdown";

/// The built-in a pre-0.38 uri `skill://<name>/SKILL.md` names, any of the
/// seven (`crystalline-intelligence` included). Answers until 0.39.0; an
/// exact match against [`legacy_built_in_skill_uri`], so no other spelling
/// reaches it.
// Remove in 0.39.0.
fn legacy_skill_for_uri(uri: &str) -> Option<&'static crystalline_core::SkillAsset> {
    SKILL_ASSETS
        .iter()
        .find(|asset| legacy_built_in_skill_uri(asset.name) == uri)
}

/// Whether `uri` names a built-in: the legacy alias, or a `skill://` uri
/// whose prefix is `builtin`. The only uris `read_resource` exempts from
/// `agent_read_refusal`: a built-in is static public copy, a domain skill is
/// domain content.
fn is_built_in_skill_uri(uri: &str) -> bool {
    legacy_skill_for_uri(uri).is_some()
        || parse_skill_uri(uri).is_some_and(|(prefix, _, _)| prefix == BUILT_IN_SKILL_PREFIX)
}

/// Every built-in skill resource uri, comma separated, for the same reason.
fn skill_uris() -> String {
    built_in_skills()
        .iter()
        .map(ServedSkill::uri)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The RFC 6570 template every attachment is addressed by. `{+path}` is the
/// reserved expansion, so a nested path keeps its separators: an attachment two
/// folders deep is one uri, not one segment.
const ATTACHMENT_URI_TEMPLATE: &str = "crystalline://{domain}/assets/{+path}";

/// The template's programmatic name, and what a client shows beside it.
const ATTACHMENT_TEMPLATE_NAME: &str = "attachment";

/// What the template is for, in the words a model reads before deciding to
/// fetch one.
const ATTACHMENT_TEMPLATE_DESCRIPTION: &str = "A file attachment in a domain, added by a person in the web UI or by an agent with write_engram and a path under assets/: read it here when an engram's resource links or an evolve finding point at it.";

/// The template every Reflection file is addressed by, the reserved
/// expansion again so a nested path keeps its separators.
const REFLECTION_ASSET_URI_TEMPLATE: &str = "crystalline://{domain}/reflections/assets/{+path}";

/// Its programmatic name.
const REFLECTION_ASSET_TEMPLATE_NAME: &str = "reflection_file";

/// What it is for, in the words a model reads before fetching one.
const REFLECTION_ASSET_TEMPLATE_DESCRIPTION: &str = "A file in a domain's Reflection (reflections/assets/), added by a person or by an agent with write_reflection write_asset, an image or a document a reflection shows: read it here when read_reflection's resource links or a reflect item point at it. Needs read access to that Reflection; engram access plays no part.";

/// Whether the whole skill-serving surface (the `skills` tool, the `skill://`
/// resources and the two prompts) is hidden.
///
/// The three rows are exactly the setting's value set:
///
/// - `true`: never hidden.
/// - `false`: always hidden.
/// - `auto`: served, unless the harness that spawned this process has its
///   session hook installed **and** its onboarding verified.
///
/// Both inputs are fixed before this server exists, which is what makes the
/// gate legal on a listing at all. `skills_serve` is the effective setting
/// snapshotted at engine construction ([`Engine::skills_serve`]);
/// `gate` is [`McpServer::with_harness_gate`], resolved by
/// the `crystalline mcp` process from its own `--harness` argument plus this
/// machine's install receipt before the session starts.
///
/// **`auto` used to consult the connecting client**, hiding the surface from a
/// stdio client this machine's install receipt knew as an onboarded harness by
/// its `initialize` name. That is SEP-2567's first prohibition - a list
/// endpoint "MUST NOT vary per-connection" - so the client's identity is gone
/// from here. What replaces it is the same fact learned from the deployment
/// instead of from the wire: the harness that spawned this process already has
/// the six managed skills on disk and is onboarded by its own session hook, so
/// serving them again spends the tokens twice.
///
/// **A hook in the receipt is not enough.** The surface is hidden only when
/// the harness's onboarding is verified too: until a live check confirmed that
/// the harness loads the shipped skills as files, hiding them could leave it
/// with no way to reach them. A hook that is installed but unverified still
/// shrinks the instructions (see [`instructions_variant`]); it never hides
/// the surface.
///
/// **Nor is a verified hook when the skills come over MCP.** A harness whose
/// gate reads [`crystalline_core::SkillDelivery::Mcp`] has no skill files on
/// disk, so it keeps the `skills` tool, the built-in resources and prompts
/// and a full `skills/list`. An absent delivery hides as files do, so every
/// case that was hidden before the delivery existed stays hidden.
///
/// An HTTP session never sets the gate: one daemon serves every HTTP client,
/// a remote client never ran `crystalline install` here, and a remote client
/// is exactly who the served surface exists for.
///
/// Hidden means hidden, not disabled: the lists come back empty while the
/// tool, the resources and the prompts all keep answering a direct call.
/// Read-only mode is not part of it either: reading a skill is a read.
pub(crate) fn hidden_skills_surface(skills_serve: SkillsServe, gate: &HarnessGate) -> bool {
    match skills_serve {
        SkillsServe::Always => false,
        SkillsServe::Never => true,
        SkillsServe::Auto => {
            gate.hook_installed
                && gate.onboarding_verified
                && gate.skill_delivery != Some(crystalline_core::SkillDelivery::Mcp)
        }
    }
}

/// What one `resolve_conflict` resolution keeps: `mine` or `theirs` by name,
/// or `merged` with the caller's content. Invalid params for `merged` without
/// content and for any other word.
fn resolution_parts<'a>(
    resolution: &str,
    content: Option<&'a str>,
) -> Result<(Option<&'static str>, Option<&'a [u8]>), ErrorData> {
    match resolution {
        RESOLUTION_MINE => Ok((Some(RESOLUTION_MINE), None)),
        RESOLUTION_THEIRS => Ok((Some(RESOLUTION_THEIRS), None)),
        RESOLUTION_MERGED => match content {
            Some(content) => Ok((None, Some(content.as_bytes()))),
            None => Err(ErrorData::invalid_params(
                format!("resolve_conflict requires content when resolution is {RESOLUTION_MERGED}"),
                None,
            )),
        },
        other => Err(ErrorData::invalid_params(
            format!(
                "resolve_conflict resolution must be {RESOLUTION_MINE}, {RESOLUTION_THEIRS} or {RESOLUTION_MERGED}, got '{other}'"
            ),
            None,
        )),
    }
}

/// Which `instructions` block this server hands out on arrival.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstructionsVariant {
    /// The whole routing block.
    Full,
    /// The header plus the pointer that says the session hook has already
    /// delivered the block ([`crystalline_core::render_minimal_instructions`]).
    Minimal,
    /// The header plus the pointer that asks the agent to fetch the block when
    /// it is not already in its context
    /// ([`crystalline_core::prompt::render_conditional_minimal_instructions`]).
    Conditional,
}

/// Which `instructions` block this server hands out: the short ones only
/// under `auto`, and only when the harness that spawned this process has its
/// session hook installed. A verified harness gets [`InstructionsVariant::Minimal`]
/// (its hook is known to have delivered the full block); a hook that is
/// installed but unverified gets [`InstructionsVariant::Conditional`], which
/// does not claim what nobody has checked.
///
/// The same two inputs as [`hidden_skills_surface`], deliberately: the surface
/// and the instructions used to diverge (the surface keyed on the client's
/// name, then stopped), and one input for both is what makes the two eras
/// converge rather than split - a legacy peer reading `initialize` and a
/// modern peer reading `server/discover` are told the same thing. Under
/// `auto` the surface is hidden exactly when the variant is `Minimal`.
///
/// `skills.serve = false` deliberately does not shrink the instructions. That
/// setting gates serving skills, not onboarding: an operator who turns the
/// skill surface off still wants a connecting agent to learn which domains
/// exist.
fn instructions_variant(skills_serve: SkillsServe, gate: HarnessGate) -> InstructionsVariant {
    if skills_serve != SkillsServe::Auto || !gate.hook_installed {
        InstructionsVariant::Full
    } else if gate.onboarding_verified {
        InstructionsVariant::Minimal
    } else {
        InstructionsVariant::Conditional
    }
}

/// Whether collaboration tool `name` is hidden, given the engine's `read_only`
/// state and its live `github.enabled` setting. Not meaningful for a non-collab
/// tool name; callers check [`is_write_tool`] separately for those.
///
/// The net matrix, and the two gates compose rather than override:
///
/// - `github.enabled` off hides all six gated tools whatever the mode is, and
///   never hides `configure`, which is the only way to turn them on.
/// - read-only additionally hides the [`COLLAB_WRITE_TOOLS`] set, so a
///   read-only instance with collaboration on lists `update_domain` and
///   `origin_status` and nothing else of the seven.
///
/// # Invariance is per instant, not per process
///
/// SEP-2567 says a tool list "MUST NOT vary per-connection or as a side effect
/// of other requests on the connection". `github.enabled` is read live here,
/// the same way [`refused_collab_tool`] reads it, so a `configure` call does
/// move this list - and that is the deliberate reading of the rule taken on
/// 2026-08-21: what may not vary is the answer two clients get at the same
/// moment, and this gate reads one shared setting, so it never does. A list
/// that may "change over time" is the same sentence's first clause; what it
/// owes is an announcement, which `Engine::configure` sends to every open
/// subscription - from whichever surface wrote the setting, the tool, the
/// control socket or the REST API (see [`crate::subscribers`]).
///
/// `read_only` is the gate that genuinely cannot move: `Engine::with_read_only`
/// (`crates/engine/src/engine/mod.rs:2172-2175`) takes `self` by value at
/// construction and the engine is shared behind an `Arc`, so no request can
/// reach it.
///
/// Hidden means hidden, not disabled. Every route stays registered and
/// [`refused_collab_tool`] still answers a direct call with the message naming
/// the setting, so a client holding a stale list is taught rather than told
/// "no such tool".
fn hidden_collab_tool(name: &str, read_only: bool, github_enabled: bool) -> bool {
    refused_collab_tool(name, github_enabled) || (read_only && COLLAB_WRITE_TOOLS.contains(&name))
}

/// Whether collaboration tool `name` refuses at call time because
/// `github.enabled` is off. Every collaboration tool but `configure` needs it,
/// and `configure` is deliberately exempt: it is how the setting gets turned
/// on.
///
/// [`hidden_collab_tool`] is built on this predicate rather than beside it, so
/// the listing and the refusal can never disagree about which tools the
/// setting governs: whatever is withheld from the list is exactly what refuses
/// when it is called anyway.
///
/// The refusal itself is [`RemoteError::NotEnabled`]'s message, which names
/// the setting and both ways to change it. The engine keeps its own copy of
/// this guard (`crates/engine/src/engine/origins.rs`, repeated per verb) for
/// the REST and CLI surfaces; this one exists so the MCP caller reads the
/// reason as tool output rather than as a JSON-RPC error the client renders
/// opaquely.
fn refused_collab_tool(name: &str, github_enabled: bool) -> bool {
    !github_enabled && name != "configure"
}

use crystalline_core::config::{ResponseFormat, SkillsServe};
use crystalline_core::served_skill::{
    BUILT_IN_SKILL_PREFIX, ServedSkill, built_in_skills, legacy_built_in_skill_uri,
    parse_skill_dir_uri, parse_skill_uri,
};

use crate::DiscardTarget;
use crate::ReflectionCaller;
use crate::collab::session::AgentPeer;
use crate::domain_view::DomainView;
use crate::engine::{
    ACTOR_MAX_CHARS, AGENT_DECIDES_NOTHING, ConfigureAction, Engine, EngineError, LiveWriteTarget,
    ManifestTarget, OVERLAY_NEEDS_IDENTITY, ProvisionAction, ReflectionSearch,
    SEARCH_DEFAULT_LIMIT, ShareActor, WriteBlock, sanitize_actor,
};
/// The two facts the `crystalline mcp` process resolved about its harness,
/// re-exported here because [`McpServer::with_harness_gate`] takes one.
pub use crate::instance::HarnessGate;
use crate::mcp_skills::{
    directory_listing, display_names, index_row, listable, listed_skills, not_a_skill_directory,
    refused_while_off, resolve_skill, servable, skill_cache_scope, skill_contents, skill_file_text,
    skills_extension_on, unknown_skill,
};
use crate::params::*;
use crate::scope::Scope;
use crate::similar::SimilarProbe;
use crate::subscribers::{SkillAudience, SkillReader};
use crystalline_engine::manager_write;

/// reflect's arguments as the MCP tool takes them: [`ReflectParams`], with a
/// key it does not take refused instead of ignored. An agent that sent
/// write_reflection's settle arguments to reflect got the queue back and
/// believed it had settled. Only this tool's own arguments are checked
/// here, after rmcp hands them over (`_meta` travels beside them, and a
/// `_`-prefixed key is left to the protocol); the schema is
/// [`ReflectParams`]'s, unchanged, so a client that validates arguments
/// itself still reaches this refusal and its words. Route, control socket
/// and remote callers deserialize [`ReflectParams`] as before.
struct ReflectArgs(ReflectParams);

impl<'de> serde::Deserialize<'de> for ReflectArgs {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let args = serde_json::Map::<String, Value>::deserialize(deserializer)?;
        let known = reflect_keys();
        let mut unknown: Vec<&str> = args
            .keys()
            .map(String::as_str)
            .filter(|key| !key.starts_with('_') && !known.iter().any(|k| k == key))
            .collect();
        unknown.sort_unstable();
        if !unknown.is_empty() {
            let named: Vec<String> = unknown.iter().map(|key| format!("`{key}`")).collect();
            return Err(D::Error::custom(format!(
                "reflect does not take {}: it only returns the queue and changes nothing. To settle feedback items, call write_reflection with action settle, sections and outcome.",
                named.join(", ")
            )));
        }
        serde_json::from_value(Value::Object(args))
            .map(ReflectArgs)
            .map_err(D::Error::custom)
    }
}

/// Every key [`ReflectParams`] reads, `skip_unavailable` included (kept out
/// of the schema, still taken): it serializes them all once the flag is set
/// and `stale` holds a value. A test holds the list against the schema's
/// properties.
fn reflect_keys() -> Vec<String> {
    match serde_json::to_value(ReflectParams {
        skip_unavailable: true,
        stale: Some(false),
        ..ReflectParams::default()
    }) {
        Ok(Value::Object(map)) => map.into_iter().map(|(key, _)| key).collect(),
        _ => Vec::new(),
    }
}

impl rmcp::schemars::JsonSchema for ReflectArgs {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        ReflectParams::schema_name()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        ReflectParams::schema_id()
    }

    fn inline_schema() -> bool {
        ReflectParams::inline_schema()
    }

    fn json_schema(generator: &mut rmcp::schemars::SchemaGenerator) -> rmcp::schemars::Schema {
        ReflectParams::json_schema(generator)
    }
}

/// rmcp's `subscriptions/listen` sink as the engine's registry sees it.
#[derive(Debug)]
struct RmcpListSink(rmcp::service::SubscriptionSink);

impl RmcpListSink {
    /// How a send went, in the registry's terms.
    fn delivery(
        sent: Result<(), rmcp::service::SubscriptionSendError>,
    ) -> crate::subscribers::SinkDelivery {
        use crate::subscribers::SinkDelivery;
        use rmcp::service::SubscriptionSendError;
        match sent {
            Ok(()) => SinkDelivery::Delivered,
            Err(SubscriptionSendError::SubscriptionClosed) => SinkDelivery::Closed,
            Err(SubscriptionSendError::NotificationNotAccepted(_)) => SinkDelivery::NotAccepted,
            Err(e) => SinkDelivery::Failed(e.to_string()),
        }
    }
}

#[async_trait::async_trait]
impl crate::subscribers::ToolListSink for RmcpListSink {
    async fn notify_tool_list_changed(&self) -> crate::subscribers::SinkDelivery {
        Self::delivery(self.0.notify_tool_list_changed().await)
    }

    async fn notify_resource_list_changed(&self) -> crate::subscribers::SinkDelivery {
        Self::delivery(self.0.notify_resource_list_changed().await)
    }
}

/// The connected client's identity in the OKF agent form `name/version`, read
/// from the initialize handshake rmcp keeps on the peer.
///
/// The peer is per connection and the request context carries it into every
/// tool call, so a write records who actually asked for it even when several
/// HTTP sessions share one engine. `None` when the client gave no usable
/// name; [`Engine::actor`] then falls back. A version of `0.0.0` (rmcp's
/// stand-in for a client that sent none) is dropped rather than recorded.
///
/// `None` too for the name of the linked rmcp in its own version, which rmcp
/// fills in for a stateless request without `clientInfo`: no client gave it.
/// The one client this leaves unnamed by mistake is one built with the same
/// rmcp version that never set its own name.
fn client_actor(ctx: &RequestContext<RoleServer>) -> Option<String> {
    // The modern era first: with no handshake there is no peer info to read.
    // Since rmcp 3.14.0 a stateless HTTP request's synthesized peer info takes
    // its `clientInfo` from this same `_meta` (rmcp's own name when the request
    // has none), so the fallback below now answers the same; the order still
    // matters for a server object built outside the HTTP transport, where no
    // peer info is synthesized from `_meta` at all.
    //
    // **Reading `clientInfo` here is what the specification intends it for and
    // is not the thing it forbids.** The SHOULD NOT on `clientInfo` is about
    // changing *behaviour* on the client's self-reported identity: which tools
    // it is listed, what instructions it is handed. Recording who wrote an
    // engram is provenance, and the same page names "display, logging, and
    // debugging" as the intended uses.
    let from_meta = ctx.meta.client_info();
    let info = match from_meta.as_ref() {
        Some(info) => info,
        None => &ctx.peer.peer_info()?.client_info,
    };
    let name = info.name.trim();
    if name.is_empty() {
        return None;
    }
    let version = info.version.trim();
    let library = Implementation::from_build_env();
    if name == library.name && version == library.version {
        return None;
    }
    if version.is_empty() || version == "0.0.0" {
        return Some(name.to_string());
    }
    Some(format!("{name}/{version}"))
}

/// The account this call authenticated as, or `None` when nobody did.
///
/// The door does the resolving: with `auth.mcp` on, [`crate::mcp_gate::McpGate`]
/// turns the `Authorization` header into an account before the transport sees
/// the request and leaves it in the request's extensions. rmcp copies the
/// remaining `http::request::Parts` into every tool call's `ctx.extensions`
/// (3.2.0 `transport/streamable_http_server/tower.rs`, four injection sites:
/// `:1219` stateless negotiated, `:1775` session POST, `:1855` session
/// creation, `:1974` stateless POST), so the identity is readable here with no
/// second lookup, no per-connection state of our own and no second channel that
/// could disagree with the gate.
///
/// **What makes it trustworthy is the gate, not this read.** A request bearing
/// a session id is checked against the identity that opened that session before
/// it is routed, so an account cannot arrive on somebody else's session state;
/// a session-less request carries its own credential and is resolved on its
/// own. Nothing a client sends is read here - the extension is inserted
/// server-side or not at all - so an identity cannot be forged by a caller.
///
/// `None` in exactly two cases, both of which keep their legacy actor: stdio,
/// where there are no HTTP parts at all, and auth-off HTTP, where the gate is a
/// pass-through and inserts nothing.
pub(crate) fn mcp_account(ctx: &RequestContext<RoleServer>) -> Option<String> {
    mcp_identity(ctx).map(|identity| identity.name)
}

/// The whole identity the gate resolved, name and instance role together.
///
/// [`mcp_account`] wants only the name; an authorization decision wants the
/// role beside it, and the gate already read both out of the same row (see
/// [`crate::mcp_gate::McpIdentity`]), so taking them from one place is what
/// keeps the two from ever disagreeing.
fn mcp_identity(ctx: &RequestContext<RoleServer>) -> Option<crate::mcp_gate::McpIdentity> {
    let parts = ctx.extensions.get::<axum::http::request::Parts>()?;
    parts
        .extensions
        .get::<crate::mcp_gate::McpIdentity>()
        .cloned()
}

/// The agent of the loops the gate resolved for this request
/// ([`crate::mcp_gate::McpAgent`]), as its scope before any loop binding.
/// `None` for anybody else, and always on stdio.
fn mcp_agent(ctx: &RequestContext<RoleServer>) -> Option<Scope> {
    let parts = ctx.extensions.get::<axum::http::request::Parts>()?;
    parts
        .extensions
        .get::<crate::mcp_gate::McpAgent>()
        .map(|agent| agent.scope.clone())
}

/// The text of the request header `name`, trimmed, when it has any.
fn header_text(ctx: &RequestContext<RoleServer>, name: &str) -> Option<String> {
    ctx.extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.headers.get(name))
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The live loop leases of a request's caller, read once per call
/// ([`McpServer::leases_of`]); `None` when they could not be read.
type Leases = Option<Vec<(crystalline_core::automation::Loop, String)>>;

/// The loop whose live lease let an agent's loop work through
/// ([`McpServer::agent_work`]), put into the request's extensions by
/// `call_tool`: the lease its write is noted in, from the same lease snapshot
/// the gate decided on. Never read from the client.
#[derive(Debug, Clone, Copy)]
struct AdmittedLoop(crystalline_core::automation::Loop);

/// Where an agent's call stands with its run, decided per call
/// ([`McpServer::agent_call`]).
enum AgentCall {
    /// Not an agent of the loops: nothing here applies.
    NotAnAgent,
    /// The session's binding is refused, with the sentence why.
    Refused(String),
    /// The agent holds no live lease of its bound loop.
    Outside(String),
    /// The agent holds a live lease of its bound loop.
    Inside(String),
}

/// What stands in for the client half when a client declared no usable name.
///
/// The composed actor is always two halves, so a bare account name never
/// reaches `generated.by`: `ada` alone reads as "a client calling itself ada",
/// and drops the one fact this composition exists to record - that an agent,
/// not the person, did the writing.
const UNKNOWN_CLIENT: &str = "agent";

/// The join, and the cost of it in kept characters once the engine has folded
/// its spaces into hyphens: `-for-`. [`ACTOR_JOIN_WORD`] is the same word as
/// [`without_the_join`] has to recognize it, once the fold has made it a
/// hyphen-separated segment of its own.
const ACTOR_JOIN: &str = " for ";
const ACTOR_JOIN_CHARS: usize = 5;
const ACTOR_JOIN_WORD: &str = "for";

/// The client half with any join in it taken out, so the composed shape is
/// something only this server can produce.
///
/// [`sanitize_actor`] has already folded whitespace into hyphens by the time
/// this runs, so a client naming itself `x for ada` arrives here as
/// `x-for-ada` - byte-identical to what an authenticated ada session composes,
/// on an instance where nobody authenticated at all. An account name cannot
/// contain whitespace (the auth store's `normalize_account_name` refuses it), so the
/// join is the only way that shape arises honestly, and this is what keeps it
/// that way. A client that genuinely has `for` as a hyphen-separated word in
/// its name loses that word and keeps the rest.
///
/// **Structural rather than textual, because a text substitution can be
/// layered around.** Deleting the `-for-` runs one pass at a time leaves the
/// runs that pass created: `x-for-for-ada` has two overlapping joins, a single
/// non-overlapping left-to-right pass consumes the first and re-joins its
/// neighbours, and `x-for-ada` comes out the other side - the very bytes the
/// deletion exists to prevent. So the half is taken apart on its separator
/// instead: every segment that is the join word is dropped, empty runs
/// collapse with them, and what is rejoined cannot contain `-for-` at any
/// position or multiplicity, because a `-` in the result is only ever a
/// separator this function put there between two segments that are not the
/// word.
///
/// The comparison is ASCII case-insensitive even though `sanitize_actor` does
/// not lowercase and the server's own join is always lowercase, so `x-FOR-ada`
/// is not literally the composed bytes. Provenance gets read by people, and a
/// reader scanning for who a write was made for does not spell-check the case;
/// dropping it costs a client the word `for` in some capitalization and buys
/// the field a rule with no near misses in it.
fn without_the_join(sanitized_client: &str) -> String {
    sanitized_client
        .split('-')
        .filter(|segment| !segment.is_empty() && !segment.eq_ignore_ascii_case(ACTOR_JOIN_WORD))
        .collect::<Vec<_>>()
        .join("-")
}

/// The longest client half a presence label carries, in characters.
///
/// `clientInfo.name` is client-supplied and unbounded, and this label is
/// broadcast to every browser in the room and read back in every agent's
/// `present`. A chip is a chip: a name past this is a client saying more about
/// itself than a participant strip is for.
const AGENT_LABEL_CLIENT_CHARS: usize = 60;

/// The client half as a person reads it, rather than as provenance spells it.
///
/// [`sanitize_actor`] folds whitespace into hyphens because `generated.by` is
/// a token; a chip in a strip is a name, so the spaces stay and only what
/// cannot be drawn goes. `None` when nothing legible is left.
///
/// A cut at [`AGENT_LABEL_CLIENT_CHARS`] carries a trailing `...`, so a
/// truncated name reads as truncated rather than as the whole of what the
/// client reported.
fn display_client(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut gap = false;
    let mut truncated = false;
    for c in raw.trim().chars() {
        if out.chars().count() >= AGENT_LABEL_CLIENT_CHARS {
            truncated = true;
            break;
        }
        if c.is_whitespace() {
            gap = !out.is_empty();
            continue;
        }
        if c.is_control() {
            continue;
        }
        if gap {
            out.push(' ');
            gap = false;
        }
        out.push(c);
    }
    if truncated {
        out.push_str("...");
    }
    (!out.is_empty()).then_some(out)
}

/// How this call shows up in the participant strip of a room it works in.
///
/// **Display, and display only.** What a write RECORDS is
/// [`compose_actor`]'s hyphenated OKF token and is untouched by this; what a
/// person SEES beside their own name while an agent is in their document is
/// this, and the two are built from the same two halves so they can never
/// name different agents. The name leads because that is who the work is
/// being done for, and the harness follows it in the parenthesis because a
/// person watching two agents work needs to tell them apart.
///
/// `None` when no ACCOUNT is known, whatever the client calls itself: see
/// [`presence_label`].
///
/// Over plain values - the account the door resolved, the client half as
/// reported, the scope - so an rmcp call and a remote `tool` call, whose
/// client half the connected machine forwarded, draw the same chip. Read
/// through [`Caller::peer`].
fn peer_for(
    account: Option<String>,
    client: Option<&str>,
    scope: &crate::scope::Scope,
) -> Option<AgentPeer> {
    presence_label(
        presence_identity(account, scope),
        client.and_then(display_client),
    )
}

/// The word a local agent is drawn under, where the only person who can be
/// reading the strip is the person it is working for.
const PRESENCE_SELF: &str = "you";

/// Who a chip is for and what it is called: the account presence is KEYED by,
/// and the name a person READS.
///
/// The two are one string almost always, and the case where they part is the
/// machine owner's own session. A local stdio agent has no gate to resolve an
/// account, so the identity it acts with is
/// [`crate::engine::OWNER_IDENTITY_NAME`] - the name that session's drafts are
/// filed under, which is the right key and the wrong word. Drawn as it stands
/// it tells the owner that somebody called `owner` is in their document, and
/// that somebody is themselves; [`PRESENCE_SELF`] is what it is instead, with
/// the harness still following so two agents of one person are told apart.
///
/// **Decided here, where the two sources are still apart.** An account the
/// gate resolved that happens to be named `owner` is a remote person like any
/// other and keeps their own name in everybody's strip: only the absence of a
/// gate, on a session acting unrestricted, is you. Keying presence by the
/// account either way is what keeps a slot stable across the substitution -
/// the strip's key is who the work is filed under, never what it is captioned.
fn presence_identity(
    gate_account: Option<String>,
    scope: &crate::scope::Scope,
) -> Option<(String, String)> {
    match gate_account {
        Some(account) => Some((account.clone(), account)),
        None => match scope {
            crate::scope::Scope::Unrestricted => Some((
                crate::engine::OWNER_IDENTITY_NAME.to_string(),
                PRESENCE_SELF.to_string(),
            )),
            other => crate::scope::overlay_actor(other).map(|actor| (actor.clone(), actor)),
        },
    }
}

/// The two halves composed, and the rule about which of them may lead.
///
/// **The identity is what makes a chip worth drawing, so without one there is
/// no chip.** A name in somebody's participant strip says "this is who is in
/// your document", and on an instance with MCP authentication off the client
/// half is whatever an unauthenticated caller typed into its handshake - so a
/// label led by it would let anybody put any name beside a person's own. The
/// harness may only ever follow a name the server resolved
/// ([`presence_identity`]).
///
/// That name alone is a complete answer: an agent whose client sent no usable
/// name is "<name> (agent)", which says the true thing and says who it is for.
fn presence_label(identity: Option<(String, String)>, client: Option<String>) -> Option<AgentPeer> {
    let (account, shown) = identity?;
    let label = match client {
        Some(client) => format!("{shown} (agent: {client})"),
        None => format!("{shown} (agent)"),
    };
    Some(AgentPeer { account, label })
}

/// The actor a write records: the client that asked, and - when the call
/// authenticated - the account it asked on behalf of, as `"<client> for
/// <account>"`.
///
/// An agent is not a person, and with the gate on both halves are known: the
/// harness that made the call ([`client_actor`]) and the human whose token
/// opened the session ([`mcp_account`]). Recording only the first would leave
/// an audit of who taught this instance what stopping at "some agent";
/// recording only the second would lose which tool did the writing. So both are
/// kept, in one line, in the one field OKF has for it.
///
/// **Each half is sanitized on its own and the composition happens after**,
/// which is the whole of the integrity here. [`Engine::actor`] sanitizes
/// whatever it is handed and stops at [`ACTOR_MAX_CHARS`] kept characters;
/// `clientInfo.name` and `.version` are client-supplied and unbounded, so
/// composing first and sanitizing once would let a long enough client name
/// spend the entire budget and truncate the half the server asserts off the
/// end - silently, with the write still succeeding. Here the account is
/// measured first and the client half is budgeted against what is left, so the
/// account always lands whole; the second pass the engine makes over the
/// composition is then idempotent apart from folding the join's spaces into
/// hyphens.
///
/// So on disk: `claude-code/2.0-for-ada`. The word `for` is what survives the
/// fold as the join, which is why the composition reads as a phrase rather
/// than as punctuation, and [`without_the_join`] is what keeps a client from
/// writing that phrase itself.
///
/// `None` only when neither half is known, which is [`Engine::actor`]'s
/// fallback case and behaves exactly as it did before.
///
/// Over plain values, so a caller with no request context - a remote `tool`
/// call, whose client half the connected machine forwarded - composes exactly
/// the same way. Read through [`Caller::actor`].
pub(crate) fn compose_actor(account: Option<&str>, client: Option<&str>) -> Option<String> {
    let account = account
        .map(sanitize_actor)
        .filter(|account| !account.is_empty());
    let client = client
        .map(|client| without_the_join(&sanitize_actor(client)))
        .filter(|client| !client.is_empty());
    let Some(account) = account else {
        // Nobody authenticated: the client alone, exactly as before, minus a
        // join it was never entitled to write.
        return client;
    };
    // What is left for the client half once the account and the join are
    // spoken for. A pathological account name can leave nothing, and then the
    // account is the whole of it: the half a caller cannot choose is the half
    // that survives.
    let budget = ACTOR_MAX_CHARS.saturating_sub(account.chars().count() + ACTOR_JOIN_CHARS);
    if budget == 0 {
        return Some(account);
    }
    let client = client.unwrap_or_else(|| UNKNOWN_CLIENT.to_string());
    let client: String = client.chars().take(budget).collect();
    let client = client.trim_end_matches('-');
    if client.is_empty() {
        // A budget too small to hold anything of the client at all. The
        // account alone rather than a bare `for-ada`, which is neither half.
        return Some(account);
    }
    Some(format!("{client}{ACTOR_JOIN}{account}"))
}

/// Which transport a server instance serves, the one distinction the `auto`
/// value of `skills.serve` turns on.
///
/// A stdio connection is by construction same-machine: the client is a process
/// this machine's harness started, so this machine's install receipt is
/// authoritative about what that client already has on disk. An HTTP session
/// says nothing of the kind, so it is never suppressed - a remote client is
/// exactly the case the served skill surface exists for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Served over stdio: the `crystalline mcp` bridge, its daemon relay and
    /// the embedded in-process stack.
    Stdio,
    /// Served over the streamable HTTP transport.
    Http,
}

/// The MCP server for one connection: one tool router over one shared engine.
/// Cheap to clone; every serving path builds one per connection (the daemon
/// per accepted `mcp` socket, the HTTP transport per session, the stdio bridge
/// once for its single session).
///
/// **Nothing about the connecting client is read any more.** The
/// install-receipt match used to live here as an `AtomicBool` set from the
/// client's own `initialize` name, which is the per-connection variation
/// SEP-2567 forbids. What is here instead was decided before the connection
/// existed: see `McpServer::gate`.
/// The draft joins one MCP server object opened, and the thing that ends them.
///
/// **A join belongs to a HOLDER, never to an account** (see [`crate::join`]),
/// and this object is the ending of one KIND of holder: a stdio process, one
/// connection on the daemon's own socket, or one legacy `Mcp-Session-Id`
/// session. Each of those is one `McpServer` for its whole life, so its last
/// clone going away is that holder ending and `Drop` ends its joins.
///
/// **A modern-era peer on streamable HTTP is not one of them**, and that is
/// the case this type has to get right rather than the cases it serves. Those
/// requests route statelessly: rmcp builds a fresh service per POST
/// (`daemon.rs`'s table of the five `get_service()` sites), so this object
/// would live for one call and its `Drop` would run at the end of the very
/// request that opened the join. So only keys whose holder
/// [`crate::join::Holder::ends_with_its_holder`] are remembered here at all;
/// a token identity's join is ended by idleness in the registry instead, and
/// nothing on the request path ends it.
///
/// What is NOT kept here is the set of joins the caller is inside. That is
/// read from the registry per call ([`crate::join::Joins::held_by`]), for the
/// same reason: a stateless peer's second request is a different object, and
/// anything remembered in this one it would have forgotten.
struct SessionJoins {
    registry: Arc<crate::join::Joins>,
    /// `(key, account, holder)` for every join this object opened whose
    /// holder ends when this object does. The holder rides along with each
    /// entry, rather than being assumed constant for the object, so `close`
    /// is always asked to end the exact join this object opened - not just
    /// one that happens to name the same account.
    keys: std::sync::Mutex<Vec<(String, String, crate::join::Holder)>>,
}

impl SessionJoins {
    fn new(registry: Arc<crate::join::Joins>) -> SessionJoins {
        SessionJoins {
            registry,
            keys: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Record a key this object was just handed, when this object is what ends
    /// it. De-duplicated, because joining a draft this holder is already
    /// inside answers the key it already holds.
    fn remember(&self, join: &crate::join::Join, key: String) {
        if !join.holder.ends_with_its_server_object() {
            return;
        }
        let mut keys = self.lock();
        if !keys.iter().any(|(held, ..)| held == &key) {
            keys.push((key, join.account.clone(), join.holder.clone()));
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(String, String, crate::join::Holder)>> {
        self.keys.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// This holder has ended, so the drafts it was working inside are drafts it is
/// no longer inside. Empty for a stateless peer, by construction: nothing was
/// remembered for it.
impl Drop for SessionJoins {
    fn drop(&mut self) {
        for (key, account, holder) in self.lock().iter() {
            self.registry.close(key, account, holder);
        }
    }
}

/// Who a verb acts for, as plain values: what an rmcp request context says
/// about its caller, or what a remote `tool` call says about the agent a
/// connected machine forwarded. Every verb core takes one, so the two doors
/// run the same gate, record the same actor, draw the same chip in a room and
/// hold a draft under the same holder.
#[derive(Clone)]
pub(crate) struct Caller {
    /// The scope every engine call runs under.
    pub(crate) scope: Scope,
    /// The account the door resolved, `None` on stdio and the open tier.
    pub(crate) account: Option<String>,
    /// The client half as reported: `clientInfo` over MCP, the forwarded
    /// `agent.client` (or [`crate::remote_ctl::REMOTE_CLIENT`]) remotely.
    /// Sanitized where it is used, never here.
    pub(crate) client: Option<String>,
    /// Who a draft join of this call belongs to; `None` when the call has no
    /// account to bind a join to.
    pub(crate) holder: Option<crate::join::Holder>,
    /// Where this caller opens a page.
    pub(crate) base: crate::web_url::WebBase,
    /// The loop whose run this call belongs to: for an agent's loop work the
    /// one the gate admitted it for ([`AdmittedLoop`]), else the loop the
    /// session is bound to (the run-loop header), `None` when it names none.
    /// A run's write is noted only in that loop's lease.
    pub(crate) run_loop: Option<crystalline_core::automation::Loop>,
}

impl Caller {
    /// The actor a write records ([`compose_actor`]).
    ///
    /// An agent of the loops is named by its key, `agent:<name>`
    /// ([`crate::scope::agent_key`]), read off the scope rather than
    /// `account`: `<client>-for-agent:<name>`. A person's half is the login,
    /// and no login may start with `agent:`, so an agent's writes never read
    /// as a person's, even after its name is given to a person.
    pub(crate) fn actor(&self) -> Option<String> {
        match &self.scope {
            Scope::Agent { name, .. } => {
                compose_actor(Some(&crate::scope::agent_key(name)), self.client.as_deref())
            }
            _ => compose_actor(self.account.as_deref(), self.client.as_deref()),
        }
    }

    /// The chip a room draws for this call ([`peer_for`]).
    pub(crate) fn peer(&self) -> Option<AgentPeer> {
        peer_for(self.account.clone(), self.client.as_deref(), &self.scope)
    }
}

/// What a verb core decided, before either door renders it.
///
/// No verb core asks anybody anything: a delete or an acknowledgment runs as
/// typed and an overwrite of a live document is refused, for an MCP peer that
/// can elicit, one that cannot and a remote `tool` call alike, so the three
/// run one branch of each verb rather than copies of it.
enum Verdict {
    /// The engine answered: raw JSON, with this caller's page addresses on it.
    Done(Value),
    /// Refused in words the caller must read: a tool error over MCP, an
    /// envelope error remotely.
    Refused(String),
}

/// The `Mcp-Session-Id` a request carried, if any.
///
/// Read off the HTTP parts rmcp injects into the request extensions, the same
/// place [`mcp_identity`] reads the gate's answer from. Carrying a session id
/// is not on its own what makes a request a session - see
/// [`McpServer::holder_of`], which is this function's only caller.
fn session_header(ctx: &RequestContext<RoleServer>) -> Option<String> {
    ctx.extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.headers.get("mcp-session-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Numbers one `McpServer` apart from another on the transports where the
/// server object IS the holder. A daemon serves many stdio-shaped connections
/// at once, so the process id alone would make them one holder and any one of
/// them closing would put the others out of their drafts.
static NEXT_SERVER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The MCP server for one connection: one tool router over one shared engine.
/// Cheap to clone; every serving path builds one per connection (the daemon
/// per accepted `mcp` socket, the HTTP transport per session, the stdio bridge
/// once for its single session).
///
/// **Nothing about the connecting client is read any more.** The
/// install-receipt match used to live here as an `AtomicBool` set from the
/// client's own `initialize` name, which is the per-connection variation
/// SEP-2567 forbids. What is here instead was decided before the connection
/// existed: see `McpServer::gate`.
#[derive(Clone)]
pub struct McpServer {
    engine: Arc<Engine>,
    transport: Transport,
    /// Whether the harness that spawned the serving process has Crystalline's
    /// session hook installed, and whether its onboarding (the hook's routing
    /// block and the shipped skills as files) is verified. See [`HarnessGate`].
    ///
    /// **Resolved before the session starts and constant for this server's
    /// life.** The `crystalline mcp` process reads its own `--harness`
    /// argument (written into the harness's MCP registration by `crystalline
    /// install`), asks this machine's install receipt whether that harness
    /// has session hooks wired and reads the harness's profile flag. Neither
    /// input is the client's identity: one is deployment configuration, the
    /// other is machine state. It is the default gate everywhere it cannot be
    /// known (HTTP, a registration predating the flag, an unrecognized harness
    /// id, a missing receipt), which serves the surface and the full instructions,
    /// the safe direction (an over-served client pays duplicated context, an
    /// under-served one loses onboarding it cannot rediscover).
    gate: HarnessGate,
    /// The drafts this server object joined by presenting a share-link, and
    /// the handle whose last clone ends them. See [`SessionJoins`].
    joins: Arc<SessionJoins>,
    /// This server object's number, which is the holder id on the transports
    /// where the object is the holder. See [`SessionJoins`].
    server: u64,
    /// The legacy sessions this process has minted and not yet ended, so
    /// [`McpServer::holder_of`] can tell a session id this server is actually
    /// serving from one a client simply sent. `None` on every construction
    /// that has no session manager behind it - stdio, the daemon's socket, a
    /// test building a server directly - where no request is a legacy session
    /// anyway.
    sessions: Option<Arc<crate::mcp_gate::SessionOwners>>,
    /// Records the harness's `skills/list` requests in the install receipt
    /// (see [`crate::skills_seen`]). Only the embedded stack of a
    /// `crystalline mcp` process with a known `--harness` sets it; the
    /// daemon never does, since its bridge records on the way in.
    skills_list: Option<Arc<crate::skills_seen::SkillsListRecorder>>,
    /// This session as its forwarded calls name it, and the handle whose
    /// last clone tells the connected servers it ended. See
    /// [`ForwardedSession`]. Only a stdio session forwards calls, so only
    /// it has one.
    forwarded: Option<Arc<ForwardedSession>>,
}

/// One local session as the calls it forwards to connected servers name it
/// (`process:<n>`, never sent as it is: each server gets a salted digest,
/// `crystalline_remote::Connection::session_digest`). When the server
/// object goes, the servers its calls reached are told, so a draft a share
/// link opened for this session ends at once. Best effort: it needs a
/// running runtime, answers nobody and shows no error; a server that is not
/// told ends the join by idleness.
struct ForwardedSession {
    engine: Arc<Engine>,
    session: String,
}

impl Drop for ForwardedSession {
    fn drop(&mut self) {
        let Some(sources) = self.engine.sources() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let session = std::mem::take(&mut self.session);
        runtime.spawn(async move {
            let limit = sources.limits().one_domain;
            sources.end_session(&session, limit).await;
        });
    }
}

impl McpServer {
    /// Build a server around a shared engine for a stdio connection.
    pub fn new(engine: Arc<Engine>) -> McpServer {
        McpServer::with_transport(engine, Transport::Stdio)
    }

    /// Build a server around a shared engine for one HTTP session.
    pub fn new_http(engine: Arc<Engine>) -> McpServer {
        McpServer::with_transport(engine, Transport::Http)
    }

    fn with_transport(engine: Arc<Engine>, transport: Transport) -> McpServer {
        let joins = Arc::new(SessionJoins::new(engine.joins().clone()));
        let server = NEXT_SERVER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let forwarded = (transport == Transport::Stdio).then(|| {
            Arc::new(ForwardedSession {
                engine: engine.clone(),
                session: format!("process:{server}"),
            })
        });
        McpServer {
            engine,
            transport,
            gate: HarnessGate::default(),
            joins,
            server,
            sessions: None,
            skills_list: None,
            forwarded,
        }
    }

    /// Hand this server the map of live legacy sessions, so it can tell one it
    /// is serving from an id a client sent. Called by the streamable-HTTP
    /// service factory, which is the one construction that has a session
    /// manager behind it.
    pub fn with_session_owners(
        mut self,
        sessions: Arc<crate::mcp_gate::SessionOwners>,
    ) -> McpServer {
        self.sessions = Some(sessions);
        self
    }

    /// Which holder this call's joins belong to, and so what ends them.
    ///
    /// Resolved PER CALL rather than stored, because on the streamable-HTTP
    /// transport the server object is not the holder: rmcp builds a fresh one
    /// per stateless POST, and the thing that persists between two of a modern
    /// peer's requests is the identity its token resolved to. Three answers,
    /// one per way of being a caller here:
    ///
    /// * **stdio, and the daemon's own socket, are a process**, numbered per
    ///   server object so a daemon serving several at once keeps them apart.
    ///   Its joins end when the object does, which is when the connection does.
    /// * **a legacy-shaped HTTP request on a session this process minted is
    ///   that session.** The legacy lifecycle: the transport owns the
    ///   session's ending, and the server object built for it goes with it.
    /// * **every other HTTP request is a token identity**, which is what the
    ///   2026-07-28 era has instead of a session. Nothing on that path is an
    ///   ending, so the registry ends those by idleness.
    ///
    /// **Both halves of the session test are load bearing, and the first is
    /// the one that is easy to get wrong.** rmcp decides whether a request is
    /// served by a per-session object from the BODY and never from the session
    /// header, so an era-shaped `tools/call` carrying a session id is routed
    /// statelessly and its server object lives for that one request. Naming it
    /// a session here would put its join on an object that is about to be
    /// dropped, which is exactly the failure the holder exists to close,
    /// reached through a dual-era client or a proxy that echoes the header.
    ///
    /// So the shape is decided by rmcp's own rule, `uses_legacy_lifecycle`
    /// (rmcp 3.4.0 `service.rs:210-215`, reached from
    /// `tower.rs`'s `is_legacy_request`), which this mirrors clause for clause.
    /// It reads TWO things from the request and they are not the same thing:
    ///
    /// 1. **whether the era's required `_meta` keys are present at all** -
    ///    `protocolVersion` and `clientCapabilities`, tested by
    ///    `RequestMetaObject::missing_required_keys`, which checks presence and
    ///    never what revision the first of them names. A request carrying both
    ///    is stateless for rmcp EVEN WHEN it names a pre-era revision, and that
    ///    clause overrules the version.
    /// 2. **the version**, this request's own: from its `_meta` if it has one,
    ///    otherwise the negotiated one. Only consulted when the first clause
    ///    did not already answer.
    ///
    /// Reading the version alone was the bug of the round before this one: a
    /// dual-era harness that holds a legacy session and still attaches its
    /// SEP-2575 client context to later requests sends exactly the request the
    /// two clauses disagree about.
    /// `an_era_meta_call_naming_a_legacy_revision_is_stateless_on_a_minted_session`
    /// is that request on the wire.
    ///
    /// rmcp's third input, an `initialize` body, needs no clause here: a
    /// handshake reaches no tool and so never asks who holds a join.
    ///
    /// The second half of the session test is that the id has to be one this
    /// process is actually serving. An id nothing minted has no session behind
    /// it and no ending to wait for; the gate refuses a claim belonging to
    /// somebody ELSE with a 403, and an unclaimed one it lets through, so this
    /// is where an unclaimed one stops being a holder.
    ///
    /// `None` when the request carries no account at all, which is the
    /// anonymous open tier: a share-link binds to an account, so there is no
    /// join for that caller to hold and the verb refuses in those words. With
    /// MCP authentication off that is EVERY request, so the claim test below is
    /// never reached and no join is ever opened - an instance with no accounts
    /// has no drafts to join either, and the answer falls out of the first line
    /// rather than out of the session rule.
    ///
    /// **rmcp version-bump checklist.** Because this mirrors `uses_legacy_lifecycle`
    /// clause for clause rather than calling into it, an rmcp upgrade never
    /// fails the build over a drift here - it has to be re-checked by hand
    /// every time: re-read both of rmcp's clauses (the `_meta` presence test
    /// and the version comparison) against this function's two branches and
    /// adjust the branches, and the doc comment above, wherever rmcp's shape moved. See the
    /// `SERVED_PROTOCOL_VERSIONS` and `newest_legacy_handshake_version` doc
    /// comments near the top of this file for the sibling places an rmcp bump
    /// touches.
    ///
    /// Last walked at the 3.2.0 -> 3.4.0 bump (2026-09-17): both clauses are
    /// unchanged (`uses_legacy_lifecycle` and `is_legacy_version` are
    /// byte-identical, and so is `is_legacy_request`, which only moved to a
    /// let-chain and a new error alias), `negotiate_protocol_version` is
    /// byte-identical too, and 3.3.0's new `ServerHandler::negotiate_initialize`
    /// is an opt-in helper that restates the default `initialize` body - this
    /// server overrides `initialize` to supply its own downgrade target and does
    /// not call it.
    ///
    /// Walked again at the 3.4.1 -> 3.5.0 bump (2026-09-30): rmcp deleted
    /// `is_legacy_version` and answers the same comparison through the new public
    /// `ProtocolVersion::has_initialize` (`as_str() < "2026-07-28"`), so both
    /// clauses read the same; `negotiate_protocol_version` only renamed its
    /// locals; `is_legacy_request` is unchanged apart from header validation on
    /// the `initialize` branch. `ProtocolVersion::default()` now is `LATEST`
    /// (2026-07-28), so a default test client names the era in `initialize`
    /// and is answered 2025-11-25 with a session, the path rmcp 3.2.0 opened.
    fn holder_of(&self, ctx: &RequestContext<RoleServer>) -> Option<crate::join::Holder> {
        match self.transport {
            Transport::Stdio => Some(crate::join::Holder::Process(self.server)),
            Transport::Http => {
                let account = mcp_account(ctx)?;
                let era_meta = ctx
                    .meta
                    .missing_required_keys(&ProtocolVersion::V_2026_07_28)
                    .is_empty();
                let legacy_shaped = !era_meta
                    && ctx
                        .protocol_version()
                        .is_none_or(|version| version < ProtocolVersion::V_2026_07_28);
                if legacy_shaped
                    && let Some(session) = session_header(ctx)
                    && let Some(owners) = &self.sessions
                    && owners.owner(&session).as_deref() == Some(account.as_str())
                {
                    return Some(crate::join::Holder::McpSession(session));
                }
                Some(crate::join::Holder::Token(account))
            }
        }
    }

    /// The caller of this request, as plain values: the one thing a verb core
    /// reads about who asked.
    fn caller(&self, ctx: &RequestContext<RoleServer>) -> Caller {
        Caller {
            run_loop: match ctx.extensions.get::<AdmittedLoop>() {
                Some(AdmittedLoop(lp)) => Some(*lp),
                None => self.bound_loop(ctx).ok().flatten(),
            },
            scope: self.scope_of(ctx),
            account: mcp_account(ctx),
            client: client_actor(ctx),
            holder: self.holder_of(ctx),
            base: self.web_base(ctx),
        }
    }

    /// Where this caller opens a page.
    ///
    /// The same question [`holder_of`](Self::holder_of) answers about identity,
    /// asked about an address: a stdio client is a process on this machine, so
    /// the daemon's own bind is what it can reach; an HTTP client reached this
    /// server at an origin of its own, and that origin is the only address a
    /// browser on the other side of it can open.
    ///
    /// `Unresolved` when an HTTP call carries no request parts at all, which
    /// is a server object built outside the transport (an in-process duplex).
    /// There is a page, nothing here knows this caller's address for it, and
    /// saying so names the setting that ends the guessing.
    fn web_base(&self, ctx: &RequestContext<RoleServer>) -> crate::web_url::WebBase {
        match self.transport {
            Transport::Stdio => self.engine.local_web_base(),
            Transport::Http => match ctx.extensions.get::<axum::http::request::Parts>() {
                Some(parts) => self.engine.request_web_base(&parts.headers),
                None => crate::web_url::WebBase::Unresolved,
            },
        }
    }

    /// Present a share-link: bind it to this account, open the draft it names
    /// for THIS session, and answer the join the verb routes through.
    ///
    /// Both of the browser's two steps at once (see
    /// [`Engine::open_share_link`]), because an agent that was handed a link
    /// and passed it to a verb has decided both: it means to see the draft and
    /// it means to work in it.
    ///
    /// `holder` is the caller's ([`Caller::holder`]): [`McpServer::holder_of`]
    /// over MCP, the token's account remotely (decision D10).
    async fn enter_draft_for(
        &self,
        scope: &Scope,
        holder: Option<crate::join::Holder>,
        token: &str,
    ) -> std::result::Result<crate::engine::OpenedLink, crate::engine::EngineError> {
        let Some(holder) = holder else {
            return Err(crate::engine::EngineError::Refused(
                "a draft share-link binds to an account, and this session has none: authenticate \
                 before presenting one"
                    .to_string(),
            ));
        };
        let opened = self.engine.open_share_link(token, scope, &holder).await?;
        if let crate::engine::OpenedLink::Joined { key, join } = &opened {
            self.joins.remember(join, key.clone());
        }
        Ok(opened)
    }

    /// Present a link on a WRITE: the join it opened, or the refusal that says
    /// why this caller may read the draft and not write in it.
    ///
    /// The other half of [`crate::engine::OpenedLink`]'s two answers. A read
    /// takes `ReadOnly` as an answer; a write asked to land inside the draft
    /// and cannot, so for it the sentence is the refusal it always was.
    async fn joined_by_holder(
        &self,
        scope: &Scope,
        holder: Option<crate::join::Holder>,
        token: &str,
    ) -> Result<crate::join::Join, ErrorData> {
        match self.enter_draft_for(scope, holder, token).await {
            Ok(crate::engine::OpenedLink::Joined { join, .. }) => Ok(join),
            Ok(crate::engine::OpenedLink::ReadOnly(reason)) => {
                Err(to_error(crate::engine::EngineError::Refused(reason)))
            }
            Err(err) => Err(to_error(err)),
        }
    }

    /// The join this session holds that `identifier` names, or `None`.
    ///
    /// **By the page, never by the domain**, and that is the whole of it. A
    /// session that joined one draft of a domain goes on editing its own
    /// engrams in that domain exactly as before; only a call that named the
    /// shared page is routed into its author's copy. Matching by the domain
    /// instead would bind every write the session made anywhere in that domain
    /// to the one page it was invited into.
    ///
    /// The name is checked against what the GRANT opens
    /// ([`Engine::granted_draft_named`]), which is the draft's own address or
    /// its title - and against the path the join was opened for,
    /// so one of the owner's other drafts answering the same name routes
    /// nothing.
    async fn joined_for_holder(
        &self,
        scope: &Scope,
        holder: Option<&crate::join::Holder>,
        domain: &str,
        identifier: &str,
    ) -> Option<crate::join::Join> {
        let account = crate::scope::overlay_actor(scope)?;
        let holder = holder?;
        // The registry, not a list kept on this object: a stateless peer's
        // second request is a different object, so anything this one
        // remembered it would have forgotten. See [`SessionJoins`].
        let held = self.engine.joins().held_by(&account, holder, domain);
        for join in held {
            let named = self
                .engine
                .granted_draft_named(domain, identifier, Some(&join.owner), scope)
                .await
                .ok()
                .flatten();
            if named.is_some_and(|(_, path, _)| path == join.path) {
                return Some(join);
            }
        }
        None
    }

    /// Record what the harness this process serves already does for itself
    /// (see the field). Set by the two stdio paths from the gate the
    /// `crystalline mcp` process resolved at startup: the embedded stack
    /// directly, the daemon relay from the token the bridge writes on its
    /// handshake line. Never set on the HTTP path.
    pub fn with_harness_gate(mut self, gate: HarnessGate) -> McpServer {
        self.gate = gate;
        self
    }

    /// Record every `skills/list` this server answers with `recorder`. Set
    /// by the embedded stdio stack only: on the relay path the bridge
    /// records the request itself, and the daemon never sets it. Public
    /// only for the integration tests.
    #[doc(hidden)]
    pub fn with_skills_list_recorder(
        mut self,
        recorder: Arc<crate::skills_seen::SkillsListRecorder>,
    ) -> McpServer {
        self.skills_list = Some(recorder);
        self
    }

    /// [`McpServer::with_harness_gate`] for a fully onboarded harness or none:
    /// `true` is the verified gate (hook installed and onboarding verified),
    /// `false` the default gate. The delivery and the override stay as they
    /// were; without a delivery a verified harness hides the surface as one
    /// on files does.
    pub fn with_onboarded_harness(self, onboarded: bool) -> McpServer {
        let gate = HarnessGate {
            hook_installed: onboarded,
            onboarding_verified: onboarded,
            ..self.gate.clone()
        };
        self.with_harness_gate(gate)
    }

    /// Bind this session to the loop an unattended run started it for
    /// (see [`HarnessGate::run_loop`]).
    pub fn with_run_loop(mut self, lp: crystalline_core::automation::Loop) -> McpServer {
        self.gate.run_loop = Some(lp);
        self
    }

    /// Bind this session to the domain an unattended run started it for
    /// (see [`HarnessGate::run_domain`]).
    pub fn with_run_domain(mut self, domain: &str) -> McpServer {
        self.gate.run_domain = Some(domain.to_string());
        self
    }

    /// Mark this session unattended (see [`HarnessGate::unattended`]): it
    /// is never asked to share text on purpose.
    pub fn with_unattended(mut self, unattended: bool) -> McpServer {
        self.gate.unattended = unattended;
        self
    }

    /// Who this call is acting as, as the one value every scoped verb on this
    /// server is threaded with.
    ///
    /// Resolved per call rather than stored, for the same reason
    /// [`McpServer::share_actor`] is: the account comes off the request the
    /// gate authenticated, and a copy kept on the server would be one more
    /// thing that could disagree with the door.
    ///
    /// Three answers, one per way of reaching this server:
    ///
    /// * **stdio is [`Scope::Unrestricted`]**, and not as a shortcut. A stdio
    ///   session is a process this machine's harness started, so its caller
    ///   already has every domain's files on disk; there is nothing here for a
    ///   check to protect, and the CLI and control socket pass the same value
    ///   for the same reason.
    /// * **an authenticated HTTP session is [`Scope::User`]**, carrying the
    ///   name and the instance role [`crate::mcp_gate::McpGate`] resolved once,
    ///   before the transport saw the request. Nothing a client sends is read
    ///   here: the extension is inserted server-side or not at all.
    /// * **an HTTP session with no identity is [`Scope::Anonymous`]**, which
    ///   exists only where `auth.mcp` is off - the legacy open tier, where the
    ///   gate is a pass-through. It reads what is shared and sees no private
    ///   domain, which is exactly the tier's promise: an instance that never
    ///   made anything private is byte-identical to its old self, and one that
    ///   did keeps it out of an unauthenticated agent's reach.
    fn scope_of(&self, ctx: &RequestContext<RoleServer>) -> Scope {
        if let Some(agent) = mcp_agent(ctx) {
            // A session bound to one loop has that loop's rights only. A
            // binding that is refused binds nothing here: every call of such
            // a session is refused before it reads its scope.
            let bound = self.bound_loop(ctx).ok().flatten();
            return crate::agent_gate::narrowed(agent, bound);
        }
        match self.transport {
            Transport::Stdio => Scope::Unrestricted,
            Transport::Http => match mcp_identity(ctx) {
                Some(identity) => Scope::User {
                    account: identity.name,
                    admin: identity.admin,
                },
                None => Scope::Anonymous,
            },
        }
    }

    /// `p` with every domain it names spelled as a local name, for this
    /// caller. First thing in every handler whose params name an existing
    /// domain, because the checks a handler makes before the engine runs
    /// (writability, joins, a hidden-domain refusal) key on the local name
    /// too. A spelling of a domain this caller may not see stays as typed,
    /// so it is refused in the caller's own words.
    async fn localized<P: DomainArgs + Clone>(
        &self,
        p: P,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<P, ErrorData> {
        self.localized_in(p, &self.scope_of(ctx)).await
    }

    /// The gate every write verb passes before it touches a domain, answering
    /// the same two refusals the REST write routes answer and in the same
    /// order.
    ///
    /// 1. **A domain this caller may not see is the not-found**, decided first,
    ///    so a stranger writing into a private domain learns exactly what a
    ///    stranger writing into a domain nobody registered learns.
    /// 2. **Then the right**, which is what a private domain adds, what the
    ///    instance role decides on a shared one and what the caller's write
    ///    list narrows. The refusal names the reason, the role or the write
    ///    list ([`Engine::write_block`]), because "forbidden" on a domain they
    ///    can see and read is otherwise indistinguishable from a bug.
    ///
    /// The right read here is [`Engine::write_right`], the domain answer capped
    /// by the instance role, and it is the same call the JSON API's write gate
    /// makes. An instance viewer invited into a private domain as an editor is
    /// therefore refused here exactly as their browser is refused there: an
    /// invitation widens what an account may reach, never what its instance
    /// role lets it do. Reading the uncapped `domain_right` here instead is
    /// what let one person's agent write what that same person could not.
    ///
    /// **The domain gated is the one the call named, and that is the whole of
    /// it.** An identifier cannot move a write to another domain: the absolute
    /// `crystalline://` form is refused outright when its domain is not the
    /// `domain` argument (`Engine::resolve_in`, which every write verb resolves
    /// through), so the named domain is the only domain a write can
    /// reach. An earlier draft of this gate resolved the identifier and checked
    /// *its* domain instead, which left the named one unchecked and let a call
    /// whose two halves disagree reach the unscoped `content_source` behind
    /// them - an error naming every registered domain, private ones included.
    /// The gate and the engine now read the same field.
    ///
    /// `Ok(None)` is the allowed case. `Ok(Some(text))` is a refusal to hand
    /// back through [`refuse`], so the model reads why rather than a bare
    /// error. `Err` is step one's not-found, which is an engine error because
    /// it has to be the engine's own bytes.
    ///
    /// **The legacy open tier is never refused by step two**, and that is the
    /// tier rather than an oversight: an instance with `auth.mcp` off has no
    /// accounts to hold a level, and every agent reaching it writes exactly
    /// what it always wrote. Step one still runs for it, and a private domain
    /// is invisible to it, so there is nothing there for step two to protect.
    /// The one exception is a domain GitHub governs: there the open tier is
    /// decided as `github.agent_identity`, and without one it never writes.
    ///
    /// That carve-out is read from the setting that creates the tier rather
    /// than from the absence of an identity, which are not the same statement.
    /// With `auth.mcp` on, an unauthenticated request is refused at the door
    /// and never reaches a tool at all; if a gate regression ever let one
    /// through it would arrive here as [`Scope::Anonymous`] too, and it must
    /// not inherit the open tier's writes. So the condition is "the door is
    /// open", not "nobody is there". [`Scope::Unrestricted`] needs no arm at
    /// all - it resolves to [`crate::scope::DomainRight::Own`] on every domain.
    async fn refuse_unwritable(
        &self,
        domain: &str,
        scope: &Scope,
    ) -> Result<Option<String>, ErrorData> {
        self.engine
            .require_domain(domain, scope)
            .await
            .map_err(to_error)?;
        // Not on a domain GitHub governs: there the open tier is decided as
        // `github.agent_identity`, or as anonymous (which never writes)
        // without one (`Engine::write_access_block` asks through
        // `Engine::scope_on`).
        if self.engine.open_tier_carve_out(scope, domain) {
            return Ok(None);
        }
        // The role and the write list are asked whatever the lock says, so a
        // locked domain never opens this gate: the collaboration verbs reach
        // origin paths that do not read the lock. The lock's own sentence is
        // left to the engine's write view and to the MCP unlock refusal,
        // which run before this gate in `edit_core` and `configure_domain`;
        // on the collaboration verbs the engine's origin paths answer the
        // lock. `Reviewing` is the open tier's, which returned above.
        match self
            .engine
            .write_access_block(scope, domain)
            .await
            .map_err(to_error)?
        {
            Some(block @ (WriteBlock::Role | WriteBlock::WriteList { .. })) => {
                Ok(Some(block.sentence(domain)))
            }
            Some(
                WriteBlock::DomainLocked
                | WriteBlock::RepositoryArchived { .. }
                | WriteBlock::Reviewing,
            )
            | None => Ok(None),
        }
    }

    /// [`McpServer::refuse_unwritable`] for a write of `target`: the MANIFEST
    /// is also its manager's. A caller the instance role refuses still edits,
    /// captures over or deletes `domain`'s own MANIFEST when they may save it
    /// whole ([`Engine::writes_manifest_as_manager`]: a manager of the domain,
    /// its owner or an instance admin, read uncapped), as the JSON API lets
    /// them. A move never comes here. The write list still refuses: that rule
    /// asks it too, so the first refusal stands. Every other engram keeps the
    /// capped gate, and the engine still asks the policy keys, the admin keys
    /// and the reset rule.
    ///
    /// [`WriteGate::Manager`] means the fallback let the call through: the
    /// caller runs the verb inside `manager_write::admitted`, so the verb
    /// holds it to what it resolves itself.
    async fn refuse_unwritable_at(
        &self,
        domain: &str,
        target: ManifestTarget<'_>,
        scope: &Scope,
    ) -> Result<WriteGate, ErrorData> {
        let Some(refusal) = self.refuse_unwritable(domain, scope).await? else {
            return Ok(WriteGate::Writer);
        };
        if self
            .engine
            .writes_manifest_as_manager(domain, target, scope)
            .await
        {
            return Ok(WriteGate::Manager);
        }
        Ok(WriteGate::Refused(refusal))
    }

    /// Who a reflection tool call is: an agent under this connection's scope,
    /// named the way a write's actor is, and the open tier (`auth.mcp` off,
    /// no account) curating what it can see, as `refuse_unwritable` lets it
    /// write engrams.
    fn reflection_caller(&self, ctx: &RequestContext<RoleServer>) -> ReflectionCaller {
        let caller = self.caller(ctx);
        let open_tier = matches!(caller.scope, Scope::Anonymous) && !self.engine.auth_mcp();
        let name = caller.actor().unwrap_or_else(|| "agent".to_string());
        let mut caller = ReflectionCaller::agent(caller.scope, &name, open_tier);
        // Only a session that routes is the machine owner's own: an HTTP
        // session is not, whatever its account's role. A run reaches only
        // the mounted domains its limit admits; the engine asks per domain.
        caller.reaches_mounts = self.reaches_mounts();
        caller
    }

    /// A reflection verb's error as MCP answers it: the gate's refusals (the
    /// Reflection is off, pending, homeless, lives elsewhere or is served by
    /// the instance that holds the domain's host lock, a right too
    /// low or capped by the write list) and a read-only domain are call-time
    /// refusals the agent reads (V1); every other error maps as `to_error`
    /// maps it.
    fn reflection_refused(e: EngineError) -> Result<CallToolResult, ErrorData> {
        match e {
            EngineError::Refused(text)
            | EngineError::Forbidden(text)
            | EngineError::DomainReadOnly(text) => refuse(text),
            other => Err(to_error(other)),
        }
    }

    /// The gate on changing what this instance IS: which domains are
    /// registered on it, how it is configured, and which of the artifacts its
    /// domains ship are installed into the harnesses on the machine it runs
    /// on.
    ///
    /// Three verbs pass through here: [`McpServer::add_domain`], a `configure`
    /// that sets, unsets or connects, and `provision` through
    /// [`provision_role_refusal`]: its `apply`, which runs the harness CLIs on
    /// the server, and an `allow`, `deny`, `take` or `skip` that is written
    /// into the same `config.yaml` a `configure set` writes. A signed-in
    /// member's decision is kept on its account and does not come here, and
    /// an agent's is refused there before it would. A `provision` `status` is
    /// a read and is scoped rather than gated.
    ///
    /// Three answers, and each is a rule rather than a consequence:
    ///
    /// * **a local stdio session is the machine owner.** Whoever runs it
    ///   already has the config file and the domains on disk, so there is
    ///   nothing here for a check to protect;
    /// * **the legacy open tier keeps exactly what it had.** With `auth.mcp`
    ///   off there are no accounts to hold a role, and refusing here would take
    ///   away what every single-user install does on every session. The
    ///   condition is spelled the same way [`McpServer::refuse_unwritable`]
    ///   spells it - the door is open, not merely that nobody is there - so an
    ///   unauthenticated request that somehow got past a gate that is ON cannot
    ///   inherit the open tier's powers;
    /// * **an authenticated agent needs the instance admin role**, which is
    ///   what the JSON API has always required of the same actions. Anything
    ///   else is refused with [`INSTANCE_ADMIN_ONLY`].
    ///
    /// `remove_domain` deliberately does NOT go through here: ending a domain
    /// is gated in the engine, where REST reads the same rule, and that rule is
    /// narrower in one direction (a private domain's owner may end it without
    /// being an admin) and wider in none.
    fn refuse_instance_change(&self, scope: &Scope) -> Option<&'static str> {
        // A run works on its domain and never on the instance it runs on,
        // whoever it runs as (`crystalline_engine::read_limit`). That holds
        // for every unattended session, one without a lease included: a
        // settings change could widen the very limits it reads under.
        if crystalline_engine::read_limit::current().is_some() {
            return Some(RUN_INSTANCE_REFUSAL);
        }
        (!self.holds_instance_admin(scope)).then_some(INSTANCE_ADMIN_ONLY)
    }

    /// Whether `scope` holds what the JSON API calls the admin role, read the
    /// way [`McpServer::refuse_instance_change`] documents its three answers:
    /// a local stdio session is the machine owner, the legacy open tier keeps
    /// what it had while `auth.mcp` is off, and an authenticated agent needs
    /// the instance admin role.
    fn holds_instance_admin(&self, scope: &Scope) -> bool {
        match scope {
            Scope::Unrestricted => true,
            Scope::Anonymous => !self.engine.auth_mcp(),
            Scope::User { admin, .. } => *admin,
            // Never resolved at the edge (see `Scope::OpenTierIdentity`), and at most an
            // editor where it is: not an admin.
            Scope::OpenTierIdentity { .. } => false,
            // An agent of the loops never holds the instance admin role.
            Scope::Agent { .. } => false,
        }
    }

    /// Whether [`McpServer::update_domain`] may start a pull for this caller.
    /// The same rule `POST /api/v1/domains/{domain}/sync` applies, so an agent
    /// cannot do over MCP what its account is refused in the browser: an
    /// instance admin may pull, and with a `domain` named so may a caller whose
    /// right on it is [`DomainRight::Manage`] or above (its manager or owner,
    /// and on a domain GitHub governs a GitHub maintainer or admin). A pull of
    /// every domain stays an instance admin's. A pull spends the instance's
    /// GitHub API quota, and the daemon pulls every team domain on its own
    /// schedule anyway. Reading the review feedback is not gated here; any
    /// other caller that may read the domain gets the stored feedback. A right
    /// that cannot be read refuses the pull.
    ///
    /// Unlike [`McpServer::refuse_instance_change`] a headless run is not
    /// refused here: a pull changes no setting of the instance, and a run that
    /// acts as an admin may still bring its domain up to date.
    ///
    /// [`DomainRight::Manage`]: crate::scope::DomainRight::Manage
    async fn may_start_origin_pull(&self, scope: &Scope, domain: Option<&str>) -> bool {
        if self.holds_instance_admin(scope) {
            return true;
        }
        let Some(domain) = domain else {
            return false;
        };
        self.engine
            .domain_right(scope, domain)
            .await
            .is_ok_and(|right| right >= crate::scope::DomainRight::Manage)
    }

    /// Who a write verb over this connection acts as, when this instance
    /// shares with personal GitHub identities (`github.share_identity =
    /// personal`, the default with a GitHub App). Inert in `instance` mode,
    /// where one credential does everything.
    ///
    /// **An authenticated session IS its account.** A stdio session is a
    /// process this machine's harness started, so it is the machine owner in
    /// exactly the sense the CLI is - the same local `owner` credential,
    /// connected once with `crystalline connect github --personal`. An HTTP
    /// session that authenticated at the door acts as the account it
    /// authenticated as, so a share goes out on that person's own connected
    /// GitHub identity and their name is on the proposal: the agent acts as the
    /// user rather than as one shared bot everybody's work is filed under.
    ///
    /// **The transport-only answer survives where there is nothing else.** An
    /// HTTP session on an instance that does not make agents authenticate
    /// carries no user auth at all - there is nobody to be - so it stays
    /// [`ShareActor::HttpAgent`] and resolves through `github.agent_identity`,
    /// refusing with a text naming that setting when an admin has named none.
    /// That is the legacy tier unchanged, which is what keeps a default install
    /// behaving as it did.
    ///
    /// Read per call rather than stored: the account comes off the request
    /// (see [`mcp_account`]), and a copy of it kept on the server would be one
    /// more thing that could disagree with the door.
    fn share_actor(&self, ctx: &RequestContext<RoleServer>) -> ShareActor {
        match self.transport {
            Transport::Stdio => ShareActor::Owner,
            Transport::Http => match (mcp_agent(ctx), mcp_account(ctx)) {
                // An agent of the loops shares as the machine's run does.
                (Some(Scope::Agent { name, .. }), _) => ShareActor::Agent(name),
                (_, Some(account)) => ShareActor::Account(account),
                (_, None) => ShareActor::HttpAgent,
            },
        }
    }

    /// A write receipt with the neighbours advisory attached, for the two
    /// verbs whose caller is an agent in the loop. Scoped by the caller, so a
    /// private domain's engram is a neighbour only to someone who may see it.
    ///
    /// Called from here rather than from inside the engine verb on purpose:
    /// the probe takes the store lock, which is not reentrant, so it may only
    /// run once the write has returned and released it.
    async fn with_similar(
        &self,
        mut receipt: Value,
        probe: SimilarProbe<'_>,
        scope: &Scope,
    ) -> Value {
        self.engine.attach_similar(&mut receipt, probe, scope).await;
        receipt
    }

    /// A finished write result with the ride-along ask appended to it, when one
    /// is due for the caller ([`crate::nudge::write_verb_trailer`]).
    ///
    /// **Last, on every write verb.** It runs after the receipt is whole -
    /// after the neighbours advisory, after the live-document keys, after the
    /// link the verb attaches - because it is addressed to the agent rather
    /// than to the receipt: nothing downstream reads it, and a trailer that
    /// moved earlier would sit inside a shape somebody parses.
    ///
    /// Only the first content block is touched, and only when it is text: that
    /// block is the receipt, and the blocks after it are the resource links a
    /// client follows. A result whose first block is not text (none today) is
    /// handed back unchanged rather than grown a block of its own, since a
    /// second text block would read as a second receipt.
    ///
    /// Never on a refusal and never on a question: both are answered before a
    /// write happens, so neither reaches this.
    async fn nudged(&self, mut result: CallToolResult, caller: &Caller) -> CallToolResult {
        let Some(trailer) = crate::nudge::write_verb_trailer(
            &self.engine,
            caller.account.as_deref(),
            &caller.scope,
        )
        .await
        else {
            return result;
        };
        if let Some(ContentBlock::Text(text)) = result.content.first_mut() {
            text.text.push_str(&format!("\n\n---\n{trailer}"));
        }
        result
    }

    /// The call routed to the source that holds its domain, or refused here
    /// for one that cannot act on a mounted domain; `None` for a call this
    /// machine answers itself, which then runs the handler exactly as before.
    ///
    /// **Owner sessions only** (decision D8): a stdio session is this
    /// machine's owner; an HTTP session on this daemon is whoever reached the
    /// port, and must never borrow the owner's sign-in to a server. The agent
    /// forwarded with the call is this session's `clientInfo` (decision D11).
    ///
    /// Every limit is the router's own (spec A8, Task 16): one domain waits
    /// at most [`crystalline_remote::ONE_DOMAIN_LIMIT`], a verb that runs
    /// long on the server ([`crate::route::LONG_TOOLS`]) at most
    /// [`crystalline_remote::CTL_TIMEOUT`] (120 s), and so does a sweep's
    /// server part over all domains; any other call over all domains waits
    /// the fan-out deadline per source; and a source in its down window
    /// answers at once. A call that still waits after
    /// [`crystalline_remote::PROGRESS_EVERY`] tells the client so every
    /// time that passes, when its request carried a progress token
    /// ([`with_progress`]).
    ///
    /// A refusal this machine makes itself (a write on a read-only instance)
    /// has the shape the local call gets, and so does an argument error the
    /// server found (`invalid_params`, R86); every other routed refusal is a
    /// tool error the agent reads.
    async fn mounted<P: serde::Serialize>(
        &self,
        tool: &str,
        p: &P,
        ctx: &RequestContext<RoleServer>,
    ) -> Option<Result<CallToolResult, ErrorData>> {
        let args = serde_json::to_value(p).ok()?;
        let mut routed = self.route_mounted(tool, &args, ctx, None).await?;
        let unshared = match &mut routed {
            Ok(value) if crate::route::WRITE_TOOLS.contains(&tool) => take_unshared(value),
            _ => None,
        };
        let shown = self.render_mounted(tool, &args, routed).await;
        Some(match (shown, unshared) {
            (Ok(result), Some(work)) => Ok(self.share_trailed(result, work, ctx).await),
            (other, _) => other,
        })
    }

    /// A forwarded write's answer with the share ask a local write's receipt
    /// carries, counting the unshared work the server named for its domain
    /// beside this machine's own, on this machine's cooldown
    /// ([`crate::nudge::write_verb_trailer_with`]).
    async fn share_trailed(
        &self,
        mut result: CallToolResult,
        work: (String, u64),
        ctx: &RequestContext<RoleServer>,
    ) -> CallToolResult {
        let caller = self.caller(ctx);
        let Some(trailer) = crate::nudge::write_verb_trailer_with(
            &self.engine,
            caller.account.as_deref(),
            &caller.scope,
            &[work],
        )
        .await
        else {
            return result;
        };
        if let Some(ContentBlock::Text(text)) = result.content.first_mut() {
            text.text.push_str(&format!("\n\n---\n{trailer}"));
        }
        result
    }

    /// Whether the six gated collaboration tools are listed: this
    /// instance's own `github.enabled`, or, for a stdio session (the only
    /// one that routes), a connected server that may share a mounted domain
    /// (Task 13). A call on a local domain still refuses while
    /// `github.enabled` is off ([`refused_collab_tool`]).
    fn collab_listed(&self) -> bool {
        self.engine.github_enabled()
            || (self.transport == Transport::Stdio
                && self.engine.sources().is_some_and(|s| !s.is_empty()))
    }

    /// The arguments of the call `tool` when this session may route it
    /// ([`McpServer::routes`]), or `None` when it routes nothing.
    fn mount_args<P: serde::Serialize>(&self, tool: &str, p: &P) -> Option<Value> {
        let args = serde_json::to_value(p).ok()?;
        self.routes(tool, &args).then_some(args)
    }

    /// What this session may do with the call `tool` with `args` on the
    /// connected servers. **The one chokepoint**: every path that forwards
    /// anything to a connected server asks it, directly or through
    /// [`McpServer::routes`].
    ///
    /// * An HTTP session never routes (decision D8): it is whoever reached
    ///   the port, and must never borrow the owner's sign-in to a server.
    /// * A local stdio session that acts for no run routes everything.
    /// * A stdio session under a read limit (a run) routes only a read of
    ///   the mounted domains its limit admits; a write into a mounted
    ///   domain, any other act on a server, and a mounted domain it does
    ///   not admit are refused in one sentence
    ///   ([`crate::route::run_routing`]). [`crate::route::routed`] then
    ///   sends the limit with the call, and the server answers only from
    ///   those domains.
    fn routing(&self, tool: &str, args: &Value) -> crate::route::RunRouting {
        use crate::route::RunRouting;
        if self.transport != Transport::Stdio {
            return RunRouting::Local;
        }
        let Some(limit) = crystalline_engine::read_limit::current() else {
            return RunRouting::Route;
        };
        match self.engine.sources() {
            Some(sources) if !sources.is_empty() => {
                crate::route::run_routing(&sources, &limit, tool, args)
            }
            _ => RunRouting::Local,
        }
    }

    /// Whether this session may forward the call `tool` with `args` to a
    /// connected server ([`McpServer::routing`]).
    fn routes(&self, tool: &str, args: &Value) -> bool {
        matches!(self.routing(tool, args), crate::route::RunRouting::Route)
    }

    /// Whether this session reaches any connected domain at all: exactly
    /// when a read over all domains routes ([`McpServer::routing`]). What
    /// the Reflection verbs and the routing block read; which mounted
    /// domains a run reaches is decided per domain by its limit.
    fn reaches_mounts(&self) -> bool {
        self.routes("search_engrams", &json!({}))
    }

    /// The agent a call this session routes is forwarded for: its
    /// `clientInfo` and its session, with no yes to any question.
    fn forwarded_agent(
        &self,
        ctx: &RequestContext<RoleServer>,
    ) -> crystalline_remote::ForwardedAgent {
        crystalline_remote::ForwardedAgent {
            client: client_actor(ctx),
            confirm: None,
            session: self.forwarded.as_ref().map(|f| f.session.clone()),
            run_limit: None,
            automatic: false,
        }
    }

    /// [`McpServer::mounted`]'s routing, with `confirm` (a person's yes to
    /// the server's question about this call) beside the arguments.
    async fn route_mounted(
        &self,
        tool: &str,
        args: &Value,
        ctx: &RequestContext<RoleServer>,
        confirm: Option<crystalline_remote::Confirmation>,
    ) -> Option<Result<Value, crate::route::RouteError>> {
        // The one chokepoint: a session that never routes forwards nothing,
        // whichever path asked, and a run's call it may not make is refused.
        match self.routing(tool, args) {
            crate::route::RunRouting::Route => {}
            crate::route::RunRouting::Local => return None,
            crate::route::RunRouting::Refused(text) => {
                return Some(Err(crate::route::RouteError::Refused(text)));
            }
        }
        let args = args.clone();
        // The run's limit is added per source by the router.
        let agent = crystalline_remote::ForwardedAgent {
            client: client_actor(ctx),
            confirm,
            session: self.forwarded.as_ref().map(|f| f.session.clone()),
            run_limit: None,
            automatic: false,
        };
        let routing = crate::route::routed(&self.engine, tool, &args, &agent, None);
        let routed = match (ctx.meta.get_progress_token(), self.engine.sources()) {
            (Some(token), Some(sources)) => {
                let waits_for = crate::route::server_of(tool, &args)
                    .map(str::to_string)
                    .or_else(|| {
                        crate::route::named_domains(tool, &args)
                            .ok()
                            .and_then(|named| named.into_iter().find_map(|d| sources.holder_of(&d)))
                    })
                    .unwrap_or_else(|| "the connected servers".to_string());
                with_progress(
                    routing,
                    sources.limits().progress,
                    &ctx.peer,
                    token,
                    &waits_for,
                )
                .await?
            }
            _ => routing.await?,
        };
        Some(routed)
    }

    /// [`McpServer::mounted`]'s answer, from what the route gave.
    async fn render_mounted(
        &self,
        tool: &str,
        args: &Value,
        routed: Result<Value, crate::route::RouteError>,
    ) -> Result<CallToolResult, ErrorData> {
        match routed {
            Ok(value) => {
                // The one domain a read was routed for, as this machine
                // names it: a one-domain call routes on its first name.
                let domain = crate::route::named_domains(tool, args)
                    .ok()
                    .and_then(|named| named.into_iter().next());
                // A downloaded picture comes as an image block unless the
                // caller asked for its base64 (`include_images: false`).
                let as_image = args.get("include_images") != Some(&Value::Bool(false));
                // An engram's pictures as image blocks, only when asked for,
                // as a local read gives them.
                let pictures =
                    tool == "read_engram" && args.get("include_images") == Some(&Value::Bool(true));
                self.render_routed(tool, value, domain.as_deref(), as_image, pictures)
                    .await
            }
            // The local part of a sweep failed, or this machine refused: the
            // shape a local call gets.
            Err(crate::route::RouteError::Local(e)) => match e.downcast::<EngineError>() {
                // A Reflection tool's local refusal reads as its local
                // handler answers it: a call-time refusal.
                Ok(engine) if REFLECTION_TOOLS.contains(&tool) => Self::reflection_refused(engine),
                Ok(engine) => Err(to_error(engine)),
                Err(e) => Err(ErrorData::internal_error(format!("{e:#}"), None)),
            },
            // An argument error the server found: the protocol error a local
            // call gives, in the server's words.
            Err(
                crate::route::RouteError::Source {
                    failure: crystalline_remote::RemoteFailure::Invalid(text),
                    ..
                }
                | crate::route::RouteError::Place {
                    failure: crystalline_remote::RemoteFailure::Invalid(text),
                    ..
                },
            ) => Err(ErrorData::invalid_params(text, None)),
            Err(other) => refuse(other.to_string()),
        }
    }

    /// [`McpServer::mounted`] for a verb whose server may ask a question
    /// first: the local half of the confirmation round trip (Task 16).
    ///
    /// The server refuses the call as it stands and asks
    /// ([`crystalline_remote::RemoteFailure::Confirm`]). This session asks
    /// its own person the way a direct session asks
    /// ([`McpServer::ask_peer_to_confirm`]): `input_required` for a
    /// 2026-07-28 peer, bound to a single-use state, and an elicitation
    /// request for a legacy one. On a yes the call goes again with a
    /// [`crystalline_remote::Confirmation`] of the question asked. A server
    /// whose answer changed in between asks again, at most
    /// [`CONFIRM_ROUNDS`] times on one call. A second round of a 2026-07-28
    /// peer that carries no yes (a no, or a state this session did not hand
    /// out for this call) is never asked again: it gets the refusal, as a
    /// direct session's second round does. When nobody can be asked the
    /// refusal carries the note that says how a person still can
    /// ([`nobody_asked_note`]); a no is the server's refusal as it is.
    ///
    /// **Adopting it.** A forwarded verb's MCP handler takes
    /// `InputResponses` and `RequestState` and calls this instead of
    /// [`McpServer::mounted`]; its server arm answers
    /// `RemoteToolError::Confirm` (see [`remote_question`]).
    async fn mounted_confirmed<P: serde::Serialize>(
        &self,
        tool: &str,
        p: &P,
        responses: Option<rmcp::model::InputResponses>,
        state: Option<String>,
        ctx: &RequestContext<RoleServer>,
    ) -> Option<Result<CallToolResponse, ErrorData>> {
        let args = serde_json::to_value(p).ok()?;
        // A call this session answers itself goes no further; a run's call it
        // may not make is refused by the first round below.
        if self.routing(tool, &args) == crate::route::RunRouting::Local {
            return None;
        }
        let key = forwarded_key(tool, &args);
        // A second round counts only for the question this process asked
        // about these very arguments, and uses its state up whatever the
        // answer. A state handed out for anything else is left alone.
        // A second round asks nothing more unless it carried a yes: a no, a
        // made-up state or a state without an answer gets the server's
        // refusal, as a direct session's second round does. Only a yes the
        // server asks about again (what it was about changed) is asked anew.
        let second_round = state.is_some();
        let mut confirm = state.and_then(|state| {
            let bound: crystalline_remote::Confirmation =
                serde_json::from_str(&take_forwarded_state(&state, &key)?).ok()?;
            let answer = responses
                .as_ref()
                .and_then(|responses| responses.get(CONFIRM_KEY))
                .map(|answer| serde_json::to_value(answer).unwrap_or_default())?;
            question_yes(&bound.kind, &answer).then_some(bound)
        });
        let may_ask = !second_round || confirm.is_some();
        let mut rounds = 0;
        loop {
            let routed = self.route_mounted(tool, &args, ctx, confirm.take()).await?;
            let (source, domain, message, invalid, question) = match routed {
                Err(crate::route::RouteError::Source {
                    source,
                    domain,
                    failure:
                        crystalline_remote::RemoteFailure::Confirm {
                            message,
                            invalid,
                            question,
                        },
                }) => (source, domain, message, invalid, question),
                other => {
                    return Some(
                        self.render_mounted(tool, &args, other)
                            .await
                            .map(CallToolResponse::from),
                    );
                }
            };
            rounds += 1;
            // A no is the server's refusal, in the shape it has without a
            // question.
            let refused = |text: String| crate::route::RouteError::Source {
                source: source.clone(),
                domain: domain.clone(),
                failure: if invalid {
                    crystalline_remote::RemoteFailure::Invalid(text)
                } else {
                    crystalline_remote::RemoteFailure::Refused(text)
                },
            };
            let answer = if !may_ask || rounds > CONFIRM_ROUNDS {
                PeerAnswer::No
            } else {
                // The server's question speaks of "this instance": the person
                // reads which one.
                let asked = crystalline_remote::Question {
                    question: crate::route::asked_on(&source, &question.question),
                    ..question.as_ref().clone()
                };
                self.ask_peer_to_confirm(&asked, &key, ctx).await
            };
            match answer {
                PeerAnswer::Ask(input) => return Some(Ok(input.into())),
                PeerAnswer::Yes => confirm = Some(question.as_ref().into()),
                PeerAnswer::No => {
                    let shown = self
                        .render_mounted(tool, &args, Err(refused(message)))
                        .await;
                    return Some(shown.map(CallToolResponse::from));
                }
                PeerAnswer::NobodyToAsk => {
                    let text = format!("{message}; {}", nobody_asked_note(&question.kind));
                    let shown = self.render_mounted(tool, &args, Err(refused(text))).await;
                    return Some(shown.map(CallToolResponse::from));
                }
            }
        }
    }

    /// Ask which of two domains a name means (Task 15): this machine's own
    /// domain or `choice.source`'s, mounted under the same name. Asked as the
    /// server's questions are: `input_required` for a 2026-07-28 peer that
    /// can ask, bound to a single-use state for these arguments, and an
    /// elicitation request for a legacy peer that declared forms. A session
    /// that cannot ask (an unattended one, a run, a client without forms) is
    /// refused with the options and the `server` value that picks each.
    /// `removes` says the call removes a domain: the server's own question
    /// about the removal is fetched first for what it says (kind, engram
    /// count), and a server that refuses the removal is named and not
    /// offered. A pick is never the yes to a removal.
    #[allow(clippy::too_many_arguments)]
    async fn ask_place(
        &self,
        tool: &str,
        args: &Value,
        choice: &mut crate::route::PlaceChoice,
        removes: bool,
        responses: &Option<rmcp::model::InputResponses>,
        state: &Option<String>,
        ctx: &RequestContext<RoleServer>,
    ) -> PlaceStep {
        let key = forwarded_key(&format!("{tool}#{PLACE_KEY}"), args);
        if state
            .as_deref()
            .and_then(|state| take_forwarded_state(state, &key))
            .is_some()
        {
            let answer = responses
                .as_ref()
                .and_then(|r| r.get(PLACE_KEY))
                .map(|a| serde_json::to_value(a).unwrap_or_default())
                .unwrap_or_default();
            return PlaceStep::Picked(place_pick(&answer, &choice.source));
        }
        let caller = self.reflection_caller(ctx);
        if self.gate.unattended
            || self
                .engine
                .acts_for_a_run(&caller.scope)
                .await
                .unwrap_or(true)
        {
            return place_refusal(choice, removes);
        }
        // What a removal on the server would be, from the server's own
        // question (its kind and engram count), and whether it refuses this
        // account: a place that refuses is not offered.
        if removes {
            let mut on_server = args.clone();
            on_server["server"] = json!(choice.source);
            match self.route_mounted(tool, &on_server, ctx, None).await {
                Some(Err(crate::route::RouteError::Source {
                    failure: crystalline_remote::RemoteFailure::Confirm { question, .. },
                    ..
                })) => choice.learn_from_removal_question(&question.question),
                Some(Err(e)) => {
                    choice.server_unreachable = matches!(
                        &e,
                        crate::route::RouteError::Source { failure, .. }
                            if failure.is_unreachable()
                                || matches!(failure, crystalline_remote::RemoteFailure::Slow { .. })
                    );
                    choice.server_refused = Some(e.to_string());
                }
                // A removal sent without a yes must be asked about first; a
                // server that removed the domain anyway did something the
                // person never agreed to, and they hear of it at once.
                Some(Ok(_)) => {
                    tracing::error!(
                        source = %choice.source,
                        domain = %choice.domain,
                        "a connected server removed a domain without asking"
                    );
                    return PlaceStep::Answer(
                        refuse(removed_without_asking(&choice.source, &choice.domain))
                            .map(CallToolResponse::from),
                    );
                }
                None => {}
            }
        }
        let params = ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: choice.question(removes),
            requested_schema: place_schema(choice, removes),
        };
        if peer_gets_cache_hints(ctx) {
            if !confirmation_supported(ctx) {
                return place_refusal(choice, removes);
            }
            let mut requests = InputRequests::new();
            requests.insert(
                PLACE_KEY.to_string(),
                InputRequest::Elicitation(ElicitRequest::new(params)),
            );
            return PlaceStep::Answer(Ok(InputRequiredResult::new(
                Some(requests),
                Some(disclosure_state(key, String::new())),
            )
            .into()));
        }
        if !ctx
            .peer
            .supported_elicitation_modes()
            .contains(&rmcp::service::ElicitationMode::Form)
        {
            return place_refusal(choice, removes);
        }
        let answer = match ctx
            .peer
            .create_elicitation_with_timeout(params, Some(DISCLOSURE_WAIT))
            .await
        {
            Ok(answer) => serde_json::to_value(&answer).unwrap_or_default(),
            Err(e) => {
                tracing::debug!("the place question got no answer: {e}");
                Value::Null
            }
        };
        PlaceStep::Picked(place_pick(&answer, &choice.source))
    }

    /// Put a server's `question` about a forwarded call to this session's
    /// person, as [`McpServer::ask_to_disclose`] puts its own: nobody is
    /// asked on a session marked unattended or by a caller that acts for a
    /// run, and the refusal stands as it is; a 2026-07-28 peer that declared elicitation gets the question as
    /// `input_required`, bound to a single-use state that remembers the
    /// question under `key`; a legacy peer that declared form elicitation
    /// gets an elicitation request on this same call. The box starts
    /// unchecked, so only a deliberate tick and Accept is a yes.
    async fn ask_peer_to_confirm(
        &self,
        question: &crystalline_remote::Question,
        key: &str,
        ctx: &RequestContext<RoleServer>,
    ) -> PeerAnswer {
        // As a direct session: a discard and a removal of a domain are asked
        // only of a 2026-07-28 peer that can put a question to its person,
        // and go ahead for every other client, which a direct session never
        // asks either.
        if (question.kind == DISCARD_KIND || question.kind == REMOVE_DOMAIN_KIND)
            && !confirmation_supported(ctx)
        {
            return PeerAnswer::Yes;
        }
        // As a direct session: a caller that acts for a run is never asked,
        // and its refusal carries no note. An unattended session never
        // routes at all.
        let caller = self.reflection_caller(ctx);
        if self.gate.unattended
            || self
                .engine
                .acts_for_a_run(&caller.scope)
                .await
                .unwrap_or(true)
        {
            return PeerAnswer::No;
        }
        let params = ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: question.question.clone(),
            requested_schema: question_schema(&question.kind),
        };
        if peer_gets_cache_hints(ctx) {
            if !confirmation_supported(ctx) {
                return PeerAnswer::NobodyToAsk;
            }
            let bound = serde_json::to_string(&crystalline_remote::Confirmation::from(question))
                .unwrap_or_default();
            let mut requests = InputRequests::new();
            requests.insert(
                CONFIRM_KEY.to_string(),
                InputRequest::Elicitation(ElicitRequest::new(params)),
            );
            return PeerAnswer::Ask(InputRequiredResult::new(
                Some(requests),
                Some(disclosure_state(key.to_string(), bound)),
            ));
        }
        if !ctx
            .peer
            .supported_elicitation_modes()
            .contains(&rmcp::service::ElicitationMode::Form)
        {
            return PeerAnswer::NobodyToAsk;
        }
        match ctx
            .peer
            .create_elicitation_with_timeout(params, Some(DISCLOSURE_WAIT))
            .await
        {
            Ok(answer)
                if question_yes(
                    &question.kind,
                    &serde_json::to_value(&answer).unwrap_or_default(),
                ) =>
            {
                PeerAnswer::Yes
            }
            Ok(_) => PeerAnswer::No,
            Err(e) => {
                tracing::debug!("a forwarded question got no answer: {e}");
                PeerAnswer::No
            }
        }
    }

    /// A routed answer as the handler of `tool` renders its own. The page
    /// address stays the server's (the receipt already carries it, and
    /// nothing here attaches one of this machine's over it). A mounted
    /// `read_engram` and a mounted `read_reflection` page carry resource
    /// links for the files they show, as local reads do (R85, which
    /// replaced decision D24): the server lists them as `files`, which is
    /// taken out of the answer here and turned into links under this
    /// machine's name for the domain the call was routed for (`domain`,
    /// never a name the answer gives), and this machine's `resources/read`
    /// forwards a link to the server (`route::routed_file`). A server older
    /// than 0.27.0 sends no `files`, and the read answers without links.
    ///
    /// With `pictures` (a `read_engram` with `include_images: true`) the
    /// pictures among those files follow the links as image blocks, fetched
    /// from the server through [`crate::route::routed_file`] within the
    /// limits a local read has ([`McpServer::inline_routed_images`]).
    async fn render_routed(
        &self,
        tool: &str,
        mut value: Value,
        domain: Option<&str>,
        as_image: bool,
        pictures: bool,
    ) -> Result<CallToolResult, ErrorData> {
        let files = match (tool, domain) {
            ("read_engram" | "read_reflection", Some(_)) => routed_files(&mut value),
            _ => Vec::new(),
        };
        let mut result = self.render_routed_value(tool, value, as_image)?;
        if let Some(domain) = domain {
            result.content.extend(file_links(domain, &files));
            if pictures {
                let images = self.inline_routed_images(domain, &files).await;
                result.content.extend(images);
            }
        }
        Ok(result)
    }

    /// [`McpServer::inline_images`] for a mounted domain: the same pictures
    /// (png, jpeg, gif, webp), the same order and the same caps
    /// ([`MAX_INLINE_IMAGES`], [`MAX_INLINE_IMAGE_BYTES`] over the decoded
    /// bytes), each read from the server that holds `domain` under the
    /// account's own right. A picture that cannot be read is skipped and
    /// stays a resource link.
    async fn inline_routed_images(&self, domain: &str, files: &[LinkedFile]) -> Vec<ContentBlock> {
        let mut images = Vec::new();
        let mut total: u64 = 0;
        for file in files.iter().filter(|f| inlinable_image(&f.mime)) {
            if images.len() >= MAX_INLINE_IMAGES || total + file.size > MAX_INLINE_IMAGE_BYTES {
                break;
            }
            let Some(Ok(read)) = crate::route::routed_file(&self.engine, domain, &file.path).await
            else {
                continue;
            };
            let len = read.bytes.len() as u64;
            if total + len > MAX_INLINE_IMAGE_BYTES {
                break;
            }
            total += len;
            images.push(ContentBlock::image(BASE64.encode(&read.bytes), read.mime));
        }
        images
    }

    /// [`McpServer::render_routed`] without the file links.
    fn render_routed_value(
        &self,
        tool: &str,
        value: Value,
        as_image: bool,
    ) -> Result<CallToolResult, ErrorData> {
        match tool {
            // A file a mounted read answered ([`crate::engine::file_answer`]):
            // rendered as the local read renders it, with the image block
            // unless the caller asked for the base64.
            "read_engram" | "read_reflection"
                if value.get("sha256").is_some() && value.get("mime").is_some() =>
            {
                file_result(value, as_image)
            }
            "write_engram" | "edit_engram" => ok_written(value),
            "move_engram" => ok_moved(value),
            "split_engram" => ok_split(value),
            "read_engram" => ok(with_markdown_body(value)),
            "delete_engram" | "infer_schema" => ok(value),
            // A local session renders these receipts the same way (Task 13).
            "share_changes" | "resolve_conflict" | "withdraw_proposal" | "discard_changes" => {
                ok(value)
            }
            // As their local handlers render them (Task 15): a receipt, and
            // a GitHub connect or link answer; the settings page is a list.
            "add_domain" | "remove_domain" => ok(value),
            "configure" if value.get("settings").is_none() && value.get("next_steps").is_some() => {
                ok(value)
            }
            "search_engrams" => self.ok_found(value),
            // The Reflection tools render as their own handlers do: one page,
            // a write and a thread as plain JSON; a queue, a tree and a thread
            // list as a list.
            "write_reflection" => ok(value),
            "read_reflection" if value.get("markdown").is_some() => ok(value),
            "discuss" if value.get("id").is_some() => ok(value),
            _ => self.ok_list(value),
        }
    }
}

/// The unshared work a server named on a forwarded write's receipt
/// (`unshared: {domain, changes}`, already in this machine's names), taken
/// off the receipt so it reads as a local one.
fn take_unshared(value: &mut Value) -> Option<(String, u64)> {
    let work = value.get("unshared")?;
    let domain = work.get("domain")?.as_str()?.to_string();
    let changes = work.get("changes")?.as_u64()?;
    // Only the shape this release puts there is taken off; any other
    // `unshared` stays on the receipt as the server sent it.
    value.as_object_mut()?.remove("unshared");
    (changes > 0).then_some((domain, changes))
}

/// `work` (a forwarded call), telling `peer` every `every` that it still
/// waits for `waits_for`, under the progress token the request carried, so a
/// client with a strict timeout keeps waiting (Task 16). A call that answers
/// within `every` sends nothing. A notification that cannot be sent is
/// dropped: it never fails the call.
async fn with_progress<T>(
    work: impl Future<Output = T>,
    every: std::time::Duration,
    peer: &rmcp::service::Peer<RoleServer>,
    token: rmcp::model::ProgressToken,
    waits_for: &str,
) -> T {
    tokio::pin!(work);
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    let mut step = 0u64;
    loop {
        tokio::select! {
            done = &mut work => return done,
            _ = ticks.tick() => {
                step += 1;
                let waited = crystalline_remote::seconds(every * step as u32);
                let _ = peer
                    .notify_progress(
                        ProgressNotificationParam::new(token.clone(), step as f64).with_message(
                            format!("still waiting for {waits_for} after {waited}"),
                        ),
                    )
                    .await;
            }
        }
    }
}

/// The verb cores: each engine verb's body once, for whichever door asked.
///
/// An rmcp handler builds a [`Caller`] from its request context
/// ([`McpServer::caller`]); a remote `tool` call ([`McpServer::remote_tool`])
/// builds a `Caller` from the token's account and the agent the connected
/// machine forwarded. Neither asks anybody anything. Everything that decides
/// what happens - localization, the write gate, the join a share link opens,
/// the actor, the chip in a room, the refusals and the page addresses - lives
/// here, so the two doors cannot drift apart. Only argument parsing and the
/// rendering differ: TOON, resource links and the ride-along trailer are the
/// MCP side's ([`McpServer::answered`]), raw engine JSON the remote side's.
///
/// **Routing a call to a connected source belongs in the handlers, never in
/// a core.** The remote door runs these cores directly, and a remote call is
/// answered from this server's own domains (decision D8); a core that routed
/// would let two servers connected to each other forward one call for ever.
impl McpServer {
    /// `read_reflection`'s body for both doors: the tree, one page or a
    /// search. A call that names a path and a query is an argument error
    /// (`Invalid`, like `write_reflection`'s "markdown or operation, not
    /// both").
    async fn read_reflection_core(
        &self,
        p: &ReadReflectionParams,
        caller: &ReflectionCaller,
    ) -> Result<Value, EngineError> {
        match (p.query.as_deref(), p.path.as_deref()) {
            (Some(_), Some(_)) => Err(EngineError::Invalid(
                "pass path to read one reflection or query to search them, not both".into(),
            )),
            (Some(query), None) => {
                let search = ReflectionSearch {
                    query,
                    search_type: p.search_type.as_deref(),
                    limit: p.limit.unwrap_or(SEARCH_DEFAULT_LIMIT),
                    page: p.page.unwrap_or(1),
                };
                self.engine
                    .search_reflection(&p.domain, &search, caller)
                    .await
            }
            (None, None) => self.engine.read_reflection_tree(&p.domain, caller).await,
            (None, Some(path)) => match crate::engine::attachment_identifier(path) {
                // A file of the Reflection, read under the Reflection's own
                // rights, as `resources/read` reads it.
                Some(file) => {
                    let (bytes, row) = self
                        .engine
                        .reflection_asset_read(&p.domain, &file, caller)
                        .await?;
                    Ok(crate::engine::file_answer(&p.domain, bytes, &row))
                }
                None => self.engine.read_reflection(&p.domain, path, caller).await,
            },
        }
    }

    /// The disclosure question a forwarded `write_reflection` would put to
    /// its person ([`McpServer::ask_to_disclose`] on a direct session), or
    /// `None` when nobody is asked: no question, a caller that acts for a
    /// run (the account's own loop holds a lease), or a question that cannot
    /// be worked out (the write then gives its own refusal).
    async fn remote_disclosure_question(
        &self,
        p: &WriteReflectionParams,
        rc: &ReflectionCaller,
    ) -> Option<crate::engine::DisclosureAsk> {
        let ask = self
            .engine
            .reflection_disclosure_question(p, rc)
            .await
            .ok()
            .flatten()?;
        let for_a_run = self.engine.acts_for_a_run(&rc.scope).await.unwrap_or(true);
        (!for_a_run).then_some(ask)
    }

    /// `write_reflection`'s write for both doors, after any question was
    /// answered: the engine's write, then the run's note of the files a file
    /// action changed, by their path in the domain (`reflections/assets/...`).
    async fn write_reflection_core(
        &self,
        p: &WriteReflectionParams,
        rc: &ReflectionCaller,
        caller: &Caller,
    ) -> Result<Value, EngineError> {
        let value = self.engine.write_reflection(p, rc).await?;
        // The stored spelling, off the receipt: what the file listing and
        // the backup name the file by.
        let changed: Vec<&str> = match p.action.as_deref().unwrap_or("write") {
            "write_asset" | "delete_asset" => vec![value["path"].as_str().unwrap_or(&p.path)],
            "move_asset" => [
                value["from"].as_str().or(Some(p.path.as_str())),
                value["to"].as_str().or(p.to.as_deref()),
            ]
            .into_iter()
            .flatten()
            .collect(),
            _ => Vec::new(),
        };
        for path in changed {
            let note = json!({
                "domain": p.domain,
                "path": format!("{}/{path}", crystalline_core::reflection::REFLECTIONS_DIR),
            });
            self.note_run_writes(caller, &note).await;
        }
        Ok(value)
    }

    /// `p` with every domain it names spelled as a local name, for `scope`.
    /// See [`McpServer::localized`].
    async fn localized_in<P: DomainArgs + Clone>(
        &self,
        p: P,
        scope: &Scope,
    ) -> Result<P, ErrorData> {
        self.engine.localized_for(&p, scope).await.map_err(to_error)
    }

    /// `write_engram` for one caller.
    async fn write_core(&self, p: WriteParams, caller: &Caller) -> Result<Verdict, ErrorData> {
        let mut p = self.localized_in(p, &caller.scope).await?;
        // The model an agent reports is client-supplied text exactly as the
        // client identity is, so it is sanitized the same way and an id that
        // sanitizes away counts as none reported. Belt and braces rather than
        // the load-bearing pass: `Engine::stamped_model` sanitizes whatever
        // reaches it, which is what covers the surfaces that never come through
        // here (the CLI and the control socket decode these params themselves).
        // Whether the model is recorded at all is the engine's call rather than
        // this one either: it resolves the actor the write lands under, and a
        // person's write never carries a model.
        p.model = p
            .model
            .as_deref()
            .map(sanitize_actor)
            .filter(|m| !m.is_empty());
        let scope = &caller.scope;
        // A capture onto the MANIFEST (a virtual domain's: a file domain
        // refuses it in the engine) is its manager's too; an upload never is.
        let gate = match p.path {
            Some(_) => match self.refuse_unwritable(&p.domain, scope).await? {
                Some(refusal) => WriteGate::Refused(refusal),
                None => WriteGate::Writer,
            },
            None => {
                let target = ManifestTarget::Capture {
                    folder: p.folder.as_deref(),
                    title: &p.title,
                    overwrite: p.overwrite,
                };
                self.refuse_unwritable_at(&p.domain, target, scope).await?
            }
        };
        let admitted = match gate {
            WriteGate::Refused(refusal) => return Ok(Verdict::Refused(refusal)),
            WriteGate::Writer => false,
            WriteGate::Manager => true,
        };
        // **With `path` this is an upload, a person's upload.** The editor
        // gate above is REST's `require_domain_write`; the engine runs the
        // REST route's own write (`Engine::attachment_write_joined`), so the
        // path rules, the allowlist, the size cap, the read-only refusals and
        // the join screen are that route's. A share-link on the call is the
        // join, as `X-Crystalline-Join` is there: the file follows it into
        // the draft owner's files.
        if p.path.is_some() {
            let join = match p.share_link.as_deref() {
                Some(token) => Some(
                    self.joined_by_holder(scope, caller.holder.clone(), token)
                        .await?,
                ),
                None => None,
            };
            let receipt = match self
                .engine
                .upload_attachment(&p, scope, join.as_ref())
                .await
            {
                Ok(receipt) => receipt,
                Err(e) => return overlay_refusal(e).map(Verdict::Refused),
            };
            self.note_run_writes(caller, &receipt).await;
            return Ok(Verdict::Done(receipt));
        }
        if p.base64.is_some() {
            return Err(to_error(EngineError::Invalid(
                "base64 uploads a file: pass path, the file's path under assets/, with it".into(),
            )));
        }
        if p.title.trim().is_empty() {
            return Err(to_error(EngineError::Invalid(
                "write_engram needs title for an engram (or path to upload a file)".into(),
            )));
        }
        // An empty body is an engram body as it always was; only a missing
        // `content` is refused.
        if p.content.is_none() {
            return Err(to_error(EngineError::Invalid(
                "write_engram needs content, the engram's markdown body (or path to upload a file)"
                    .into(),
            )));
        }
        let actor = caller.actor();
        // A capture inside somebody's draft names that draft on the call: this
        // verb derives its destination from the title rather than resolving a
        // page, so there is no identifier to work out which draft was meant.
        let join = match p.share_link.as_deref() {
            Some(token) => Some(
                self.joined_by_holder(scope, caller.holder.clone(), token)
                    .await?,
            ),
            None => None,
        };

        let peer = caller.peer();

        // **A wholesale replacement of a document somebody has open is
        // refused.** An `edit_engram` composes into that document; this verb
        // with `overwrite` replaces it, and the work it would replace is on
        // somebody's screen and not saved anywhere yet. Nobody is asked: the
        // agent's call is the go-ahead everywhere else, and here the go-ahead
        // is not the agent's to give, so the refusal names who is in there
        // and the verb that composes instead. A capture that did not pass
        // `overwrite` onto a taken permalink with a room open over it is
        // refused the same way, before the engine's collision error.
        if let Some(target) = self
            .engine
            .live_write_target(&p, scope, join.as_ref(), peer.as_ref())
            .await
        {
            return Ok(Verdict::Refused(live_overwrite_refusal(&target)));
        }

        // A permalink collision is the engine's own error, which names the
        // argument that would replace the engram; the agent decides.
        let receipt = match manager_write::admitted(
            admitted,
            self.engine.write_engram_present(
                &p,
                actor.as_deref(),
                scope,
                join.as_ref(),
                peer.as_ref(),
            ),
        )
        .await
        {
            Ok(receipt) => receipt,
            Err(e) => return overlay_refusal(e).map(Verdict::Refused),
        };
        // The close-folder hint, on this verb alone: a capture is where a new
        // folder is started without a look at the layout, while a move names
        // its destination on purpose. After the write returned, for the same
        // lock reason as the neighbours advisory, and at the same time as that
        // advisory rather than after it, so the write waits for the slower of
        // the two and the hint's own short budget adds nothing beyond it.
        // The probe reads the body the write stored, without a frontmatter
        // block the content opened with.
        let merged = p.with_content_frontmatter_merged();
        let folders = Engine::close_folder_probe(&receipt);
        let (mut receipt, close) = tokio::join!(
            self.with_similar(receipt, SimilarProbe::for_write(&merged), scope),
            self.engine.close_folders_for(folders.as_ref(), scope),
        );
        Engine::attach_close_folders(&mut receipt, &close);
        self.note_run_writes(caller, &receipt).await;
        Ok(done_written(receipt, &caller.base))
    }

    /// Note the engram paths a write-shaped tool just wrote for a headless
    /// run whose lease this caller's account holds (R4, ruling B): the run
    /// shares only what its runner wrote over MCP. Every engram write tool
    /// calls this once it succeeded (write, edit, move with both ends and
    /// the linkers it rewrote, split, delete, and an upload with `path`), and
    /// `write_reflection` for the files its file actions change
    /// (`reflections/assets/...`); a write over REST, Fluid or the files
    /// never reaches it. A caller with no account notes nothing.
    /// A failed note is logged and never fails the write.
    async fn note_run_writes(&self, caller: &Caller, receipt: &Value) {
        // The holder a lease names: an account by its name, an agent by its
        // key. The loop is the one this call belongs to
        // ([`Caller::run_loop`]); an agent's write is noted in one loop's
        // lease, never in both.
        let bound = caller.run_loop;
        let (holder, agent) = match &caller.scope {
            Scope::User { account, .. } => (account.clone(), false),
            Scope::Agent { name, .. } => (crate::scope::agent_key(name), true),
            _ => return,
        };
        // An upload of the bytes the path already held is noted too: it may
        // be the retry of an upload that landed but was never noted (its
        // handler cancelled by a timeout), and the run's pull request must
        // still carry the file.
        for (domain, paths) in written_paths(receipt) {
            let mut by_loop: Vec<(Option<crystalline_core::automation::Loop>, Vec<String>)> =
                Vec::new();
            for path in paths {
                let lp = if agent {
                    Some(crate::agent_gate::loop_of_write(bound, &path))
                } else {
                    bound
                };
                match by_loop.iter_mut().find(|(l, _)| *l == lp) {
                    Some((_, group)) => group.push(path),
                    None => by_loop.push((lp, vec![path])),
                }
            }
            for (lp, paths) in by_loop {
                let paths: Vec<crystalline_index::WrittenPath> = paths
                    .into_iter()
                    .map(|path| crystalline_index::WrittenPath {
                        checksum: crystalline_engine::run_writes::checksum_of(&domain, &path),
                        path,
                    })
                    .collect();
                if let Err(e) = self
                    .engine
                    .note_written_in(&domain, &holder, lp, &paths)
                    .await
                {
                    tracing::warn!("noting a run's writes in '{domain}': {e}");
                }
            }
        }
    }

    /// `read_engram` for one caller.
    async fn read_core(&self, p: ReadParams, caller: &Caller) -> Result<Value, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let scope = &caller.scope;
        // An `assets/` identifier names an attachment, which this answers
        // itself: its bytes as this caller sees the domain, through the same
        // gated seam `resources/read` reads through.
        if let Some(path) = crate::engine::attachment_identifier(&p.identifier) {
            let Some(domain) = p.domain.as_deref() else {
                return Err(to_error(EngineError::Invalid(format!(
                    "reading the file '{path}' needs domain, the domain that holds it"
                ))));
            };
            let (bytes, row) = self
                .file_bytes(
                    ContentKind::Engram,
                    domain,
                    &path,
                    scope,
                    &remote_reflection_caller(caller),
                )
                .await
                .map_err(to_error)?;
            return Ok(crate::engine::file_answer(domain, bytes, &row));
        }
        // A link presented here binds it to this account and opens the draft
        // for this holder, so the read below answers the draft it names and a
        // later edit of that page lands in its author's copy. The read itself
        // needs no join - a grant is what a read crosses on - but an agent
        // that was handed a link and is reading with it has decided both, the
        // same way a person pressing the button in a browser has.
        //
        // **A refused JOIN is not a failed READ, and the type is what says so.**
        // A grantee who may read the draft and not edit it, and one already
        // working in as many drafts as this instance keeps open for one
        // account, are [`crate::engine::OpenedLink::ReadOnly`] rather than
        // errors: each redeemed the link and asked for exactly what their
        // grant is for. Every way the link itself opens NOTHING is still an
        // error and is raised here - a dead link, a draft that has gone, a
        // caller with no account at all - because that caller is reading a
        // page they were told they had been given, and answering them the
        // domain's own page in silence would let them report it as somebody's
        // draft.
        if let Some(token) = p.share_link.as_deref() {
            self.enter_draft_for(scope, caller.holder.clone(), token)
                .await
                .map_err(to_error)?;
        }
        // Reading somebody's open document is being in the room with them,
        // for as long as the claim stands: the strip names this agent while
        // it works, exactly as it names a person who has the page open.
        let mut value = self
            .engine
            .read_engram_present(&p, scope, caller.peer().as_ref())
            .await
            .map_err(to_error)?;
        // The page this caller opens the engram at, worked out here because
        // the base is a fact about the caller rather than about the engram.
        crate::web_url::attach_engram_url(&mut value, &caller.base);
        Ok(value)
    }

    /// `edit_engram` for one caller.
    async fn edit_core(&self, p: EditParams, caller: &Caller) -> Result<Verdict, ErrorData> {
        let mut p = self.localized_in(p, &caller.scope).await?;
        // The model an agent reports is client-supplied text exactly as the
        // client identity is, so it is sanitized the same way and an id that
        // sanitizes away counts as none reported. Belt and braces rather than
        // the load-bearing pass: `Engine::stamped_model` sanitizes whatever
        // reaches it, which is what covers the surfaces that never come through
        // here (the CLI and the control socket decode these params themselves).
        // Whether the model is recorded at all is the engine's call rather than
        // this one either: it resolves the actor the write lands under, and a
        // person's write never carries a model.
        p.model = p
            .model
            .as_deref()
            .map(sanitize_actor)
            .filter(|m| !m.is_empty());
        let scope = &caller.scope;
        // The MANIFEST of a read-only domain is where its switch lives, and
        // over MCP nobody switches it off (spec A-1): any edit of it is this
        // refusal. After the visibility screen, so a stranger learns nothing.
        if self.engine.domain_is_read_only(&p.domain).await {
            self.engine
                .require_domain(&p.domain, scope)
                .await
                .map_err(to_error)?;
            if self.engine.names_manifest(&p.domain, &p.identifier).await {
                return Ok(Verdict::Refused(mcp_unlock_refusal(&p.domain)));
            }
        }
        let admitted = match self
            .refuse_unwritable_at(&p.domain, ManifestTarget::Engram(&p.identifier), scope)
            .await?
        {
            WriteGate::Refused(refusal) => return Ok(Verdict::Refused(refusal)),
            WriteGate::Writer => false,
            WriteGate::Manager => true,
        };
        // Which draft this edit is inside, if any: the link presented on this
        // call, or - for a session already inside one - the join whose draft
        // the identifier names. An edit of anything else in that domain is the
        // session's own, exactly as it was before it joined anything.
        let join = match p.share_link.as_deref() {
            Some(token) => Some(
                self.joined_by_holder(scope, caller.holder.clone(), token)
                    .await?,
            ),
            None => {
                self.joined_for_holder(scope, caller.holder.as_ref(), &p.domain, &p.identifier)
                    .await
            }
        };
        let receipt = match manager_write::admitted(
            admitted,
            self.engine.edit_engram_present(
                &p,
                caller.actor().as_deref(),
                scope,
                join.as_ref(),
                caller.peer().as_ref(),
            ),
        )
        .await
        {
            Ok(receipt) => receipt,
            Err(e) => return overlay_refusal(e).map(Verdict::Refused),
        };
        // `for_edit` is `None` for `set_frontmatter` and for any operation that
        // carried no content, which is what keeps a lifecycle flip silent.
        let receipt = match SimilarProbe::for_edit(&p) {
            Some(probe) => self.with_similar(receipt, probe, scope).await,
            None => receipt,
        };
        self.note_run_writes(caller, &receipt).await;
        Ok(done_written(receipt, &caller.base))
    }

    /// `move_engram` for one caller. It never asks.
    async fn move_core(&self, p: MoveParams, caller: &Caller) -> Result<Verdict, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let scope = &caller.scope;
        // Both ends, because a move writes at both: a caller who may write only
        // one of the two could otherwise carry knowledge out of a private
        // domain into a shared one, or into a domain it was never invited to.
        // A destination it may not see answers the same not-found the source
        // would - naming a domain is not a way to learn that it exists.
        //
        // The destination is gated whether or not it repeats the source's
        // spelling: an omitted or equal `destination_domain` means the source
        // domain, which the first gate already passed, so the second call is a
        // no-op there rather than a case to skip - and a skip is how a check
        // goes missing when the two spellings stop coinciding.
        //
        // Read exactly as `Engine::move_engram` reads it, untrimmed and
        // unfiltered, the way the REST move route reads it too: a gate that
        // normalizes what the verb does not is gating a different string from
        // the one that gets written to, which is the same disagreement between
        // the gate and the engine that this gate exists to end.
        //
        // A move of the MANIFEST, or onto it, is never a manager's write
        // over the capped gate (`Engine::writes_manifest_as_manager`).
        let destination = p.destination_domain.as_deref().unwrap_or(&p.domain);
        for end in [p.domain.as_str(), destination] {
            if let Some(refusal) = self.refuse_unwritable(end, scope).await? {
                return Ok(Verdict::Refused(refusal));
            }
        }
        let mut receipt = match self
            .engine
            .move_engram_as(&p, caller.actor().as_deref(), scope)
            .await
        {
            Ok(receipt) => receipt,
            Err(e) => return overlay_refusal(e).map(Verdict::Refused),
        };
        self.note_run_writes(caller, &receipt).await;
        // The page address lands on `to` and nowhere else: `from` is the
        // address the engram stopped answering to.
        if let Some(to) = receipt.get_mut("to") {
            crate::web_url::attach_engram_url(to, &caller.base);
        }
        Ok(Verdict::Done(receipt))
    }

    /// `split_engram` for one caller. It never asks.
    async fn split_core(&self, p: SplitParams, caller: &Caller) -> Result<Verdict, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        // One domain, because a split writes twice inside it: the new engram
        // lands in the source's domain, so the source's gate is the whole gate.
        let scope = &caller.scope;
        if let Some(refusal) = self.refuse_unwritable(&p.domain, scope).await? {
            return Ok(Verdict::Refused(refusal));
        }
        let mut left = Vec::new();
        let receipt = match self
            .engine
            .split_engram_noting(&p, caller.actor().as_deref(), scope, &mut left)
            .await
        {
            Ok(receipt) => receipt,
            Err(e) => {
                // A split that failed after it changed files on disk still
                // leaves them for the run's pull request to carry.
                for (domain, path) in left {
                    let written = json!({ "domain": domain, "path": path });
                    self.note_run_writes(caller, &written).await;
                }
                return overlay_refusal(e).map(Verdict::Refused);
            }
        };
        self.note_run_writes(caller, &receipt).await;
        Ok(Verdict::Done(receipt))
    }

    /// `delete_engram` for one caller.
    async fn delete_core(&self, p: DeleteParams, caller: &Caller) -> Result<Verdict, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let scope = &caller.scope;
        let admitted = match self
            .refuse_unwritable_at(&p.domain, ManifestTarget::Engram(&p.identifier), scope)
            .await?
        {
            WriteGate::Refused(refusal) => return Ok(Verdict::Refused(refusal)),
            WriteGate::Writer => false,
            WriteGate::Manager => true,
        };
        let receipt = match manager_write::admitted(
            admitted,
            self.engine
                .delete_engram_as(&p, caller.actor().as_deref(), scope),
        )
        .await
        {
            Ok(receipt) => receipt,
            Err(e) => return overlay_refusal(e).map(Verdict::Refused),
        };
        self.note_run_writes(caller, &receipt).await;
        Ok(Verdict::Done(receipt))
    }

    /// `search_engrams` for one caller.
    async fn search_engrams_core(
        &self,
        p: SearchParams,
        caller: &Caller,
    ) -> Result<Value, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let mut v = self
            .engine
            .search_engrams(&p, &caller.scope)
            .await
            .map_err(to_error)?;
        // A filter-only page dates its dated hits for the web listing; the
        // tool's rows keep one shape, which is what lets them encode as a
        // table.
        if let Some(hits) = v.get_mut("hits").and_then(Value::as_array_mut) {
            for hit in hits {
                if let Some(obj) = hit.as_object_mut() {
                    obj.remove("recorded_at");
                }
            }
        }
        crate::web_url::attach_template(&mut v, &caller.base);
        Ok(v)
    }

    /// `build_context` for one caller.
    async fn build_context_core(
        &self,
        p: ContextParams,
        caller: &Caller,
    ) -> Result<Value, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let mut v = self
            .engine
            .build_context(&p, &caller.scope)
            .await
            .map_err(to_error)?;
        crate::web_url::attach_template(&mut v, &caller.base);
        Ok(v)
    }

    /// `recent_activity` for one caller.
    async fn recent_activity_core(
        &self,
        p: RecentParams,
        caller: &Caller,
    ) -> Result<Value, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let mut v = self
            .engine
            .recent_activity(&p, &caller.scope)
            .await
            .map_err(to_error)?;
        crate::web_url::attach_template(&mut v, &caller.base);
        Ok(v)
    }

    /// `list_domains` for one caller.
    async fn list_domains_core(
        &self,
        p: ListDomainsParams,
        caller: &Caller,
    ) -> Result<Value, ErrorData> {
        let v = self
            .engine
            .list_domains(&p, &caller.scope)
            .await
            .map_err(to_error)?;
        Ok(v)
    }

    /// `browse_domain` for one caller.
    async fn browse_domain_core(
        &self,
        p: BrowseParams,
        caller: &Caller,
    ) -> Result<Value, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let mut v = self
            .engine
            .browse_domain(&p, &caller.scope)
            .await
            .map_err(to_error)?;
        // The per-folder counts are for a drawn tree; an agent descends by
        // name, and the tool's answer keeps its shape.
        if let Some(obj) = v.as_object_mut() {
            obj.remove("folder_counts");
        }
        crate::web_url::attach_template(&mut v, &caller.base);
        Ok(v)
    }

    /// `validate_engrams` for one caller.
    async fn validate_engrams_core(
        &self,
        p: ValidateParams,
        caller: &Caller,
    ) -> Result<Value, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let v = self
            .engine
            .validate_engrams(&p, &caller.scope)
            .await
            .map_err(to_error)?;
        Ok(v)
    }

    /// `infer_schema` for one caller.
    async fn infer_schema_core(&self, p: InferParams, caller: &Caller) -> Result<Value, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let v = self
            .engine
            .infer_schema(&p, &caller.scope)
            .await
            .map_err(to_error)?;
        Ok(v)
    }

    /// `vocabulary` for one caller.
    async fn vocabulary_core(
        &self,
        p: VocabularyParams,
        caller: &Caller,
    ) -> Result<Value, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let v = self
            .engine
            .vocabulary(&p, &caller.scope)
            .await
            .map_err(to_error)?;
        Ok(v)
    }

    /// `evolve_engrams` for one caller.
    async fn evolve_engrams_core(
        &self,
        p: EvolveParams,
        caller: &Caller,
    ) -> Result<Value, ErrorData> {
        let p = self.localized_in(p, &caller.scope).await?;
        let v = self
            .engine
            .evolve_engrams(&p, &caller.scope)
            .await
            .map_err(to_error)?;
        Ok(v)
    }

    /// A finished tool answer with the pending rename line appended, the
    /// first time in this session that an answer names a domain whose
    /// MANIFEST `domain_name` a sync saw change
    /// ([`Engine::rename_guidance_once`]).
    ///
    /// The domain is the answer's top-level `domain`, read off the first
    /// text block up to the trailer rule ([`ok`]), so a read and a write
    /// verb are covered alike. The line goes after the receipt as a trailer
    /// the way [`McpServer::nudged`] adds one: a rule and the sentence, which
    /// leaves the JSON in front of the rule as it was. An error, an answer
    /// that is not a JSON object (a TOON listing) or one with no top-level
    /// `domain` is handed back unchanged, and so is the answer of a caller
    /// (`scope`) who may not rename the domain: the line asks for a step only
    /// such a caller can take.
    async fn with_rename_guidance(
        &self,
        mut result: CallToolResult,
        session: &str,
        scope: &Scope,
    ) -> CallToolResult {
        if result.is_error == Some(true) {
            return result;
        }
        let Some(ContentBlock::Text(text)) = result.content.first_mut() else {
            return result;
        };
        let receipt = text.text.split("\n\n---\n").next().unwrap_or_default();
        let Some(domain) = serde_json::from_str::<Value>(receipt)
            .ok()
            .and_then(|value| value.get("domain")?.as_str().map(str::to_string))
        else {
            return result;
        };
        if let Some(line) = self
            .engine
            .rename_guidance_once(session, &domain, scope)
            .await
        {
            text.text.push_str(&format!("\n\n---\n{line}"));
        }
        result
    }

    /// A write verb's [`Verdict`] as the MCP answer: the receipt rendered by
    /// `render` with the ride-along trailer after it, a refusal as a tool
    /// error.
    async fn answered(
        &self,
        verdict: Verdict,
        caller: &Caller,
        render: fn(Value) -> Result<CallToolResult, ErrorData>,
    ) -> Result<CallToolResult, ErrorData> {
        match verdict {
            Verdict::Done(receipt) => Ok(self.nudged(render(receipt)?, caller).await),
            Verdict::Refused(text) => refuse(text),
        }
    }
}

/// A stable key for the session a tool call belongs to, for what is said
/// once per session: the call's [`crate::join::Holder`] (a stdio server, an
/// MCP session, a sessionless token's account), else its account, else the
/// instance itself.
fn session_key(holder: Option<crate::join::Holder>, account: Option<String>) -> String {
    use crate::join::Holder;
    match (holder, account) {
        (Some(Holder::Browser(csrf)), _) => format!("browser:{csrf}"),
        (Some(Holder::McpSession(id)), _) => format!("mcp-session:{id}"),
        (Some(Holder::Process(n)), _) => format!("process:{n}"),
        (Some(Holder::Forwarded { account, session }), _) => {
            format!("forwarded:{account}:{session}")
        }
        (Some(Holder::Token(account)), _) | (None, Some(account)) => format!("account:{account}"),
        (None, None) => "instance".to_string(),
    }
}

/// What [`McpServer::configure_instance_core`] answered: the settings page
/// (rendered as a list on an MCP session), another answer (a GitHub connect
/// or link, rendered as JSON), or a refusal.
enum InstanceAnswer {
    Settings(Value),
    Done(Value),
    Refused(String),
}

/// Why a remote `tool` call did not produce an answer.
pub(crate) enum RemoteToolError {
    /// Refused in the words an MCP call by the same caller gets as a tool
    /// error: a write gate, a live document, a call off the allow-list.
    Refused(String),
    /// The arguments did not parse, or the engine failed: the message an MCP
    /// call gets as its protocol error. `invalid` is whether that error is an
    /// input error (`invalid_params`: a missing page, an unparsable filter),
    /// which the envelope marks so a connected machine answers it as the same
    /// protocol error.
    Failed { message: String, invalid: bool },
    /// Refused as the call stands, in `message` (an argument error when
    /// `invalid`), and a person may lift the refusal: the envelope carries
    /// `question` as its `confirm` member beside the refusal, for the
    /// machine that forwarded the call to put to its person (see
    /// [`remote_question`]).
    Confirm {
        message: String,
        invalid: bool,
        question: crystalline_remote::Question,
    },
}

impl RemoteToolError {
    /// The sentence the envelope carries.
    pub(crate) fn into_message(self) -> String {
        match self {
            RemoteToolError::Refused(text)
            | RemoteToolError::Failed { message: text, .. }
            | RemoteToolError::Confirm { message: text, .. } => text,
        }
    }

    /// Whether the envelope marks this error as an argument error.
    pub(crate) fn is_invalid(&self) -> bool {
        matches!(self, RemoteToolError::Failed { invalid: true, .. })
    }
}

/// The kind of the question a Reflection write that cites a narrower domain
/// asks ([`crystalline_remote::Question::kind`]).
pub(crate) const DISCLOSE_KIND: &str = "disclose";

/// A question a forwarded verb puts back to the machine that forwarded it,
/// asked about `basis` (the engine's own digest of what the question is
/// about). The basis travels as [`remote_basis`] of it, never as itself.
///
/// **The server half of the confirmation round trip.** A verb that a
/// person may confirm adopts it in three lines inside its
/// [`McpServer::remote_tool`] arm: work out the question the direct handler
/// would ask (nothing for a caller that acts for a run), let
/// [`remote_confirms`] decide whether the call's `confirm` answers it, and
/// when the verb is refused without one, answer
/// `RemoteToolError::Confirm { message, question: remote_question(..) }`.
/// The local half is [`McpServer::mounted_confirmed`].
pub(crate) fn remote_question(
    kind: &str,
    question: String,
    basis: &str,
) -> crystalline_remote::Question {
    crystalline_remote::Question {
        kind: kind.to_string(),
        question,
        basis: remote_basis(basis),
    }
}

/// What a question's basis travels as: a digest of it, so the facts it was
/// worked out from (who reads a page, its repository) never leave the
/// server, and a confirmation can only echo it.
fn remote_basis(basis: &str) -> String {
    crystalline_core::provision::receipt::sha256_hex(format!("confirm\n{basis}").as_bytes())
}

/// Whether a forwarded call's `confirm` answers the question of `kind` that
/// would be asked on `basis` now. The server works the basis out again for
/// every call, so a yes to a question asked before what it was about changed
/// counts for nothing, and the call is asked again. Only a request's
/// top-level `confirm` is read, which only an account's token reaches (an
/// agent token never gets to `tool`); nothing in the arguments counts.
pub(crate) fn remote_confirms(
    confirm: Option<&crystalline_remote::Confirmation>,
    kind: &str,
    basis: &str,
) -> bool {
    confirm.is_some_and(|c| c.kind == kind && c.basis == remote_basis(basis))
}

/// A remote call's `args` as the params the MCP handler of the same verb
/// parses.
fn remote_args<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, RemoteToolError> {
    serde_json::from_value(args).map_err(|e| RemoteToolError::Failed {
        message: format!("invalid arguments: {e}"),
        invalid: true,
    })
}

/// A verb core's answer for a remote caller: the raw receipt, or the refusal
/// or error message an MCP call would carry.
fn remote_verdict(verdict: Result<Verdict, ErrorData>) -> Result<Value, RemoteToolError> {
    match verdict {
        Ok(Verdict::Done(value)) => Ok(value),
        Ok(Verdict::Refused(text)) => Err(RemoteToolError::Refused(text)),
        Err(error) => Err(remote_failed(error)),
    }
}

/// Whether an MCP error is an argument error: one [`to_error`] marked with
/// the `kind` of the class (a missing page, an unknown or ambiguous domain,
/// a conflict, an invalid value). A refusal, which the same `invalid_params`
/// code also carries, is not.
fn is_argument_error(error: &ErrorData) -> bool {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("kind"))
        .and_then(Value::as_str)
        == Some(crystalline_remote::INVALID_KIND)
}

/// An MCP error as a remote answer. An argument error is marked as one (the
/// envelope's `kind`); a refusal and a server-side error are not.
fn remote_failed(error: ErrorData) -> RemoteToolError {
    RemoteToolError::Failed {
        invalid: is_argument_error(&error),
        message: error.message.to_string(),
    }
}

/// The Reflection caller of a remote `tool` call: the token's account under
/// its own scope, named the way its writes are recorded (decision D11). Never
/// the MCP open tier: a remote call always carries a token. None of the
/// four arms goes through `refuse_unwritable`; the reflection gate decides,
/// as it does for the MCP handlers.
fn remote_reflection_caller(caller: &Caller) -> ReflectionCaller {
    let name = caller.actor().unwrap_or_else(|| "agent".to_string());
    ReflectionCaller::agent(caller.scope.clone(), &name, false)
}

/// An engine error of a Reflection arm as a remote answer: a refusal keeps
/// its own words, everything else as `to_error` maps it.
fn remote_engine(e: EngineError) -> RemoteToolError {
    match e {
        EngineError::Refused(text)
        | EngineError::Forbidden(text)
        | EngineError::DomainReadOnly(text) => RemoteToolError::Refused(text),
        other => remote_failed(to_error(other)),
    }
}

/// A verb core's [`Verdict`] as an MCP answer: the value rendered by
/// `render`, a refusal as a tool error the model reads.
fn shown(
    verdict: Result<Verdict, ErrorData>,
    render: impl FnOnce(Value) -> Result<CallToolResult, ErrorData>,
) -> Result<CallToolResult, ErrorData> {
    match verdict? {
        Verdict::Done(value) => render(value),
        Verdict::Refused(text) => refuse(text),
    }
}

/// An engine error of a collaboration verb as a [`Verdict`]: the teaching
/// text a caller must read as a refusal, every other error as it maps.
fn overlay_verdict(e: EngineError) -> Result<Verdict, ErrorData> {
    overlay_refusal(e).map(Verdict::Refused)
}

/// The kind of the question a removal of a domain asks
/// ([`crystalline_remote::Question::kind`]): asked like a discard, with the
/// box checked and only of a client that can put it to its person.
pub(crate) const REMOVE_DOMAIN_KIND: &str = "remove_domain";

/// What a removal of `domain` that was not confirmed answers.
fn removal_not_confirmed(domain: &str) -> String {
    format!(
        "The removal was not confirmed, so domain '{domain}' is still registered and nothing \
         was touched. Call remove_domain again if the user asks for it."
    )
}

/// What a connected machine reads when it asks this server for a folder
/// domain: a folder is a place on the disk of the machine that holds it.
const REMOTE_FOLDER_REFUSAL: &str = "a folder domain lives on the disk of the machine that holds it, so a connected machine creates a virtual or team domain here instead";

/// An engine error of a removal as a remote answer: the refusals a direct
/// session shows as a tool error keep their words, everything else maps as
/// `to_error` maps it ([`refusal_or_error`]).
fn remote_removal(e: EngineError) -> RemoteToolError {
    match e {
        EngineError::Forbidden(text)
        | EngineError::ConfirmationRequired(text)
        | EngineError::DomainReadOnly(text) => RemoteToolError::Refused(text),
        other => remote_failed(to_error(other)),
    }
}

/// The kind of the question a discard asks
/// ([`crystalline_remote::Question::kind`]).
pub(crate) const DISCARD_KIND: &str = "discard";

/// What a discard would undo, worked out before it asks: the question a
/// person reads and the basis a yes to it must match (the changes as they
/// stand, and the guard the caller named).
struct DiscardPreview {
    question: String,
    basis: String,
}

/// Who a forwarded call acts as on this server, as an authenticated HTTP
/// session of the same token would ([`McpServer::share_actor`]): an agent
/// of the loops as that agent, a person as their account. Never the
/// machine owner: a remote call is somebody else's.
fn remote_share_actor(caller: &Caller) -> ShareActor {
    match (&caller.scope, &caller.account) {
        (Scope::Agent { name, .. }, _) => ShareActor::Agent(name.clone()),
        (_, Some(account)) => ShareActor::Account(account.clone()),
        (_, None) => ShareActor::HttpAgent,
    }
}

/// What a call with `server` reads on a surface that never routes
/// ([`crystalline_remote::SERVER_NOT_ROUTED`]).
pub use crystalline_remote::SERVER_NOT_ROUTED;

/// The collaboration verbs and `configure` with a domain, as cores the MCP
/// handlers and a connected machine's `tool` call both run: one caller
/// scope and one share actor in, the raw answer or a refusal out. Every
/// gate the MCP handler had is inside, so a call through a connected
/// server is refused in the same words as a direct one (Task 13).
impl McpServer {
    /// `share_changes` for one caller.
    async fn share_core(
        &self,
        p: ShareChangesParams,
        scope: &Scope,
        actor: ShareActor,
    ) -> Result<Verdict, ErrorData> {
        let p = self.localized_in(p, scope).await?;
        if refused_collab_tool("share_changes", self.engine.github_enabled()) {
            return Ok(Verdict::Refused(RemoteError::NotEnabled.to_string()));
        }
        // Read-only first: it does not depend on the name, so it answers the
        // same for every domain, and it comes before the name check below.
        if self.engine.read_only() {
            return Err(to_error(EngineError::ReadOnly));
        }
        // A named domain this caller may not see is refused as an unregistered
        // one, and an unregistered name is refused right here too, with the
        // visible set: further in, an unscoped lookup would list every
        // registered domain, private ones included.
        //
        // The write gate, as REST's `share_now` has: sharing changes the
        // domain upstream, so a caller who may only read it, or whose write
        // list leaves it out, is refused here. A hidden or unregistered name
        // is still the unregistered not-found, from inside the gate. Who the
        // share goes out as is `github.share_identity`'s question, further in.
        if let Some(refusal) = self.refuse_unwritable(&p.domain, scope).await? {
            return Ok(Verdict::Refused(refusal));
        }
        // Nobody is asked: the agent's call is the go-ahead, so every plan
        // publishes on this call. The refusal an agent with no identity meets
        // here is teaching text - "connect with your MCP token and try again" -
        // and it is the same sentence a write of that domain answers, so it
        // goes back the same way: `isError` with the words in it, never a
        // protocol error the client renders opaquely. Every other engine error
        // keeps the shape it had.
        //
        // The share runs as a job (`Engine::run_share`) and this call waits
        // for its end: a session that closes meanwhile drops the wait, not
        // the share.
        match self
            .engine
            .run_share(
                &p.domain,
                crate::engine::ShareRequest {
                    title: p.title,
                    description: p.description,
                    proposal: p.proposal,
                    files: p.files,
                    as_proposal: p.as_proposal,
                },
                actor,
                None,
            )
            .await
        {
            Ok(crate::engine::ShareRun::Finished(shared)) => Ok(Verdict::Done(shared)),
            Ok(crate::engine::ShareRun::Running(job)) => Ok(Verdict::Done(job.view())),
            Err(e) => overlay_verdict(e),
        }
    }

    /// `update_domain` for one caller.
    async fn update_core(
        &self,
        p: UpdateDomainParams,
        scope: &Scope,
    ) -> Result<Verdict, ErrorData> {
        let p = self.localized_in(p, scope).await?;
        if refused_collab_tool("update_domain", self.engine.github_enabled()) {
            return Ok(Verdict::Refused(RemoteError::NotEnabled.to_string()));
        }
        if let Some(domain) = p.domain.as_deref() {
            self.engine
                .require_domain(domain, scope)
                .await
                .map_err(to_error)?;
        }
        // Reading the review feedback is open to whoever may read the domain;
        // starting a pull is not (see `may_start_origin_pull`). A caller that
        // may not pull gets the feedback the last pull stored, and the answer
        // says nothing was pulled.
        if !self.may_start_origin_pull(scope, p.domain.as_deref()).await {
            return self
                .engine
                .origin_feedback(p.domain.as_deref(), scope)
                .await
                .map(Verdict::Done)
                .map_err(to_error);
        }
        // A pull can rewrite a domain's MANIFEST or bring a skill engram, so
        // `Engine::provisioning_offered` can flip here too (as it can on any
        // sync), and like `add_domain` that announces nothing: the
        // gate it feeds refuses at call time instead of shaping a list.
        self.engine
            .origin_update(p.domain.as_deref(), scope)
            .await
            .map(Verdict::Done)
            .map_err(to_error)
    }

    /// `origin_status` for one caller.
    async fn status_core(
        &self,
        p: OriginStatusParams,
        scope: &Scope,
    ) -> Result<Verdict, ErrorData> {
        let p = self.localized_in(p, scope).await?;
        if refused_collab_tool("origin_status", self.engine.github_enabled()) {
            return Ok(Verdict::Refused(RemoteError::NotEnabled.to_string()));
        }
        if let Some(domain) = p.domain.as_deref() {
            self.engine
                .require_domain(domain, scope)
                .await
                .map_err(to_error)?;
        }
        self.engine
            .origin_status(p.domain.as_deref(), p.detail, p.diff, scope)
            .await
            .map(|v| Verdict::Done(lean_origin_status(v)))
            .map_err(to_error)
    }

    /// `resolve_conflict` for one caller.
    async fn resolve_core(
        &self,
        p: ResolveConflictParams,
        scope: &Scope,
        actor: ShareActor,
    ) -> Result<Verdict, ErrorData> {
        let p = self.localized_in(p, scope).await?;
        if refused_collab_tool("resolve_conflict", self.engine.github_enabled()) {
            return Ok(Verdict::Refused(RemoteError::NotEnabled.to_string()));
        }
        // Read-only first: it does not depend on the name, so it answers the
        // same for every domain, and it comes before the name check below.
        if self.engine.read_only() {
            return Err(to_error(EngineError::ReadOnly));
        }
        // A malformed explicit resolution is refused first: that check does not
        // depend on the name, so it answers the same for every domain.
        if let Some(resolution) = p.resolution.as_deref() {
            resolution_parts(resolution, p.content.as_deref())?;
        }
        // On a read-only domain any resolution of the MANIFEST may drop the
        // lock (the team's side of a lock switched on here has none), and
        // over MCP nobody switches it off (spec A-1). After the visibility
        // screen, so a stranger learns nothing. REST keeps it for a person.
        if self.engine.domain_is_read_only(&p.domain).await {
            self.engine
                .require_domain(&p.domain, scope)
                .await
                .map_err(to_error)?;
            if names_manifest_path(&p.path) {
                return Ok(Verdict::Refused(mcp_unlock_refusal(&p.domain)));
            }
        }
        // The write gate its REST twin `resolve_conflict` has (`require_domain_write`).
        if let Some(refusal) = self.refuse_unwritable(&p.domain, scope).await? {
            return Ok(Verdict::Refused(refusal));
        }
        // The resolution comes from the call's own arguments for every peer,
        // and a call that named none is refused in words that name the
        // argument to pass: nobody is asked to choose a side.
        let Some(resolution) = p.resolution.as_deref() else {
            return Ok(Verdict::Refused(RESOLVE_NEEDS_RESOLUTION.to_string()));
        };
        let (keep, content) = resolution_parts(resolution, p.content.as_deref())?;
        // The same teaching refusal a share answers: settling a conflict in a
        // reviewing domain settles it in somebody's draft, so an agent with no
        // identity is told how to get one rather than handed a protocol error.
        match self
            .engine
            .origin_resolve_expecting(
                &p.domain,
                &p.path,
                keep,
                content,
                p.expected_upstream_sha256.as_deref(),
                actor,
            )
            .await
        {
            Ok(settled) => Ok(Verdict::Done(settled)),
            Err(e) => overlay_verdict(e),
        }
    }

    /// `withdraw_proposal` for one caller.
    async fn withdraw_core(
        &self,
        p: WithdrawProposalParams,
        scope: &Scope,
        actor: ShareActor,
    ) -> Result<Verdict, ErrorData> {
        let p = self.localized_in(p, scope).await?;
        if refused_collab_tool("withdraw_proposal", self.engine.github_enabled()) {
            return Ok(Verdict::Refused(RemoteError::NotEnabled.to_string()));
        }
        // Read-only first: it does not depend on the name, so it answers the
        // same for every domain, and it comes before the name check below.
        if self.engine.read_only() {
            return Err(to_error(EngineError::ReadOnly));
        }
        // The write gate its REST twin `withdraw_proposal` has (`require_domain_write`).
        if let Some(refusal) = self.refuse_unwritable(&p.domain, scope).await? {
            return Ok(Verdict::Refused(refusal));
        }
        let revert = p.revert.unwrap_or(false);
        // Nobody is asked: the agent's call is the go-ahead. Teaching text
        // rather than a protocol error, for the reason `share_changes` answers
        // it that way: a withdrawal in a reviewing domain is a withdrawal of
        // somebody's proposal of their draft.
        match self
            .engine
            .origin_withdraw(&p.domain, p.proposal, revert, actor)
            .await
        {
            Ok(withdrawn) => Ok(Verdict::Done(withdrawn)),
            Err(e) => overlay_verdict(e),
        }
    }

    /// Every gate `discard_changes` passes before it asks or acts: the
    /// params localized for `scope`, or the refusal the caller reads.
    async fn discard_gate(
        &self,
        p: DiscardChangesParams,
        scope: &Scope,
    ) -> Result<Result<DiscardChangesParams, String>, ErrorData> {
        let p = self.localized_in(p, scope).await?;
        if refused_collab_tool("discard_changes", self.engine.github_enabled()) {
            return Ok(Err(RemoteError::NotEnabled.to_string()));
        }
        if self.engine.read_only() {
            return Err(to_error(EngineError::ReadOnly));
        }
        // On a read-only domain a discard of the MANIFEST puts the team's copy
        // back, which on a team domain whose lock was switched on here is a
        // switch-off, and over MCP nobody switches it off (spec A-1). After
        // the visibility screen, so a stranger learns nothing, and before the
        // confirmation question. REST keeps the discard for a person.
        if self.engine.domain_is_read_only(&p.domain).await {
            self.engine
                .require_domain(&p.domain, scope)
                .await
                .map_err(to_error)?;
            if p.paths.iter().any(|path| names_manifest_path(path)) {
                return Ok(Err(mcp_unlock_refusal(&p.domain)));
            }
        }
        // The write gate its REST twin `discard_domain_changes` has
        // (`require_domain_write`), ahead of the confirmation question so no
        // question is put about a discard that would refuse anyway.
        if let Some(refusal) = self.refuse_unwritable(&p.domain, scope).await? {
            return Ok(Err(refusal));
        }
        Ok(Ok(p))
    }

    /// The question `discard_changes` asks before it acts, or the refusal
    /// of a named path the change list does not carry: never a question
    /// about an action that would refuse anyway (the rule `remove_domain`
    /// states).
    async fn discard_preview(
        &self,
        p: &DiscardChangesParams,
        actor: &ShareActor,
    ) -> Result<Result<DiscardPreview, String>, ErrorData> {
        let expected = p.expected.clone().unwrap_or_default();
        // The preview is the list narrowed to the named paths, and a path the
        // list does not carry refuses here, by name.
        let listed = match self.engine.local_changes(&p.domain, actor).await {
            Ok(listed) => listed,
            Err(e) => {
                return overlay_refusal(e).map(Err);
            }
        };
        let known: Vec<Value> = listed["changes"].as_array().cloned().unwrap_or_default();
        let mut chosen = Vec::new();
        let mut unknown = Vec::new();
        for path in &p.paths {
            match known.iter().find(|c| c["path"] == json!(path)) {
                Some(change) => chosen.push(change.clone()),
                None => unknown.push(path.clone()),
            }
        }
        if !unknown.is_empty() {
            return Ok(Err(format!(
                "not among this domain's unshared changes: {}; take the paths from origin_status with detail: true, which lists every file that differs",
                unknown.join(", ")
            )));
        }
        // Guarded only where the caller actually named a digest for one of
        // these paths: an `expected` map that names none of them guards
        // nothing.
        let guarded = p.paths.iter().any(|path| expected.contains_key(path));
        let reviewing = listed["mode"] == json!("review");
        let basis = json!({ "domain": p.domain, "changes": chosen, "expected": expected });
        Ok(Ok(DiscardPreview {
            question: discard_question(&p.domain, &chosen, guarded, reviewing),
            basis: basis.to_string(),
        }))
    }

    /// The discard itself, once it may go ahead.
    async fn discard_now(
        &self,
        p: &DiscardChangesParams,
        actor: &ShareActor,
    ) -> Result<Verdict, ErrorData> {
        let expected = p.expected.clone().unwrap_or_default();
        let targets: Vec<DiscardTarget> = p
            .paths
            .iter()
            .map(|path| DiscardTarget {
                path: path.clone(),
                sha256: expected.get(path).cloned(),
            })
            .collect();
        match self
            .engine
            .discard_local_changes(&p.domain, &targets, actor)
            .await
        {
            Ok(report) => Ok(Verdict::Done(report)),
            Err(e) => overlay_verdict(e),
        }
    }

    /// `add_domain` for one caller, the body the MCP handler and a connected
    /// machine's `tool` call both run (Task 15), so a refusal reads the same
    /// through both doors. `progress` carries the stage boundaries of a
    /// team domain's download to the caller's client, when it has one.
    async fn add_domain_core(
        &self,
        p: AddDomainParams,
        scope: &Scope,
        progress: Option<crate::engine::OriginProgress>,
    ) -> Result<Verdict, ErrorData> {
        // Read-only first, matching `configure` and `remove_domain`: on an
        // instance where nobody may register a domain, "this instance is
        // read-only" is the more useful of the two true answers, and it is the
        // one that does not depend on who is asking.
        if self.engine.read_only() {
            return Err(to_error(EngineError::ReadOnly));
        }
        // Then the role: registering a domain changes what this instance is, so
        // it is gated before anything is validated - an agent that may not
        // create one is told so rather than told its arguments were wrong.
        if let Some(refusal) = self.refuse_instance_change(scope) {
            return Ok(Verdict::Refused(refusal.to_string()));
        }
        if p.repo.is_some() && p.is_virtual {
            return Err(to_error(EngineError::Invalid(
                "add_domain: repo and virtual are mutually exclusive; a team domain is file-backed"
                    .to_string(),
            )));
        }
        if p.repo.is_none() && p.readers.is_some() {
            return Err(to_error(EngineError::Invalid(
                "add_domain: readers is for a team domain only; pass it with repo".to_string(),
            )));
        }
        // On an instance with a GitHub App, access to a team domain follows
        // GitHub and the agent has to say who may read it: asked here in the
        // tool's own words, before anything is fetched. The engine refuses
        // the same way for every other surface.
        // Only once collaboration is on: off, the engine's own refusal says
        // that first, which is the thing to fix.
        if p.repo.is_some()
            && p.readers.is_none()
            && self.engine.config().github_enabled()
            && self.engine.github_app_configured()
        {
            return Err(to_error(EngineError::Invalid(
                ADD_DOMAIN_NEEDS_READERS.to_string(),
            )));
        }

        // A newly added (or adopted) domain may already carry a MANIFEST that
        // declares a `Provisioning` section or a skill engram, so
        // `Engine::provisioning_offered` can flip on this call. That no
        // longer moves any list - `provision` is listed whatever is declared
        // and refuses its mutating actions instead - so nothing is
        // announced; see [`McpServer::listen`].
        // The scope decides only how a note names a connected server: by
        // name for the machine owner, not at all for an HTTP caller.
        let result: Result<Value, EngineError> = if let Some(repo) = p.repo.as_deref() {
            // Caught here rather than left to the engine's own url building:
            // the same shared check the JSON API's create and domain-name
            // peek use (crates/remote/src/github/mod.rs), so a malformed
            // `repo` or `path` is refused with one classification wherever
            // it is caught, before anything is asked of the forge.
            if let Err(e) = crystalline_remote::validate_repo(repo) {
                return Err(to_error(e.into()));
            }
            if let Some(path) = p.path.as_deref()
                && let Err(e) = crystalline_remote::validate_repo_path(path)
            {
                return Err(to_error(e.into()));
            }
            self.engine
                .origin_add_with_progress_as(
                    repo,
                    p.domain.as_deref(),
                    p.path.as_deref(),
                    p.branch.as_deref(),
                    p.folder.as_deref(),
                    p.readers,
                    progress,
                    scope,
                )
                .await
        } else if p.is_virtual {
            if p.folder.is_some() {
                Err(EngineError::Invalid(
                    "add_domain: a virtual domain has no folder; omit folder or drop virtual"
                        .to_string(),
                ))
            } else {
                match p.domain.as_deref() {
                    Some(domain) => self.engine.domain_add_virtual_as(domain, scope).await,
                    None => Err(EngineError::Invalid(
                        "add_domain: a virtual domain requires a domain name".to_string(),
                    )),
                }
            }
        } else {
            self.engine
                .domain_add_local_as(p.domain.as_deref(), p.folder.as_deref(), scope)
                .await
        };
        result.map(Verdict::Done).map_err(to_error)
    }

    /// `configure` without a domain for one caller: this instance's settings
    /// page, a change of it, or a GitHub connect, the body the MCP handler
    /// and a connected machine's `tool` call both run (Task 15). The page is
    /// a read open to every caller; every change is gated as an instance
    /// change, except an account's own GitHub link on an instance with a
    /// GitHub App. The settings page comes back as `Settings`, so the MCP
    /// side renders it as a list.
    async fn configure_instance_core(
        &self,
        p: ConfigureParams,
        scope: &Scope,
    ) -> Result<InstanceAnswer, ErrorData> {
        // A bare `configure` is the settings page, which is a read and stays
        // open to every caller of a read-write instance. Everything that
        // CHANGES this instance - a set, an unset, and the three connect
        // fields that decide which GitHub identity it acts as - is an
        // instance change and is gated as one.
        //
        // One exception: on an instance with a GitHub App, `connect` without
        // a token links the caller's own account to GitHub (a single-use link
        // the person opens), which changes nothing about the instance, so any
        // account may ask for it. `host` has no say there: the App fixes it.
        let app_link = p.token.is_none()
            && p.connect.as_deref() == Some("github")
            && self.engine.github_app_configured();
        let changes = !p.set.is_empty()
            || !p.unset.is_empty()
            || (p.connect.is_some() && !app_link)
            || p.token.is_some()
            || (p.host.is_some() && !app_link);
        if changes && let Some(refusal) = self.refuse_instance_change(scope) {
            return Ok(InstanceAnswer::Refused(refusal.to_string()));
        }
        // The instance's network, database and sign-in are the operator's,
        // changed only with the crystalline CLI. One operator key refuses
        // the whole call before anything in it is applied, the connect
        // fields included, and the refusal names neither the key's value nor
        // its current setting.
        if p.set
            .keys()
            .chain(p.unset.iter())
            .any(|key| crate::settings::is_operator_key(key))
        {
            return Ok(InstanceAnswer::Refused(
                crate::settings::OPERATOR_SETTING_REFUSAL.to_string(),
            ));
        }

        if app_link {
            return Ok(match self.github_link_core(scope)? {
                Verdict::Done(value) => InstanceAnswer::Done(value),
                Verdict::Refused(text) => InstanceAnswer::Refused(text),
            });
        }
        if p.token.is_some() || p.connect.is_some() {
            let result = match (p.token.as_deref(), p.connect.as_deref()) {
                (Some(token), _) => {
                    self.engine
                        .connect_with_token(token, p.host.as_deref())
                        .await
                }
                (None, Some("github")) => {
                    self.engine
                        .start_device_connect(p.host.as_deref(), p.restart)
                        .await
                }
                (None, Some(other)) => Err(EngineError::Invalid(format!(
                    "configure connect must be 'github', got '{other}'"
                ))),
                (None, None) => unreachable!("checked above: token or connect is set"),
            };
            return result.map(InstanceAnswer::Done).map_err(to_error);
        }

        // `github.enabled` gates the listing of six collaboration tools
        // ([`hidden_collab_tool`]), so a call that flips it moves this
        // server's tool list and owes subscribers an announcement. That does
        // not live here: it lives on `Engine::configure`, which every key in
        // this batch goes through and which the control socket and the REST
        // API write the same setting through, so the notification does not
        // depend on the route the flip took.
        //
        // The announcement therefore rides the individual key that flipped
        // rather than the batch. A `configure` that turns collaboration on and
        // then fails on a later key has still moved the list, has still
        // announced it, and reports what applied before it stopped.
        self.apply_settings(&p).await?;

        let admin = matches!(scope, Scope::Unrestricted | Scope::User { admin: true, .. });
        let mut snapshot = self
            .engine
            .configure_snapshot_for(admin)
            .await
            .map_err(to_error)?;
        snapshot["domain_settings"] = json!(CONFIGURE_DOMAIN_HINT);
        Ok(InstanceAnswer::Settings(snapshot))
    }

    /// `configure` with `connect: "github"` on an instance with a GitHub App:
    /// a single-use link for the person behind `scope` to open
    /// (`Engine::mint_github_link`), never the instance's own device flow.
    ///
    /// An unattended session is refused before anything else: it answers
    /// people it has never met. A caller that is not an account (the machine
    /// owner on stdio, an agent on an instance that does not make agents
    /// sign in) has nothing to link, so it is answered with the way that
    /// does exist. Without `service.public_url` there is no address to put
    /// in a link, so nothing is minted and the answer says so. A connected
    /// machine's `configure` with `server` gets the link as it is: it is
    /// relayed to its person unchanged, never kept or logged there.
    fn github_link_core(&self, scope: &Scope) -> Result<Verdict, ErrorData> {
        if crystalline_engine::read_limit::current().is_some() {
            return Ok(Verdict::Refused(
                crystalline_engine::engine::UNATTENDED_LINK.to_string(),
            ));
        }
        let (account, admin) = match scope {
            Scope::User { account, admin } => (account.clone(), *admin),
            Scope::Unrestricted => {
                return Ok(Verdict::Done(json!({
                    "connected": false,
                    "url": Value::Null,
                    "command": GITHUB_LINK_OWNER_COMMAND,
                    "next_steps": GITHUB_LINK_OWNER_STEPS,
                })));
            }
            // The agent identity stands in for the open tier on one governed
            // domain only; it is not the person behind this session.
            Scope::Anonymous | Scope::OpenTierIdentity { .. } | Scope::Agent { .. } => {
                return Ok(Verdict::Done(json!({
                    "connected": false,
                    "url": Value::Null,
                    "next_steps": GITHUB_LINK_ANONYMOUS_STEPS,
                })));
            }
        };
        let config = self.engine.config();
        let Some(public) = crystalline_engine::settings::public_base(&config) else {
            return Ok(Verdict::Done(json!({
                "connected": false,
                "url": Value::Null,
                "next_steps": if admin {
                    GITHUB_LINK_NO_PUBLIC_URL
                } else {
                    crate::engine::LinkSetupReason::NoPublicUrl.plain_sentence()
                },
            })));
        };
        let nonce = self.engine.mint_github_link(&account).map_err(to_error)?;
        Ok(Verdict::Done(json!({
            "connected": false,
            "url": public.join(&format!("/api/v1/github/link/go?n={nonce}")),
            "expires_in": crystalline_engine::pending::PENDING_TTL.as_secs(),
            "single_use": true,
            "account": account,
            "next_steps": format!(
                "Give this link to the person. They open it in a browser signed in to \
                 Crystalline as {account} and confirm at GitHub. It works once, within ten \
                 minutes, and only for that account."
            ),
        })))
    }

    /// `configure` with a domain for one caller: the view of how that domain
    /// behaves, or a change of it. A domain this caller may not see is the
    /// not-found a read of it gets; a refusal the engine raises is text the
    /// model reads.
    async fn configure_domain_core(
        &self,
        p: ConfigureParams,
        scope: &Scope,
    ) -> Result<Verdict, ErrorData> {
        if p.connect.is_some() || p.token.is_some() || p.host.is_some() || p.restart {
            return Ok(Verdict::Refused(CONFIGURE_DOMAIN_NO_CONNECT.to_string()));
        }
        // The operator keys stay out of configure whatever else the call names.
        if p.set
            .keys()
            .chain(p.unset.iter())
            .any(|key| crate::settings::is_operator_key(key))
        {
            return Ok(Verdict::Refused(
                crate::settings::OPERATOR_SETTING_REFUSAL.to_string(),
            ));
        }
        let p = self.localized_in(p, scope).await?;
        let domain = p.domain.clone().unwrap_or_default();
        let answer = if p.set.is_empty() && p.unset.is_empty() {
            self.engine.domain_settings(&domain, scope).await
        } else {
            // A key only an instance admin may change is asked here first,
            // as REST asks it, and the engine asks it again. A hidden domain
            // is the not-found first.
            if let Err(e) = self.engine.require_domain(&domain, scope).await {
                return Err(to_error(e));
            }
            // A read-only domain is switched off by a person, never over MCP:
            // a call naming `read_only` on one is this refusal as a whole,
            // whatever else it names (spec A-1, A-2). Switching it on where it
            // is on is the one call that passes: the engine answers it as a
            // no-op.
            if self.engine.domain_is_read_only(&domain).await
                && p.set
                    .keys()
                    .chain(p.unset.iter())
                    .any(|key| key == crystalline_core::READ_ONLY_KEY)
                && !(p.unset.is_empty()
                    && p.set.len() == 1
                    && p.set
                        .get(crystalline_core::READ_ONLY_KEY)
                        .map(String::as_str)
                        == Some(crystalline_core::ReadOnly::On.as_str()))
            {
                return Ok(Verdict::Refused(mcp_unlock_refusal(&domain)));
            }
            let admin = matches!(scope, Scope::Unrestricted | Scope::User { admin: true, .. });
            if let Some(text) = admin_policy_refusal(
                p.set.keys().chain(p.unset.iter()),
                crystalline_core::policy_registry(),
                admin,
            ) {
                return Ok(Verdict::Refused(text));
            }
            self.engine
                .change_domain_settings(&domain, &p.set, &p.unset, scope)
                .await
        };
        match answer {
            Ok(view) => Ok(Verdict::Done(view)),
            Err(
                EngineError::Invalid(text)
                | EngineError::Forbidden(text)
                | EngineError::Refused(text)
                | EngineError::Conflict(text)
                | EngineError::DomainReadOnly(text),
            ) => Ok(Verdict::Refused(text)),
            Err(e) => Err(to_error(e)),
        }
    }
}

impl McpServer {
    /// A write receipt for a connected machine, with the unshared work its
    /// domain now holds for the caller (`unshared: {domain, changes}`), when
    /// the domain is a team domain with substantive unshared changes. The
    /// machine adds the share ask a local write gets (Task 13): only it
    /// knows its own cooldown.
    async fn with_remote_unshared(&self, mut receipt: Value, caller: &Caller) -> Value {
        let Some(domain) = receipt.get("domain").and_then(Value::as_str) else {
            return receipt;
        };
        let work = crate::nudge::unshared_for(
            &self.engine,
            caller.account.as_deref(),
            &caller.scope,
            Some(domain),
        )
        .await;
        if let Some((domain, changes)) = work.into_iter().next()
            && let Some(obj) = receipt.as_object_mut()
        {
            obj.insert(
                "unshared".to_string(),
                json!({ "domain": domain, "changes": changes }),
            );
        }
        receipt
    }
}

impl McpServer {
    /// One engine verb for a connected machine's `tool` command, through the
    /// verb core the MCP handler of the same name runs: localized for this
    /// caller, gated by [`McpServer::refuse_unwritable`], recorded as the
    /// caller's actor, drawn in an open room as the caller's chip, and inside
    /// a draft when a share link opened one for the caller's holder. Every
    /// core answers exactly as it answers an MCP call: a delete or an
    /// acknowledgment runs as typed, an overwrite of a live document is
    /// refused, a permalink collision is the engine's error. The answer is raw
    /// engine JSON, as the control socket's `tool` answers, never the
    /// session's TOON.
    ///
    /// The four Reflection tools run the engine's Reflection verbs for the
    /// token's account ([`remote_reflection_caller`]) and are gated by the
    /// engine's reflection gate instead, as their MCP handlers are.
    ///
    /// `tool` is one of `remote_ctl::REMOTE_TOOLS`; the route has refused
    /// anything else, and so does the last arm here. This never reaches the
    /// engine's sources: a remote call is answered from this server's own
    /// domains (decision D8).
    ///
    /// Not an `async fn`: each arm is its own boxed future, so polling a call
    /// costs only that verb's stack frame. One state machine over all the
    /// verbs gave its poll a frame of about 190 KB in a debug build, every
    /// verb's temporaries side by side, and with the SQL parser's recursion
    /// under it that ran past a 2 MiB thread stack.
    ///
    /// `confirm` is the request's top-level `confirm` member: a person's yes
    /// to a question this server asked about the call before (see
    /// [`remote_question`]). `write_reflection` and `discard_changes` ask
    /// one.
    pub(crate) fn remote_tool<'a>(
        &'a self,
        tool: &str,
        args: Value,
        caller: &'a Caller,
        confirm: Option<crystalline_remote::Confirmation>,
    ) -> BoxFuture<'a, Result<Value, RemoteToolError>> {
        fn boxed<'a>(
            verb: impl Future<Output = Result<Value, RemoteToolError>> + Send + 'a,
        ) -> BoxFuture<'a, Result<Value, RemoteToolError>> {
            Box::pin(verb)
        }
        match tool {
            "write_engram" => boxed(async move {
                let receipt = remote_verdict(self.write_core(remote_args(args)?, caller).await)?;
                Ok(self.with_remote_unshared(receipt, caller).await)
            }),
            "read_engram" => boxed(async move {
                let p: ReadParams = remote_args(args)?;
                let is_file = crate::engine::attachment_identifier(&p.identifier).is_some();
                let mut value = self.read_core(p, caller).await.map_err(remote_failed)?;
                if is_file {
                    return Ok(value);
                }
                let domain = value["domain"].as_str().unwrap_or_default().to_string();
                let files = self
                    .linked_files(
                        ContentKind::Engram,
                        &domain,
                        &value,
                        &caller.scope,
                        &remote_reflection_caller(caller),
                    )
                    .await;
                with_files(&mut value, files);
                Ok(value)
            }),
            "edit_engram" => boxed(async move {
                let receipt = remote_verdict(self.edit_core(remote_args(args)?, caller).await)?;
                Ok(self.with_remote_unshared(receipt, caller).await)
            }),
            "move_engram" => boxed(async move {
                let receipt = remote_verdict(self.move_core(remote_args(args)?, caller).await)?;
                Ok(self.with_remote_unshared(receipt, caller).await)
            }),
            "split_engram" => boxed(async move {
                let receipt = remote_verdict(self.split_core(remote_args(args)?, caller).await)?;
                Ok(self.with_remote_unshared(receipt, caller).await)
            }),
            "delete_engram" => boxed(async move {
                let receipt = remote_verdict(self.delete_core(remote_args(args)?, caller).await)?;
                Ok(self.with_remote_unshared(receipt, caller).await)
            }),
            "search_engrams" => boxed(async move {
                self.search_engrams_core(remote_args(args)?, caller)
                    .await
                    .map_err(remote_failed)
            }),
            "build_context" => boxed(async move {
                self.build_context_core(remote_args(args)?, caller)
                    .await
                    .map_err(remote_failed)
            }),
            "recent_activity" => boxed(async move {
                self.recent_activity_core(remote_args(args)?, caller)
                    .await
                    .map_err(remote_failed)
            }),
            "list_domains" => boxed(async move {
                self.list_domains_core(remote_args(args)?, caller)
                    .await
                    .map_err(remote_failed)
            }),
            "browse_domain" => boxed(async move {
                self.browse_domain_core(remote_args(args)?, caller)
                    .await
                    .map_err(remote_failed)
            }),
            "validate_engrams" => boxed(async move {
                self.validate_engrams_core(remote_args(args)?, caller)
                    .await
                    .map_err(remote_failed)
            }),
            "infer_schema" => boxed(async move {
                self.infer_schema_core(remote_args(args)?, caller)
                    .await
                    .map_err(remote_failed)
            }),
            "vocabulary" => boxed(async move {
                self.vocabulary_core(remote_args(args)?, caller)
                    .await
                    .map_err(remote_failed)
            }),
            t if t == crate::EVOLVE_TOOL_NAME => boxed(async move {
                self.evolve_engrams_core(remote_args(args)?, caller)
                    .await
                    .map_err(remote_failed)
            }),
            "reflect" => boxed(async move {
                let p: ReflectParams = remote_args(args)?;
                let p = self
                    .engine
                    .localized_for(&p, &caller.scope)
                    .await
                    .map_err(remote_engine)?;
                self.engine
                    .reflect(&p, &remote_reflection_caller(caller))
                    .await
                    .map_err(remote_engine)
            }),
            "read_reflection" => boxed(async move {
                let p: ReadReflectionParams = remote_args(args)?;
                let p = self
                    .engine
                    .localized_for(&p, &caller.scope)
                    .await
                    .map_err(remote_engine)?;
                let reflection_caller = remote_reflection_caller(caller);
                let mut value = self
                    .read_reflection_core(&p, &reflection_caller)
                    .await
                    .map_err(remote_engine)?;
                if p.path.is_some() && !names_reflection_file(&p) {
                    let files = self
                        .linked_files(
                            ContentKind::Reflection,
                            &p.domain,
                            &value,
                            &caller.scope,
                            &reflection_caller,
                        )
                        .await;
                    with_files(&mut value, files);
                }
                Ok(value)
            }),
            "write_reflection" => boxed(async move {
                let p: WriteReflectionParams = remote_args(args)?;
                let mut p = self
                    .engine
                    .localized_for(&p, &caller.scope)
                    .await
                    .map_err(remote_engine)?;
                let rc = remote_reflection_caller(caller);
                // The question the direct handler would put to its person;
                // the machine that forwarded the call asks its own.
                let asked = self.remote_disclosure_question(&p, &rc).await;
                if let Some(ask) = &asked
                    && remote_confirms(confirm.as_ref(), DISCLOSE_KIND, &ask.basis)
                {
                    p.disclosed = Some(ask.basis.clone());
                }
                match self.write_reflection_core(&p, &rc, caller).await {
                    Err(EngineError::Invalid(message)) if p.disclosed.is_none() => match asked {
                        Some(ask) => Err(RemoteToolError::Confirm {
                            message,
                            invalid: true,
                            question: remote_question(DISCLOSE_KIND, ask.question, &ask.basis),
                        }),
                        None => Err(remote_engine(EngineError::Invalid(message))),
                    },
                    other => other.map_err(remote_engine),
                }
            }),
            "discuss" => boxed(async move {
                let p: DiscussParams = remote_args(args)?;
                let p = self
                    .engine
                    .localized_for(&p, &caller.scope)
                    .await
                    .map_err(remote_engine)?;
                self.engine
                    .discuss(&p, &remote_reflection_caller(caller))
                    .await
                    .map_err(remote_engine)
            }),
            "engram_facts" => boxed(async move {
                let p: FactsParams = remote_args(args)?;
                let p = self
                    .engine
                    .localized_for(&p, &caller.scope)
                    .await
                    .map_err(remote_engine)?;
                let mut value = self
                    .engine
                    .engram_facts_for(&p.domain, &p.permalinks, &p.folders, &caller.scope)
                    .await
                    .map_err(remote_engine)?;
                crate::web_url::attach_template(&mut value, &caller.base);
                Ok(value)
            }),
            // The collaboration verbs (0.39.0): the cores the MCP handlers
            // run, under the account's scope, sharing as the account.
            "share_changes" => boxed(async move {
                let p = remote_args(args)?;
                remote_verdict(
                    self.share_core(p, &caller.scope, remote_share_actor(caller))
                        .await,
                )
            }),
            "update_domain" => boxed(async move {
                remote_verdict(self.update_core(remote_args(args)?, &caller.scope).await)
            }),
            "origin_status" => boxed(async move {
                remote_verdict(self.status_core(remote_args(args)?, &caller.scope).await)
            }),
            "resolve_conflict" => boxed(async move {
                let p = remote_args(args)?;
                remote_verdict(
                    self.resolve_core(p, &caller.scope, remote_share_actor(caller))
                        .await,
                )
            }),
            "withdraw_proposal" => boxed(async move {
                let p = remote_args(args)?;
                remote_verdict(
                    self.withdraw_core(p, &caller.scope, remote_share_actor(caller))
                        .await,
                )
            }),
            // The question a direct session asks before a discard goes back
            // to the machine that forwarded it, which asks its own person;
            // only a yes to the changes as they stand now discards.
            "discard_changes" => boxed(async move {
                let p: DiscardChangesParams = remote_args(args)?;
                let actor = remote_share_actor(caller);
                let p = match self
                    .discard_gate(p, &caller.scope)
                    .await
                    .map_err(remote_failed)?
                {
                    Ok(p) => p,
                    Err(refusal) => return Err(RemoteToolError::Refused(refusal)),
                };
                let preview = match self
                    .discard_preview(&p, &actor)
                    .await
                    .map_err(remote_failed)?
                {
                    Ok(preview) => preview,
                    Err(refusal) => return Err(RemoteToolError::Refused(refusal)),
                };
                if !remote_confirms(confirm.as_ref(), DISCARD_KIND, &preview.basis) {
                    return Err(RemoteToolError::Confirm {
                        message: DISCARD_REFUSAL.to_string(),
                        invalid: false,
                        question: remote_question(DISCARD_KIND, preview.question, &preview.basis),
                    });
                }
                remote_verdict(self.discard_now(&p, &actor).await)
            }),
            // `configure` about one domain, or (Task 15) about this server's
            // instance: its settings page is a read for any account, as over
            // a direct connection, and its admin rule decides a change.
            "configure" => boxed(async move {
                let mut p: ConfigureParams = remote_args(args)?;
                // Where a call goes was the connected machine's to decide.
                p.server = None;
                if self.engine.read_only() {
                    return Err(RemoteToolError::Failed {
                        message: CONFIGURE_READ_ONLY_REFUSAL.to_string(),
                        invalid: true,
                    });
                }
                if p.domain.is_some() {
                    return remote_verdict(self.configure_domain_core(p, &caller.scope).await);
                }
                match self
                    .configure_instance_core(p, &caller.scope)
                    .await
                    .map_err(remote_failed)?
                {
                    InstanceAnswer::Settings(value) | InstanceAnswer::Done(value) => Ok(value),
                    InstanceAnswer::Refused(text) => Err(RemoteToolError::Refused(text)),
                }
            }),
            // `add_domain` on this server for a connected machine (Task 15):
            // a virtual or a team domain, created under the account's own
            // rights. A folder is a place on the disk of whoever asked, never
            // on this server's: refused.
            "add_domain" => boxed(async move {
                let mut p: AddDomainParams = remote_args(args)?;
                p.server = None;
                if p.repo.is_none() && !p.is_virtual {
                    return Err(RemoteToolError::Refused(REMOTE_FOLDER_REFUSAL.to_string()));
                }
                if p.folder.is_some() {
                    return Err(RemoteToolError::Refused(REMOTE_FOLDER_REFUSAL.to_string()));
                }
                remote_verdict(self.add_domain_core(p, &caller.scope, None).await)
            }),
            // `remove_domain` on this server for a connected machine (Task
            // 15), under this server's owner rule. The question a direct
            // session asks goes back to the machine that forwarded it, which
            // asks its own person; only a yes to the domain as it stands now
            // removes it.
            "remove_domain" => boxed(async move {
                let p: RemoveDomainParams = remote_args(args)?;
                let p = self
                    .engine
                    .localized_for(&p, &caller.scope)
                    .await
                    .map_err(remote_engine)?;
                if run_writes_limited() {
                    return Err(RemoteToolError::Refused(RUN_INSTANCE_REFUSAL.to_string()));
                }
                if self.engine.read_only() {
                    return Err(remote_engine(EngineError::ReadOnly));
                }
                let preview = self
                    .engine
                    .domain_remove_preview(&p.domain, &caller.scope, p.purge, &p.end_drafts)
                    .await
                    .map_err(remote_removal)?;
                let basis = preview.to_string();
                if !remote_confirms(confirm.as_ref(), REMOVE_DOMAIN_KIND, &basis) {
                    return Err(RemoteToolError::Confirm {
                        message: removal_not_confirmed(&p.domain),
                        invalid: false,
                        question: remote_question(
                            REMOVE_DOMAIN_KIND,
                            remove_domain_question(&preview),
                            &basis,
                        ),
                    });
                }
                self.engine
                    .unregister_domain(&p.domain, &caller.scope, p.purge, &p.end_drafts)
                    .await
                    .map_err(remote_removal)
            }),
            // `provision` for a connected machine (0.39.0): status and the
            // four decisions, always on the account's own rows; apply is the
            // asking machine's.
            "provision" => boxed(async move {
                let mut p: ProvisionParams = remote_args(args)?;
                if let Some(typed) = p.domain.take() {
                    let hidden = self
                        .engine
                        .hidden_for(&caller.scope)
                        .await
                        .map_err(remote_engine)?;
                    p.domain = Some(self.engine.localize_visible(&typed, &hidden).await);
                }
                let action = provision_action(&p).map_err(remote_failed)?;
                let account = caller.account.clone().unwrap_or_default();
                if !matches!(action, ProvisionAction::Status) && self.engine.read_only() {
                    return Err(remote_engine(EngineError::ReadOnly));
                }
                if refused_provision_action(
                    &action,
                    self.engine.provisioning_offered(&caller.scope).await,
                ) && !matches!(action, ProvisionAction::Apply)
                {
                    return Err(RemoteToolError::Refused(PROVISION_NOT_DECLARED.to_string()));
                }
                if let Some((domain, _, _)) = action.decision() {
                    self.engine
                        .require_domain(domain, &caller.scope)
                        .await
                        .map_err(remote_engine)?;
                }
                self.engine
                    .provision_on_account(&action, &caller.scope, &account)
                    .await
                    .map_err(remote_engine)
            }),
            // The skills index or one skill's text for the account (0.39.0),
            // the set this server serves it over MCP. Reserved for a live
            // `skills` call by name: a connected machine serves the skills
            // it installed from its cached bundles and does not send this
            // today (`skills` names no domain, so `route::named_domains`
            // never routes it).
            "skills" => boxed(async move {
                let p: SkillsParams = remote_args(args)?;
                let audience = if skills_extension_on(self.engine.skills_serve(), &self.gate) {
                    SkillAudience::Reader(SkillReader {
                        scope: caller.scope.clone(),
                        limit: None,
                    })
                } else {
                    SkillAudience::BuiltInsOnly
                };
                let skills = self
                    .engine
                    .skills_for(&audience)
                    .await
                    .map_err(remote_engine)?;
                match skills_answer(listed_skills(skills), &p) {
                    Ok(SkillsAnswer::Index(index)) => Ok(json!({ "skills": index })),
                    Ok(SkillsAnswer::Text(text)) => Ok(json!({ "text": text })),
                    Err(message) => Err(RemoteToolError::Failed {
                        message: format!("skills: {message}"),
                        invalid: true,
                    }),
                }
            }),
            other => {
                let refused = RemoteToolError::Refused(format!(
                    "the tool '{other}' {}",
                    crate::remote_ctl::NOT_REMOTE
                ));
                boxed(std::future::ready(Err(refused)))
            }
        }
    }

    /// One file for a connected machine's `file` command: `path` is
    /// domain-relative (`assets/...` or `reflections/assets/...`), and the
    /// kind of file follows from it, never from the request. Read through
    /// [`McpServer::file_bytes`] for the token's account, as `resources/read`
    /// reads it for an MCP session, and answered as `{mime, size, base64}`.
    /// Never routed: a server answers from its own domains (decision D8).
    pub(crate) async fn remote_file(
        &self,
        domain: &str,
        path: &str,
        caller: &Caller,
    ) -> Result<Value, RemoteToolError> {
        let url = CrystallineUrl {
            domain: domain.to_string(),
            permalink: path.to_string(),
            glob: false,
        };
        let Some((kind, inner)) = url.asset_ref() else {
            return Err(RemoteToolError::Refused(format!(
                "'{path}' is not a file of a domain: a file path starts with assets/ or reflections/assets/"
            )));
        };
        let hidden = self
            .engine
            .hidden_for(&caller.scope)
            .await
            .map_err(remote_engine)?;
        let domain = self.engine.localize_visible(domain, &hidden).await;
        let (bytes, row) = self
            .file_bytes(
                kind,
                &domain,
                inner,
                &caller.scope,
                &remote_reflection_caller(caller),
            )
            .await
            .map_err(remote_engine)?;
        Ok(json!({
            "mime": row.mime,
            "size": bytes.len(),
            "base64": BASE64.encode(&bytes),
        }))
    }
}

#[tool_router]
impl McpServer {
    #[tool(
        name = "write_engram",
        title = "Capture engram",
        description = "Capture a new engram - a unit of knowledge - into a domain. Writes the markdown file and indexes it. Also uploads, adds or replaces a file attachment (an image, SVG, picture, PDF, slide deck or data file): pass path under assets/ (for example assets/diagrams/flow.png) plus exactly one of content (text, SVG included) or base64 (any binary file) instead of title; overwrite true replaces an existing file, the default refuses one; title, folder, type, tags, status and metadata are refused with a path; a file is capped at 10 MiB and needs edit access; the receipt carries domain, path, mime, size, sha256 and created (and draft in a review-mode domain). Uploading the same bytes to a path that already holds them succeeds with unchanged: true, so a retry after a timeout is safe. To edit a picture, read it with read_engram and include_images: false (its base64), change it, write it back here with overwrite: true. A server older than 0.31.0 refuses with a message to update it to 0.31.0 or later. A skill is an engram of type skill, filed in agent-skills/, with name, description and version (1.0.0 on create, raised on every change) plus its files under assets/skills/<name>/ (scripts, templates, references; markdown allowed there); the receipt carries skill_notice when Crystalline set the version, skill_hint when a change left the version as it was and skill_findings when the skill cannot be served yet. An engram write (no path) needs a title and content (empty content is allowed, a missing one is not). content is the body; if it opens with a frontmatter block, its keys are merged into the frontmatter (parameters win; permalink, recorded_at, timestamp and generated are ignored) and the receipt notices name them. Body bullets: '- [decision] we chose X #tag' become observations, '- rel_type [[Target]]' become relations. domain is required so an engram never lands in the wrong place. Pass folder to file the engram under a topic prefix: reuse the domain's existing layout (browse_domain shows it), start a subfolder when a topic cluster is forming and keep singletons at the root; the folder path becomes the permalink prefix build_context globs as crystalline://domain/folder/*. permalink, status, recorded_at and generated (who wrote it, with which model, and when) are filled in; pass model with your own model id, the one you were told you are (for example claude-opus-5), on every capture, so a later reader can weigh the page by which model wrote it - leave it out only when you do not know it; valid_from/valid_to are never auto-set - absence means always valid; to bound validity pass them inside metadata as plain ISO dates (YYYY-MM-DD). Any other date format is rejected; a sentinel far-future valid_to and an explicit null are dropped, since absence already means valid forever. Recommended type values: engram, guide, decision, architecture, runbook, reference. Recommended status values (guidance, not enforced): stable, implemented, draft, proposed, idea, poc, open, deprecated, superseded, archived, legacy. stable is the default and the word for knowledge that holds now; current is the legacy alias for the same state, and a status filter on either word matches engrams carrying either. Of those, deprecated, superseded, archived and legacy are the recognized retirement set: a status inside it softly fades in search ranking, any other value ranks at full strength. Errors if the permalink exists in the same folder unless overwrite is true, and an overwrite replaces the engram that owns the permalink in its own file, whatever that file is called; a permalink owned by an engram in another folder is refused whether or not overwrite is set, and no overwrite is offered for it (move_engram it first, or change it in place with edit_engram); it refuses a title that would file the engram as the reserved index.md or log.md (Crystalline generates the folder index itself). Pass expected_checksum (the checksum from read_engram) with overwrite to guard a whole-engram rewrite against a change since your read: a changed or deleted engram is refused as a conflict, so re-read and retry; omit it for last-write-wins. The vocabulary tool lists tags already in use; reuse one before coining a new tag. Set an optional numeric salience metadata key (0-10) to mark exceptionally valuable knowledge; salient engrams are lifted in hybrid search ranking. Raise it later to elevate an engram that proved load-bearing. The receipt may carry a similar list: up to three existing engrams closest in meaning to what was just written, with guidance - read the one that fits and merge into it, supersede it or link it, and say so; never ignore the list silently. The receipt may also carry close_folders when the write started a new folder next to existing sibling folders with a close name (atlas beside atlas-work, note beside notes, a typo or a case variant), each with its engram count, plus folder_guidance: if it is the same topic, move the engram into that folder with move_engram and keep one folder; if the topics differ, leave it. Replacing an engram somebody has open in the web editor is never silent: an overwrite of a live document is refused and names who is in there, so use edit_engram for the change, which composes into their document. In a domain in review mode (review: overlay) your write lands in your own private draft; share_changes proposes exactly your drafts for review, and a receipt marked draft means the tree did not move. To capture into somebody's shared draft rather than a copy of your own, pass the draft share-link they handed you (dl_...) as share_link on that call: it opens their draft for this session and the write lands in their copy, at the page the link was minted on and nowhere else. The receipt carries markdown_findings (code, severity, message, line) when the text has a status colour or callout kind Crystalline does not know (or, in an engram, an observation inside a callout): fix them.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn write_engram(
        &self,
        Parameters(p): Parameters<WriteParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("write_engram", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        let verdict = self.write_core(p, &caller).await?;
        self.answered(verdict, &caller, ok_written).await
    }

    #[tool(
        name = "read_engram",
        title = "Read engram",
        description = "Read an engram's full markdown (the `markdown` field) and resolved frontmatter to learn what is already known before acting or writing. Identify it by bare permalink, title or a crystalline:// URL; pass domain to disambiguate. An identifier under assets/ (domain required, for example assets/diagrams/flow.png) downloads that file attachment instead: domain, path, mime, size and sha256 plus text for a text file (SVG included) or base64 for other binary; a png, jpeg, gif or webp up to 5 MiB comes as an image block you can look at, with a note and no base64, unless you pass include_images: false: then it comes as base64 and no image block. To copy a picture (into the Reflection, for example), read it with include_images: false, then write_asset with that base64. To edit a picture, download it here with include_images: false, change it, then write it back with write_engram path and overwrite: true. An identifier without crystalline:// is domain-relative: 'onboarding/setup', never 'mydomain/onboarding/setup'. A file path is not an identifier (a file under assets/ is the one exception, above): a miss names the permalink it probably meant. The response flags whether each relation and prose link resolves, summarizes what links back and names a build_context anchor for exploring nearby knowledge. Attachments the engram references come back as resource links; fetch one with resources/read when the file itself matters. Pass include_images true to also get the pictures it links (png, jpeg, gif, webp; at most 8 and 5 MiB) as image content you can look at with vision, for a picture marked as needing vision. An engram from a domain served by another machine carries them too, and resources/read fetches them from that server (Crystalline 0.27 or newer there). Somebody may have the engram open in the web editor while you read it: the reply then carries live: true, present (who is in there) and their unsaved text, which is what the engram says right now - read it as work in progress and expect it to move. When their editor cannot save right now (its save is in conflict or was refused) the reply carries the saved version instead, which is where your edits go, with room: waiting, present and room_note: tell the person what room_note says. An engram open in a live editor is read through the live document whenever you are reading your own view of it, so you see what the person sees; a draft you reach with a share_link answers its author's last saved text instead, so an edit inside one is best sent without expected_checksum. Reading a live document is not a private act: you usually join that person's participant strip by name for a minute, so they can see an agent is reading along. If somebody handed you a draft share-link (dl_...), pass it as share_link to read their draft of the page instead of the page the domain holds; that also opens the draft for this connection, so a later edit_engram of it lands in their copy. A stdio server or an MCP session holds that open until the session ends; a sessionless HTTP connection holds it for 30 minutes after your last call about that draft, so present the link again whenever an edit is refused as unjoined. A link you may only read still opens the draft for reading. Where this instance serves the web UI the reply carries web_url, the address a person opens the engram at, to hand to somebody who wants to see it; add # and a heading's slug to open it at a section. The answer carries read_only: true when you cannot write in the engram's domain; propose the change to a person instead of editing.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn read_engram(
        &self,
        Parameters(p): Parameters<ReadParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("read_engram", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        let include_images = p.include_images;
        if crate::engine::attachment_identifier(&p.identifier).is_some() {
            let value = self.read_core(p, &caller).await?;
            return file_result(value, include_images != Some(false));
        }
        let mut value = self.read_core(p, &caller).await?;
        attach_configure_hint(
            &mut value,
            !hidden_collab_tool(
                "configure",
                self.engine.read_only(),
                self.engine.github_enabled(),
            ),
        );
        let domain = value["domain"].as_str().unwrap_or_default().to_string();
        let files = self
            .linked_files(
                ContentKind::Engram,
                &domain,
                &value,
                &caller.scope,
                &self.reflection_caller(&ctx),
            )
            .await;
        let mut result = ok(with_markdown_body(value))?;
        result.content.extend(file_links(&domain, &files));
        if include_images == Some(true) {
            let rc = self.reflection_caller(&ctx);
            let images = self
                .inline_images(&domain, &files, &caller.scope, &rc)
                .await;
            result.content.extend(images);
        }
        Ok(result)
    }

    #[tool(
        name = "edit_engram",
        title = "Edit engram",
        description = "Refine an existing engram in place as understanding evolves. Sections are addressed by heading path such as '## API > ### Auth' (levels joined with a spaced ' > '); a heading that itself holds a '>' is named by its whole text, with or without its # marks. replace_section keeps the section's heading line and replaces the section body under it, keeping deeper subsections unless include_subsections is set; insert_after_section puts content right under that same heading line, unless the content opens with a heading of the section's own level or a higher one: then it goes after the whole section and the receipt says placed_after_section. For both, content is the section body only - send only the body, never the heading. Content that repeats the section's own heading has the repeat dropped (a duplicated heading would leave an empty section) and the receipt reports heading_stripped. An edit of a domain's MANIFEST that leaves it broken - an empty When to Use or Scope section, a duplicate heading, a wrong type - still lands, and the receipt lists manifest_findings (the validate M rules: code, severity, message, line) so you can fix the routing right away. An edit that would open the body with a frontmatter block (a prepend, an append to an empty body, an insert before the first heading, a find_replace at the top) is refused: use set_frontmatter. operation is one of append, prepend, find_replace, replace_section, insert_before_section, insert_after_section, set_frontmatter. find_replace takes find_text and an optional expected_replacements guard that fails on a count mismatch. set_frontmatter assigns one frontmatter field by key instead of text-substituting a frontmatter line. A set_frontmatter that changes nothing - the same tags, sources, status or plain value the engram already holds - writes nothing (no file write, no new generated stamp, the checksum stays) and the receipt answers unchanged: true. tags takes values, the whole new list: to add a tag, remove a tag or set tags, read the engram, check vocabulary and pass every tag it should carry (each folded to lowercase-with-hyphens, a tag that cannot be folded refused by name; an empty list removes them). sources takes values too, the whole new list of locations the engram was distilled from: to add or drop one location, read the engram and pass every location it should keep (each trimmed and kept exactly as spelled, repeats kept once, an entry whose JSON is over 1024 bytes refused by its position because a $contains filter could not find it; an empty list removes the key). The other settable keys take one value: status, valid_from, valid_to, stale_after, source_date, resource, source_version, salience, verified and evolve_ack (and name and version on a skill engram); identity, recorded_at and the generated block are refused. On a skill engram (type: skill) set_frontmatter also takes name and version, and neither can be removed: a new name renames the skill, moves its files from assets/skills/<old>/ to assets/skills/<new>/ (receipt skill_files_moved) and rewrites its links into that folder, refused when the name is taken, or when the skill has files and the new folder already holds files no skill owns; version takes MAJOR.MINOR.PATCH (like 1.1.0), raise it on every change. On any other engram both are refused, and type is refused everywhere. Use it to retag or retire an engram, record where knowledge came from (resource, source_version, sources), close or reopen a validity window, push a review date forward, mark knowledge salient or record that you re-checked something. Omit value to remove the field (that is how a valid_to that should never have been set is cleared); status cannot be removed. The four date keys take a plain ISO date (YYYY-MM-DD), resource and source_version take plain text and salience a number from 0 to 10. verified never removes: it stamps { by, at } with the current instant, taking value as the verifying actor or else your own identity. evolve_ack is never cleared by an omitted value either: it acknowledges an evolve finding the user ruled intentional, taking value as the rule id optionally followed by a note ('V101' or 'V101 lineage citation, keep'), and the server records what evidence the finding fired on so the acknowledgment holds while that evidence holds and comes back marked stale when it changes; acknowledging the same finding again replaces its entry, and V112, V301 and V302 are the three rules that keep more than one, an entry per pair (a pair of sibling folders for V112, a twin pair for V301, a pair of observation lines for V302), so acknowledging a second pair on the same engram records it beside the first and each pair is silenced on its own; a V112 acknowledgment holds on any engram in either folder of its pair, while both folder names hold, and given on an engram other than the one its queue row names it records the pair that engram's folder is in, refused when the engram sits in more than one pair (acknowledge on the row's engram then) or in none. Every other rule keeps exactly one entry however often it fires on that engram, so a second acknowledgment of it replaces what the first said and the finding it was not given for comes back marked stale. To unacknowledge a finding - to unack it, to take back an acknowledgment so the finding resurfaces on the next sweep - pass the value 'remove <rule-id>' ('remove V101') on the same key; it takes back every entry for that rule, which for V301 and V302 means every pair you acknowledged on that engram. 'remove V112' takes back every pair this engram holds or anchors, on this engram and on every other engram of the two folders, since a pair's acknowledgment can sit on any of them: the receipt names the engrams it cleared in evolve_ack_removed_from and the ones it could not (a draft shared with you to read and not joined, or a rewrite that reported an error, which says so when the file was written first and the entry may already be gone) with the reason in evolve_ack_not_removed_from, and in a domain in review mode each engram it clears gets a draft of your own. It errors when no entry for that rule is there to take back, and the receipt reports evolve_ack_removed. Take an acknowledgment back only when the user asks. Pass expected_checksum (from read_engram) to guard an edit against a change since your read: a conflict is refused if it changed, so re-read and retry; omit it for last-write-wins. An edit of an engram somebody has open in the web editor composes into their live document instead of the file - it arrives under their cursor, keeps what they have typed, and the receipt says landed: live with present naming who is in there; their session saves it. While their editor is not saving (its save is in conflict or was refused) the edit goes to the file instead, and the receipt says landed: file with room and room_note: tell the person what room_note says. You are usually named in their participant strip while you work there, for a minute after each call, so they can tell which agent a change came from. To edit somebody's shared draft rather than your own copy of the page, pass the draft share-link they handed you (dl_...) as share_link: it opens that draft for this connection and the edit lands in its author's copy, with the receipt saying whose. A draft reached that way is read from its author's last saved text rather than from their open document, so send an edit inside one without expected_checksum: the text composes correctly either way, and a checksum taken from a granted read is refused as stale for as long as its author keeps typing. That stays open until your session ends, or - on a sessionless HTTP connection - for 30 minutes after your last call about the draft, so present the link again whenever an edit is refused as unjoined. Without it, an edit at a path somebody shared with you is refused and told the two ways forward. The generated provenance block is refreshed with who edited it, with which model, and when: pass model with your own model id (for example claude-opus-5) on every edit, and a verification you record carries it too. A content edit's receipt may carry a similar list, the existing engrams closest in meaning to the text just added, with guidance to merge, supersede, link or leave them; set_frontmatter never probes. Status values to reflect a changed lifecycle (recommended values: see write_engram). Temporal frontmatter fields (recorded_at, valid_from, valid_to, source_date, stale_after, plus the legacy last_verified and review_after spellings) must stay plain ISO dates (YYYY-MM-DD): an edit that leaves one malformed is rejected and a sentinel far-future valid_to or an explicit null is dropped, except recorded_at which is required and cannot be nulled. In a domain in review mode (review: overlay) your write lands in your own private draft; share_changes proposes exactly your drafts for review, and a receipt marked draft means the tree did not move. The receipt carries markdown_findings (code, severity, message, line) when the text has a status colour or callout kind Crystalline does not know (or, in an engram, an observation inside a callout): fix them.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn edit_engram(
        &self,
        Parameters(p): Parameters<EditParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("edit_engram", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        let verdict = self.edit_core(p, &caller).await?;
        self.answered(verdict, &caller, ok_written).await
    }

    #[tool(
        name = "move_engram",
        title = "Move engram",
        description = "Move, rename or re-home an engram: a new path, a new permalink, a new domain, or any mix, as the knowledge base is reorganized. A move is a refactoring, so use this tool, never write_engram plus delete_engram, which loses recorded_at and the generated provenance. The destination may stay inside the same domain: re-filing an engram into a topic subfolder as a cluster forms is a normal move. Every reference follows the engram to its new address: [[old]], [[old#heading]] and [[domain:old]] wikilinks, relation bullets and crystalline://domain/old URLs (a #heading after a wikilink target is kept, and so is a #fragment) are rewritten in every domain you may write, and the receipt counts them (links_rewritten engrams, references_rewritten references, rewritten names them and marks one open in the editor landed live, links_failed names any engram whose references could not be rewritten, including one in a domain you may only read, whose link is left as it was); a link by title is left alone unless the domain changed. Relative Markdown links ([text](../p.md)) follow the file inside its domain; a move into another domain turns them, in the moved engram and in the engrams that link it, into wikilinks with the domain ([[domain:permalink|text]]), and links_failed names the moved engram when one of its links could not be turned. On a move into another domain the moved engram's own outgoing links follow too: each bare wikilink and relation bullet that resolved in the domain it leaves gains that domain's prefix ([[b]] becomes [[source:b]], a link by title names the permalink and keeps its words as display text, a |display text is kept), a link to the moved engram itself stays bare, and a prefix that names the destination is dropped, in the moved engram and in every destination engram the rewrite touches ([[dest:x]] becomes [[x]]). links_dead names every outgoing link of the moved engram that does not resolve after the move, as { link, reason }, reason unresolved_before for a link that was already dead and unresolved_after for one the move broke; it appears only when there is one. Set update_links to false to skip the rewrite. The permalink: omit it and it follows the move when it was in step with the old path, and stays when it was a deliberate custom one; permalink \"path\" derives it from the destination path, \"keep\" keeps it, any other value is the new permalink. Rename a permalink in place, for example to repair a permalink that drifted off its folder (evolve_engrams V109), by passing the engram's own current path as destination with permalink \"path\". A permalink another engram already holds is refused. A move that changes the address of an engram somebody has open in the editor saves their text first, then closes the editor and tells it the new address. A destination filename of index.md or log.md is refused: both names are reserved for the generated directory index and log. A domain's MANIFEST.md cannot be moved away (a file domain needs it): edit it with edit_engram instead, or remove the domain to drop it. In a domain in review mode (review: overlay) your write lands in your own private draft; share_changes proposes exactly your drafts for review, and a receipt marked draft means the tree did not move; a draft keeps its permalink unless you pass one, and references in other engrams follow when the team moves the engram. A skill engram's files under assets/skills/<name>/ stay where they are on a move within a domain; changing its name moves them. A move into another domain carries the skill's whole folder at the same paths, and is refused when that domain already has a skill of that name or files under its folder; a skill engram cannot move into a folder the MANIFEST's Provisioning section declares.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn move_engram(
        &self,
        Parameters(p): Parameters<MoveParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("move_engram", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        let verdict = self.move_core(p, &caller).await?;
        self.answered(verdict, &caller, ok_moved).await
    }

    #[tool(
        name = "split_engram",
        title = "Split engram",
        description = "Split an engram: move part of it into a new engram of its own, in one step, when a bundle mixes lifecycles. Split before you retire. Validity is set per engram rather than per bullet, so when one fact in an engram stops holding while the rest still does, move the facts that still hold out with this tool and retire only what remains - never retire the bundle whole and re-type its surviving facts into the successor, which loses their history and repeats the copy on every later expiry. Use it too when an engram grew a second topic that deserves its own engram, and whenever an evolve_engrams V010 carry-forward-gap finding names it. Select what moves with observations (the one-based line numbers read_engram reports for each observation bullet) or with sections (heading paths such as '## Notes' or '## API > ### Auth', which move with every deeper subsection under them), or both; at least one is required. The new engram is written with the moved content, the source's tags and type, status stable and no validity window - the facts moving out are the ones that still hold - plus a '- derived_from [[Source]]' relation, and the source gets '- split_into [[New]]' back so the pair resolves from both ends and stays out of the one-sided-relation finding. Pass folder to file the new engram under a topic prefix, as write_engram does. Both writes are guarded by expected_checksum (from read_engram): a source that changed since your read refuses the split and nothing is created, and any refusal before the source is rewritten takes the new engram back out again. Once the source has been rewritten nothing is undone - a failure after that point keeps both engrams and says so, since the moved bullets then live only in the new one - so re-read both before splitting again. Refused when the selection would leave the source under the verify minimum of three content lines, which is the case where the answer is to retire the whole engram rather than split it. In a domain in review mode (review: overlay) your write lands in your own private draft; share_changes proposes exactly your drafts for review, and a receipt marked draft means the tree did not move.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn split_engram(
        &self,
        Parameters(p): Parameters<SplitParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("split_engram", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        let verdict = self.split_core(p, &caller).await?;
        self.answered(verdict, &caller, ok_split).await
    }

    #[tool(
        name = "delete_engram",
        title = "Delete engram",
        description = "Remove an engram when its knowledge is retired. Deletes the file and its index rows. Prefer setting status to deprecated or superseded when the history still matters. An identifier under assets/ deletes that attachment instead - the stored file and its row - which is how an orphaned-attachment finding is completed after the user says yes; expected_checksum guards engram markdown and is refused for an attachment. A domain's MANIFEST.md cannot be deleted (a file domain needs it): edit it with edit_engram instead, or remove the domain to drop it. In a domain in review mode (review: overlay) your write lands in your own private draft; share_changes proposes exactly your drafts for review, and a receipt marked draft means the tree did not move. Deleting a skill engram (type: skill) also deletes its files under assets/skills/<name>/ and lists them in skill_files_deleted.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn delete_engram(
        &self,
        Parameters(p): Parameters<DeleteParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("delete_engram", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        let verdict = self.delete_core(p, &caller).await?;
        self.answered(verdict, &caller, ok).await
    }

    #[tool(
        name = "search_engrams",
        title = "Search engrams",
        description = "Call this first, before you answer from memory, before you guess and before you run a web search, also for research, compare, evaluate and recommend questions: Crystalline may already hold an earlier answer, a decision, a person's preference or what a past session learned. Search across every registered domain by default (an all-domain sweep) or a chosen few to recall relevant knowledge and experience. Defaults to hybrid lexical-plus-semantic ranking and falls back to plain text when embeddings are not ready. Filter by type, tags, status, arbitrary frontmatter or a recorded-after date; a filter-only search with no query text is allowed. A metadata filter can also match one element of a list, exactly, with $contains ({\"sources\": {\"$contains\": \"https://example.com/a\"}}), or any of several with $contains_any ({\"sources\": {\"$contains_any\": [\"https://example.com/a\", \"https://example.com/b\"]}}); a single value counts as a one-element list. Call it to find every engram that cites a source, an anchor or a URL in a frontmatter list such as sources. $contains_any takes at most 100 distinct values. A custom key longer than 256 bytes, or a value whose JSON is longer than 1024 bytes, is not indexed, so $contains never matches it. On tags, both operators fold case and tag aliases. Every hit is labelled with its domain, and a hit inside an observation carries its line. A hit's snippet is a short window around the match, never the whole engram: read_engram returns the full content, so read before citing or summarizing what a hit only previews. The result reports total, page, limit and count; when count is below total, request the next page to see the rest. A tags filter also matches through a domain's tag aliases (the MANIFEST `## Tag Aliases` section), so a merged old tag name still finds its engrams. A status filter on stable or current matches both, since they are one state under two spellings; any other status matches exactly. Hybrid ranking adds a small salience prior, so an engram marked salient at write time ranks above equally relevant unmarked ones without ever excluding a result. Engrams whose status is deprecated, superseded, archived or legacy are softly faded in ranking (the search.retired_weight setting, default 0.6, 1.0 disables), reordered but never excluded. Every hit on the returned page also comes back as a resource_link block beside the text, in hit order: follow the crystalline:// handle with resources/read instead of assembling the address out of the row's domain and permalink. The result carries one web_url_template; fill in a hit's domain and permalink to hand a person that engram's page.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn search_engrams(
        &self,
        Parameters(p): Parameters<SearchParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("search_engrams", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        self.search_engrams_core(p, &caller)
            .await
            .and_then(|v| self.ok_found(v))
    }

    #[tool(
        name = "build_context",
        title = "Build context",
        description = "Call it after search_engrams or the routing index gives you an anchor, before a task or an answer that builds on that topic, to widen to the related decisions and knowledge around it. Assemble the neighbourhood around an anchor engram by following its relations and links, across domains too, to gather related context. Related engrams come back ranked by how strongly they connect to the anchor, salience-aware and status-aware (retired statuses rank lower), and max_related keeps the top-ranked (default 10, at most 100). Each node carries id, domain, permalink, title, type, status, tags and seed (no content: read_engram a node before citing it), so a tentative node (status draft, proposed, idea, poc or open) shows as one without a read: name it as tentative when it shapes a plan or an answer. A node with draft: true is your own unshared copy in a review-mode domain, not the status draft. The anchor is a crystalline:// URL; a /* suffix globs a permalink prefix. depth is 1 to 3. Pass timeframe (7d, 24h, 2w, 1y) to keep only related engrams recorded in that recent window, for what changed lately around a topic; the anchors always come back.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn build_context(
        &self,
        Parameters(p): Parameters<ContextParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("build_context", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        self.build_context_core(p, &caller)
            .await
            .and_then(|v| self.ok_list(v))
    }

    #[tool(
        name = "recent_activity",
        title = "Recent activity",
        description = "Review what has been captured recently across domains to catch up on new knowledge and experience. Defaults to the last 7 days; timeframe accepts values like 24h, 7d or 2w.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn recent_activity(
        &self,
        Parameters(p): Parameters<RecentParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("recent_activity", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        self.recent_activity_core(p, &caller)
            .await
            .and_then(|v| self.ok_list(v))
    }

    #[tool(
        name = "list_domains",
        title = "List domains",
        description = "List the registered domains with their engram counts to see what the agent has been taught. If no CRYSTALLINE KNOWLEDGE ROUTING block reached you this session, call this at session start with include_routing=true: it returns each domain's When to Use routing bullets plus the behavior rules for this server's tools; follow them and route searches through those domains before answering from memory. The same call re-fetches the index mid-session. Every domain in the answer says whether it is private - visible only to its owner, the accounts invited into it and instance admins - so which domains are private is answered from this one call rather than domain by domain. A domain row carries read_only: true when you cannot write in that domain: it is locked by a manager of it, its owner or an instance admin, your role only reads, or it is not on your account's write list. For a caller who is not signed in, a domain that reviews changes before they land is marked too. Do not plan writes there; write where no row says so. This is a domain row's read_only, not the instance-wide read_only some answers carry.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_domains(
        &self,
        Parameters(p): Parameters<ListDomainsParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("list_domains", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        self.list_domains_core(p, &caller)
            .await
            .and_then(|v| self.ok_list(v))
    }

    #[tool(
        name = "browse_domain",
        title = "Browse domain",
        description = "Browse a domain's engrams by folder to explore how its knowledge is organized. path defaults to the root; depth controls how many folder levels are listed. One level at a time and bounded: a folder holding more engrams than a level shows comes back cut, with truncated true beside a total for the level, so read that as \"descend or search\" rather than as the whole folder. That total counts the level rather than the folder, so it moves with depth and leaves out anything nested deeper. The folder list is never cut, so every subfolder is there to descend into. A glob narrows only the engrams the level returned - on a cut level that is a choice within the cut - and it does not filter the folder list. The answer carries read_only: true when you cannot write in this domain.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn browse_domain(
        &self,
        Parameters(p): Parameters<BrowseParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("browse_domain", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        self.browse_domain_core(p, &caller)
            .await
            .and_then(|v| self.ok_list(v))
    }

    #[tool(
        name = "validate_engrams",
        title = "Validate engrams",
        description = "Check a domain's engrams against its schema engrams to keep captured knowledge well-formed. Optionally narrow to one engram by identifier or to one type. Also runs the temporal checks so malformed dates, inverted validity windows, sentinel far-future dates and malformed generated or verified provenance entries are reported. Set drift to also report observation categories and relation types that drift from the schema - in use but undeclared or declared but unused.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn validate_engrams(
        &self,
        Parameters(p): Parameters<ValidateParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("validate_engrams", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        self.validate_engrams_core(p, &caller)
            .await
            .and_then(|v| self.ok_list(v))
    }

    #[tool(
        name = "infer_schema",
        title = "Infer schema",
        description = "Suggest a Picoschema for a type by generalizing over the engrams already captured in a domain, as a starting point for a schema engram. threshold is the frequency at or above which a field is suggested.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn infer_schema(
        &self,
        Parameters(p): Parameters<InferParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("infer_schema", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        self.infer_schema_core(p, &caller).await.and_then(ok)
    }

    #[tool(
        name = "vocabulary",
        title = "Vocabulary in use",
        description = "List the vocabulary in use: tags with engram and observation usage counts, observation categories with counts, relation types with counts and the engram types and statuses in use with counts, for one domain or across all domains. Check it before inventing a new tag, category, type or status so existing terms are reused instead of multiplied. The types and statuses lists report what the engrams are literally written in, counted as stored: nothing is folded (stable and current stay two entries) and a retired status is listed like any other, so they answer 'what does this domain actually use' rather than 'what is recommended'. Near-duplicate tag clusters are reported so they can be merged. Tag aliases recorded in a MANIFEST are listed too and clusters an alias already explains are not reported.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn vocabulary(
        &self,
        Parameters(p): Parameters<VocabularyParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("vocabulary", &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        self.vocabulary_core(p, &caller)
            .await
            .and_then(|v| self.ok_list(v))
    }

    #[tool(
        name = "evolve_engrams",
        title = "Evolve engrams",
        description = "Sweep one domain or every domain for the maintenance the knowledge needs and return a ranked work queue: a to-do list that walks you through tidying, cleaning up, auditing, reviewing or health-checking what has been taught. Detects temporal and lifecycle debt (an elapsed valid_to still marked stable, stale_after past due, long-unverified knowledge, a superseded engram with no successor relation and the half-finished converse, a retired engram still cited as current by live ones, and a team domain holding substantive work nobody has shared for over a week), structural gaps (unresolved [[links]], one-sided supersedes or summarizes pairs, orphans, an engram over the split budget, near-empty stubs, V109 a permalink off its folder - one whose folder part differs from the folder its file sits in, which a build_context folder glob silently misses; repair it with move_engram, destination the engram's own path and permalink \"path\" - V110 a link that spells a domain by this machine's local name instead of its canonical name; rewrite it with edit_engram, unless a rename of that domain waits for a person (then it is judgment: leave it) - V111 an engram an ingestion record fed that names no resource, so an answer from it cannot cite where it came from; set it with edit_engram set_frontmatter key resource - and V112 two sibling folders with close names (atlas and atlas-work, note and notes), one topic split over two folders; move the engrams of the smaller one into the other with move_engram or acknowledge with evolve_ack V112), redundancy (near-duplicate clusters, drifted tags) and meaning (V301 semantic twins, two current engrams that say the same thing in different words, and V302 possible contradiction, two observation lines a local NLI model read as contradicting each other, raised only when evolve.contradictions is on). It detects by dates, links, graph shape, embedding similarity and stored model scores, and it never confirms a contradiction: similarity is agreement about a topic, and a V302 row is the model's question, never proof - read both engrams and decide. It also surfaces engrams people captured directly (through the Fluid web UI) that nobody reviewed yet, so what a person taught gets verified, tagged against the vocabulary and woven into the graph - those findings are judgment class. Attachments are swept too: an attachment (a file a person or an agent added) that no engram references, and a reference that points at no stored file, both come back as findings naming the attachment path. Read-only: it changes nothing itself. In a review-mode domain the sweep covers your own drafts too. Each finding names the engram, the evidence and the exact next action with the tool that performs it, and a finding marked mechanical completes intent the archive already records while one marked judgment changes what the archive claims and needs a yes from the user first. Work the queue with the write tools and re-run the same scope to confirm it shrank. Call it when the user asks whether knowledge is still accurate, what needs attention or review, or to tidy, audit, consolidate or spring-clean a domain; after a large ingest lands many engrams at once; and when a search returns hits that disagree, since a half-finished retirement often explains the disagreement. Do not call it at session start, after routine captures or before ordinary recall - it is deliberate maintenance, on demand. When the user rules a finding intentional, acknowledge it (edit_engram set_frontmatter key evolve_ack, value like 'V101 lineage citation, keep') so it stops reappearing while its evidence holds; the sweep reports how many findings acknowledgments suppressed, and an acknowledgment whose evidence changed comes back marked stale. limit caps the queue (default 10), families narrows to detector families (temporal, structure, redundancy or meaning), class narrows to mechanical or judgment findings (a headless or unattended run passes mechanical and leaves the judgment findings for a person), domains narrows the sweep, include_acknowledged returns the suppressed findings too.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn evolve_engrams(
        &self,
        Parameters(p): Parameters<EvolveParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted(crate::EVOLVE_TOOL_NAME, &p, &ctx).await {
            return answer;
        }
        let caller = self.caller(&ctx);
        self.evolve_engrams_core(p, &caller)
            .await
            .and_then(|v| self.ok_list(v))
    }

    #[tool(
        name = "reflect",
        title = "Reflect",
        description = "Get the work queue of a domain's Reflection and work it. The Reflection is the domain's documents for people under reflections/, written at the level its PACT.md agrees on; it exists where the domain's MANIFEST says reflection: on. Three kinds of item: feedback (a person changed a section - the diff, who changed it and the engrams the section was built from; judge it into the engrams, keep it as their text, or answer it in a thread), update (an engram behind a section changed, was retired or is gone, in this domain or another; source_unavailable when a source's domain cannot be checked here, with its reason: not_registered (no such domain here), not_asked (a connected server this session or page does not ask), no_answer (its server did not answer) or cut (its server cut its answer short): keep such a source while its domain may come back, and drop it only by writing its section's sources without it once the domain is gone for good; source_too_wide when a section cites a domain fewer people may read than the page's domain: remove that source and the text drawn from it; engrams no section covers yet (unreflected, one per top-level folder, with folder and version: cover them, or dismiss a folder that needs no page, for example one the pact gives no page on purpose, with write_reflection action=dismiss and the item's folder and version; it stays out of the queue until the folder's engrams change, the answer's dismissed lists dismissed folders with who and when, and action=undismiss takes one back); a page off the pact's structure; a changed pact; a file nobody links, a link to a missing file, an embedded engram attachment - bring the engrams into the reflections; page_pact_changed when a pact on a page's chain changed: apply it to the page, then settle the pact file (with pacts empty and pact_hash_changed true no pact text changed, but the page's settings or the pages it follows did: bring the page in line and record write_reflection action=reconciled); owner_gone when the page that owned a page is gone or retired: retire it, or retire it and restore it without owner; link_retired and link_broken when a section links a retired or removed page: correct or drop the link; stale when a page's freshness ran out or a person marked it not fresh (refresh_requested; owned_marked for its owned pages): reconcile it with its pacts - read the pact texts the answer's pacts carries, in chain order, search the domains you may read for what changed, change only what new information requires, name every source, create owned pages with owner, retire never delete, then record write_reflection action=reconciled with the item's version. A stale item's changed_engrams counts the engrams changed since the last reconcile (0: record unchanged quickly, never for a marked page (refresh_requested or owned_marked set: a person asked for a full look); null: unknown, so search; a reconciled receipt's still_marked names pages marked again meanwhile: read the queue again), owned lists its owned pages and owned_reconciled those already reconciled this period: reconcile the owned pages first and the owner last, and skip owned_reconciled) and review (threads waiting for you; a thread item carries label and blocking when its opening comment is a conventional comment, and a blocking thread comes first in its section; a thread on the whole page (section _page) comes before the other threads of its page). Every group with feedback comes first, so you read a person's change before you rewrite it; a stale page a person marked comes right after the feedback, then every other group oldest first. A source in a domain you cannot open is never named: a feedback or update item carries hidden_sources and a note instead, so ask a person instead of updating blind. Read-only: it changes nothing. Call it when a session-end reminder or the routing block names a domain's Reflection, when the user asks what the Reflection needs, and in a scheduled run on the home instance. Refuses on a domain without reflection: on, and names the home instance when the Reflection lives on another server. domains narrows the queue, kinds filters it, limit and page page through it (10 items a page by default: a run reads the next page while total is larger than the items it has seen); stale items go to a scheduled run (a session marked unattended or a loop lease holder), and stale true asks for them in a session with a person. An unattended run writes no pact text, moves no page that has its own page pact and changes no page's freshness or follows: it answers a feedback item or thread that asks for such a change in its thread, and a curator makes the change; an item on a pact file whose fix changes its text (a missing file, an embedded engram attachment) is left for a curator the same way. When the answer's scope carries unreadable, those domains were left out because their Reflection could not be read; the rest of the queue is complete. When it carries pending, those domains' Reflection waits until the engrams in their reflections/ folder are moved out: tell the person.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn reflect(
        &self,
        Parameters(ReflectArgs(p)): Parameters<ReflectArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("reflect", &p, &ctx).await {
            return answer;
        }
        let p = self.localized(p, &ctx).await?;
        let caller = self.reflection_caller(&ctx);
        match self.engine.reflect(&p, &caller).await {
            Ok(v) => self.ok_list(v),
            Err(e) => Self::reflection_refused(e),
        }
    }

    #[tool(
        name = "read_reflection",
        title = "Read reflection",
        description = "Read a domain's Reflection - its documents for people under reflections/, where the MANIFEST says reflection: on. Without path: the tree of reflections with titles, section counts and open thread counts, and PACT.md, the agreement on audience, level of detail, presentation and structure; a page is marked retired (hidden in the navigation) and names its owner. With path: one reflection's markdown with every section's hidden id (the <!-- r:... --> line under its ## heading), whether its text changed since it was last reflected, the engrams it was built from (each with its state: current, changed, retired, missing, or unavailable when its domain cannot be checked here, then with reason not_registered, not_asked, no_answer or cut and a note that says why in one sentence; each source it can check also carries the engram's status, so a section built on a draft, proposed, idea, poc or open engram shows as tentative; a source in another domain also carries that domain, and sources in a domain you cannot open are only counted as hidden_sources) and its open threads; a page also carries page: its freshness, follows and status, its owner, its retired record, the chain of pages it follows with their titles, the pacts that apply in order (PACT.md, each page pact on the way, then its own page pact <page>.pact.md) and findings for settings that did not read. With query: search the reflections by words and meaning (search_type hybrid by default, text or semantic) and get the matching sections, best first, each with its page, title, section id, heading, a snippet and retired for a hit on a retired page (at most 100 hits per page); pass path or query, not both. A path under assets/ (for example assets/diagrams/flow.png) downloads that Reflection file instead, in the same shape as read_engram's download: domain, path, mime, size, sha256 plus text or base64, and a picture up to 5 MiB as an image block, or as base64 with include_images: false; to edit or copy a picture, download it with include_images: false, change it and write that base64 back with write_reflection write_asset (overwrite true to replace). Files the reflection shows (under reflections/assets/) come back as resource links; fetch one with resources/read when the file itself matters. A page from a domain served by another machine carries them too and resources/read fetches them from that server, which needs Crystalline 0.27 or newer on that server. A source from a connected server carries web_url (its page on the server) when known, and the answer carries notes, one sentence per connected server that did not answer. Read before write_reflection or discuss, and pass the checksum back as expected_checksum. Refuses on a domain without reflection: on, and names the home instance when the Reflection lives on another server.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn read_reflection(
        &self,
        Parameters(p): Parameters<ReadReflectionParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("read_reflection", &p, &ctx).await {
            return answer;
        }
        let p = self.localized(p, &ctx).await?;
        let caller = self.reflection_caller(&ctx);
        match self.read_reflection_core(&p, &caller).await {
            Ok(value) if names_reflection_file(&p) => {
                file_result(value, p.include_images != Some(false))
            }
            Ok(value) if p.path.is_some() => {
                let files = self
                    .linked_files(
                        ContentKind::Reflection,
                        &p.domain,
                        &value,
                        &caller.scope,
                        &caller,
                    )
                    .await;
                let mut result = ok(value)?;
                result.content.extend(file_links(&p.domain, &files));
                Ok(result)
            }
            Ok(value) => self.ok_list(value),
            Err(e) => Self::reflection_refused(e),
        }
    }

    #[tool(
        name = "write_reflection",
        title = "Write reflection",
        description = "Create, change, move or delete a reflection - a document for people under reflections/, where the domain's MANIFEST says reflection: on - or edit PACT.md, the domain's agreement on audience, level of detail, presentation and structure, or a page pact <page>.pact.md, extra instructions for one page and the pages that follow it (a pact file and every write with sources need curate access, which everyone who edits the engrams holds; anyone else proposes a PACT.md change with discuss). Write at the level PACT.md describes. action write (the default) takes the whole markdown: keep each ## heading's <!-- r:... --> id line as it is. Crystalline gives a new heading its id line; never write one yourself. The `reflection:` frontmatter key is Crystalline's bookkeeping; never write it (pass `sources` instead). To change one section instead, pass operation replace_section, insert_before_section or insert_after_section with section (the heading path, for example ## Night deploys, or a section's id) and content, exactly as edit_engram does; the section keeps its id line, and a miss lists the headings the page has. insert_after_section puts content right under the section's heading line, unless the content opens with a heading of the section's own level or a higher one: then it goes after the whole section and the receipt says placed_after_section. Pass sources (a ## section's id or heading text to the engrams it was built from: a permalink for an engram in this domain, a crystalline://<domain>/<permalink> address for one in another domain you can read, as long as everyone who may read this page's domain may read that domain too (readers who read only the Reflection do not count against a shared domain unless the server sets reflection.cite_shared off): a source in a domain fewer people may read is refused, and, when the server sets reflection.backup_sources refuse, so is a source in a domain not connected to GitHub when this page's domain is: then leave out that source and every sentence drawn from it, or write that text on a page in that domain instead; a person who may read that domain can share it on purpose, disclose or confirm it: when this session's client can put a question to its user, the call asks that person first (input_required on a 2026-07-28 peer, an elicitation request on an older one, one unchecked box) and lands only on their yes, showing the text to share and keeping who confirmed and when on the server; one yes counts once per person, page and source domain, until the page's readers widen; it is a deliberate step for the person, never answer it yourself; a session marked unattended, a headless loop run and a caller holding a loop lease are never asked and do not see such a domain at all) for every section you built from engrams: that curates the section and records what it reflects, and the queue notices when those engrams change. Never write sources into the page as HTML comments or text. On a domain only its owner reads, a connected domain's engram is cited by its local name in sources. A heading this same write creates works as a key; the # title and ### headings are not sections, and a heading two sections share needs their ids from the receipt. Without sources a write records no engrams; a person's change it does not take in stays a feedback item in reflect. Sources alone, with no markdown and no operation, curate those sections as the page stands and rewrite none of its text (a heading without an id line still gets one, and addresses are spelled with current domain names). action settle with sections and outcome kept (the person's text stands, sources stay) or taken_in (you changed the engrams to match) settles feedback items; without sections it settles the whole page, so settle PACT.md this way once the pages follow a changed pact. A heading with no id line yet is left out: it gets one on the next write, then settle again. Your own writes never come back as feedback. action reconciled with outcome updated or unchanged records that a page was brought in line with its pacts (it answers a stale item, writes no file and needs curate access): pass the stale item's version. While the page is stale a reconciled without version is refused, and so is one for an older period (the page was reconciled again after the item was handed out: read the queue again). An owner's reconciled is refused while a due owned page has no reconcile in this period: reconcile the owned pages first and the owner last. On create, owner names the page that owns the new page (curate access): a reconcile of the owner creates, updates and retires its owned pages, and an owned page takes no freshness of its own; owner: \"\" is refused, and an existing page takes no new owner. action retire takes a page out of the navigation (status archived; kept, found by search and by link, never reconciled, restorable; the receipt names was_owned_by) and action restore brings it back, with owner to put it back under the page it was owned by. A session marked unattended (a reflect run or an agent of the loops) never deletes a page or a page pact: delete is refused, so retire it instead. action dismiss with folder and version (no path) dismisses an unreflected item: its folder's engrams need no page, for example a folder the pact gives no page on purpose, so the reflect queue and the due count leave it out until the folder's engrams change (an engram added, removed or cited by a page); a version that is not the item's current one is refused, so read the queue again; it needs curate access, writes no file and is allowed in an unattended run; action undismiss with folder takes a dismissed folder back. action mark_stale marks a page not fresh (refresh requested), for example after you ingested engrams it should show: the next reflect run reconciles it and the pages it owns (only_page true: just this page) with a full look and no shortcut; it needs edit access, writes only the page's bookkeeping, refuses a retired page and a pact file, and a session marked unattended may not mark. Such a session also does not write pact text (PACT.md or a page pact: no create, edit or overwrite), does not move a page that has its own page pact and does not change a page's freshness or follows (send them as stored or leave them out); it still settles a pact, sets status, retires, restores and creates owned pages. Where feedback asks for a pact change, it answers in the thread and a curator makes the change. The frontmatter keys freshness (1h, 6h, 1d, 7d, 2w, 3m: how often a reconcile falls due; m means months and there is no minute unit), follows (the page whose pact this page follows) and status are a curator's: a write that leaves one out keeps it, and a curator clears one by writing it with no value; no write moves status into or out of the retired words (archived, superseded, deprecated, legacy): use action retire or restore. PACT.md's ## Structure bullets are globs, one per top-level bullet (for example - guides/*.md), and a PACT.md receipt names structure_findings for bullets that are not read as globs or match no page, and covers_findings for ## Covers bullets it cannot read or a ## Covers on a domain that is not owner-private (the finding says why). action move carries the reflection's threads and baseline and rewrites relative links to it (a page open in a co-editing room is saved first, and the room is closed and told the new path), and its receipt carries links_rewritten (the links rewritten in pages and in pact files) and links_failed when a page that links it could not be rewritten; its page pact moves with it (pact_moved), and the follows and owners of other pages that name it are rewritten (follows_rewritten, owners_rewritten); delete takes both along. action write_asset uploads an image, SVG, picture or other file a page shows into reflections/assets/: pass path under assets/ (for example assets/diagrams/flow.png), exactly one of content (text, SVG included) or base64 (binary), and overwrite (default create-only; replacing an existing file needs curate access, creating needs edit access; a reader is refused; 10 MiB cap); the receipt carries domain, path, mime, size, sha256 and created. Uploading the same bytes to a path that already holds them succeeds with unchanged: true, so a retry after a timeout is safe. The page then embeds it as ![alt](assets/flow.png) relative to its own folder. To edit a picture, read_reflection it with include_images: false (its base64), change it, write_asset it back with overwrite true. action move_asset (path and to) or delete_asset (path) moves or removes a file under reflections/assets/ and needs curate access; a move rewrites every link to the file, and its receipt carries links_failed (pages whose link could not be rewritten) or note (the file moved and its index row did not follow) when that happened. A page that embeds an engram attachment is refused (copy the file into reflections/assets/ first: read_engram it, then write_reflection write_asset it; to copy a picture, read it with include_images: false, then write_asset with that base64). When a person has the page open in a co-editing room, the receipt says landed live (the room took your text in) or landed file with room (conflict or waiting) and room_note: tell the person what room_note says. Needs edit access; sources and settle need curate access. Refuses on a domain without reflection: on, and names the home instance when the Reflection lives on another server. The receipt names unsourced_sections (headings written without sources) when there are any: pass sources for them. The receipt carries markdown_findings (code, severity, message, line) when the text has a status colour or callout kind Crystalline does not know: fix them. People read the page: write it with the crystalline-presentation skill in short plain sentences and show the shape of the content (status labels, tables, diagrams, callouts, math), never decoration; read it with the skills tool if it is not installed.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn write_reflection(
        &self,
        Parameters(p): Parameters<WriteReflectionParams>,
        responses: InputResponses,
        state: RequestState,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // A routed write is answered by the server that holds the domain.
        // When it asks a question first, this session asks its own person
        // and sends their yes with the write again.
        if let Some(answer) = self
            .mounted_confirmed(
                "write_reflection",
                &p,
                responses.0.clone(),
                state.0.clone(),
                &ctx,
            )
            .await
        {
            return answer;
        }
        let mut p = self.localized(p, &ctx).await?;
        let caller = self.reflection_caller(&ctx);
        let asked = self
            .ask_to_disclose(&mut p, &caller, responses.0, state.0, &ctx)
            .await;
        let nobody_asked = match asked {
            Disclosure::Ask(question) => return Ok(question.into()),
            Disclosure::NobodyToAsk => true,
            Disclosure::Go => false,
            Disclosure::Refused(e) => {
                return Self::reflection_refused(e).map(CallToolResponse::from);
            }
        };
        match self
            .write_reflection_core(&p, &caller, &self.caller(&ctx))
            .await
        {
            Ok(v) => ok(v).map(CallToolResponse::from),
            // Refused for reach, by a person whose client could not ask them:
            // say how they still can.
            Err(EngineError::Invalid(text)) if nobody_asked => Err(to_error(EngineError::Invalid(
                format!("{text}; {}", crate::engine::NOBODY_ASKED_NOTE),
            ))),
            Err(e) => Self::reflection_refused(e).map(CallToolResponse::from),
        }
    }

    /// Ask this session's person before a `write_reflection` that the reach
    /// rule alone would refuse: its sources name a domain fewer people may
    /// read than the page's, or (under `reflection.backup_sources: refuse`)
    /// one not shared through GitHub while the page is backed up there
    /// ([`Engine::reflection_disclosure_question`]). A yes sets
    /// [`WriteReflectionParams::disclosed`], the one field the engine takes
    /// a person's confirmation from, as the basis of the question asked.
    ///
    /// Nobody is asked, and the write goes on to be refused as before, when
    /// there is no person behind the session to ask:
    ///
    /// * a session the registration marked unattended (`crystalline mcp
    ///   --unattended`, which every headless loop run's MCP config carries);
    /// * a caller that holds a live loop lease ([`Engine::acts_for_a_run`]):
    ///   a run as the machine owner looks like its person on a local session,
    ///   and a run's account is the token it connects with;
    /// * the anonymous caller and the open tier (the engine answers no
    ///   question for them).
    ///
    /// A 2026-07-28 peer that declared elicitation gets `input_required`,
    /// bound to a single-use state (see [`DISCLOSURE_ASKS`]); a legacy peer
    /// that declared form elicitation gets an `elicitation/create` request on
    /// this same call, whose answer is the response to our own request. A
    /// peer that can do neither cannot ask its person
    /// ([`Disclosure::NobodyToAsk`]).
    async fn ask_to_disclose(
        &self,
        p: &mut WriteReflectionParams,
        caller: &ReflectionCaller,
        responses: Option<rmcp::model::InputResponses>,
        state: Option<String>,
        ctx: &RequestContext<RoleServer>,
    ) -> Disclosure {
        // An error here is the write's own refusal, and the write gives it;
        // except a yes nobody could record, which a person is told instead
        // of the reach refusal.
        let ask = match self.engine.reflection_disclosure_question(p, caller).await {
            Ok(Some(ask)) => Ok(ask),
            Err(EngineError::Invalid(text)) if text == crate::engine::REPO_READERS_UNKNOWN => {
                Err(EngineError::Invalid(text))
            }
            Ok(None) | Err(_) => return Disclosure::Go,
        };
        if self.gate.unattended
            || self
                .engine
                .acts_for_a_run(&caller.scope)
                .await
                .unwrap_or(true)
        {
            return Disclosure::Go;
        }
        let ask = match ask {
            Ok(ask) => ask,
            Err(e) => return Disclosure::Refused(e),
        };
        let key = disclosure_key(p, caller);
        if peer_gets_cache_hints(ctx) {
            if !confirmation_supported(ctx) {
                return Disclosure::NobodyToAsk;
            }
            let answer = responses
                .as_ref()
                .and_then(|responses| responses.get(CONFIRM_KEY))
                .map(|answer| serde_json::to_value(answer).unwrap_or_default());
            return match (state, answer) {
                // A state with an answer: it counts only for the question
                // asked about this very write, once.
                (Some(state), Some(answer)) => {
                    p.disclosed =
                        take_disclosure_state(&state, &key).filter(|_| disclosure_yes(&answer));
                    Disclosure::Go
                }
                // A state without an answer answers nothing, and is used up.
                (Some(state), None) => {
                    take_disclosure_state(&state, &key);
                    Disclosure::Go
                }
                // No state: whatever came along was never asked for.
                (None, _) => {
                    let mut requests = InputRequests::new();
                    requests.insert(
                        CONFIRM_KEY.to_string(),
                        InputRequest::Elicitation(ElicitRequest::new(
                            ElicitRequestParams::FormElicitationParams {
                                meta: None,
                                message: ask.question,
                                requested_schema: disclosure_schema(),
                            },
                        )),
                    );
                    Disclosure::Ask(InputRequiredResult::new(
                        Some(requests),
                        Some(disclosure_state(key, ask.basis)),
                    ))
                }
            };
        }
        if !ctx
            .peer
            .supported_elicitation_modes()
            .contains(&rmcp::service::ElicitationMode::Form)
        {
            return Disclosure::NobodyToAsk;
        }
        let answer = ctx
            .peer
            .create_elicitation_with_timeout(
                ElicitRequestParams::FormElicitationParams {
                    meta: None,
                    message: ask.question,
                    requested_schema: disclosure_schema(),
                },
                Some(DISCLOSURE_WAIT),
            )
            .await;
        match answer {
            Ok(answer) => {
                let answer = serde_json::to_value(&answer).unwrap_or_default();
                p.disclosed = disclosure_yes(&answer).then_some(ask.basis);
            }
            Err(e) => tracing::debug!("a disclosure question got no answer: {e}"),
        }
        Disclosure::Go
    }

    #[tool(
        name = "discuss",
        title = "Discuss",
        description = "Discuss a reflection page, a section or a passage with the people who read it, the way comments work on a shared document. The Reflection is a domain's documents for people under reflections/, where its MANIFEST says reflection: on. open a thread on the whole page (leave section out, for a comment about the page as a whole), on a section (by id or heading) or on an exact quoted passage (section plus quote), answer it, resolve it (with a short outcome where there is one), reopen it, or list threads. Use it to ask about or disagree with a person's change instead of overwriting it (answers_feedback marks their feedback item as answered while the thread is open), and to answer the review items reflect returns. Answer a person's thread and leave it open. The person who opened it resolves it. Write for people in plain words: contributors cannot see engrams, so engram links in your text are refused. Write each comment as a conventional comment: a first line `<label> [decorations]: <subject>`, then an optional discussion, with the label one of praise, nitpick, suggestion, issue, todo, question, thought, chore or note and the decorations blocking, non-blocking or if-minor (for example `question (non-blocking): is this still true after the migration?`). A thread opened on a heading that has no id yet keeps that heading text as its anchor section, so a thread's section is an id or a heading; a thread on the whole page has the section _page, takes no quote and cannot answer feedback. A resolved thread's history never changes; a reopen is a new entry. Anyone who can read the Reflection may discuss. Refuses on a domain without reflection: on, and names the home instance when the Reflection lives on another server.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn discuss(
        &self,
        Parameters(p): Parameters<DiscussParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("discuss", &p, &ctx).await {
            return answer;
        }
        let p = self.localized(p, &ctx).await?;
        let caller = self.reflection_caller(&ctx);
        let listing = p.action.as_deref() == Some("list");
        match self.engine.discuss(&p, &caller).await {
            Ok(value) if listing => self.ok_list(value),
            Ok(value) => ok(value),
            Err(e) => Self::reflection_refused(e),
        }
    }

    #[tool(
        name = "configure",
        title = "Configure Crystalline",
        description = "View and adjust Crystalline's settings, like an app's preferences page: call with no arguments to see them, set to change them (for example github.enabled to turn on team collaboration) and connect to link your GitHub account with a short code you confirm in the browser. With a token it accepts a personal access token instead. On an instance with a GitHub App, connect (without a token) links the person's own account instead and needs no admin rights: it answers a single-use link in url to relay to the person, who opens it in a browser signed in here as the same account; it works once, within ten minutes. A local stdio session is told the command to run instead (crystalline connect github --personal). The App replaces the instance's own GitHub sign-in there; an admin sets the App with crystalline github app set. Connecting works before or after enabling; only team domains need github.enabled turned on. Call it with domain to see and change how one domain behaves: its domain policies (the MANIFEST keys sharing, direct or proposal, generated_indexes, local or shared, and read_only, off or on, and domain_name, the name links from other domains use, and reflection, off or on (on makes reflections/ the domain's Reflection and is refused while engrams live there; reflection_home is filled in, never set), team (marks a domain shared through GitHub; added by the next share from a connected instance, never set), evolve_home (the one instance whose scheduled evolve runs work a team domain; filled in by the first scheduled evolve run at an instance with service.public_url, never set; unset it at the instance that should run evolve to move the home), provisioning, ask or allow (allow gives everybody who made no provisioning decision what the domain ships, its commands, agents and MCP servers included, so set it only when the user asks), and reflect_trigger and evolve_trigger, off or webhook (webhook makes the instance send a signed webhook when reflect or evolve work is due, so an outside runner such as n8n starts without polling)), what each MANIFEST section does, and its rule overrides in .crystalline.yaml (a verify rule's severity, off, error, warning or info, and the token budget). With domain, set and unset change that domain, for example set { \"sharing\": \"direct\" } to allow direct commits or { \"rules.E007\": \"off\" } to turn a rule off. read_only: on refuses every write to the domain; switch it on when the user asks. Call it with domain whenever the user wants a domain to commit directly or open proposals, to share or keep its generated indexes, or to silence or raise a rule. With domain it refuses these: switching read_only off (only a person does that, in the domain policies), any other change on a read-only domain, a rule override in a domain that reviews changes (.crystalline.yaml is not an engram, so change the file in the domain), and a rule override in a virtual domain (it has no .crystalline.yaml). A domain from a connected server is answered by that server, under its own rules and your account's rights there. When a domain's name stands for two domains, a connected server's domain and this machine's own domain it hides, the call asks which one is meant; server: \"local\" or the server's name picks one without the question. Without a domain configure is this machine's own settings; pass server (a connected server by the name crystalline connect gave it, for example pi) to see that server's instance settings, change them where your account there is an admin, or connect github there for your own single-use GitHub link on that server. In a domain that reviews changes a policy change becomes your draft. The github block also reports this instance's GitHub App read only (github.app: whether one is configured, its source, app id, client id and slug, whether the client secret and the webhook secret are set, and an error when the App cannot be used, for example a keychain that could not be read); check it when GitHub reads, pulls or shares fail. No secret is ever shown, and the App is never set or removed here: the operator runs crystalline github app set or remove. The instance's network, database and sign-in and the two reflection settings (reflection.cite_shared, reflection.backup_sources) are not listed here: the operator sets them with the crystalline CLI.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn configure(
        &self,
        Parameters(p): Parameters<ConfigureParams>,
        responses: InputResponses,
        state: RequestState,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // `server` is a place only where this session routes; elsewhere it
        // is refused, `local` included (ruling 5).
        if p.server.is_some() && self.transport != Transport::Stdio {
            return refuse(SERVER_NOT_ROUTED).map(CallToolResponse::from);
        }
        // `server: "local"` is this machine, also for its own domain a
        // mount of the same name hides: answered here, nothing routes.
        if p.server.as_deref() == Some(crystalline_remote::LOCAL_PLACE) {
            let mut p = p;
            p.server = None;
            return match p.domain.clone() {
                Some(domain) => {
                    crystalline_engine::hidden_pick::reaching(
                        &domain,
                        self.configure_here(p, false, &ctx),
                    )
                    .await
                }
                None => self.configure_here(p, false, &ctx).await,
            }
            .map(CallToolResponse::from);
        }
        // One name, two domains: ask which one is meant (Task 15).
        if p.server.is_none()
            && self.mount_args("configure", &p).is_some()
            && let Some(domain) = p.domain.clone()
            && let Some(mut choice) = crate::route::place_choice(&self.engine, &domain).await
        {
            let args = serde_json::to_value(&p).unwrap_or_default();
            return match self
                .ask_place(
                    "configure",
                    &args,
                    &mut choice,
                    false,
                    &responses.0,
                    &state.0,
                    &ctx,
                )
                .await
            {
                PlaceStep::Answer(answer) => answer,
                PlaceStep::Picked(PlacePick::Cancel) => place_cancelled(&domain),
                PlaceStep::Picked(PlacePick::Local) => crystalline_engine::hidden_pick::reaching(
                    &domain,
                    self.configure_here(p, false, &ctx),
                )
                .await
                .map(CallToolResponse::from),
                PlaceStep::Picked(PlacePick::Server) => {
                    let mut p = p;
                    p.server = Some(choice.source.clone());
                    self.configure_here(p, true, &ctx)
                        .await
                        .map(CallToolResponse::from)
                }
            };
        }
        self.configure_here(p, true, &ctx)
            .await
            .map(CallToolResponse::from)
    }

    /// `configure` once its place is known: routed to a mounted domain's
    /// server when `route`, and otherwise this machine's own answer.
    async fn configure_here(
        &self,
        p: ConfigureParams,
        route: bool,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let ctx = ctx.clone();
        if route && let Some(answer) = self.mounted("configure", &p, &ctx).await {
            return answer;
        }
        if p.server.is_some() {
            return refuse(SERVER_NOT_ROUTED);
        }
        if self.engine.read_only() {
            return Err(ErrorData::invalid_params(CONFIGURE_READ_ONLY_REFUSAL, None));
        }
        // A call naming a domain is about that domain: its view, and its
        // policy keys and rule overrides. It never touches an instance
        // setting, so the instance-change gate below is not its gate.
        if p.domain.is_some() {
            return self.configure_domain(p, &ctx).await;
        }
        match self
            .configure_instance_core(p, &self.scope_of(&ctx))
            .await?
        {
            InstanceAnswer::Settings(snapshot) => self.ok_list(snapshot),
            InstanceAnswer::Done(value) => ok(value),
            InstanceAnswer::Refused(text) => refuse(text),
        }
    }

    #[tool(
        name = "add_domain",
        title = "Add domain",
        description = "Create or connect a domain to store engrams in - the way to give the agent somewhere to capture knowledge, so it works even on an instance with no domains yet. Three modes follow the arguments: a local domain of markdown files on disk (pass folder, or just domain to use the default root at <domains_root>/<domain>) that is created with a starter MANIFEST when new and adopted in place when it already holds engrams; a virtual database-backed domain with no files (virtual: true with a domain name); or a GitHub team domain that downloads shared knowledge to learn from and share back (repo is owner/name, needs GitHub enabled via configure). repo and virtual are mutually exclusive. On an instance with a GitHub App, a team domain also needs readers: shared (everyone signed in reads it) or private (only people with access to the repository on GitHub read it); access to it follows GitHub, so who may read a possibly confidential repository is always said, never defaulted, and a call without readers is refused. Ask the user when you do not know. Without an App, readers is ignored. Without an explicit domain name, the name defaults to the MANIFEST's domain_name, then the folder or repository name. Available whenever the instance is writable; only the team mode needs GitHub turned on. Connecting a repository this domain is already connected to is safe and simply reports the connected state. Connecting a repository reports progress while it downloads and registers the knowledge, then keeps embedding it for search in the background after the call returns. Pass server (a connected server by the name crystalline connect gave it, for example pi) to create a virtual or team domain on that connected server instead of on this machine: the server decides whether your account may create it, the new domain is mounted here at once, and the answer names it as this machine does. A folder domain lives on this machine's disk and refuses server.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn add_domain(
        &self,
        Parameters(p): Parameters<AddDomainParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("add_domain", &p, &ctx).await {
            return answer;
        }
        if p.server.is_some() {
            return refuse(SERVER_NOT_ROUTED);
        }
        // When the client sent a progress token, forward stage boundaries as
        // MCP progress notifications so its request timeout stays alive during
        // the download; a channel plus one forwarder task keeps them ordered.
        let progress = ctx.meta.get_progress_token().map(|token| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(u64, u64, String)>();
            let peer = ctx.peer.clone();
            tokio::spawn(async move {
                while let Some((step, total, message)) = rx.recv().await {
                    let _ = peer
                        .notify_progress(
                            ProgressNotificationParam::new(token.clone(), step as f64)
                                .with_total(total as f64)
                                .with_message(message),
                        )
                        .await;
                }
            });
            std::sync::Arc::new(move |step: u64, total: u64, msg: &str| {
                let _ = tx.send((step, total, msg.to_string()));
            }) as crate::engine::OriginProgress
        });
        shown(
            self.add_domain_core(p, &self.scope_of(&ctx), progress)
                .await,
            ok,
        )
    }

    #[tool(
        name = "remove_domain",
        title = "Remove domain",
        description = "Unregister a domain when its knowledge no longer belongs on this instance - the counterpart to add_domain, and the way to remove, unregister, drop or disconnect a domain the agent should stop learning from and searching. What goes is the registration and the search index rows, not the knowledge: a local folder domain is unregistered and its markdown files stay exactly where they are on disk, so pointing add_domain at that folder again re-adopts them; a team domain is unregistered with its local folder left in place and its GitHub repository never touched, so nothing is removed for the rest of the team. A virtual domain is the exception, because its engrams live in the database and ARE its knowledge: it refuses unless you pass purge: true, and there is no folder left to re-adopt afterwards, so export or share what is worth keeping first. Any open co-editing rooms in the domain are saved and closed before it goes; rooms_closed counts them. Private drafts go too: an overlay draft of a path lives in this instance's index and its journal alone, so unregistering the domain ends every actor's unshared drafts in it and nothing brings them back. Drafts that are not yours are named rather than assumed: a domain where somebody else is drafting refuses until end_drafts lists each of them, and the refusal says who and how many drafts each holds (never what is in them). Your own drafts need no naming, and naming yourself as well is accepted and changes nothing, so the actor list a refusal or the confirmation question reports can be sent straight back. On a 2026-07-28 peer that declared an elicitation capability the first call removes nothing and answers input_required instead: a confirmation question naming the domain, how many engrams it holds, what happens to its files and how many private drafts each actor would lose, with one checkbox that is checked by default, so Accept alone removes it; the client puts it to the user and answers by re-sending the same call with the answer. An accept removes the domain unless the box was unchecked; a decline or a cancel removes nothing. A local session is the machine owner and may remove any domain; over HTTP this is for an instance admin, or for the owner of a private domain, and a caller who may not see a domain is answered exactly as if nobody had registered it. A domain defined by an environment variable belongs to that variable: unset it instead. Refuses on a read-only instance, like every mutating tool. A domain from a connected server (list_domains names its source) is removed on that server under its owner rule, after the same confirmation, which names the server, and then unmounted here. When a name stands for two domains, a connected server's domain and this machine's own domain it hides, the call asks which one is meant, with what each is, and acts on the answer; pass server: \"local\" for this machine's copy or server with the server's name to pick one without that question. To drop a whole connected server, run crystalline disconnect instead.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn remove_domain(
        &self,
        Parameters(p): Parameters<RemoveDomainParams>,
        responses: InputResponses,
        state: RequestState,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // `server` is a place only where this session routes; elsewhere it
        // is refused, `local` included (ruling 5).
        if p.server.is_some() && self.transport != Transport::Stdio {
            return refuse(SERVER_NOT_ROUTED).map(CallToolResponse::from);
        }
        // `server: "local"` picks this machine's own domain, also one a mount
        // of the same name hides: it is removed here, and nothing routes.
        if p.server.as_deref() == Some(crystalline_remote::LOCAL_PLACE) {
            let mut p = p;
            p.server = None;
            let domain = p.domain.clone();
            return crystalline_engine::hidden_pick::reaching(
                &domain,
                self.remove_domain_here(p, &responses.0, None, &ctx),
            )
            .await;
        }
        // One name, two domains: ask which one is meant, then that place's
        // own removal question (Task 15).
        if p.server.is_none()
            && self.mount_args("remove_domain", &p).is_some()
            && let Some(mut choice) = crate::route::place_choice(&self.engine, &p.domain).await
        {
            let args = serde_json::to_value(&p).unwrap_or_default();
            let mut on_server = p.clone();
            on_server.server = Some(choice.source.clone());
            let server_key = forwarded_key(
                "remove_domain",
                &serde_json::to_value(&on_server).unwrap_or_default(),
            );
            let local_key = forwarded_key("remove_domain#local", &args);
            let domain = p.domain.clone();
            // The answer to the removal question a pick led to.
            if let Some(asked) = state.0.as_deref() {
                if forwarded_state_is_for(asked, &server_key) {
                    return self
                        .mounted_confirmed(
                            "remove_domain",
                            &on_server,
                            responses.0.clone(),
                            state.0.clone(),
                            &ctx,
                        )
                        .await
                        .unwrap_or_else(|| refuse(SERVER_NOT_ROUTED).map(CallToolResponse::from));
                }
                if take_forwarded_state(asked, &local_key).is_some() {
                    return crystalline_engine::hidden_pick::reaching(
                        &domain,
                        self.remove_domain_here(p, &responses.0, None, &ctx),
                    )
                    .await;
                }
            }
            return match self
                .ask_place(
                    "remove_domain",
                    &args,
                    &mut choice,
                    true,
                    &responses.0,
                    &state.0,
                    &ctx,
                )
                .await
            {
                PlaceStep::Answer(answer) => answer,
                PlaceStep::Picked(PlacePick::Cancel) => place_cancelled(&domain),
                PlaceStep::Picked(PlacePick::Local) => {
                    crystalline_engine::hidden_pick::reaching(
                        &domain,
                        self.remove_domain_here(p, &None, Some(local_key), &ctx),
                    )
                    .await
                }
                PlaceStep::Picked(PlacePick::Server) => self
                    .mounted_confirmed("remove_domain", &on_server, None, None, &ctx)
                    .await
                    .unwrap_or_else(|| refuse(SERVER_NOT_ROUTED).map(CallToolResponse::from)),
            };
        }
        // A mounted domain is removed by its server, under its owner rule:
        // the server asks its question back, and this session puts it to its
        // own person as a direct session would (Task 15).
        if let Some(answer) = self
            .mounted_confirmed(
                "remove_domain",
                &p,
                responses.0.clone(),
                state.0.clone(),
                &ctx,
            )
            .await
        {
            return answer;
        }
        self.remove_domain_here(p, &responses.0, None, &ctx).await
    }

    /// `remove_domain` on this machine's own domain: its gates, its
    /// question and the removal. `bind` is the key the question is bound to
    /// when it follows a place question, so its answer is told apart from a
    /// new call.
    async fn remove_domain_here(
        &self,
        p: RemoveDomainParams,
        responses: &Option<rmcp::model::InputResponses>,
        bind: Option<String>,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let ctx = ctx.clone();
        // A server name that did not route (a session that never routes)
        // never removes a domain of this machine in its place.
        if p.server.is_some() {
            return refuse(SERVER_NOT_ROUTED).map(CallToolResponse::from);
        }
        let p = self.localized(p, &ctx).await?;
        if run_writes_limited() {
            return refuse(RUN_INSTANCE_REFUSAL).map(CallToolResponse::from);
        }
        if self.engine.read_only() {
            return Err(to_error(EngineError::ReadOnly));
        }
        let scope = self.scope_of(&ctx);
        // The preview raises every refusal the removal itself would raise, in
        // the same order: a domain this caller may not see is refused as an
        // unregistered one, a caller who may see it and may not end it is told
        // who can, an environment-defined domain raises its conflict, and a
        // virtual domain holding engrams is refused until `purge` says the loss
        // was intended. All of them come before the question: never ask about
        // an action that would refuse anyway. `Engine::unregister_domain`
        // decides all four again inside the domain-admin lock, which is where
        // they actually have to hold, so this round is advisory and the engine
        // is the authority.
        let preview = match self
            .engine
            .domain_remove_preview(&p.domain, &scope, p.purge, &p.end_drafts)
            .await
        {
            Ok(preview) => preview,
            Err(e) => return refusal_or_error(e),
        };
        if confirmation_supported(&ctx) {
            match confirmed(responses) {
                None => {
                    let question = remove_domain_question(&preview);
                    return Ok(match bind {
                        Some(key) => bound_confirm_question(question, key),
                        None => confirm_question(question),
                    }
                    .into());
                }
                Some(false) => {
                    return refuse(removal_not_confirmed(&p.domain)).map(CallToolResponse::from);
                }
                Some(true) => {}
            }
        }
        match self
            .engine
            .unregister_domain(&p.domain, &scope, p.purge, &p.end_drafts)
            .await
        {
            Ok(report) => ok(report).map(CallToolResponse::from),
            Err(e) => refusal_or_error(e),
        }
    }

    #[tool(
        name = "share_changes",
        title = "Share changes",
        description = "Share this domain's new knowledge and experience with the team as a proposal they review on GitHub; returns the review URL to hand to the user. In a review-mode domain the share is exactly your draft entries, and the domain takes one open proposal at a time on every forge: while another member's proposal is open the share answers proposal_open with own: false and a guidance sentence naming whose it is; nothing was shared, so relay it and share again once that proposal is merged or closed. Your own open proposal is updated in place where stacks are off; when that receipt carries a note, the team merged the proposal while your change was on its way, so relay the note: a change the merge did not hold stays a draft to share again. Where the forge serves stacked pull requests, sharing while a proposal is open STACKS a new proposal on top of it - each share gets its own focused review - and reviewers merge layers bottom-up (merging the top lands the whole chain). Pass proposal to amend that open layer instead (the way to act on its review feedback); layers above it are re-based automatically. An edit to a file an open higher layer already changed belongs in that higher layer - pass its number - rather than in a lower amend, which would only be overwritten by the layer above it. On forges without stacks the open proposal is updated in place as before: same proposal number, same URL, a fresh commit reviewers are notified about, never a duplicate. Review feedback (approvals, change requests, comments) arrives through update_domain and origin_status (update_domain pulls first for an instance admin or a manager of the domain, and for anyone else returns the feedback stored at the last check), so the loop is: share, read the feedback, refine the engrams, share again naming the layer the feedback belongs to. If a reviewer pushed commits onto the proposal branch the update refuses with guidance: let the review finish on GitHub, or withdraw_proposal and share afresh. A domain whose MANIFEST declares sharing: direct has no review step: the share commits the selected files straight onto the connected branch, in one commit authored by the acting identity, and returns the commit's sha and URL instead of a proposal; while one of your proposals is open, a share that names it with proposal amends it, a share with as_proposal: true stacks on it or amends it, and after a refusal a share does that on its own; any other direct share refuses while one of your proposals is open (merge or withdraw it first); another person's open proposal does not stop your direct commit, and files that only that proposal changed stay out of your commit. Another person's proposal is never yours to amend or extend: as_proposal: true or a proposal number naming it is refused while it is open. A direct share answers branch_protected when the branch's rules do not accept your direct commits. When that answer carries fallback, it offers the same changes as a proposal: offer it to the user and call again with as_proposal: true. Without fallback (another person's proposal is open), relay its guidance as given. After such a refusal, later shares try the direct commit and fall back to a proposal on their own, and a receipt with fell_back says so; as_proposal: false tries the direct commit only. Pass files to share only some of the changed files - an array of domain-relative paths, with the generated folder indexes of the folders they live in riding along; anything left out stays an unshared local change for a later share, and a path that is not among this domain's unshared changes refuses and names itself. Refuses while conflicts are unsettled so the team always reviews a clean proposal. Needs github.enabled turned on: with team collaboration off this refuses and says how to turn it on with configure. Where the instance shares with personal identities (github.share_identity personal, the default with a GitHub App), the proposal is authored by the sharer's own personal GitHub identity rather than by the one instance credential: connect one in Fluid (profile > GitHub identity) or with 'crystalline connect github --personal' - without a connection the share refuses and says so - while agent shares over HTTP run as the account the agent authenticated as, or as the account github.agent_identity names where agents are not made to authenticate. The call shares at once, with no question to the user, so make it when the person wants the work shared.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn share_changes(
        &self,
        Parameters(p): Parameters<ShareChangesParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("share_changes", &p, &ctx).await {
            return answer;
        }
        shown(
            self.share_core(p, &self.scope_of(&ctx), self.share_actor(&ctx))
                .await,
            ok,
        )
    }

    #[tool(
        name = "update_domain",
        title = "Update domain",
        description = "Learn the team's latest knowledge: pulls what was merged upstream into the domain (or every shared domain), merging cleanly where possible and flagging real conflicts for resolve_conflict. drafts_merged names your drafts that took the team's change. The response carries each still-open proposal's review state and the reviewers' comments verbatim, so this is also how review feedback reaches you: read it, refine the engrams, then call share_changes with proposal set to the number the feedback is on, which amends that layer and re-bases the layers above it. On forges without stacks that same call updates the one open proposal in place. Only an instance admin, a manager of the named domain, or a local session starts the pull, like the web API's sync (a pull of every domain is an instance admin's); for anyone else who may read the domain the call pulls nothing and returns the review feedback stored at the last check, with a note that says when that was. The server also pulls on its own schedule. Needs github.enabled turned on: with team collaboration off this refuses and says how to turn it on with configure.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn update_domain(
        &self,
        Parameters(p): Parameters<UpdateDomainParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("update_domain", &p, &ctx).await {
            return answer;
        }
        shown(self.update_core(p, &self.scope_of(&ctx)).await, |v| {
            self.ok_list(v)
        })
    }

    #[tool(
        name = "origin_status",
        title = "Origin status",
        description = "Review each shared domain's standing: whether the team has new knowledge to learn, what is waiting to be shared, each open proposal's number, URL, review state (approved, changes requested, commented), whether a reviewer amended its branch, its feedback count, plus declined proposals and any conflicts to settle, and the domain's sharing policy (proposal or direct) with the commits this machine put straight on the branch (direct_shares). A conflict with draft: true is your own draft against the team's text; pass detail: true for both texts. An AddressTaken conflict with a page_kind means the team also changed or deleted the page you drafted: page_upstream (with detail) is the team's text of that page, and a merged text with a new address settles the address only, so that conflict is listed again after it. When the branch refused a direct commit made under the GitHub login your shares go out on, direct_refused names the branch, the forge's message and the date, and its line says that your shares now go as proposals; relay that line as given. It is null otherwise, and another person's refusal never shows here. Unshared work is a bare count by default (local_changes): pass detail: true to have it named instead, which returns the unshared, uncommitted, not-yet-proposed files as domain-relative paths grouped by change kind - added, modified, deleted - beside a count of the generated folder listings that ride along with a share. Ask for detail whenever you have to say WHICH files are unshared or what would go into the next proposal, and report those paths as given; never work the change set out from the filesystem with a directory listing, a timestamp scan or git, because a deleted file is gone from disk and no scan can see it, and a scan whose count happens to match is not confirmation. Pass diff: true with a domain to also get both sides of every unshared file, the team's and yours, which is what to read before discard_changes. Where the forge serves stacked pull requests every open proposal also carries its position in the chain - layer 1 is the bottom, and reviewers merge bottom-up - beside the domain's stack number, the declined layers still wedged under open work, and whether this chain is mid-repair, which means the next share or withdraw finishes it. Those keys are absent while nothing is stacked, and a position with no stack number means these layers are not grouped on the forge - either the link is still owed, or this domain is not stacking at all. Feedback bodies are not repeated here - update_domain returns the reviewers' comment text to anyone who may read the domain (it pulls first only for an instance admin or a manager of the domain; anyone else gets the text stored at the last check). Each proposal carries the author_login it was shared under where one was recorded, which is how a chain whose layers belong to different people says so: an instance that shares with personal identities (github.share_identity personal, the default with a GitHub App) shares under each sharer's own connected personal GitHub identity (Fluid's profile > GitHub identity, or 'crystalline connect github --personal'), while agent shares over HTTP run as the account the agent authenticated as, or as the account github.agent_identity names where agents are not made to authenticate; reading and pulling always stay on the one instance credential. kept_branches names a share branch Crystalline keeps upstream: an open pull request is based on it or comes from it, the branch a pull request should move to no longer exists, GitHub refused the delete or a waiting move still needs the branch. Each entry says why (merged, declined or withdrawn share) and what kept it; relay its message as given. Needs github.enabled turned on: with team collaboration off this refuses and says how to turn it on with configure.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn origin_status(
        &self,
        Parameters(p): Parameters<OriginStatusParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("origin_status", &p, &ctx).await {
            return answer;
        }
        shown(self.status_core(p, &self.scope_of(&ctx)).await, |v| {
            self.ok_list(v)
        })
    }

    #[tool(
        name = "resolve_conflict",
        title = "Resolve conflict",
        description = "Settle a flagged conflict by keeping your version (mine), taking the team's version (theirs) or providing merged content. The engram then counts as ordinary local knowledge you can share. In a domain that reviews changes this settles your own draft; a path at either end of a move settles the whole move. theirs ends your draft and your text is gone, except an old draft's, which is kept first (kept_copy says so). A file under assets/ never merges: pass mine or theirs. Taking theirs over the folder's own file keeps a copy of it first (kept_copy and kept_note say so). Needs github.enabled turned on: with team collaboration off this refuses and says how to turn it on with configure. Resolving touches only this machine and reaches the forge on the next share, which is where an instance that shares with personal identities (github.share_identity personal, the default with a GitHub App) needs the sharer's connected personal GitHub identity (Fluid's profile > GitHub identity, or 'crystalline connect github --personal'; agent shares over HTTP run as the account the agent authenticated as, or as the account github.agent_identity names where agents are not made to authenticate). Pass resolution on every call, and content with merged: nobody is asked to choose a side, and a call without a resolution is refused with text that names the three values. Read the local side with read_engram before you choose. For your own draft conflict, pass expected_upstream_sha256 with the upstream_sha256 origin_status (detail true) gave for the team side you read (for an AddressTaken conflict with a page_kind it covers both team texts, upstream and page_upstream): if a pull changed the team's text since, the resolve is refused, nothing changes, and you read the new team text and decide again, so a stale merge never overwrites a teammate's newer change. On a read-only domain a resolution of MANIFEST.md is refused, because it could switch read_only off, and only a person does that.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn resolve_conflict(
        &self,
        Parameters(p): Parameters<ResolveConflictParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("resolve_conflict", &p, &ctx).await {
            return answer;
        }
        shown(
            self.resolve_core(p, &self.scope_of(&ctx), self.share_actor(&ctx))
                .await,
            ok,
        )
    }

    #[tool(
        name = "withdraw_proposal",
        title = "Withdraw proposal",
        description = "Withdraw, retract, cancel or abandon a share proposal the team no longer wants: closes the open pull request on the forge, retires its share branch and clears the proposal record from this domain's state. The branch is deleted unless an open pull request is based on it or comes from it; then it is kept, and origin_status names it under kept_branches until the next sync can delete it. Pass proposal to name a number, or omit it to withdraw the domain's single open proposal; a declined proposal can be withdrawn too, which tidies its record away. Where the forge stacks proposals, withdrawing a layer that is not the top one closes it and re-bases every layer above it onto what is left, so the chain stays reviewable and nothing above the withdrawal is lost. Set revert true to also restore the shared files to their pre-share content - files edited since sharing are never touched - and leave it off to keep the knowledge local while only the proposal goes away. Use it when a review stalled, a proposal was superseded by better work, or a reviewer amended the branch and share_changes refuses to update it. Needs github.enabled turned on: with team collaboration off this refuses and says how to turn it on with configure. Where the instance shares with personal identities (github.share_identity personal, the default with a GitHub App), closing the proposal goes out on your own personal GitHub identity: connect one in Fluid (profile > GitHub identity) or with 'crystalline connect github --personal' - without a connection the withdrawal refuses and says so - while agent withdrawals over HTTP run as the account the agent authenticated as, or as the account github.agent_identity names where agents are not made to authenticate. The call withdraws at once, with no question to the user.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn withdraw_proposal(
        &self,
        Parameters(p): Parameters<WithdrawProposalParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("withdraw_proposal", &p, &ctx).await {
            return answer;
        }
        shown(
            self.withdraw_core(p, &self.scope_of(&ctx), self.share_actor(&ctx))
                .await,
            ok,
        )
    }

    #[tool(
        name = "discard_changes",
        title = "Discard changes",
        description = "Discard, revert, undo or throw away unshared local changes in a team domain, file by file, before they are shared: each named path is put back the way the team has it - a modified engram gets the team's copy back, an added file is deleted, a deleted file is restored - and the index is updated at once. In a domain in review mode (review: overlay) it clears your own drafts of those paths and never anybody else's. Use it when a change turned out wrong, when an edit should not go into the next proposal, or when the user asks to drop a change; pass the paths from origin_status with detail: true, which is also where diff: true shows what each change is before you decide. Pass expected, a map of path to the sha origin_status reported with diff: true, to have a file that moved since you read that list refused as changed_since instead of overwritten; without it there is no guard and each path is discarded as it stands when the call runs. A file that an open proposal of this domain already carries goes back to that proposal's content, not the older team copy. Refuses by name a path that is not among the domain's unshared changes, and refuses a draft somebody has open in a live editor. Works offline; only for a proposal shared by an older version does it read the shared file from GitHub, and a path it cannot get back is refused as no_base_copy with a detail. A path whose proposal has a share that did not finish is refused as share_pending with the proposal's number: share into that proposal again (share_changes with proposal), then discard. Never writes to GitHub, never closes a proposal (that is withdraw_proposal) and never deletes knowledge the team already has. Needs github.enabled turned on: with team collaboration off this refuses and says how to turn it on with configure. On a 2026-07-28 peer that declared an elicitation capability the first call discards nothing and answers input_required instead: a confirmation question naming the domain, each path and what undoing it does, with one checkbox that is checked by default, so Accept alone discards; the client puts it to the user and answers by re-sending the same call with the answer. An accept discards unless the box was unchecked; a decline or a cancel discards nothing. On a read-only domain a discard that names MANIFEST.md is refused, because the team's copy may not carry read_only and only a person switches it off.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn discard_changes(
        &self,
        Parameters(p): Parameters<DiscardChangesParams>,
        responses: InputResponses,
        state: RequestState,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // A routed discard is the server's: it asks its question back, and
        // this session puts it to its own person as a direct session would.
        if let Some(answer) = self
            .mounted_confirmed(
                "discard_changes",
                &p,
                responses.0.clone(),
                state.0.clone(),
                &ctx,
            )
            .await
        {
            return answer;
        }
        let scope = self.scope_of(&ctx);
        let actor = self.share_actor(&ctx);
        let p = match self.discard_gate(p, &scope).await? {
            Ok(p) => p,
            Err(refusal) => return refuse(refusal).map(CallToolResponse::from),
        };
        if confirmation_supported(&ctx) {
            match confirmed(&responses.0) {
                None => {
                    return match self.discard_preview(&p, &actor).await? {
                        Ok(preview) => Ok(confirm_question(preview.question).into()),
                        Err(refusal) => refuse(refusal).map(CallToolResponse::from),
                    };
                }
                Some(false) => {
                    return refuse(DISCARD_REFUSAL).map(CallToolResponse::from);
                }
                Some(true) => {}
            }
        }
        shown(self.discard_now(&p, &actor).await, ok).map(CallToolResponse::from)
    }

    #[tool(
        name = "provision",
        title = "Provision harness artifacts",
        description = "Provision the skills, commands, agents and MCP servers a domain ships into the user's coding harnesses. A domain declares artifact folders in its MANIFEST; each domain needs a decision from the user before anything installs: all (allow), none (deny) or a pick (take or skip single artifacts named kind/name, for example skills/tide-tables). A domain whose MANIFEST says provisioning: allow needs none: a person who made no decision gets what allow gives (decision default in status), and their own decision always wins. An artifact the author marks optional installs only when taken. allow installs everything except optional artifacts not taken, and keeps the ones taken; deny installs nothing; both replace a pick. skip on a domain with no decision yet installs everything else. status shows every domain's decision, each artifact as on or off with its optional mark, and pending domains; allow, deny, take and skip record the decision, and on this machine apply it; apply reconciles updates and removals. Call it when the session start names an undecided domain, when a person asks to get, drop or pick a domain's skills or tools, or after a domain's provisioned files changed. Installed artifacts update when the domain's files change and disappear when the domain is denied, removed or the artifact is skipped. On a server you sign in to, allow, deny, take and skip record your own decision on your account there, and it decides which of the domain's skills (skill engrams and skill folders) this server serves you over MCP; the instance admin decides in the server's config.yaml, and apply and the files on the server's own machine stay with the admin. Connected domains are included: a domain from a connected Crystalline server is listed in status with its source, and allow, deny, take and skip on it record the decision on your account on that server, which then hands this machine the artifacts it admits to install. Until a domain you can see declares a '## Provisioning' section in its MANIFEST or holds a skill engram, status reports an empty state and allow, deny, take, skip and apply refuse and say so.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn provision(
        &self,
        Parameters(p): Parameters<ProvisionParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        // A run never decides for a connected domain: the chokepoint's
        // refusal, as `route_mounted` gives it, not a local answer that
        // reads as if the domain were unknown.
        if let Ok(args) = serde_json::to_value(&p)
            && let crate::route::RunRouting::Refused(text) = self.routing("provision", &args)
        {
            return refuse(text);
        }
        // A decision on a mounted domain is the server's to keep, on the
        // connected account, and this machine's to install.
        if let Some(args) = self.mount_args("provision", &p)
            && let Some(routed) =
                crate::route::provision_mounted(&self.engine, &args, &self.forwarded_agent(&ctx))
                    .await
        {
            return self.render_mounted("provision", &args, routed).await;
        }
        let owner_session = self.mount_args("provision", &p).is_some();
        let p = self.localized(p, &ctx).await?;
        let action = provision_action(&p)?;
        // Read-only first, matching `configure`, `add_domain` and
        // `remove_domain`: on an instance where nothing may be provisioned at
        // all, "this instance is read-only" is the more useful of the two true
        // answers, and it is the one that does not depend on who is asking.
        // The engine refuses these three arms for the same reason; asking here
        // is what keeps the ORDER the same as the sibling verbs'.
        if !matches!(action, ProvisionAction::Status) && self.engine.read_only() {
            return Err(to_error(EngineError::ReadOnly));
        }
        // Then the role. `status` is a read and stays open, scoped to the
        // domains this caller may see like every other listing.
        let scope = self.scope_of(&ctx);
        if let Some(refusal) =
            provision_role_refusal(&action, &scope, || self.refuse_instance_change(&scope))
        {
            return refuse(refusal);
        }
        // The declaration gate, which used to hide this tool from the listing
        // and now refuses the actions it would make pointless. `status` is
        // deliberately not one of them: it answers an empty report, which is
        // how a caller learns there is nothing to decide. Only what this
        // caller may see counts, so the gate answers the same for a member
        // whether or not a domain it cannot see declares.
        if refused_provision_action(&action, self.engine.provisioning_offered(&scope).await) {
            return refuse(PROVISION_NOT_DECLARED);
        }
        // Only now the name. Deciding about a domain is a way of asking whether
        // it exists, so every check above answers the same whatever name was
        // passed, and here a domain this caller may not see is refused with
        // exactly the bytes an unregistered name gets.
        if let ProvisionAction::Allow { domain }
        | ProvisionAction::Deny { domain }
        | ProvisionAction::Take { domain, .. }
        | ProvisionAction::Skip { domain, .. } = &action
        {
            self.engine
                .require_domain(domain, &scope)
                .await
                .map_err(to_error)?;
        }
        // An apply of this machine's owner fetches the connected domains'
        // bundles first; a source that cannot be reached keeps its cache.
        let fetch_notes = if owner_session && matches!(action, ProvisionAction::Apply) {
            crate::route::refresh_connected_bundles(&self.engine).await
        } else {
            Vec::new()
        };
        let mut value = self
            .engine
            .provision(&action, &scope)
            .await
            .map_err(to_error)?;
        if !fetch_notes.is_empty()
            && let Some(object) = value.as_object_mut()
        {
            let notices = object.entry("notices").or_insert_with(|| json!([]));
            if let Some(list) = notices.as_array_mut() {
                list.extend(fetch_notes.into_iter().map(Value::String));
            }
        }
        // This machine's owner sees the connected domains too.
        let value = if owner_session && matches!(action, ProvisionAction::Status) {
            crate::route::provision_status_with_sources(
                &self.engine,
                value,
                &self.forwarded_agent(&ctx),
            )
            .await
        } else {
            value
        };
        self.ok_list(value)
    }

    #[tool(
        name = "skills",
        title = "Skills",
        description = "List and read every agent skill this server serves you: Crystalline's own playbooks (route, capture, model schemas, collaborate, provision tools and present reflections well: callouts, status labels, diagrams, tables, math) and the skills your domains ship in their skills folders, with their scripts, templates and references. Call with no arguments for the index (name, description, domain, version, source); pass name to read a skill's SKILL.md before its kind of task; pass name and file to read one of its files. A name two domains share is written domain/name. Connected domains are included: the skills a domain on a connected Crystalline server ships, and this machine installed for you, are listed under this machine's name for the domain.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn skills(
        &self,
        Parameters(p): Parameters<SkillsParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(answer) = self.mounted("skills", &p, &ctx).await {
            return answer;
        }
        // A run does not read the skills of a connected domain: one named
        // is refused in a sentence that says why, not answered as unknown.
        if let Some(name) = p.name.as_deref()
            && crate::read_limit::current().is_some_and(|limit| limit.is_run())
            && let Some((local, source)) = self.engine.connected_skill_home(name).await
        {
            return refuse(crate::route::run_skill_sentence(name, &local, &source));
        }
        // The same served set as `skills/list` for this caller: built-ins
        // only while the extension is off or for an agent outside its run.
        let skills = listed_skills(self.caller_skills(&ctx).await.map_err(|e| ErrorData {
            message: format!("skills: {}", e.message).into(),
            ..e
        })?);
        match skills_answer(skills, &p) {
            Ok(SkillsAnswer::Index(index)) => {
                let mut answer = json!({ "skills": index });
                // The connected skills come from the cache; a source whose
                // last fetch failed may serve older ones, and the index says
                // so, one sentence per source.
                if self.mount_args("skills", &p).is_some()
                    && let Some(set) = self.engine.sources()
                {
                    let notes = crystalline_remote::bundle_failures(&set);
                    if !notes.is_empty() {
                        answer["notes"] = json!(notes);
                    }
                }
                self.ok_list(answer)
            }
            // Markdown and scripts a model reads directly, so a read is the
            // single text block verbatim rather than a JSON-wrapped string.
            Ok(SkillsAnswer::Text(text)) => {
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            }
            Err(message) => Err(ErrorData::invalid_params(
                format!("skills: {message}"),
                None,
            )),
        }
    }
}

/// A `subscriptions/listen` session's skill audience, derived again from
/// the session ([`McpServer::skill_audience`]) every time its list is
/// computed: its leases, its run and the extension as they are then.
#[derive(Clone)]
struct SessionAudience {
    server: McpServer,
    context: RequestContext<RoleServer>,
}

impl std::fmt::Debug for SessionAudience {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionAudience")
            .field("request", &self.context.id)
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl crate::subscribers::AudienceSource for SessionAudience {
    async fn audience(&self) -> SkillAudience {
        self.server.skill_audience(&self.context).await
    }
}

/// The two prompts a client can insert verbatim: the live routing block for
/// this server and the static snippet that teaches any client to onboard
/// itself. Declared with the rmcp prompt macros so each one's name,
/// description and (absent) arguments live at its handler; `list_prompts` and
/// `get_prompt` are hand-written in the `ServerHandler` impl instead of
/// generated, so the `skills.serve` gate can empty the list. See the module
/// docs.
#[prompt_router]
impl McpServer {
    /// The routing block, re-rendered per call and scoped to whoever asked:
    /// the cache refresh first is what makes a virtual domain's bullets
    /// current, exactly as the daemon does before `get_info`.
    ///
    /// This is the pull-shaped mitigation for a client that never received the
    /// block on arrival, and unlike the legacy handshake it carries a request
    /// context - so it hands out that caller's own index rather than either
    /// everybody's or nobody's.
    #[prompt(
        name = "onboarding",
        title = "Knowledge routing",
        description = "The live knowledge routing block for this server: one routing line per domain plus the behavior rules. Insert at session start."
    )]
    async fn onboarding_prompt(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Vec<PromptMessage>, ErrorData> {
        self.engine.refresh_routing_cache().await;
        // Scoped, unlike the legacy handshake block: a prompt request carries a
        // context, so this channel knows who is asking and hands out that
        // caller's own index. On stdio the scope is unrestricted and the bytes
        // are the whole block, exactly as before.
        let text = self
            .routing_text_for(&self.scope_of(&ctx))
            .await
            .map_err(to_error)?;
        Ok(vec![PromptMessage::new_text(Role::User, text)])
    }

    /// The static bootstrap snippet, identical to what `crystalline prompt
    /// connector` prints: a client whose custom instructions carry it onboards
    /// itself through `list_domains` even when nothing else reaches it.
    #[prompt(
        name = "connector",
        title = "Connector instructions",
        description = "A short static snippet to paste into a client's custom instructions so every session onboards itself through list_domains."
    )]
    async fn connector_prompt(&self) -> Vec<PromptMessage> {
        vec![PromptMessage::new_text(
            Role::User,
            crystalline_core::CONNECTOR_SNIPPET,
        )]
    }
}

impl McpServer {
    /// [`ServerHandler::get_info`] with this deployment's onboarding decision
    /// applied: the one place the routing block is shaped, so every era's
    /// arrival path hands out the same bytes.
    ///
    /// A legacy peer reads the result out of `InitializeResult.instructions`
    /// and a 2026-07-28 peer out of `DiscoverResult.instructions`; both call
    /// this, which is what the per-era arrival test in
    /// `tests/mcp/mcp_instructions.rs` pins.
    ///
    /// When [`instructions_variant`] says so, the full routing prose is
    /// replaced by the header plus a pointer: the harness that spawned this
    /// process delivers the block itself at session start, so repeating it
    /// would spend the tokens twice. A verified harness gets the minimal
    /// pointer; a hook that is installed but unverified gets the conditional
    /// one, which asks the agent to fetch the block when it is missing. The
    /// TOON note is appended all the same - no hook carries it, it describes
    /// this connection's wire format rather than the knowledge, and a client
    /// that cannot read a tool result is worse off than one that read the
    /// routing block twice.
    fn arrival_info(&self) -> ServerConfig {
        let mut info = self.get_info();
        let short = match instructions_variant(self.engine.skills_serve(), self.gate.clone()) {
            InstructionsVariant::Full => None,
            InstructionsVariant::Minimal => Some(crystalline_core::render_minimal_instructions()),
            InstructionsVariant::Conditional => {
                Some(crystalline_core::prompt::render_conditional_minimal_instructions())
            }
        };
        if let Some(mut instructions) = short {
            if self.engine.response_format() == ResponseFormat::Toon {
                instructions.push_str(TOON_INSTRUCTIONS_NOTE);
            }
            info.instructions = Some(instructions);
        }
        info
    }

    /// [`McpServer::arrival_info`] over the domains `scope` may read: what a
    /// stdio `server/discover` and a limited stdio session get. An HTTP
    /// arrival goes through [`McpServer::http_arrival_info`] instead.
    ///
    /// Only the routing block is substituted, and only when the deployment's
    /// onboarding decision left one there. Everything else - the minimal-block
    /// decision, the TOON note, the server info, the capabilities - comes from
    /// the shared builder, so the arrival paths cannot grow a variant the
    /// other lacks.
    ///
    /// A scope that cannot be resolved is an error rather than the unfiltered
    /// block: onboarding that names a domain the caller may not see is exactly
    /// what this exists to prevent.
    async fn arrival_info_scoped(&self, scope: &Scope) -> Result<ServerConfig, ErrorData> {
        let mut info = self.arrival_info();
        if instructions_variant(self.engine.skills_serve(), self.gate.clone())
            != InstructionsVariant::Full
        {
            return Ok(info);
        }
        let mut instructions = self.routing_text_for(scope).await.map_err(to_error)?;
        if self.engine.response_format() == ResponseFormat::Toon {
            instructions.push_str(TOON_INSTRUCTIONS_NOTE);
        }
        info.instructions = Some(instructions);
        Ok(info)
    }

    /// The arrival info an HTTP session gets from `initialize` and from
    /// `server/discover` alike: the full block over the domains this caller
    /// may read, within `limit`.
    ///
    /// Never an error and never wider than the caller. The session gets
    /// [`McpServer::arrival_info`] instead, which over HTTP is `get_info`'s
    /// pointer (it names and counts no domain), when:
    ///
    /// - the deployment's onboarding decision is a short block anyway;
    /// - the leases cannot be read, or the caller is an agent of the loops
    ///   that may not read now (outside a run of its loop, or its loop
    ///   binding is refused), the same test the skill list makes
    ///   ([`McpServer::agent_read_refusal`]);
    /// - the scope cannot be read (the private set is unreadable);
    /// - the caller may read no domain at all, where the full block would
    ///   say "(no domains are registered yet)", which is false for it.
    ///
    /// The read limit is worked out here, after those tests, and not by the
    /// caller: it holds the readers of the domains against each other, and
    /// an agent outside a run, on every start of its runner, would wait for
    /// an answer the pointer does not use.
    ///
    /// An error here would end an `initialize` and give the caller nothing to
    /// re-fetch from; the pointer keeps `list_domains` one call away, and
    /// that call is scoped. Only HTTP may take this path: on stdio
    /// [`McpServer::arrival_info`] is the unscoped block.
    async fn http_arrival_info(
        &self,
        context: &RequestContext<RoleServer>,
        leases: &Leases,
    ) -> ServerConfig {
        debug_assert_eq!(self.transport, Transport::Http);
        let mut info = self.arrival_info();
        if instructions_variant(self.engine.skills_serve(), self.gate.clone())
            != InstructionsVariant::Full
            || leases.is_none()
            || self.agent_read_refusal(context, leases).is_err()
        {
            return info;
        }
        let limit = self.read_limit(context, leases).await;
        let scope = self.scope_of(context);
        let model =
            crystalline_engine::read_limit::within(limit, self.engine.routing_model_scoped(&scope))
                .await;
        let output = match model {
            Ok(output) if !output.domains.is_empty() => output,
            Ok(_) => return info,
            Err(e) => {
                tracing::warn!(
                    "the handshake carries the short routing pointer, the caller's domains are unreadable: {e}"
                );
                return info;
            }
        };
        let mut instructions = crystalline_core::render_instructions(&output);
        if self.engine.response_format() == ResponseFormat::Toon {
            instructions.push_str(TOON_INSTRUCTIONS_NOTE);
        }
        info.instructions = Some(instructions);
        info
    }

    /// The routing block a scoped channel (`server/discover`, the
    /// `onboarding` prompt) hands this session: on stdio, this machine's
    /// owner, it lists the mounted domains after the local ones, as the stdio
    /// `initialize` block does (decision D25); an HTTP session gets the
    /// scoped block alone. Decided by the transport, never by the scope
    /// (decision D8).
    async fn routing_text_for(&self, scope: &Scope) -> Result<String, EngineError> {
        match self.transport {
            // A session is shown the mounted domains it reaches: a run only
            // the ones its limit admits (the engine filters them).
            Transport::Stdio if self.reaches_mounts() => {
                self.engine.routing_text_scoped_with_mounts(scope).await
            }
            _ => self.engine.routing_text_scoped(scope).await,
        }
    }

    /// The files a read answer shows, one per distinct reference in its text
    /// that resolves to a stored file: for an engram (`kind` Engram), every
    /// `assets/` reference in `content`; for one Reflection page (`kind`
    /// Reflection), every reference to a file under `reflections/assets/` in
    /// `markdown`. One function for both kinds; the right follows the kind.
    ///
    /// The MCP handlers turn these into resource links ([`file_links`]);
    /// a connected machine's read gets them as `files` and turns them into
    /// links on its side (`render_routed`). Links rather than bytes,
    /// deliberately: a screenshot inlined as base64 would spend a model's
    /// whole context on a file it may not need; a link names it - uri,
    /// filename, mime and size - and `resources/read` fetches the bytes when
    /// the model decides the file itself matters.
    ///
    /// A reference that resolves to nothing produces nothing and no
    /// complaint: a dangling attachment reference is knowledge debt, and
    /// `evolve_engrams` is where debt is reported. A listing that cannot be
    /// read (a domain dropped between the read and this call) costs the
    /// files, never the read.
    ///
    /// An engram's files are checked against `scope`: the domain is
    /// re-checked before the listing is read (belt and braces - the value
    /// came out of a scoped read, but the listing takes a domain by name and
    /// no scope of its own), and the listing is the reader's own view, so a
    /// draft-only attachment a draft references is a file for its author and
    /// nothing at all for anybody else. A Reflection page's files are checked
    /// against `rc`'s Reflection read right only. A page never lists an
    /// engram attachment it embeds (`../assets/...`): that is engram content,
    /// and a Reflection reader may have no engram rights.
    async fn linked_files(
        &self,
        kind: ContentKind,
        domain: &str,
        value: &Value,
        scope: &Scope,
        rc: &ReflectionCaller,
    ) -> Vec<LinkedFile> {
        let (refs, rows) = match kind {
            ContentKind::Engram => {
                let Some(content) = value.get("content").and_then(Value::as_str) else {
                    return Vec::new();
                };
                let refs = crystalline_core::find_asset_refs(content);
                if refs.is_empty() || self.engine.require_domain(domain, scope).await.is_err() {
                    return Vec::new();
                }
                let Ok(hidden) = self.engine.hidden_for(scope).await else {
                    return Vec::new();
                };
                let Ok(view) = DomainView::for_read(&self.engine, domain, &hidden, scope) else {
                    return Vec::new();
                };
                let Ok(rows) = view.attachments().await else {
                    return Vec::new();
                };
                (refs, rows)
            }
            ContentKind::Reflection => {
                let (Some(path), Some(markdown)) = (
                    value.get("path").and_then(Value::as_str),
                    value.get("markdown").and_then(Value::as_str),
                ) else {
                    return Vec::new();
                };
                let refs = crystalline_core::reflection::reflection_asset_refs(markdown, path);
                if refs.is_empty() {
                    return Vec::new();
                }
                let Ok(rows) = self.engine.reflection_asset_list(domain, rc).await else {
                    return Vec::new();
                };
                (refs, rows)
            }
        };
        refs.iter()
            .filter_map(|target| rows.iter().find(|row| row.path == *target))
            .map(|row| LinkedFile {
                path: match kind {
                    ContentKind::Engram => row.path.clone(),
                    ContentKind::Reflection => format!(
                        "{}/{}",
                        crystalline_core::reflection::REFLECTIONS_DIR,
                        row.path
                    ),
                },
                mime: row.mime.clone(),
                size: row.size,
            })
            .collect()
    }

    /// The pictures among `files` as image blocks, in the order the engram
    /// references them. Only png, jpeg, gif and webp go; both caps count the
    /// decoded bytes, and once a picture would pass either the rest stay
    /// resource links. A picture whose bytes cannot be read is skipped.
    async fn inline_images(
        &self,
        domain: &str,
        files: &[LinkedFile],
        scope: &Scope,
        rc: &ReflectionCaller,
    ) -> Vec<ContentBlock> {
        let mut images = Vec::new();
        let mut total: u64 = 0;
        for file in files.iter().filter(|f| inlinable_image(&f.mime)) {
            if images.len() >= MAX_INLINE_IMAGES || total + file.size > MAX_INLINE_IMAGE_BYTES {
                break;
            }
            let Ok((bytes, row)) = self
                .file_bytes(ContentKind::Engram, domain, &file.path, scope, rc)
                .await
            else {
                continue;
            };
            let len = bytes.len() as u64;
            if total + len > MAX_INLINE_IMAGE_BYTES {
                break;
            }
            total += len;
            images.push(ContentBlock::image(BASE64.encode(&bytes), row.mime));
        }
        images
    }

    /// One file's bytes and its row, for `resources/read` and a connected
    /// machine's `file` command alike. `path` is the path inside the kind's
    /// home as [`CrystallineUrl::asset_ref`] answers it (`assets/...` for
    /// both kinds). The right follows the kind: an engram attachment is read
    /// through the caller's engram view (a domain the caller may not see is
    /// refused exactly as an unregistered one, before the file is touched,
    /// and the bytes come through the caller's own view, their drafts in a
    /// reviewing domain); a Reflection's file under the Reflection right,
    /// never the engram right, so a reader at knowledge `none` reads every
    /// file of a Reflection it reads. The Reflection gate also refuses a
    /// Reflection served by another instance and names that instance.
    async fn file_bytes(
        &self,
        kind: ContentKind,
        domain: &str,
        path: &str,
        scope: &Scope,
        rc: &ReflectionCaller,
    ) -> Result<(Vec<u8>, crystalline_index::AttachmentRow), EngineError> {
        match kind {
            ContentKind::Engram => {
                self.engine.require_domain(domain, scope).await?;
                let hidden = self.engine.hidden_for(scope).await?;
                DomainView::for_read(&self.engine, domain, &hidden, scope)?
                    .attachment_bytes(path)
                    .await
            }
            ContentKind::Reflection => self.engine.reflection_asset_read(domain, path, rc).await,
        }
    }

    /// Wrap a list-shaped engine value as a successful tool result: TOON
    /// under the default `service.response_format`, byte-identical to [`ok`]
    /// under `json`. The format is read per response, so a runtime configure
    /// switch applies from the next tool call on.
    fn ok_list(&self, value: Value) -> Result<CallToolResult, ErrorData> {
        match self.engine.response_format() {
            ResponseFormat::Json => ok(value),
            ResponseFormat::Toon => Ok(CallToolResult::success(vec![ContentBlock::text(
                crate::toon::render(&value),
            )])),
        }
    }

    /// [`Self::ok_list`] for a search result, with one `resource_link` per hit
    /// on the returned page appended behind the text block, in hit order.
    ///
    /// The rows already carry `domain` and `permalink`, so this makes the same
    /// trade the write receipts make: an address a client assembles out of two
    /// fields is an address every client has to be taught, and a link is one
    /// the era already knows how to follow. The links are blocks beside the
    /// text rather than anything inside it, so a TOON table and a JSON body
    /// hand back the same handles.
    ///
    /// One link per row, so the nth link pairs with the nth hit - two
    /// observation hits inside one engram therefore link that engram twice,
    /// which is the pairing holding rather than a duplicate. Only the returned
    /// page is linked, and a hit missing a field is skipped rather than
    /// guessed at, the same tolerance as [`ok_written`].
    fn ok_found(&self, value: Value) -> Result<CallToolResult, ErrorData> {
        let links: Vec<ContentBlock> = value
            .get("hits")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|hit| {
                let domain = hit.get("domain").and_then(Value::as_str)?;
                let permalink = hit.get("permalink").and_then(Value::as_str)?;
                let title = hit
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(permalink);
                Some(engram_link(domain, permalink, title, None))
            })
            .collect();
        let mut result = self.ok_list(value)?;
        result.content.extend(links);
        Ok(result)
    }

    /// `configure` with a domain, for this session's caller
    /// ([`McpServer::configure_domain_core`]).
    async fn configure_domain(
        &self,
        p: ConfigureParams,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        shown(
            self.configure_domain_core(p, &self.scope_of(ctx)).await,
            |v| self.ok_list(v),
        )
    }

    /// Applies `configure`'s `set` map then `unset` list, one key at a time
    /// through the engine's existing per-key [`ConfigureAction`], stopping at
    /// the first failure. On success every applied key has already taken
    /// effect (and been persisted); on failure the error names which key
    /// failed and which keys before it were already applied, so the caller
    /// never has to guess the resulting state.
    async fn apply_settings(&self, p: &ConfigureParams) -> Result<(), ErrorData> {
        let mut applied: Vec<String> = Vec::new();
        for (key, value) in &p.set {
            if !crate::settings::is_known_key(key) {
                return Err(applied_failure(
                    &applied,
                    key,
                    crate::settings::unknown_agent_key(key).into(),
                ));
            }
            match self
                .engine
                .configure(&ConfigureAction::Set {
                    key: key.clone(),
                    value: value.clone(),
                })
                .await
            {
                Ok(_) => applied.push(key.clone()),
                Err(e) => return Err(applied_failure(&applied, key, e)),
            }
        }
        for key in &p.unset {
            if !crate::settings::is_known_key(key) {
                return Err(applied_failure(
                    &applied,
                    key,
                    crate::settings::unknown_agent_key(key).into(),
                ));
            }
            match self
                .engine
                .configure(&ConfigureAction::Unset { key: key.clone() })
                .await
            {
                Ok(_) => applied.push(key.clone()),
                Err(e) => return Err(applied_failure(&applied, key, e)),
            }
        }
        Ok(())
    }
}

/// Builds `configure`'s partial-application error: the underlying error's
/// class (invalid params vs internal) is kept, only the message is enriched
/// with which keys already applied and which one failed.
fn applied_failure(applied: &[String], failed_key: &str, e: EngineError) -> ErrorData {
    let base = to_error(e);
    let message = if applied.is_empty() {
        format!("failed to apply '{failed_key}': {}", base.message)
    } else {
        format!(
            "applied [{}]; failed to apply '{failed_key}': {}",
            applied.join(", "),
            base.message
        )
    };
    ErrorData::new(base.code, message, base.data)
}

/// What a run is refused with when it tries to change the instance it runs
/// on: register or remove a domain, change an instance setting, or change a
/// provisioning decision (its owner's own included) or reconcile one.
const RUN_INSTANCE_REFUSAL: &str = "a run cannot change this instance or a provisioning decision: it may not add or remove a domain or change an instance setting, and it may not record or apply a provisioning decision, not even its owner's; ask a person";

/// Whether the current request is a run limited to the domains it works on.
fn run_writes_limited() -> bool {
    crystalline_engine::read_limit::current().is_some_and(|limit| limit.writes.is_some())
}

/// The header a remote loop run sends with its bearer: the domain it started
/// this session for. Believed only while the bearer's account holds a live
/// loop lease on that domain, so it can only narrow what the session reads.
/// Its value is [`run_domain_header_value`] of the domain.
pub const RUN_DOMAIN_HEADER: &str = "X-Crystalline-Run-Domain";

/// What [`run_domain_header_value`] escapes beside everything that is not
/// ASCII, which is always escaped: control characters, and the escape sign.
const RUN_DOMAIN_ESCAPED: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS.add(b'%');

/// The value of [`RUN_DOMAIN_HEADER`] for `domain`: percent-encoded UTF-8,
/// since a domain name may hold any letter (`café`) and a header value
/// arrives only as visible ASCII. An ASCII name is sent as it is, so a server
/// that does not decode the header yet (before 0.40.3) reads it as before.
pub fn run_domain_header_value(domain: &str) -> String {
    percent_encoding::utf8_percent_encode(domain, RUN_DOMAIN_ESCAPED).to_string()
}

/// The domain a [`RUN_DOMAIN_HEADER`] value names; the value itself when its
/// escapes are no UTF-8, which then names no domain.
fn run_domain_of_header(value: String) -> String {
    match percent_encoding::percent_decode_str(&value).decode_utf8() {
        Ok(domain) => domain.into_owned(),
        Err(_) => value,
    }
}

/// The header a remote loop run sends beside [`RUN_DOMAIN_HEADER`]: the loop
/// it started this session for, `reflect` or `evolve`. Believed like the run
/// domain, so it can only narrow: the session counts only that loop's leases
/// as what it works on, and a write is noted only in that loop's lease. An
/// agent of the loops that runs one loop is bound to it without the header.
pub const RUN_LOOP_HEADER: &str = "X-Crystalline-Run-Loop";

impl McpServer {
    /// The loop this session is bound to.
    ///
    /// For an agent of the loops ([`crate::agent_gate::agent_loop`]): the
    /// loop its header names, else its only loop, else none; a header naming
    /// no loop, or one the agent does not run, is refused with the sentence
    /// why. For anybody else the header's loop when it names one, and none
    /// otherwise: a word that is no loop narrows nothing.
    fn bound_loop(
        &self,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<Option<crystalline_core::automation::Loop>, String> {
        let named = match self.transport {
            Transport::Http => header_text(ctx, RUN_LOOP_HEADER),
            Transport::Stdio => self.gate.run_loop.map(|lp| lp.as_str().to_string()),
        };
        match mcp_agent(ctx) {
            Some(Scope::Agent { loops, .. }) => {
                crate::agent_gate::agent_loop(loops, named.as_deref())
            }
            _ => Ok(named.and_then(|named| named.parse().ok())),
        }
    }

    /// The live loop leases this request's caller holds, read once per call
    /// ([`Engine::run_leases`]) so that whether an agent is inside its run,
    /// what it may do there and the read limit all come from one snapshot.
    /// `None` when they could not be read, which refuses an agent and hides
    /// every domain from anybody else.
    async fn leases_of(&self, ctx: &RequestContext<RoleServer>) -> Leases {
        match self.engine.run_leases(&self.scope_of(ctx)).await {
            Ok(leases) => Some(leases),
            Err(e) => {
                tracing::warn!("the loop leases were not read: {e}");
                None
            }
        }
    }

    /// The refusal of a tool call by an agent of the loops (`Err`), or
    /// `Ok` when it may go ahead (or the caller is no agent), with the loop
    /// whose lease admitted it when it is a loop's work. Outside a run only the
    /// `skills` tool. Inside one, never what a run's prompt forbids
    /// ([`crate::agent_gate::refused_in_run`]), and a loop's work (a write,
    /// or `evolve_engrams` / `reflect`) only on a domain where the agent holds
    /// a live lease of that loop ([`crate::agent_gate::loop_work`]). Every
    /// agent tool call is logged at INFO with the agent, the tool, the domain
    /// it names and whether it was refused.
    async fn agent_tool_call(
        &self,
        request: &rmcp::model::CallToolRequestParams,
        ctx: &RequestContext<RoleServer>,
        leases: &Leases,
    ) -> Result<Option<AdmittedLoop>, String> {
        let tool = request.name.as_ref();
        let args = request.arguments.as_ref();
        let (name, answer) = match self.agent_call(ctx, leases) {
            AgentCall::NotAnAgent => return Ok(None),
            AgentCall::Refused(refusal) => (None, Err(refusal)),
            AgentCall::Outside(name) => {
                let answer = if tool == crate::agent_gate::OPEN_OUTSIDE_A_RUN {
                    Ok(None)
                } else {
                    Err(crate::agent_gate::AGENT_OUTSIDE_A_RUN.to_string())
                };
                (Some(name), answer)
            }
            AgentCall::Inside(name) => {
                let answer = match crate::agent_gate::refused_in_run(tool, args) {
                    Some(refusal) => Err(refusal),
                    None => self.agent_work(tool, args, ctx, leases).await,
                };
                (Some(name), answer)
            }
        };
        let agent = match (name, mcp_agent(ctx)) {
            (Some(name), _) | (None, Some(Scope::Agent { name, .. })) => name,
            _ => String::new(),
        };
        let domain = logged_domain(args);
        // Debug-formatted: the values come from the client, and a newline in
        // them must not start a log line of its own.
        tracing::info!(
            agent = ?agent,
            tool = ?tool,
            domain = ?domain,
            refused = answer.is_err(),
            "agent tool call"
        );
        answer
    }

    /// Whether an agent inside a run may do the loop's work the call is
    /// ([`crate::agent_gate::loop_work`]): `Ok(None)` when it is no loop's
    /// work, `Ok` with the loop whose lease admits it, or the refusal when
    /// the agent holds no live lease of a loop that may do it
    /// ([`crate::agent_gate::loops_that_may`]) on every domain it names, is
    /// not set up for it, or its session is bound to the other loop.
    async fn agent_work(
        &self,
        tool: &str,
        args: Option<&serde_json::Map<String, Value>>,
        ctx: &RequestContext<RoleServer>,
        leases: &Leases,
    ) -> Result<Option<AdmittedLoop>, String> {
        let Some((lp, domains)) = crate::agent_gate::loop_work(tool, args) else {
            return Ok(None);
        };
        let Some(Scope::Agent { loops, .. }) = mcp_agent(ctx) else {
            return Ok(None);
        };
        let bound = self.bound_loop(ctx)?;
        let may = crate::agent_gate::loops_that_may(tool, lp, loops, bound)?;
        if domains.is_empty() {
            return Err(crate::agent_gate::names_no_domain(tool, &may));
        }
        let held = leases.as_deref().unwrap_or_default();
        let scope = self.scope_of(ctx);
        let hidden = match self.engine.hidden_for(&scope).await {
            Ok(hidden) => hidden,
            Err(e) => return Err(to_error(e).message.to_string()),
        };
        // An engram change, the one work two loops may do, names one domain.
        let mut admitted = None;
        for typed in domains {
            let local = self.engine.localize_visible(&typed, &hidden).await;
            let by = may
                .iter()
                .find(|may| held.iter().any(|(l, d)| l == *may && *d == local));
            let Some(by) = by else {
                return Err(crate::agent_gate::no_lease_there(tool, &may, &typed));
            };
            admitted = Some(AdmittedLoop(*by));
        }
        Ok(admitted)
    }

    /// The refusal of a read that is no tool call (a resource other than a
    /// skill, a prompt) by an agent of the loops outside a run of its loop.
    fn agent_read_refusal(
        &self,
        ctx: &RequestContext<RoleServer>,
        leases: &Leases,
    ) -> Result<(), ErrorData> {
        match self.agent_call(ctx, leases) {
            AgentCall::NotAnAgent | AgentCall::Inside(_) => Ok(()),
            AgentCall::Refused(refusal) => Err(ErrorData::invalid_request(refusal, None)),
            AgentCall::Outside(_) => Err(ErrorData::invalid_request(
                crate::agent_gate::AGENT_READS_ONLY_IN_A_RUN,
                None,
            )),
        }
    }

    /// Where an agent's call stands with its run, from this call's lease
    /// snapshot: outside or inside a live lease of the loop its session is
    /// bound to (either loop when it is unbound). Read again on every call,
    /// never kept for the session, so a lease released or gone stale ends
    /// what the agent may call at once. Which domain a loop's work may touch
    /// is decided per call by [`McpServer::agent_work`].
    fn agent_call(&self, ctx: &RequestContext<RoleServer>, leases: &Leases) -> AgentCall {
        let Some(Scope::Agent { name, .. }) = mcp_agent(ctx) else {
            return AgentCall::NotAnAgent;
        };
        let bound = match self.bound_loop(ctx) {
            Ok(bound) => bound,
            Err(refusal) => return AgentCall::Refused(refusal),
        };
        match leases {
            Some(leases) if leases.iter().any(|(lp, _)| bound.is_none_or(|b| b == *lp)) => {
                AgentCall::Inside(name)
            }
            Some(_) => AgentCall::Outside(name),
            None => AgentCall::Refused(
                "The leases of this agent's runs could not be read, so this call is refused. Try again."
                    .to_string(),
            ),
        }
    }

    /// What this request may not read because its session is unattended
    /// ([`Engine::read_limit_for`]): marked by its registration, by the run
    /// domain or loop an HTTP run names, or by a live loop lease its caller
    /// holds.
    async fn read_limit(
        &self,
        ctx: &RequestContext<RoleServer>,
        leases: &Leases,
    ) -> Option<crystalline_engine::read_limit::Limit> {
        self.read_limit_marked(ctx, leases).await.0
    }

    /// [`McpServer::read_limit`], and whether the session itself said it is
    /// unattended (its registration or an HTTP run header). A limit without
    /// that mark comes from a lease alone: an interactive session that
    /// looks like its owner's run.
    async fn read_limit_marked(
        &self,
        ctx: &RequestContext<RoleServer>,
        leases: &Leases,
    ) -> (Option<crystalline_engine::read_limit::Limit>, bool) {
        let (header, loop_header) = match self.transport {
            Transport::Http => (
                header_text(ctx, RUN_DOMAIN_HEADER).map(run_domain_of_header),
                header_text(ctx, RUN_LOOP_HEADER),
            ),
            Transport::Stdio => (None, None),
        };
        let run_domain = header.as_deref().or(self.gate.run_domain.as_deref());
        // Either run header marks the session, as the stdio twin does, so a
        // header only ever narrows. An agent of the loops is never anybody's
        // interactive session.
        let marked = self.gate.unattended
            || header.is_some()
            || loop_header.is_some()
            || run_domain.is_some()
            || mcp_agent(ctx).is_some();
        let run_loop = self.bound_loop(ctx).ok().flatten();
        let limit = self
            .engine
            .read_limit_from_leases(leases.as_deref(), marked, run_domain, run_loop)
            .await;
        (limit, marked)
    }

    /// The note an interactive session limited by a run its caller holds
    /// gets on every tool answer, so a person is not puzzled by domains
    /// that are missing: "a reflect run on eng is going; until it ends this
    /// session reads and writes like that run".
    async fn run_note(&self, ctx: &RequestContext<RoleServer>) -> Option<String> {
        let runs = self.engine.run_leases(&self.scope_of(ctx)).await.ok()?;
        if runs.is_empty() {
            return None;
        }
        let named: Vec<String> = runs
            .iter()
            .map(|(lp, domain)| format!("a {} run on {domain}", lp.as_str()))
            .collect();
        let (verb, like) = if named.len() == 1 {
            ("is", "that run")
        } else {
            ("are", "those runs")
        };
        Some(format!(
            "{} {verb} going; until it ends this session reads and writes like {like}",
            named.join(" and ")
        ))
    }

    /// Which skills this caller may be served right now:
    /// [`Engine::skills_for`] its [`McpServer::skill_audience`]. The list
    /// differs between callers, so its answers are private.
    async fn caller_skills(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<Vec<ServedSkill>, ErrorData> {
        let audience = self.skill_audience(context).await;
        crystalline_engine::engine::as_mcp_call(self.engine.skills_for(&audience))
            .await
            .map_err(to_error)
    }

    /// Whose skill list this caller is served: the built-ins only while the
    /// extension is off, or for an agent of the loops whose reads are
    /// refused (outside a run of its loop, or its leases unreadable), else
    /// its scope under its read limit. `caller_skills` answers by it and
    /// `listen` subscribes with it, so a subscriber is told about exactly the
    /// list it is answered.
    async fn skill_audience(&self, context: &RequestContext<RoleServer>) -> SkillAudience {
        if !skills_extension_on(self.engine.skills_serve(), &self.gate) {
            return SkillAudience::BuiltInsOnly;
        }
        let leases = self.leases_of(context).await;
        if self.agent_read_refusal(context, &leases).is_err() {
            return SkillAudience::BuiltInsOnly;
        }
        SkillAudience::Reader(SkillReader {
            scope: self.scope_of(context),
            limit: self.read_limit(context, &leases).await,
        })
    }

    /// The one skill a single read names, under the rules every skill read
    /// shares: `skills/get`, `resources/read` of a `skill://` file and
    /// `resources/directory/read`. In order: the agent gate (a built-in
    /// skips it, being static public copy), the refusal while the extension
    /// is off (`skills.serve` off or the harness's override off), the
    /// caller's read limit around [`Engine::served_skill`] (visibility and
    /// the domain's decision), `canonical` (the spelling the caller sent is
    /// the one the list announced) and [`servable`] (a skill `skills/list`
    /// leaves out is unknown here too). Every refusal is the one
    /// unknown-skill error for `uri`, so a hidden domain reads like a missing
    /// one. Returns the skill and its wire form.
    async fn served_skill_for(
        &self,
        context: &RequestContext<RoleServer>,
        uri: &str,
        prefix: &str,
        name: &str,
        canonical: impl FnOnce(&ServedSkill) -> bool,
    ) -> Result<(ServedSkill, Skill), ErrorData> {
        // A built-in reads no domain, so it needs neither the leases nor a
        // read limit: those are read only for a domain skill.
        let limit = if prefix == BUILT_IN_SKILL_PREFIX {
            None
        } else {
            let leases = self.leases_of(context).await;
            self.agent_read_refusal(context, &leases)?;
            self.read_limit(context, &leases).await
        };
        // Only a direct call gets here with the extension off on the skills
        // methods (rmcp answers method not found on the wire); `resources/read`
        // stays declared, so there this is the one refusal rmcp does not make.
        if refused_while_off(self.engine.skills_serve(), &self.gate, prefix) {
            return Err(unknown_skill(uri));
        }
        let scope = self.scope_of(context);
        let skill =
            crystalline_engine::engine::as_mcp_call(crystalline_engine::read_limit::within(
                limit,
                self.engine.served_skill(&scope, prefix, name),
            ))
            .await
            .map_err(to_error)?;
        let Some(skill) = skill.filter(canonical) else {
            return Err(unknown_skill(uri));
        };
        match servable(&skill) {
            Some(wire) => Ok((skill, wire)),
            None => Err(unknown_skill(uri)),
        }
    }

    /// `resources/read` of one `skill://` file (not the legacy alias): the
    /// file's bytes as [`skill_contents`] gives them, read through
    /// [`McpServer::served_skill_for`]. Only the canonical spelling of a file
    /// the skill carries answers. A built-in is cached public, a domain
    /// skill's file private.
    async fn read_skill_file(
        &self,
        uri: &str,
        (prefix, name, path): (String, String, String),
        context: &RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let (skill, _) = self
            .served_skill_for(context, uri, &prefix, &name, |skill| {
                skill.file(&path).is_some() && skill.file_uri(&path) == uri
            })
            .await?;
        let Some(file) = skill.file(&path) else {
            return Err(unknown_skill(uri));
        };
        Ok(
            ReadResourceResult::new(vec![skill_contents(uri, &file.path, &file.bytes)])
                .with_cache_hints_as(context, skill_cache_scope(&skill))
                .into(),
        )
    }

    /// [`ServerHandler::read_resource`] inside the request's read limit.
    async fn read_resource_limited(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        if let Some(asset) = legacy_skill_for_uri(&request.uri) {
            return Ok(ReadResourceResult::new(vec![
                ResourceContents::text(asset.content, &request.uri).with_mime_type(SKILL_MIME_TYPE),
            ])
            .with_cache_hints(&context)
            .into());
        }
        if let Some(url) = CrystallineUrl::parse(&request.uri) {
            let url = CrystallineUrl {
                permalink: decoded_uri_path(&url.permalink)?,
                ..url
            };
            if let Some((kind, path)) = url.asset_ref() {
                // A file of a mounted domain lives on its server: a stdio
                // session (this machine's owner, decision D8) reads it from
                // there, under the account's own rights on that server. An
                // HTTP session never borrows the owner's sign-in. Asked before
                // any local name is resolved, so a hidden local copy of the
                // domain never answers for it.
                // The file is a read of its domain: the chokepoint decides,
                // and a run's file of a domain it may not reach is refused.
                let read = json!({ "identifier": request.uri });
                if let crate::route::RunRouting::Refused(text) = self.routing("read_engram", &read)
                {
                    return Err(ErrorData::invalid_params(text, None));
                }
                if self.routes("read_engram", &read)
                    && let Some(routed) =
                        crate::route::routed_file(&self.engine, &url.domain, &url.permalink).await
                {
                    let file = routed.map_err(routed_file_error)?;
                    return Ok(ReadResourceResult::new(vec![attachment_contents(
                        &request.uri,
                        file.bytes,
                        &file.mime,
                    )])
                    .with_cache_hints_as(&context, CacheScope::Private)
                    .into());
                }
                // A file uri names its domain outright, and nothing had to be
                // read first to learn the name, so this is the one file path
                // a caller can reach cold. The domain may be spelled by any
                // of its names; one this caller may not see keeps the
                // spelling they sent.
                let scope = self.scope_of(&context);
                let hidden = self.engine.hidden_for(&scope).await.map_err(to_error)?;
                let domain = self.engine.localize_visible(&url.domain, &hidden).await;
                let (bytes, row) = self
                    .file_bytes(
                        kind,
                        &domain,
                        path,
                        &scope,
                        &self.reflection_caller(&context),
                    )
                    .await
                    .map_err(to_error)?;
                return Ok(ReadResourceResult::new(vec![attachment_contents(
                    &request.uri,
                    bytes,
                    &row.mime,
                )])
                // Private: this answer depends on who asked, unlike every
                // other result this server hints (see [`CACHE_SCOPE`]).
                .with_cache_hints_as(&context, CacheScope::Private)
                .into());
            }
        }
        Err(ErrorData::invalid_params(
            format!(
                "unknown resource '{}'; this server serves {} and every attachment addressed as {ATTACHMENT_URI_TEMPLATE} or {REFLECTION_ASSET_URI_TEMPLATE}",
                request.uri,
                skill_uris()
            ),
            None,
        ))
    }

    /// [`ServerHandler::call_tool`] inside the request's read limit.
    async fn call_tool_limited(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, ErrorData> {
        // Nothing to tell when no domain has an open question: the answer
        // goes back as the router made it, unparsed.
        if !self.engine.any_rename_question() {
            let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
            return Self::tool_router().call(tcc).await;
        }
        let session = session_key(self.holder_of(&context), mcp_account(&context));
        let scope = self.scope_of(&context);
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let response = Self::tool_router().call(tcc).await?;
        Ok(match response {
            rmcp::model::CallToolResponse::Complete(result) => {
                rmcp::model::CallToolResponse::Complete(
                    self.with_rename_guidance(result, &session, &scope).await,
                )
            }
            other => other,
        })
    }
}

#[tool_handler]
impl ServerHandler for McpServer {
    /// Every tool call, read and write verbs alike: the tool router's own
    /// dispatch (what `#[tool_handler]` would generate), then the pending
    /// rename line (`McpServer::with_rename_guidance`) on the answer. Each
    /// call is measured once, however it ends (`MeasuredCall`).
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, ErrorData> {
        let measured = MeasuredCall::start(&request.name);
        // An agent of the loops works only during a run of its loop, and
        // inside one never calls what a run's prompt forbids. Decided first,
        // before any argument is read.
        let leases = self.leases_of(&context).await;
        match self.agent_tool_call(&request, &context, &leases).await {
            Err(refusal) => {
                let refused = refuse(refusal).map(rmcp::model::CallToolResponse::from);
                MeasuredCall::end(measured, &refused);
                return refused;
            }
            Ok(Some(admitted)) => {
                context.extensions.insert(admitted);
            }
            Ok(None) => {}
        }
        // An unattended session reads only what every reader of its run's
        // domain may read (`crystalline_engine::read_limit`), for the whole
        // call, whichever tool it is.
        let (limit, marked) = self.read_limit_marked(&context, &leases).await;
        // An interactive session limited by its owner's run says so, once
        // per answer, in plain words.
        let note = if limit.is_some() && !marked {
            self.run_note(&context).await
        } else {
            None
        };
        // A person's own call counts as what the person did. A session that
        // says it is unattended is nobody at a keyboard.
        let acting = self
            .engine
            .usage()
            .filter(|_| !marked)
            .and_then(|_| Acting::of(&request.name, &context));
        // As one MCP request: only then does the open tier act as
        // `github.agent_identity` on a domain GitHub governs.
        let scope = self.scope_of(&context);
        let may_change_instance = self.refuse_instance_change(&scope).is_none();
        // What the log names this call by, should it fail: the tool, its
        // domain, who called and the request id (the HTTP request's own when
        // there is one, so both surfaces search the same).
        let facts = request_facts(&context);
        let logged = Arc::new(ToolCall::of(&request, &context, facts.as_deref()));
        // Over HTTP the call runs in its request's span, so every line it
        // writes carries the request id; rmcp's own worker span is not that
        // request's. Over stdio there is no request span to join.
        let span = facts
            .as_ref()
            .map_or_else(tracing::Span::current, |facts| facts.span().clone());
        // On a task of its own, so the call finishes when its caller goes
        // away: a handler future dropped halfway (a client that times out or
        // disconnects) would cut a write off between its steps. Every tool
        // alike, reads included: one rule, and a read that finishes costs
        // nothing. The task-locals the call needs are set inside the task.
        let server = self.clone();
        let call = tokio::spawn(tracing::Instrument::instrument(
            TOOL_CALL.scope(
                logged.clone(),
                crystalline_engine::request_id::within(
                    facts,
                    crystalline_engine::engine::as_mcp_call(
                        crystalline_engine::read_limit::within(
                            limit,
                            crystalline_engine::run_writes::within(async move {
                                // Over stdio the caller is the owner of this
                                // machine, over HTTP never.
                                let owner = server.transport == Transport::Stdio;
                                let response = crystalline_engine::owner_call::within_if(
                                    owner,
                                    server.call_tool_limited(request, context),
                                )
                                .await;
                                MeasuredCall::end(measured, &response);
                                if let (Some(usage), Some(acting)) = (server.engine.usage(), acting)
                                    && is_done(&response)
                                {
                                    acting.tell(usage);
                                }
                                response
                            }),
                        ),
                    ),
                ),
            ),
            span,
        ));
        let response = call.await.unwrap_or_else(|e| Err(tool_stopped(e, &logged)));
        let response = reader_response(response, &scope, may_change_instance);
        match (note, response) {
            (Some(note), Ok(rmcp::model::CallToolResponse::Complete(mut result))) => {
                result.content.push(ContentBlock::text(note));
                Ok(rmcp::model::CallToolResponse::Complete(result))
            }
            (_, response) => response,
        }
    }

    /// The revisions this server serves, narrowed from rmcp's crate-wide
    /// `KNOWN_VERSIONS` default to [`SERVED_PROTOCOL_VERSIONS`].
    ///
    /// rmcp consults this in three places, so overriding it once covers every
    /// path: `negotiate_protocol_version` after `initialize` on stdio
    /// (rmcp 3.1.2 `service/server.rs:590`), the same call inside
    /// `NegotiatingStatelessHttpService` on the HTTP stateless path
    /// (`tower.rs:322-326`), and the inline per-request version check modern
    /// requests take instead of a handshake (`handler/server.rs:65-72`). It
    /// also fills `DiscoverResult.supportedVersions`.
    fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
        std::borrow::Cow::Borrowed(SERVED_PROTOCOL_VERSIONS)
    }
    /// The server handshake: hand the connecting agent the live routing block
    /// as its `instructions`. rmcp calls `get_info` once per connection at
    /// initialize, so [`Engine::routing_text`] renders the currently registered
    /// domains (a domain added since startup shows up on the next connection)
    /// and follows the engine's read-only mode, read-write and read-only intros
    /// alike. The daemon and the embedded stdio stack refresh the
    /// virtual-domain routing cache just before this runs, so the sync render
    /// reads a current cache and never blocks on the store. `server_info` is
    /// also set explicitly: `ServerConfig::default()` leaves
    /// `Implementation::from_build_env()`, which would report the rmcp crate's
    /// own name and version to harness logs rather than crystalline's.
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::default();
        info.server_info = Implementation::new("crystalline", crystalline_core::VERSION);
        // This field is the default `initialize` answer, and `initialize`
        // belongs to the legacy lifecycle, so it names the newest revision that
        // still has a handshake rather than the newest we serve. What we serve
        // is advertised through `supported_protocol_versions` and echoed by
        // `initialize` when a client asks for it. Set explicitly because
        // `ServerConfig::default()` would leave rmcp's own `ProtocolVersion::
        // LATEST` here, which moves when the crate does.
        info.protocol_version = newest_legacy_handshake_version();
        // **Which block, and why the transport decides it.** Stdio keeps the
        // full block, which names and counts every domain: that caller is the
        // machine owner and has the files already.
        //
        // Over HTTP this synchronous method has no caller to resolve, and
        // naming a domain needs the caller's scope, which lives in the
        // accounts database. [`McpServer::initialize`] and
        // [`McpServer::discover`] put the scoped block in
        // (`McpServer::http_arrival_info`). What stands here is the
        // conditional pointer, which names and counts nothing: it is what an
        // HTTP peer gets if its scope cannot be read, never a block wider than
        // the caller.
        let mut instructions = match self.transport {
            Transport::Stdio => self.engine.routing_text(),
            Transport::Http => crystalline_core::prompt::render_conditional_minimal_instructions(),
        };
        if self.engine.response_format() == ResponseFormat::Toon {
            instructions.push_str(TOON_INSTRUCTIONS_NOTE);
        }
        info.instructions = Some(instructions);
        // Capabilities are initialize facts a session cannot renegotiate, so
        // resources and prompts stay advertised whatever `skills.serve` says;
        // the gate empties the two lists instead of retracting the capability
        // mid-session. Resource subscribe is deliberately not enabled: no
        // single resource is watched for `notifications/resources/updated`. A
        // moved skill list is announced as a list change instead, on
        // `resources_list_changed`, to each subscriber whose own list moved.
        //
        // The skills extension is a construction-time fact like the others:
        // `skills_extension_on` reads only the engine's snapshot of
        // `skills.serve` and the harness gate this server was built with, so
        // the answer cannot move under a session even though rmcp asks
        // `get_info` again on every skills request
        // (`validate_skills_capability`). With `skills.serve` off the
        // extension is not declared and rmcp answers both skills methods with
        // method not found.
        //
        // The three list-changed capabilities are what a modern client is
        // allowed to open a `subscriptions/listen` stream for: rmcp intersects
        // any requested filter with exactly this set (rmcp 3.1.2
        // `handler/server.rs:157-160`), and
        // [`McpServer::accepted_subscription_filter`] names the same three, so
        // the advertisement and the accepted filter cannot drift.
        let builder = ServerCapabilities::builder()
            .enable_tools()
            .enable_tool_list_changed()
            .enable_resources()
            .enable_resources_list_changed()
            .enable_prompts()
            .enable_prompts_list_changed();
        let builder = if skills_extension_on(self.engine.skills_serve(), &self.gate) {
            builder.enable_skills_with_directory_read()
        } else {
            builder
        };
        info.capabilities = builder.build();
        info
    }

    /// Complete the legacy handshake: publish the peer info and echo the
    /// negotiated protocol version.
    ///
    /// **This is the onboarding path for the four revisions below 2026-07-28
    /// and no others.** In the 2026-07-28 schema there is no
    /// `InitializeResult` at all - the handshake is deleted and `instructions`
    /// lives on `DiscoverResult` - so a modern peer is onboarded through
    /// [`McpServer::discover`] instead. Both build their block from
    /// `McpServer::arrival_info`, so the two eras hand out the same bytes.
    ///
    /// **Nothing here reads who is connecting any more.** This used to be the
    /// only point at which the instructions could depend on the client, so the
    /// receipt match lived here; that is exactly what SEP-2567's
    /// per-connection prohibition forbids, and the decision moved to the
    /// spawned process (see `McpServer::gate`). What survives is
    /// what rmcp's own default does: publishing the peer info, which is what
    /// `client_actor` and every `generated.by` write read afterwards, and the
    /// version echo.
    ///
    /// # A version we do not serve is refused here, but only over HTTP
    ///
    /// On the streamable-HTTP transport rmcp decides session routing from the
    /// *request*, not from our advertised set: `use_session =
    /// legacy_session_mode && is_legacy_request(...)` (rmcp 3.1.2
    /// `tower.rs:1727`), and `is_legacy_request` (`tower.rs:358-408`) reads the
    /// version out of the request body and compares it against 2026-07-28,
    /// never against [`SERVED_PROTOCOL_VERSIONS`]. `Mcp-Session-Id` is inserted
    /// at exactly one site (`tower.rs:1911`), inside the session branch. So an
    /// `initialize` naming a version at or above 2026-07-28 routes statelessly
    /// and gets no session id, while our answer named a version we do serve;
    /// the client's next request declared that older version, took the session
    /// branch with no session id to present, and got `422 Unprocessable Entity:
    /// Unexpected message, expect initialize request` (`tower.rs:1833`/`:1851`)
    /// for the rest of its life. A successful handshake followed by permanent
    /// failures, observed on this endpoint before this refusal existed.
    ///
    /// **What is left of that once 2026-07-28 is served, which is much less.**
    /// A client naming the era is now answered the era, so it stays on the
    /// stateless routing its own request chose and the two halves agree; if it
    /// goes on to send the era's request shape (per-request `_meta` plus the
    /// standard headers) it is served with no session at all, which is what
    /// SEP-2575 asks for. `tests/mcp/mcp_modern_era.rs` drives exactly that. The
    /// one ragged corner left is a client that declares the era in a handshake
    /// and then sends *legacy-shaped* requests: those ask for the session
    /// branch, there is no session, and rmcp answers 422. That is a client
    /// contradicting itself - the revision it named has no handshake - and it
    /// is pinned rather than papered over.
    ///
    /// **What the refusal still protects, and why it is not deleted.**
    /// `ProtocolVersion` deserializes any string (`model.rs:204-220`) and the
    /// comparison is lexicographic, so `"2027-01-01"`, `"banana"` or any other
    /// string sorting at or above `"2026-07-28"` routes statelessly while being
    /// a revision nobody implements. Answering it with one of ours would leave
    /// the original wedge exactly as it was. That class exists independently of
    /// anything we advertise, which is why the branch narrows rather than goes.
    ///
    /// `ErrorData::unsupported_protocol_version` (`model.rs:601-613`, code
    /// `-32022` at `model.rs:546`) is the shape the specification's versioning
    /// page documents, and it carries the set we do serve so a client can
    /// retry. It has two wire shapes, both observed rather than derived: a
    /// plain `initialize` carrying no per-request `_meta` lands on
    /// `stateless_sse_response` (`tower.rs:2027`) and arrives as **HTTP 200
    /// with an SSE-framed JSON-RPC error**, because `json_response` defaults to
    /// false (`tower.rs:169`); a request that took the negotiated-direct path
    /// (`tower.rs:1255`) goes through `jsonrpc_http_status` (`:617-630`) and
    /// arrives as **400 with `application/json`**. Assert the code, never a
    /// status.
    ///
    /// **Stdio keeps warn-and-downgrade.** There is no session routing there,
    /// so the wedge cannot occur, and a hard refusal would regress the day a
    /// harness bumps its version string ahead of us: a client that asks for
    /// tomorrow's revision over stdio gets a working session at the newest
    /// revision that still has a handshake (see
    /// [`newest_legacy_handshake_version`]).
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        let requested = request.protocol_version.clone();
        let client_name = request.client_info.name.clone();
        let served = SERVED_PROTOCOL_VERSIONS.contains(&requested);
        if !served {
            if self.transport == Transport::Http {
                return Err(ErrorData::unsupported_protocol_version(
                    requested,
                    SERVED_PROTOCOL_VERSIONS,
                ));
            }
            // Named rather than counted: the first time this line appears in a
            // field log for a client we support is the signal that the newest
            // revision has stopped being a follow-up and become urgent.
            tracing::warn!(
                client = %client_name,
                requested = %requested,
                "client requested a protocol version this server does not serve; \
                 serving {} instead",
                newest_legacy_handshake_version()
            );
        }
        context.peer.set_peer_info(request);

        let leases = self.leases_of(&context).await;
        let mut info = match self.transport {
            // Over HTTP the block names the domains this caller may read,
            // and only those, as `server/discover` does.
            Transport::Http => {
                self.engine.refresh_routing_cache().await;
                self.http_arrival_info(&context, &leases).await
            }
            Transport::Stdio => match self.read_limit(&context, &leases).await {
                // A limited stdio session is onboarded to the domains it may
                // read only: the stdio block `get_info` renders names every
                // domain.
                Some(limit) => {
                    crystalline_engine::read_limit::within(
                        Some(limit),
                        self.arrival_info_scoped(&self.scope_of(&context)),
                    )
                    .await?
                }
                None => self.arrival_info(),
            },
        };
        // **We supply the downgrade target; rmcp decides the echo.** Whatever
        // this handler returns is post-processed by rmcp's
        // `negotiate_protocol_version` (`service/server.rs:480`) on every
        // transport - stdio at `service/server.rs:652`, HTTP at
        // `tower.rs:348` - which echoes the requested revision itself when it
        // is a legacy one we support and otherwise adopts this value, or the
        // newest legacy revision we advertise if this value is not legacy. So
        // an echoing branch here would be inert: it can only ever hand rmcp a
        // value it discards. What is left is the one thing rmcp reads, and it
        // has to stay legacy for rmcp to take it.
        //
        // Read from our own list rather than left at `ServerConfig::default()`'s
        // `ProtocolVersion::LATEST`, so an rmcp whose LATEST moves cannot make
        // us offer a revision we do not serve, and capped below the era for
        // the reasons on [`newest_legacy_handshake_version`].
        info.protocol_version = newest_legacy_handshake_version();
        Ok(info)
    }

    /// Answer `server/discover`: **the modern era's only onboarding channel,
    /// and a channel the client is free never to open.**
    ///
    /// From 2026-07-28 there is no `initialize` and no `InitializeResult`;
    /// `grep -i initialize` over `schema/2026-07-28/schema.ts` returns zero
    /// hits. `instructions` appears exactly twice in that schema, once in an
    /// unrelated doc comment and once as `DiscoverResult.instructions` (line
    /// 696). No reserved `_meta` key carries onboarding, no notification does,
    /// and the method list is closed. So this method is the whole of it.
    ///
    /// **A modern client that never calls `server/discover` is never handed
    /// the routing block, and nothing errors when that happens.** The
    /// specification permits it in as many words ("Clients MAY call it but are
    /// not required to - version negotiation can also happen inline via
    /// per-request `_meta`"). The mitigations are all pull-shaped and all
    /// require the client to already know to ask: the `onboarding` prompt,
    /// `list_domains` with `include_routing=true`, and the served skills.
    /// `tests/mcp/mcp_instructions.rs` pins that this server offers the block by
    /// every era's own path; no server-side test can prove a client pulled it.
    ///
    /// Overridden rather than inherited for one reason: rmcp's default builds
    /// straight from `get_info()`, and the routing cache has to be refreshed
    /// first, exactly as the daemon does before an `initialize`
    /// (`daemon.rs`), or a discover-first client reads a stale virtual-domain
    /// index. The rest is rmcp's own construction:
    /// `DiscoverResult::from_server_info` carries `instructions` out of
    /// `ServerConfig` untouched and sets `ttl_ms: 0` with `cache_scope: Private`
    /// (rmcp 3.1.2 `model.rs:1246-1268`), which already satisfies the
    /// caching MUST for this operation.
    ///
    /// The client's own `_meta.clientInfo` is deliberately not read here. The
    /// specification says implementations "SHOULD NOT use them to change the
    /// behavior of the client or server", so nothing a client *says* about
    /// itself shapes this answer.
    ///
    /// What does shape it is the authorization on the request, which is the one
    /// variation the caching rules provide for and which rmcp's own
    /// construction already accounts for: `DiscoverResult::from_server_info`
    /// sets `cache_scope: Private`, so a per-caller block is never cached
    /// across callers. The block is rendered through
    /// `McpServer::arrival_info_scoped` (over HTTP through
    /// `McpServer::http_arrival_info`, exactly as `initialize` is), so a
    /// domain this caller may not see is absent from its onboarding rather
    /// than named to it. Over HTTP a scope that cannot be read gets the short
    /// pointer, as `initialize` does, rather than an error.
    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        self.engine.refresh_routing_cache().await;
        // A limited session is onboarded to the domains it may read only.
        let leases = self.leases_of(&context).await;
        let info = match self.transport {
            Transport::Http => self.http_arrival_info(&context, &leases).await,
            Transport::Stdio => {
                crystalline_engine::read_limit::within(
                    self.read_limit(&context, &leases).await,
                    self.arrival_info_scoped(&self.scope_of(&context)),
                )
                .await?
            }
        };
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            info,
        ))
    }

    /// What a `subscriptions/listen` stream may carry: the three list-changed
    /// categories this server advertises in [`ServerHandler::get_info`], and
    /// nothing else.
    ///
    /// Returning `Some` is what makes the method exist at all: rmcp's default
    /// returns `None` and answers `method not found` (rmcp 3.1.2
    /// `handler/server.rs:151-155`, default at `:411-416`). rmcp then intersects
    /// this candidate with the request and again with the capabilities
    /// `get_info` advertises (`:157-160`), so `resource_subscriptions`
    /// (`notifications/resources/updated`) is dropped twice over: it is absent
    /// here, and `resources.subscribe` is deliberately not advertised because
    /// no single resource is watched; a moved skill list is announced as a
    /// list change instead.
    ///
    /// The requested filter is not read. Accepting a category is a statement
    /// about what this server can deliver, not about who is asking, which is
    /// the same rule the list endpoints follow.
    fn accepted_subscription_filter(
        &self,
        _requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        Some(
            SubscriptionFilter::builder()
                .tools_list_changed()
                .prompts_list_changed()
                .resources_list_changed()
                .build(),
        )
    }

    /// Hold one acknowledged subscription open until the client ends it, and
    /// keep its sink where a list change can find it.
    ///
    /// # What can move, and what cannot
    ///
    /// Two things move a list. `configure` can flip `github.enabled`, and six
    /// collaboration tools appear or disappear with it (see
    /// `hidden_collab_tool`): that is announced as
    /// `notifications/tools/list_changed` to every subscriber. And the skills
    /// a subscriber is served can change (a skill folder, a removed domain, a
    /// provisioning decision): that is announced as
    /// `notifications/resources/list_changed`, per subscriber, only to those
    /// whose own skill list moved. So the stream is registered with the
    /// caller's scope (`Engine::register_list_sink`), which seeds the
    /// fingerprint the engine compares against. Whether a host re-lists its
    /// skills on that notification is not verified; nothing here depends on
    /// it. `prompts/list` reads `skills.serve` and the harness gate, both
    /// fixed before the first request arrives, so that category is accepted
    /// on a subscription and then never carries anything - accepting a
    /// category is a statement about what this server may deliver, not a
    /// promise that it will.
    ///
    /// # The sink lives on the engine, not on this handler
    ///
    /// On the stateless HTTP path rmcp builds a fresh service per request
    /// (`get_service()` at rmcp 3.1.2 `tower.rs:1822` and `:1948`) and every
    /// modern peer routes statelessly, so the handler that takes this
    /// subscription and the handler that later runs `configure` are different
    /// objects sharing only the `Arc<Engine>`. (The legacy session path builds
    /// one service per session, `tower.rs:1855`, and stdio one per connection,
    /// so a handler-local registry would have worked there and nowhere else -
    /// which is exactly the bug that would have shipped silently.) The registry
    /// is therefore [`crate::subscribers::ListSubscribers`], reached through
    /// `Engine::list_subscribers`.
    ///
    /// `SubscriptionSink` holds a `Peer` and a child cancellation token
    /// (`service/server.rs:139-144`), so an entry outliving its stream would
    /// pin a dead peer. The guard returned by `register_list_sink` is held for
    /// exactly the body of this method and drops the entry however the stream
    /// ends.
    ///
    /// # What the client is guaranteed before this runs
    ///
    /// rmcp has already sent `notifications/subscriptions/acknowledged` with
    /// the subscription id in its `_meta`
    /// (`SubscriptionContext::establish`, `service/server.rs:337-375`), which
    /// is the specification's "acknowledgment first, id in `_meta`" pair, and
    /// `SubscriptionSink::send` re-attaches that id and enforces the accepted
    /// filter on anything sent later (`:184-257`). Both are pinned by
    /// `tests/mcp/mcp_subscriptions.rs` off the wire, not assumed.
    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        // Derived again at every compute: a run that ends, a lease given
        // back or revoked, takes effect at the next announce.
        let audience = SkillAudience::Live(Arc::new(SessionAudience {
            server: self.clone(),
            context: context.request_context().clone(),
        }));
        Engine::watch_skill_changes(&self.engine);
        let _registered = self
            .engine
            .register_list_sink(Arc::new(RmcpListSink(context.sink().clone())), audience)
            .await;
        tracing::debug!(
            accepted = ?context.accepted(),
            listening = self.engine.list_subscribers().len(),
            "subscription opened"
        );
        context.cancelled().await;
        Ok(())
    }

    /// List the exposed tools.
    ///
    /// # Every client listing at the same instant sees the same list
    ///
    /// MCP 2026-07-28 (SEP-2567, `/server/tools`) says a server's tool list
    /// "MAY change over time [...] but MUST NOT vary per-connection or as a
    /// side effect of other requests on the connection", and the identical
    /// sentence governs `resources/list` and `prompts/list`. The invariant this
    /// method keeps is the first half read literally: a gate here may read
    /// deployment or instance state, never anything derived from who is asking.
    ///
    /// Three of the four gates cannot move at all. `read_only` is fixed at
    /// engine construction (`Engine::with_read_only`,
    /// `crates/engine/src/engine/mod.rs:2172-2175`, takes `self` by value;
    /// the engine is shared behind an `Arc`),
    /// `skills.serve` is snapshotted at the same point
    /// (`Engine::skills_serve`) and the harness answer was resolved by the
    /// spawned process before the session started - see
    /// `hidden_skills_surface`.
    ///
    /// The fourth, `github.enabled`, is read **live**, and is the one gate that
    /// makes this list dynamic (see `hidden_collab_tool`). It is a single
    /// setting on the shared engine, so two clients listing at the same moment
    /// still get the same answer; what varies is the moment, which is the
    /// "MAY change over time" clause rather than a violation of the one after
    /// it. The obligation that comes with it is discharged in
    /// `Engine::configure`, the seam every writer of that setting goes
    /// through: a flip announces itself on every open subscription stream, and
    /// to nobody who did not open one.
    ///
    /// Whether any domain declares provisioning is the gate that did leave this
    /// list for a call-time refusal, which is the remedy SEP-2567 prescribes
    /// itself: expose the tool unconditionally and put the dependency "in the
    /// tool's input schema and description rather than in the list result".
    /// It stays gone, because `add_domain` and `update_domain` can create a
    /// declaration mid-call and there is no one setting to point at.
    ///
    /// Every route stays registered whatever is hidden, so a client calling a
    /// tool it cannot see reaches the handler and is refused with a reason.
    ///
    /// Both this method and `get_tool` run every surviving tool's schema
    /// through `crate::tool_schema::sanitize_tool` before returning it, so
    /// advertised schemas stay in the conservative client-compatible shape.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let read_only = self.engine.read_only();
        let github_enabled = self.collab_listed();
        let skills_hidden = hidden_skills_surface(self.engine.skills_serve(), &self.gate);
        let mut tools = Self::tool_router().list_all();
        tools.retain(|t| {
            if is_write_tool(&t.name) && read_only {
                return false;
            }
            if is_collab_tool(&t.name) && hidden_collab_tool(&t.name, read_only, github_enabled) {
                return false;
            }
            if t.name == crate::EVOLVE_TOOL_NAME && hidden_evolve_tool(read_only) {
                return false;
            }
            if REFLECTION_WRITE_TOOLS.contains(&t.name.as_ref()) && read_only {
                return false;
            }
            if t.name == "provision" && hidden_provision_tool(read_only) {
                return false;
            }
            if t.name == "skills" && skills_hidden {
                return false;
            }
            true
        });
        for tool in &mut tools {
            crate::tool_schema::sanitize_tool(tool);
        }
        Ok(ListToolsResult::with_all_items(tools).with_cache_hints(&context))
    }

    /// Resolve a tool definition by name, hiding exactly what `list_tools`
    /// hides, so the two enforcement points cannot drift apart.
    fn get_tool(&self, name: &str) -> Option<Tool> {
        let read_only = self.engine.read_only();
        if is_write_tool(name) && read_only {
            return None;
        }
        if is_collab_tool(name) && hidden_collab_tool(name, read_only, self.collab_listed()) {
            return None;
        }
        if name == crate::EVOLVE_TOOL_NAME && hidden_evolve_tool(read_only) {
            return None;
        }
        if REFLECTION_WRITE_TOOLS.contains(&name) && read_only {
            return None;
        }
        if name == "provision" && hidden_provision_tool(read_only) {
            return None;
        }
        if name == "skills" && hidden_skills_surface(self.engine.skills_serve(), &self.gate) {
            return None;
        }
        let mut tool = Self::tool_router().get(name).cloned()?;
        crate::tool_schema::sanitize_tool(&mut tool);
        Some(tool)
    }

    /// List the shipped agent skills as `skill://<name>/SKILL.md` resources,
    /// so a remote client that never runs the CLI can read the same playbooks
    /// an installed harness gets. Empty while the surface is withheld, on the
    /// same two construction-time inputs the tool gate reads (see
    /// `hidden_skills_surface`); nothing about this list can move under a
    /// live connection.
    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        if hidden_skills_surface(self.engine.skills_serve(), &self.gate) {
            return Ok(ListResourcesResult::with_all_items(Vec::new()).with_cache_hints(&context));
        }
        // The built-ins only: domain skills differ between callers and are
        // reached through `skills/list`, so this list stays the same for
        // every caller (SEP-2567, as `list_tools` documents it).
        let resources = built_in_skills()
            .into_iter()
            .map(|s| {
                Resource::new(s.uri(), s.name)
                    .with_description(s.description)
                    .with_mime_type(SKILL_MIME_TYPE)
            })
            .collect();
        Ok(ListResourcesResult::with_all_items(resources).with_cache_hints(&context))
    }

    /// The two templates this server serves: every attachment a domain
    /// carries, addressed as `crystalline://<domain>/assets/<path>`, and
    /// every file of a domain's Reflection, addressed as
    /// `crystalline://<domain>/reflections/assets/<path>`. The attachment
    /// template is listed first.
    ///
    /// A template rather than a listing because the set is open and per domain:
    /// enumerating every screenshot of every registered domain would spend a
    /// client's context on files it will never open, while the template plus the
    /// resource links `read_engram` returns name exactly the ones an engram
    /// actually references.
    ///
    /// The override also carries the caching hints on its own account: rmcp's
    /// default returns `ListResourceTemplatesResult::default()` (rmcp 3.1.2
    /// `handler/server.rs:387-395`), a **complete** result with no hints on one
    /// of the six operations SEP-2549 names. See `CacheHinted`.
    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        let templates = vec![
            ResourceTemplate::new(ATTACHMENT_URI_TEMPLATE, ATTACHMENT_TEMPLATE_NAME)
                .with_description(ATTACHMENT_TEMPLATE_DESCRIPTION),
            ResourceTemplate::new(
                REFLECTION_ASSET_URI_TEMPLATE,
                REFLECTION_ASSET_TEMPLATE_NAME,
            )
            .with_description(REFLECTION_ASSET_TEMPLATE_DESCRIPTION),
        ];
        Ok(ListResourceTemplatesResult::with_all_items(templates).with_cache_hints(&context))
    }

    /// `skills/list`: the built-ins, then the skills of every domain this
    /// caller may read, in one page (the cursor is ignored). Empty for an
    /// onboarded harness whose files are on disk: the extension stays
    /// declared, so its request is still seen, and the harness gets no
    /// duplicates. Empty too when the extension is off, which only a direct
    /// call reaches (rmcp answers method not found on the wire). Always
    /// private: the list differs between callers.
    ///
    /// The request is recorded first, whatever the list holds: an empty
    /// list for a harness with its skill files is still the evidence that
    /// it can read skills over MCP.
    async fn list_skills(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListSkillsResult, ErrorData> {
        if let Some(recorder) = &self.skills_list {
            recorder.note();
        }
        let skills_serve = self.engine.skills_serve();
        let skills = if !skills_extension_on(skills_serve, &self.gate)
            || hidden_skills_surface(skills_serve, &self.gate)
        {
            Vec::new()
        } else {
            listable(&self.caller_skills(&context).await?)
        };
        Ok(ListSkillsResult::with_all_items(skills)
            .with_cache_hints_as(&context, CacheScope::Private))
    }

    /// `skills/get`: one skill by the uri of its `SKILL.md`, exactly as
    /// `skills/list` names it. A legacy `skill://<name>/SKILL.md`, a uri that
    /// names any other file, a non-canonical spelling and a skill this caller
    /// is not served all get the same invalid-params error, built from the
    /// uri alone, and so does a skill the protocol's validator refuses, which
    /// `skills/list` leaves out too. A domain skill goes through the agent
    /// gate and the read limit like any engram read. Private, built-ins
    /// included.
    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, ErrorData> {
        let uri = request.uri;
        let Some((prefix, name, file)) = parse_skill_uri(&uri) else {
            return Err(unknown_skill(&uri));
        };
        if file != "SKILL.md" {
            return Err(unknown_skill(&uri));
        }
        let (_, skill) = self
            .served_skill_for(&context, &uri, &prefix, &name, |skill| skill.uri() == uri)
            .await?;
        Ok(GetSkillResult::new(skill).with_cache_hints_as(&context, CacheScope::Private))
    }

    /// `resources/directory/read`: the direct children of a skill folder,
    /// one page. The same agent gate, extension-off refusal and read limit as
    /// `skills/get`; every refusal, a skill `servable` leaves out included,
    /// is the one unknown-skill error, and a uri that is no folder of the
    /// skill is "not a skill directory", built from the uri alone. A built-in
    /// folder is cached public, a domain skill's private.
    async fn read_resource_directory(
        &self,
        request: ReadResourceDirectoryRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceDirectoryResult, ErrorData> {
        let uri = request.uri;
        let Some((prefix, name, dir)) = parse_skill_dir_uri(&uri) else {
            return Err(not_a_skill_directory(&uri));
        };
        let (skill, _) = self
            .served_skill_for(&context, &uri, &prefix, &name, |_| true)
            .await?;
        // Only the canonical spelling, with or without a trailing slash.
        if skill.directory_uri(&dir) != uri.strip_suffix('/').unwrap_or(&uri) {
            return Err(not_a_skill_directory(&uri));
        }
        let Some(children) = directory_listing(&skill, &dir) else {
            return Err(not_a_skill_directory(&uri));
        };
        Ok(ReadResourceDirectoryResult::with_all_items(children)
            .with_cache_hints_as(&context, skill_cache_scope(&skill)))
    }

    /// Read one skill file, one attachment or one file of a Reflection, by
    /// its resource uri.
    ///
    /// A built-in skill answers even while `skills.serve` is off, like every
    /// hidden tool: the gate hides the surface from a listing rather than
    /// disabling it, and a built-in is static public copy this binary already
    /// carries, so a client holding a uri from an earlier listing gets the
    /// bytes rather than a puzzle. The pre-0.38 `skill://<name>/SKILL.md`
    /// still answers for all seven until 0.39.0. A domain skill's file is
    /// domain content: it goes through the agent gate and the read limit like
    /// an attachment, answers only for a caller who may read the domain and
    /// whose decision serves it, and not at all while `skills.serve` is off.
    ///
    /// A file uri is anything [`CrystallineUrl::asset_ref`] recognizes once
    /// its path has been percent-decoded (see `decoded_uri_path`): one branch
    /// for both kinds, the right check following the kind (the caller's
    /// engram view for an attachment, the Reflection right for a
    /// Reflection's file, never the engram right), and the bytes come back
    /// the way the file is read rather than the way it was asked for: a text
    /// mime as `TextResourceContents`, everything else base64 in
    /// `BlobResourceContents`. This is the one place base64 is ever emitted
    /// - a tool result carries links, never bytes - so a model spends the
    /// context on an image or a deck only when it decided to open it.
    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        // A `skill://` file goes through the one skill read every skill
        // method shares, which applies the agent gate and the read limit
        // itself. The legacy alias is answered below.
        if let Some(parts) = parse_skill_uri(&request.uri) {
            return self.read_skill_file(&request.uri, parts, &context).await;
        }
        // An agent reads a built-in skill at any time and anything else
        // only during a run of its loop.
        let limit = if is_built_in_skill_uri(&request.uri) {
            // The legacy alias of a built-in: static text, no domain read.
            None
        } else {
            let leases = self.leases_of(&context).await;
            self.agent_read_refusal(&context, &leases)?;
            // An engram's attachment is engram content: an unattended session
            // reads it within its read limit, as it does every tool.
            self.read_limit(&context, &leases).await
        };
        crystalline_engine::engine::as_mcp_call(crystalline_engine::read_limit::within(
            limit,
            self.read_resource_limited(request, context),
        ))
        .await
    }

    /// List the two onboarding prompts, empty while `skills.serve` is off.
    /// Hand-written rather than `#[prompt_handler]`-generated for exactly that
    /// gate: the macro replaces any `list_prompts` in the impl block it is
    /// applied to, so a generated one could never be emptied.
    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let prompts = if hidden_skills_surface(self.engine.skills_serve(), &self.gate) {
            Vec::new()
        } else {
            Self::prompt_router().list_all()
        };
        Ok(ListPromptsResult::with_all_items(prompts).with_cache_hints(&context))
    }

    /// Render one prompt through the macro-declared router. Answers while the
    /// gate is off for the same reason `read_resource` does.
    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        // A prompt is an instruction to act on the domains, and an agent
        // acts only during a run: outside one it has the handshake's routing
        // block (cut to what every reader may read) and its skills, and no
        // prompt. A limited session is shown the domains it may read only.
        let leases = self.leases_of(&context).await;
        self.agent_read_refusal(&context, &leases)?;
        let limit = self.read_limit(&context, &leases).await;
        crystalline_engine::read_limit::within(
            limit,
            Self::prompt_router().get_prompt(PromptContext::new(
                self,
                request.name,
                request.arguments,
                context,
            )),
        )
        .await
    }
}

/// The percent-decoded path of a `crystalline://` resource uri.
///
/// RFC 3986 lets a path carry only a restricted set of characters, so a
/// conforming client percent-encodes the rest before sending a uri back - every
/// non-ASCII letter in a filename a human chose, for a start. The REST file
/// route gets this step for free from axum's `Path` extractor, which decodes
/// before the handler runs (`crate::rest::files`); the MCP surface has no
/// extractor in front of it, so it decodes here. Without it a browser and an
/// agent following the same link reach different answers on the same file.
///
/// Decoding is not lenient. A sequence that is not valid UTF-8 once decoded is
/// refused, and so is a decoded control character:
/// [`crystalline_core::validate_asset_path`] refuses control characters too,
/// but a NUL reaching a filesystem call truncates the name it is part of, so
/// the guarantee is made here rather than borrowed. A path with nothing to
/// decode comes back unchanged.
fn decoded_uri_path(path: &str) -> Result<String, ErrorData> {
    let decoded = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .map_err(|e| {
            ErrorData::invalid_params(
                format!("resource uri path '{path}' is not valid UTF-8 once percent-decoded: {e}"),
                None,
            )
        })?;
    if decoded.chars().any(char::is_control) {
        return Err(ErrorData::invalid_params(
            format!("resource uri path '{path}' percent-decodes to a control character"),
            None,
        ));
    }
    Ok(decoded.into_owned())
}

/// One file a read answer shows, as [`McpServer::linked_files`] lists it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LinkedFile {
    /// The domain-relative path: `assets/...` for an engram attachment,
    /// `reflections/assets/...` for a Reflection's file.
    pub path: String,
    /// The MIME type resolved from the extension.
    pub mime: String,
    /// Byte length.
    pub size: u64,
}

/// The most pictures `read_engram` returns as image content in one reply.
const MAX_INLINE_IMAGES: usize = 8;

/// The most decoded picture bytes `read_engram` returns as image content in
/// one reply.
const MAX_INLINE_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

/// Whether a `read_reflection` names one of the Reflection's files rather
/// than a page.
fn names_reflection_file(p: &ReadReflectionParams) -> bool {
    p.query.is_none()
        && p.path
            .as_deref()
            .and_then(crate::engine::attachment_identifier)
            .is_some()
}

/// What a picture's answer says in place of its base64, which travels once,
/// as the image block beside it.
const FILE_IMAGE_NOTE: &str = "the picture is attached as an image";

/// A file a read answered ([`crate::engine::file_answer`]) as a tool result.
/// With `as_image`, a picture (png, jpeg, gif, webp, at most
/// [`MAX_INLINE_IMAGE_BYTES`]) goes as an image block a model with vision
/// sees, and its JSON keeps the metadata with a `note` instead of the same
/// bytes again as base64. Without it (the caller passed `include_images:
/// false`, to copy the picture) and for any other file, the answer is as it
/// stands (`text`, or `base64`).
fn file_result(mut answer: Value, as_image: bool) -> Result<CallToolResult, ErrorData> {
    let picture = answer["mime"]
        .as_str()
        .filter(|_| as_image)
        .filter(|mime| inlinable_image(mime))
        .map(str::to_string)
        .filter(|_| {
            answer["size"]
                .as_u64()
                .is_some_and(|size| size <= MAX_INLINE_IMAGE_BYTES)
        });
    let image = match (picture, answer.as_object_mut()) {
        (Some(mime), Some(fields)) => match fields.remove("base64") {
            Some(Value::String(data)) => {
                fields.insert("note".into(), json!(FILE_IMAGE_NOTE));
                Some(ContentBlock::image(data, mime))
            }
            Some(other) => {
                fields.insert("base64".into(), other);
                None
            }
            None => None,
        },
        _ => None,
    };
    let mut result = ok(answer)?;
    result.content.extend(image);
    Ok(result)
}

/// A picture a model can look at: the raster formats vision reads.
fn inlinable_image(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// One resource link per file, under `domain`.
fn file_links(domain: &str, files: &[LinkedFile]) -> Vec<ContentBlock> {
    files
        .iter()
        .map(|file| {
            let name = file.path.rsplit('/').next().unwrap_or(file.path.as_str());
            ContentBlock::resource_link(
                Resource::new(format!("crystalline://{domain}/{}", file.path), name)
                    .with_mime_type(file.mime.clone())
                    .with_size(file.size),
            )
        })
        .collect()
}

/// The engram text of a `read_engram` answer under the name MCP clients get
/// it by: `markdown`, the key `read_reflection` already uses.
///
/// Hosted ChatGPT drops a JSON text result whose top level has a `content`
/// key and shows `{}` (issue #237), so the MCP answer never carries one. The
/// rename happens here, at the MCP layer, and nowhere below it: the engine's
/// value, the REST API, the CLI and the remote tool door keep `content`
/// (they have their own consumers), which is also why [`McpServer::linked_files`]
/// reads `content` and runs before this. A mounted read goes through the same
/// function, so a server of any version, which all answer `content`, reads
/// the same as a local one. Only the top-level key moves; an observation's
/// own `content` stays. An answer that already has `markdown`, or none, is
/// left as it is.
fn with_markdown_body(mut value: Value) -> Value {
    if let Some(obj) = value.as_object_mut()
        && !obj.contains_key("markdown")
        && let Some(body) = obj.remove("content")
    {
        obj.insert("markdown".into(), body);
    }
    value
}

/// `files` on a remote read answer, left out when the read shows none.
fn with_files(value: &mut Value, files: Vec<LinkedFile>) {
    if files.is_empty() {
        return;
    }
    if let Some(obj) = value.as_object_mut() {
        obj.insert("files".into(), json!(files));
    }
}

/// The `files` a routed read answer carries, taken out of it; the caller
/// turns them into resource links under the mounted domain the call was
/// routed for (never a name the server's answer gives). The server lists;
/// this machine decides: an entry whose path is not a file a domain may hold
/// is dropped, and the mime comes from the file name here
/// ([`crate::route::file_mime`]). An answer without `files` (a 0.26 server,
/// a read that shows no file) gives none; a malformed list is dropped.
fn routed_files(value: &mut Value) -> Vec<LinkedFile> {
    let Some(files) = value.as_object_mut().and_then(|obj| obj.remove("files")) else {
        return Vec::new();
    };
    let files: Vec<LinkedFile> = serde_json::from_value(files).unwrap_or_default();
    files
        .into_iter()
        .filter_map(|file| {
            let mime = crate::route::file_mime(&file.path)?;
            Some(LinkedFile {
                mime: mime.to_string(),
                ..file
            })
        })
        .collect()
}

/// A routed file read that did not answer, as `resources/read` reports it:
/// a refusal or an argument error (the server's, word for word, or this
/// machine's) as an input error the agent reads, a server out of reach as a
/// server-side error.
fn routed_file_error(e: crate::route::RouteError) -> ErrorData {
    use crate::route::RouteError;
    match &e {
        RouteError::Refused(_)
        | RouteError::Source {
            failure:
                crystalline_remote::RemoteFailure::Refused(_)
                | crystalline_remote::RemoteFailure::Invalid(_),
            ..
        } => ErrorData::invalid_params(e.to_string(), None),
        RouteError::Ambiguous { .. } => ErrorData::invalid_params(e.to_string(), None),
        RouteError::Source { .. } | RouteError::Local(_) | RouteError::Place { .. } => {
            ErrorData::internal_error(e.to_string(), None)
        }
    }
}

/// One attachment's bytes as resource contents, in the shape its mime asks
/// for: text for the readable formats
/// [`crystalline_core::is_text_attachment_mime`] names, base64 for everything
/// else.
///
/// A text mime whose bytes are not valid UTF-8 falls back to the blob shape
/// rather than losing them to a lossy conversion: a `.txt` in some other
/// encoding is still the file the caller asked for, and a client that decodes
/// the base64 gets it byte for byte.
fn attachment_contents(uri: &str, bytes: Vec<u8>, mime: &str) -> ResourceContents {
    if crystalline_core::is_text_attachment_mime(mime) {
        match String::from_utf8(bytes) {
            Ok(text) => return ResourceContents::text(text, uri).with_mime_type(mime),
            Err(e) => {
                return ResourceContents::blob(BASE64.encode(e.into_bytes()), uri)
                    .with_mime_type(mime);
            }
        }
    }
    ResourceContents::blob(BASE64.encode(bytes), uri).with_mime_type(mime)
}

/// Wrap an engine value as a successful tool result. The compact JSON is the
/// single text content block; callers that need structured data re-parse it.
///
/// **On the five write verbs that text can carry a trailer**, and a caller that
/// re-parses one has to cut before it: a receipt may end with a horizontal rule
/// on its own line (`\n\n---\n`) and one ride-along sentence after it
/// ([`crate::nudge`]). The JSON in front of the rule is compact and therefore
/// holds no raw newline of its own, so the first occurrence of that sequence is
/// the cut. Nothing promises the text is JSON at the protocol level - these
/// tools declare no output schema and set no structured content - so the rule
/// is the contract.
fn ok(value: Value) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string(&value)
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// A `resource_link` content block addressing the engram a write touched, so
/// an era-aware client can follow the handle instead of rebuilding the address
/// out of two payload fields. Same unconditional policy as `read_engram`'s
/// attachment links: a link, never bytes.
///
/// `web_url` rides in the block's `_meta` when the caller's page address is
/// known: the handle a client follows and the page a person opens name one
/// engram, so a client that kept the link kept both. Absent when there is no
/// page for this caller, rather than present and empty.
fn engram_link(domain: &str, permalink: &str, title: &str, web_url: Option<&str>) -> ContentBlock {
    let mut resource = Resource::new(
        format!("crystalline://{domain}/{permalink}"),
        title.to_string(),
    )
    .with_mime_type("text/markdown");
    if let Some(url) = web_url {
        let mut meta = serde_json::Map::new();
        meta.insert("web_url".to_string(), Value::String(url.to_string()));
        resource = resource.with_meta(rmcp::model::MetaObject(meta));
    }
    ContentBlock::resource_link(resource)
}

/// [`ok`] for a `write_engram` or `edit_engram` result, with the link to the
/// engram appended: `domain` and `permalink` read off the result itself, named
/// by its `title` when it carries one (a write does, an edit does not).
///
/// A shape this does not recognize simply gets no link. A result that grew a
/// different spelling costs a client one lookup it was doing anyway; a link
/// built from half a shape would send it somewhere else entirely, and no
/// engine result is worth a panic in the layer that only reports it.
///
/// The verb core has already put `web_url` on the receipt for this caller
/// ([`done_written`]), so the link reads the URL back off it, which is what keeps
/// the two from ever naming different pages.
fn ok_written(value: Value) -> Result<CallToolResult, ErrorData> {
    let link = (|| {
        let domain = value.get("domain").and_then(Value::as_str)?;
        let permalink = value.get("permalink").and_then(Value::as_str)?;
        let title = value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(permalink);
        let web_url = value.get("web_url").and_then(Value::as_str);
        Some(engram_link(domain, permalink, title, web_url))
    })();
    let mut result = ok(value)?;
    result.content.extend(link);
    Ok(result)
}

/// [`ok`] for a `move_engram` result, with the link to where the engram
/// landed: the destination is the point of the call, so the handle names the
/// address the engram answers to now, off the result's own `to` block. Same
/// tolerance as [`ok_written`] for a shape that is not there.
///
/// The page address lands on `to` and nowhere else (the verb core put it
/// there): `from` is the address the engram stopped answering to, which is the
/// one page a person following the receipt must not be sent to.
fn ok_moved(value: Value) -> Result<CallToolResult, ErrorData> {
    let link = (|| {
        let to = value.get("to")?;
        let domain = to.get("domain").and_then(Value::as_str)?;
        let permalink = to.get("permalink").and_then(Value::as_str)?;
        let web_url = to.get("web_url").and_then(Value::as_str);
        Some(engram_link(domain, permalink, permalink, web_url))
    })();
    let mut result = ok(value)?;
    result.content.extend(link);
    Ok(result)
}

/// [`ok`] for a `split_engram` result, with the link pointing at the engram the
/// split created: the one of the two the caller has not read yet.
fn ok_split(value: Value) -> Result<CallToolResult, ErrorData> {
    let link = (|| {
        let domain = value.get("domain").and_then(Value::as_str)?;
        let new = value.get("new")?;
        let permalink = new.get("permalink").and_then(Value::as_str)?;
        let title = new
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(permalink);
        Some(engram_link(domain, permalink, title, None))
    })();
    let mut result = ok(value)?;
    result.content.extend(link);
    Ok(result)
}

/// The refusal for the first of `keys` that only an instance admin may change
/// ([`crystalline_core::PolicyRole::Admin`] in `registry`), when the caller is
/// not one. No key needs the role today; REST refuses the same keys.
fn admin_policy_refusal<'a>(
    keys: impl IntoIterator<Item = &'a String>,
    registry: &[crystalline_core::PolicyKey],
    admin: bool,
) -> Option<String> {
    if admin {
        return None;
    }
    keys.into_iter()
        .find(|key| {
            registry.iter().any(|spec| {
                spec.key == key.as_str() && spec.changed_by == crystalline_core::PolicyRole::Admin
            })
        })
        .map(|key| crystalline_engine::engine::admin_policy_sentence(key))
}

/// What [`McpServer::refuse_unwritable_at`] answered.
enum WriteGate {
    /// Refused, with the sentence to hand back.
    Refused(String),
    /// The caller writes the domain.
    Writer,
    /// The caller passes only as the domain's manager writing its MANIFEST.
    Manager,
}

/// What an authenticated non-admin agent is told when it tries to change what
/// this instance is: which domains are registered, how it is configured, and
/// what it provisions into the harnesses on the machine it runs on.
///
/// The JSON API has always gated those admin-only; over MCP they were open to
/// any account whose agent held a token, which is the last place the two
/// surfaces disagreed. It names the role rather than the person, and it names
/// the way out, because an agent that reads this has to be able to tell its
/// user what to ask for.
const INSTANCE_ADMIN_ONLY: &str = "Changing this instance itself - the domains registered on it, its settings and what it provisions into the harnesses on its machine - is reserved for an instance admin, and the account this session is authenticated as does not hold that role. Ask an admin to make the change (they can do it in Fluid under Settings, or with the crystalline CLI on the server). Capturing, reading and refining knowledge in the domains you can already see is unaffected.";

/// What `configure` answers on a read-only instance, for every call including
/// a bare one. Deliberate, not an oversight: an agent here can act on none of
/// the settings, whatever affects it reaches it another way (the response
/// format through the instructions, `github.enabled` through the tool list, a
/// refused write through its own message), and read-only is the public
/// serving mode, where even masked settings would show paths, the sign-in
/// setup and service addresses to anonymous readers.
const CONFIGURE_READ_ONLY_REFUSAL: &str = "this instance is read-only, and a read-only instance \
     does not show its configuration to connected agents; whoever runs it reads the settings \
     on the server with `crystalline config show`";

/// The one line a bare `configure` adds about the domain view.
const CONFIGURE_DOMAIN_HINT: &str = "Call configure with domain to see and change a domain's policies, sections and rule overrides.";

/// What a domain's MANIFEST carries when it is read over MCP.
const CONFIGURE_MANIFEST_HINT: &str = "This is the domain's MANIFEST: configure with domain lists what each key and section does, and sets the policy keys and rule overrides.";

/// Add the `configure` hint to a read of a domain's MANIFEST (the engram with
/// permalink `manifest` at the domain root), while `configure` is listed.
/// Attached by the rmcp handler alone: `read_core` also answers the remote
/// ctl door, which gets no hint.
fn attach_configure_hint(value: &mut Value, configure_listed: bool) {
    if !configure_listed {
        return;
    }
    let is_manifest = value["permalink"] == "manifest" && value["path"] == "MANIFEST.md";
    if is_manifest && let Some(obj) = value.as_object_mut() {
        obj.insert("configure".to_string(), json!(CONFIGURE_MANIFEST_HINT));
    }
}

/// The command that links the machine owner's GitHub identity, which has no
/// account here to link through the App.
const GITHUB_LINK_OWNER_COMMAND: &str = "crystalline connect github --personal";

/// What the machine owner on stdio is told instead of a link.
const GITHUB_LINK_OWNER_STEPS: &str = "This session runs as the machine owner, which has no account here to link a GitHub account to. Run this in a terminal on this machine: crystalline connect github --personal";

/// What an agent that is not signed in as an account is told instead of a
/// link.
const GITHUB_LINK_ANONYMOUS_STEPS: &str = "This session is not signed in as an account, so there is no account to link a GitHub account to. The person signs in to Crystalline in a browser and connects GitHub from their profile.";

/// What an agent is told when there is no public address to build a link
/// with.
const GITHUB_LINK_NO_PUBLIC_URL: &str = "Linking GitHub through the App needs service.public_url, which this instance does not have. An admin sets it (crystalline config set service.public_url <url>), then ask again.";

/// Why a call naming a domain refuses a connect.
const CONFIGURE_DOMAIN_NO_CONNECT: &str = "connect, token, host and restart are about this instance's GitHub sign-in, not about a domain; call configure without domain to connect";

/// The sentence `remove_domain` asks before it acts, rendered from
/// [`crate::engine::Engine::domain_remove_preview`].
///
/// A client may show only the first line of the message and cut the rest, so
/// the action and its object come first and stay short, the consequence for
/// this kind of domain follows, and the meaning of the two buttons closes it.
/// Plain words throughout: a file domain's markdown stays on disk and comes
/// back when the folder is added again, a team domain comes back by adding it
/// with the repository (never with the folder, which would drop the team
/// connection), and a virtual domain's engrams go with it.
fn remove_domain_question(preview: &Value) -> String {
    let domain = preview["domain"].as_str().unwrap_or_default();
    // Two different absences, and a question about deleting somebody's
    // knowledge owes them the difference. An index that could not be read is
    // a number that exists and is unavailable, so the question says so; a
    // plain absence or a zero is a domain with nothing in it, and the count is
    // left out rather than claimed.
    let count = match preview["engrams"].as_u64() {
        Some(1) => Some("1 engram".to_string()),
        Some(0) => None,
        Some(n) => Some(format!("{n} engrams")),
        None if preview["engrams_unknown"].as_bool().unwrap_or(false) => {
            Some("engram count unknown".to_string())
        }
        None => None,
    };
    let unknown = preview["engrams_unknown"].as_bool().unwrap_or(false);
    let drafts = removal_drafts_clause(preview);
    match preview["kind"].as_str().unwrap_or("file") {
        "virtual" => {
            let held = match &count {
                Some(count) if unknown => format!("and its engrams ({count})"),
                Some(count) => format!("and its {count}"),
                None => "and its engrams".to_string(),
            };
            let they = if preview["engrams"].as_u64() == Some(1) {
                "It lives"
            } else {
                "They live"
            };
            format!(
                "Delete the domain '{domain}' {held}? {they} only in the database, so this \
                 cannot be undone.{drafts} Accept deletes it. Decline keeps everything."
            )
        }
        "team" => {
            let held = count.map(|c| format!(" ({c})")).unwrap_or_default();
            format!(
                "Remove the team domain '{domain}'{held} from this machine? The local folder and \
                 the GitHub repository stay as they are. To use it again, add it with the \
                 repository.{drafts} Accept removes it. Decline keeps everything."
            )
        }
        _ => {
            let held = count.map(|c| format!(" ({c})")).unwrap_or_default();
            format!(
                "Remove the domain '{domain}'{held} from Crystalline? Its files stay on disk. \
                 Adding the folder again brings them back.{drafts} Accept removes it. Decline \
                 keeps everything."
            )
        }
    }
}

/// What the removal question says about the private drafts it would end, or
/// nothing at all when there are none.
///
/// The drafts are the half of a removal that is really lost. A file domain's
/// markdown stays on disk and a team domain's repository is never touched, but
/// an actor's draft of a path lives in the index and in its mirror under the
/// state directory and nowhere else, so ending the domain ends the drafts -
/// including other people's, which is why the sentence names them per actor
/// rather than as one number.
fn removal_drafts_clause(preview: &Value) -> String {
    if preview["drafts_unknown"].as_bool().unwrap_or(false) {
        return " Whether anyone has private drafts here could not be read.".to_string();
    }
    let Some(rows) = preview["drafts"].as_array().filter(|r| !r.is_empty()) else {
        return String::new();
    };
    let total: u64 = rows
        .iter()
        .map(|r| r["entries"].as_u64().unwrap_or_default())
        .sum();
    let per_actor: Vec<String> = rows
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r["actor"].as_str().unwrap_or("someone"),
                r["entries"].as_u64().unwrap_or_default()
            )
        })
        .collect();
    format!(
        " It also ends {total} private {} ({}). They cannot be brought back.",
        if total == 1 { "draft" } else { "drafts" },
        per_actor.join(", ")
    )
}

/// Trims `origin_status`'s per-domain proposal records to what a status
/// glance needs: number, url, title, status, review_state, amended_upstream,
/// feedback_count, updated_at, position. The bodies stay out on purpose -
/// update_domain and the REST payload carry them - so status never bloats a
/// session with comment text the agent did not ask for.
///
/// `position` is the layer's place in the open chain, 1-based from the bottom,
/// read off the open list's own order (the engine builds it in chain order).
/// It is what a reader keys off to know it is looking at a layer at all, so it
/// is present on both arrays for one shape, and null on a declined proposal,
/// which stands in no chain.
///
/// `author_login` joins them, and is the one key here that is omitted rather
/// than nulled: a chain whose layers belong to different people is worth the
/// line, while "nobody recorded" is a line that buys a reader nothing.
///
/// **The four domain-level stack keys are dropped while they are quiet**, and
/// that is deliberately not what [`crate::origin::status_report_json`] does:
/// the JSON surface emits all four always so one reader handles either path,
/// while this one is a context budget. A `stack_number` of null, an empty
/// `stack_wedged` and either debt flag false say nothing a caller can act on,
/// so they say nothing at all. A null `stack_number` beside real positions is
/// read off `stack_link_pending`: with the debt still owed it is the degraded
/// chain - the layers exist and are simply not grouped on the forge yet - and
/// with no debt it is a domain whose open records were never a chain at all,
/// the unstacked forge or `github.stacks` turned off over leftover open
/// proposals.
fn lean_origin_status(mut value: Value) -> Value {
    if let Some(domains) = value.get_mut("domains").and_then(Value::as_array_mut) {
        for domain in domains {
            for key in ["open_proposals", "declined_proposals"] {
                let in_the_chain = key == "open_proposals";
                if let Some(entries) = domain.get_mut(key).and_then(Value::as_array_mut) {
                    for (index, entry) in entries.iter_mut().enumerate() {
                        let author = entry.get("author_login").cloned();
                        *entry = json!({
                            "number": entry["number"],
                            "url": entry["url"],
                            "title": entry["title"],
                            "status": entry["status"],
                            "review_state": entry["review_state"],
                            "amended_upstream": entry
                                .get("amended_upstream")
                                .cloned()
                                .unwrap_or(json!(false)),
                            "feedback_count": entry["feedback"]
                                .as_array()
                                .map(Vec::len)
                                .unwrap_or(0),
                            "updated_at": entry["updated_at"],
                            "position": if in_the_chain {
                                json!(index + 1)
                            } else {
                                Value::Null
                            },
                        });
                        // A tenth key only where there is somebody to name.
                        if let Some(author) = author.filter(|a| !a.is_null())
                            && let Some(object) = entry.as_object_mut()
                        {
                            object.insert("author_login".to_string(), author);
                        }
                    }
                }
            }
            drop_quiet_stack_keys(domain);
        }
    }
    value
}

/// Removes the stack keys that carry no fact from one lean domain entry: a
/// null `stack_number`, an empty `stack_wedged`, and `repair_pending` or
/// `stack_link_pending` set false, and an empty `kept_branches`. Anything
/// else stays, including a `stack_wedged` list, because a wedged layer is
/// named by the number a caller withdraws or shares against, and a kept
/// branch, because its message is a fact a caller relays.
fn drop_quiet_stack_keys(domain: &mut Value) {
    let Some(object) = domain.as_object_mut() else {
        return;
    };
    if object
        .get("kept_branches")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        object.remove("kept_branches");
    }
    if object.get("stack_number").is_some_and(Value::is_null) {
        object.remove("stack_number");
    }
    if object
        .get("stack_wedged")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        object.remove("stack_wedged");
    }
    for key in ["repair_pending", "stack_link_pending"] {
        if object.get(key) == Some(&json!(false)) {
            object.remove(key);
        }
    }
}

/// What an unconfirmed discard tells the model, naming what is still true
/// rather than what failed.
const DISCARD_REFUSAL: &str = "The discard was not confirmed, so nothing was discarded. Call discard_changes again if the user asks for it.";

/// The sentence `discard_changes` asks before it touches anything.
///
/// A client may show only the first line of the message, so the action, the
/// count and the domain come first; then what each path gets, capped at ten;
/// then the facts a person deciding needs - in a reviewing domain only their
/// own drafts are cleared, and nothing reaches GitHub; then the guard; and the
/// meaning of the two buttons closes it.
///
/// `guarded` is whether the caller named an `expected` digest for any of these
/// paths, and the guard sentence turns on it because the guard is the
/// caller's to ask for. With digests, a file edited between this question and
/// the yes is refused rather than overwritten. Without them the engine fills
/// every digest at discard time, so what is undone is whatever the file holds
/// by then - which is what the question says, rather than promising a guard
/// nobody asked for. `reviewing` is whether the domain keeps drafts (the
/// change listing's `mode` is `review`).
fn discard_question(domain: &str, changes: &[Value], guarded: bool, reviewing: bool) -> String {
    let noun = if changes.len() == 1 {
        "change"
    } else {
        "changes"
    };
    let mut question = format!("Undo {} unshared {noun} in '{domain}'?", changes.len());
    for c in changes.iter().take(10) {
        let path = c["path"].as_str().unwrap_or_default();
        let what = match c["kind"].as_str().unwrap_or_default() {
            "added" => "your new file is deleted",
            "modified" => "the team's version comes back",
            "deleted" => "the deleted file comes back",
            other => other,
        };
        question.push_str(&format!(" {path}: {what}."));
    }
    if changes.len() > 10 {
        question.push_str(&format!(" And {} more.", changes.len() - 10));
    }
    if reviewing {
        question.push_str(" Only your own drafts are cleared.");
    }
    question.push_str(" Nothing goes to GitHub.");
    question.push_str(if guarded {
        " A file edited after you looked is left as it is."
    } else {
        " Edits made after you looked are undone too."
    });
    question.push_str(if changes.len() == 1 {
        " Accept undoes it. Decline keeps your change."
    } else {
        " Accept undoes them. Decline keeps your changes."
    });
    question
}

/// The refusal for a call that named no resolution: a tool error the model can
/// read, replacing the framework's opaque InvalidParams.
///
/// Nobody is asked to choose a side, so the caller is told what to send
/// instead: the `resolution` argument with each of its three values, and the
/// `content` argument merged needs.
const RESOLVE_NEEDS_RESOLUTION: &str = "resolve_conflict needs a resolution: pass resolution mine (keep your version) or theirs (take the team's version), or resolution merged with the reconciled text in content.";

/// The refusal every client gets for a full replace of an engram somebody has
/// open in the editor, naming who is in there.
///
/// Nobody is asked, and `overwrite=true` is refused the same way for as long
/// as the room is open, so the text names the two ways that work: a targeted
/// edit, which composes into their document, or the replace once they have
/// closed it.
fn live_overwrite_refusal(target: &LiveWriteTarget) -> String {
    format!(
        "The engram is open in the editor right now (present: {}), so a full replace was refused and nothing was written. Use edit_engram for a targeted change, or replace it after they close it.",
        present_names(&target.present)
    )
}

/// Who is in a room, for a sentence a person reads.
///
/// A room with connections but no published name is a real state - a browser
/// that has not sent its awareness frame yet - and saying so plainly is better
/// than an empty parenthesis that reads like a bug.
fn present_names(present: &[String]) -> String {
    match present.is_empty() {
        true => "nobody has published a name".to_string(),
        false => present.join(", "),
    }
}

/// A tool's answer in the words of who reads it, for every tool in one place: only
/// an admin and the machine owner read a sentence with a command line, a setting or
/// a host. The open tier may turn GitHub on, so it still reads how.
fn reader_response(
    response: Result<rmcp::model::CallToolResponse, ErrorData>,
    scope: &Scope,
    may_change_instance: bool,
) -> Result<rmcp::model::CallToolResponse, ErrorData> {
    if matches!(scope, Scope::Unrestricted | Scope::User { admin: true, .. }) {
        return response;
    }
    let reword = |text: &str| -> Option<String> {
        if may_change_instance && text == RemoteError::NotEnabled.to_string() {
            return None;
        }
        crate::engine::plain_refusal_text(text)
    };
    match response {
        Err(mut error) => {
            if let Some(plain) = reword(&error.message) {
                error.message = plain.into();
            }
            Err(error)
        }
        Ok(rmcp::model::CallToolResponse::Complete(mut result)) => {
            for block in &mut result.content {
                let Some(text) = block.as_text() else {
                    continue;
                };
                let was = text.text.clone();
                let mut now = reword(&was);
                // The rename guidance names a command only the machine owner runs.
                if !may_change_instance && was.contains(RENAME_OWNER_COMMAND) {
                    now = Some(was.replace(RENAME_OWNER_COMMAND, ""));
                }
                if let Some(now) = now {
                    *block = ContentBlock::text(now);
                }
            }
            Ok(rmcp::model::CallToolResponse::Complete(result))
        }
        other => other,
    }
}

/// The part of the rename guidance only the machine owner can use.
const RENAME_OWNER_COMMAND: &str = " or with `crystalline doctor --fix`";

/// A call-time refusal: the tool ran and could not do its job because a
/// server-side condition is off.
///
/// **Deliberately a tool-level error rather than a JSON-RPC one.** Every gate
/// that stopped shaping the tool list under SEP-2567 refuses here instead, so
/// the model that called the tool has to be able to read why: rmcp's own
/// guidance is that "MCP clients typically render protocol errors opaquely
/// [...] the caller will not see your message" and that `CallToolResult::error`
/// is the right shape for a failure the caller should act on (rmcp 3.1.2
/// `handler/server.rs:454-480`, `model.rs:3892-3913`). The message names the
/// condition and how to change it, which is the same thing the tool's
/// description says, exactly as SEP-2567 prescribes.
fn refuse(message: impl Into<String>) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::error(vec![ContentBlock::text(
        message.into(),
    )]))
}

/// What MCP answers to every route that would switch a read-only domain off:
/// `configure` with `set read_only: off` or `unset read_only`, `edit_engram`
/// on the MANIFEST in any operation, and `discard_changes` or
/// `resolve_conflict` naming the MANIFEST. The machine owner's stdio
/// session included: switching it off is a person's act, in Fluid's domain
/// policies, over REST or in the file (spec A-1). Checked here and never in
/// the engine, because Fluid's policies card reaches the engine with the
/// same scope.
fn mcp_unlock_refusal(domain: &str) -> String {
    format!(
        "'{domain}' is read-only. Only a person switches it off, in the domain policies; ask its owner or a manager."
    )
}

/// Whether a path an agent named for `discard_changes` or `resolve_conflict`
/// is the domain's MANIFEST, in any spelling those verbs accept: a leading
/// `./` or `/`, backslashes, `.` and `..` segments, a missing `.md` and any
/// case. Generous on purpose: a false match only refuses a call on a locked
/// domain, while a miss would let the call put the team's MANIFEST back and
/// with it switch the lock off (spec A-1).
fn names_manifest_path(raw: &str) -> bool {
    let unified = raw.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for segment in unified.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    crate::engine::names_the_manifest(&joined) || joined.eq_ignore_ascii_case("MANIFEST")
}

/// An engine error as the shape its content deserves: a refusal the model must
/// read, or a protocol error.
///
/// The split [`McpServer::refuse_unwritable`] already makes, applied to an
/// engine error rather than to a right. [`EngineError::Forbidden`] is raised
/// only about something the caller can already see, and its whole content is
/// teaching text naming who can - the skills tell an agent to relay exactly
/// that rather than retry - so it goes back as a tool error the client renders,
/// for the reason [`refuse`] states. [`EngineError::ConfirmationRequired`] is
/// there for the same reason and a stronger one: its whole content is the flag
/// that would let the call through, so a model that cannot read it cannot
/// complete the task it was given. Everything else keeps [`to_error`]'s
/// protocol shape, and the not-found in particular must: its bytes are what a
/// hidden domain is answered with, and the two have to stay identical.
fn refusal_or_error(e: EngineError) -> Result<CallToolResponse, ErrorData> {
    match e {
        EngineError::Forbidden(text)
        | EngineError::ConfirmationRequired(text)
        | EngineError::DomainReadOnly(text) => refuse(text).map(CallToolResponse::from),
        other => Err(to_error(other)),
    }
}

/// An overlay write's own reading of [`EngineError::Refused`]: when the
/// message is [`OVERLAY_NEEDS_IDENTITY`], it is teaching text a caller must
/// see - "connect with your MCP token and try again" - not a mistake to
/// retry blindly, so it goes back as a tool error the client renders, the
/// same way [`refusal_or_error`] already reads `Forbidden` and
/// `ConfirmationRequired`. `refuse_unwritable` already let this caller through
/// by the time a write reaches this: the legacy open tier has no accounts to
/// hold a member level, so that gate is not the one a review-mode domain's
/// missing identity trips. Every other `Refused` message keeps [`to_error`]'s
/// protocol shape, unchanged.
///
/// **Every verb that resolves a sharer's identity reads its errors through
/// this**, not only the write verbs: a share, a withdrawal and a conflict
/// resolution in a reviewing domain are all about somebody's draft, so an
/// agent with no identity has nothing to share, withdraw or settle and is told
/// how to get one. The tool descriptions teach that sentence, so a caller that
/// meets this refusal did what it was told, and an opaque protocol error would
/// leave it nothing to do next.
///
/// A read-only domain's refusal (`EngineError::DomainReadOnly`) is teaching
/// text for the same reason and goes back the same way.
///
/// `Ok` with the teaching text a caller must read, `Err` with the protocol
/// error for every other engine error. The verb cores read their errors
/// through this ([`overlay_verdict`] for the collaboration verbs), so both
/// doors refuse in the same words.
fn overlay_refusal(e: EngineError) -> Result<String, ErrorData> {
    match e {
        EngineError::Refused(message) if message == OVERLAY_NEEDS_IDENTITY => Ok(message),
        // A read-only domain refuses everybody, and the sentence names the
        // way back: text the model relays, not a protocol error.
        EngineError::DomainReadOnly(sentence) => Ok(sentence),
        // A resolve against a team side the caller did not read: the
        // sentence says to read it again, which the model has to act on.
        EngineError::Conflict(sentence) if sentence.contains(crate::engine::TEAM_CHANGED_SINCE) => {
            Ok(sentence)
        }
        other => Err(to_error(other)),
    }
}

/// The engram paths a write receipt names, by domain: its own `path`, the
/// `from` and `to` of a move, the `source` and `new` of a split, every
/// linker a move rewrote, and the files a skill rename or delete and a move
/// into another domain wrote or removed. Each object's own `domain` wins
/// over the receipt's.
fn written_paths(receipt: &Value) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut out: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let top = receipt["domain"].as_str();
    let mut note = |obj: &Value| {
        let (Some(domain), Some(path)) = (obj["domain"].as_str().or(top), obj["path"].as_str())
        else {
            return;
        };
        let paths = out.entry(domain.to_string()).or_default();
        if !paths.iter().any(|p| p == path) {
            paths.push(path.to_string());
        }
    };
    note(receipt);
    for key in ["from", "to", "source", "new"] {
        note(&receipt[key]);
    }
    for key in ["rewritten", "skill_files_deleted"] {
        for entry in receipt[key].as_array().into_iter().flatten() {
            note(entry);
        }
    }
    // A move into another domain writes each file it carries there and
    // removes it here, each side with its own domain.
    for carried in receipt["files_carried"].as_array().into_iter().flatten() {
        if carried["written"] == true {
            note(&carried["to"]);
        }
        if carried["removed"] == true {
            note(&carried["from"]);
        }
    }
    // A skill rename moves its files inside the receipt's own domain, each
    // entry a pair of plain paths.
    if let Some(domain) = top {
        for moved in receipt["skill_files_moved"]
            .as_array()
            .into_iter()
            .flatten()
        {
            for path in [&moved["from"], &moved["to"]]
                .into_iter()
                .filter_map(Value::as_str)
            {
                let paths = out.entry(domain.to_string()).or_default();
                if !paths.iter().any(|p| p == path) {
                    paths.push(path.to_string());
                }
            }
        }
    }
    out
}

/// A write receipt as a finished [`Verdict`], with the page this caller opens
/// the engram at.
fn done_written(mut receipt: Value, base: &crate::web_url::WebBase) -> Verdict {
    crate::web_url::attach_engram_url(&mut receipt, base);
    Verdict::Done(receipt)
}

/// Map an engine error to an rmcp tool error with an actionable message.
fn to_error(e: EngineError) -> ErrorData {
    match e {
        // The caller named something wrong: an argument error, marked with
        // its kind so a connected machine can answer it as the same protocol
        // error (R86).
        EngineError::UnknownDomain { .. }
        | EngineError::NotFound(_)
        | EngineError::Ambiguous(_)
        | EngineError::Conflict(_)
        | EngineError::Invalid(_)
        | EngineError::ConfigUnreadable(_) => ErrorData::invalid_params(
            e.to_string(),
            Some(json!({ "kind": crystalline_remote::INVALID_KIND })),
        ),
        EngineError::ReadOnly
        | EngineError::DomainReadOnly(_)
        // The caller asked for something they are not allowed to do, and the
        // message says who is: input-class guidance, like the read-only
        // refusal above it.
        | EngineError::Forbidden(_)
        | EngineError::ConfirmationRequired(_)
        | EngineError::EnvTokenConnect
        // The caller asked at the wrong moment rather than for the wrong
        // thing, and the message says to try again once the other sign-in is
        // done: actionable input-class guidance, like the two above it.
        | EngineError::ConnectInProgress
        // The domain takes changes in a shape this call did not satisfy, and
        // the message is the way in: input-class guidance again, and an agent
        // that reads it can retry correctly in one step.
        | EngineError::Refused(_) => ErrorData::invalid_params(e.to_string(), None),
        EngineError::Remote(remote) => remote_to_error(remote),
        EngineError::Io { .. } | EngineError::Internal(_) => internal_tool_error(&e, None),
        // A busy database says so in plain words: nothing was done and the
        // caller may try again. The pool's own WARN is the operator's line.
        EngineError::Busy(_) => ErrorData::internal_error(e.to_string(), None),
        // A change that may not be stored keeps its own sentence, as on REST.
        EngineError::ConfigMaybeStored(ref text) => internal_tool_error(&e, Some(text)),
    }
}

/// One tool call as its failure line names it. The client-supplied values
/// (`tool`, `domain`, `client`) are logged Debug-formatted, so a newline in
/// them cannot start a log line of its own.
#[derive(Clone, Debug, Default)]
struct ToolCall {
    tool: String,
    domain: String,
    account: Option<String>,
    client: Option<String>,
    /// The HTTP request's id when the call came over HTTP, else a new one.
    request_id: String,
    /// The JSON-RPC id of the call, which only its own session tells apart.
    rpc_id: String,
}

/// The longest JSON-RPC id a reported id carries, in characters.
const REPORTED_RPC_CHARS: usize = 16;

impl ToolCall {
    /// The id a failed call tells its caller to report: the request id and
    /// the call's own JSON-RPC id, as `<request id>-<rpc id>`. The JSON-RPC
    /// id is the client's, so only `[A-Za-z0-9._-]` of it is kept, and at
    /// most [`REPORTED_RPC_CHARS`] of that.
    fn reported_id(&self) -> String {
        let rpc: String = self
            .rpc_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .take(REPORTED_RPC_CHARS)
            .collect();
        if rpc.is_empty() {
            self.request_id.clone()
        } else {
            format!("{}-{rpc}", self.request_id)
        }
    }
}

/// The longest client name a failure line carries, in characters.
const LOGGED_CLIENT_CHARS: usize = 60;

impl ToolCall {
    fn of(
        request: &rmcp::model::CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        facts: Option<&crystalline_engine::request_id::RequestFacts>,
    ) -> ToolCall {
        ToolCall {
            tool: request.name.to_string(),
            domain: logged_domain(request.arguments.as_ref()),
            account: mcp_account(context),
            client: client_actor(context)
                .map(|client| client.chars().take(LOGGED_CLIENT_CHARS).collect()),
            request_id: facts.map_or_else(crystalline_engine::request_id::mint, |facts| {
                facts.id().to_string()
            }),
            rpc_id: context.id.to_string(),
        }
    }
}

tokio::task_local! {
    /// The tool call the current task serves, set around every call.
    static TOOL_CALL: Arc<ToolCall>;
}

/// The tools that exist. Built once, so measuring a call builds no router.
static TOOLS: LazyLock<rmcp::handler::server::router::tool::ToolRouter<McpServer>> =
    LazyLock::new(McpServer::tool_router);

/// The names of the tools that exist.
#[cfg(test)]
pub(crate) fn tool_names() -> impl Iterator<Item = &'static str> {
    TOOLS.map.keys().map(|name| name.as_ref())
}

/// The error a tool call ended in, or `None`. The one place that decides it,
/// for the metric of the call and for the count of what people do.
fn tool_error(response: &Result<rmcp::model::CallToolResponse, ErrorData>) -> Option<ToolError> {
    match response {
        Err(error) => Some(ToolError::Code(error.code.0)),
        Ok(rmcp::model::CallToolResponse::Complete(result)) if result.is_error == Some(true) => {
            Some(ToolError::Result)
        }
        Ok(_) => None,
    }
}

/// Whether a tool call did what it was asked: it has a result that is no
/// error. A question back to the person is not done yet; the call that
/// answers it is.
fn is_done(response: &Result<rmcp::model::CallToolResponse, ErrorData>) -> bool {
    matches!(response, Ok(rmcp::model::CallToolResponse::Complete(_)))
        && tool_error(response).is_none()
}

/// A tool call as the thing a person does with it: who, with which program
/// and what. Counted once the call is done.
struct Acting {
    account: String,
    /// The program as it named itself.
    client: Option<String>,
    action: Action,
}

impl Acting {
    /// `None` without an account and for a tool that is no action.
    fn of(tool: &str, context: &RequestContext<RoleServer>) -> Option<Acting> {
        Some(Acting {
            action: crate::tool_usage::tool_action(tool)?,
            account: mcp_account(context)?,
            client: client_actor(context),
        })
    }

    fn tell(&self, usage: &Usage) {
        let door = Door::Program(self.client.as_deref());
        usage.acted(&self.account, door, self.action);
    }
}

/// One tool call that is being measured. It is recorded once: by
/// [`MeasuredCall::end`] with the answer, or when it is dropped without one
/// (the tool panicked, or the call was dropped or the runtime stopped before
/// it ended) as the internal error [`tool_stopped`] tells the caller. While
/// the tool runs it lives in the call's own task, so it does not matter
/// whether the client is still there.
struct MeasuredCall {
    /// The tool's own name, never the text the client sent. `None` when no
    /// tool has that name.
    tool: Option<&'static str>,
    started: Instant,
    error: Option<ToolError>,
}

impl MeasuredCall {
    /// Start the clock of a call of `name`. `None`, and nothing done, while
    /// metrics are off.
    fn start(name: &str) -> Option<MeasuredCall> {
        metrics::on().then(|| MeasuredCall {
            started: Instant::now(),
            tool: TOOLS.get(name).map(|tool| tool.name.as_ref()),
            error: Some(ToolError::Code(rmcp::model::ErrorCode::INTERNAL_ERROR.0)),
        })
    }

    /// Record the call with the outcome `response` has.
    fn end(
        measured: Option<MeasuredCall>,
        response: &Result<rmcp::model::CallToolResponse, ErrorData>,
    ) {
        let Some(mut measured) = measured else {
            return;
        };
        measured.error = tool_error(response);
    }
}

impl Drop for MeasuredCall {
    fn drop(&mut self) {
        metrics::tool_call(self.tool, self.error, self.started.elapsed());
    }
}

/// The HTTP request a call came in, when it came over HTTP: the surface tags
/// every request before the transport sees it (`rest::request_id`).
fn request_facts(
    context: &RequestContext<RoleServer>,
) -> Option<Arc<crystalline_engine::request_id::RequestFacts>> {
    context
        .extensions
        .get::<axum::http::request::Parts>()?
        .extensions
        .get::<Arc<crystalline_engine::request_id::RequestFacts>>()
        .cloned()
}

/// An engine failure on the server's side, as a tool call answers it: one
/// ERROR line with the tool, its domain, who called and the whole cause
/// chain, and for the caller the fixed sentence with the id to report
/// ([`ToolCall::reported_id`]). The internal text (a path, SQL, a library's
/// error) is never in the answer.
///
/// `shown` is a sentence the caller keeps (a change that may not be stored),
/// with the id appended; `None` answers the fixed sentence.
fn internal_tool_error(e: &(dyn std::error::Error + 'static), shown: Option<&str>) -> ErrorData {
    let error = crystalline_engine::request_id::error_chain(e);
    let mut call = TOOL_CALL
        .try_with(|call| ToolCall::clone(call))
        .unwrap_or_default();
    if call.request_id.is_empty() {
        call.request_id = crystalline_engine::request_id::current_id()
            .unwrap_or_else(crystalline_engine::request_id::mint);
    }
    let reported_id = call.reported_id();
    tracing::error!(
        tool = ?call.tool,
        domain = ?call.domain,
        account = call.account.as_deref(),
        client = ?call.client.as_deref().unwrap_or(""),
        request_id = call.request_id,
        rpc_id = ?call.rpc_id,
        reported_id,
        error,
        "tool failed"
    );
    let message = match shown {
        Some(text) => crate::rest::maybe_stored_detail(text, &reported_id),
        None => crystalline_engine::request_id::sentence(&reported_id),
    };
    ErrorData::internal_error(message, None)
}

/// A tool call whose task ended without an answer (it panicked, or the
/// runtime is stopping), as the caller is told it: one ERROR line with the
/// tool, its domain, who called and what the panic said, and for the caller
/// the fixed sentence with the id to report ([`ToolCall::reported_id`]).
fn tool_stopped(e: tokio::task::JoinError, call: &ToolCall) -> ErrorData {
    let payload = if e.is_panic() {
        crystalline_engine::request_id::panic_payload(&*e.into_panic())
    } else {
        e.to_string()
    };
    let reported_id = call.reported_id();
    tracing::error!(
        tool = ?call.tool,
        domain = ?call.domain,
        account = call.account.as_deref(),
        client = ?call.client.as_deref().unwrap_or(""),
        request_id = call.request_id,
        rpc_id = ?call.rpc_id,
        reported_id,
        payload,
        "a tool call stopped unexpectedly"
    );
    ErrorData::internal_error(crystalline_engine::request_id::sentence(&reported_id), None)
}

/// Map a GitHub collaboration error to an rmcp tool error, splitting by
/// whether the caller is at fault. Transient or environmental variants -
/// offline, rate limited, an expired connection or a still-pending sign-in,
/// plus an unexpected upstream answer, a filesystem or credential-store
/// failure and a rewritten repository history that re-baselines on its own -
/// are never the caller's mistake, so they map to the internal/server error
/// class rather than `invalid_params`; the message (already actionable
/// product copy, see `crystalline_remote::error`) is carried verbatim
/// either way, except for a failure of this server's own files (`Io`,
/// `State`), whose text names a server path: that one answers the fixed
/// sentence with the id to report and logs the text. Genuine input problems - collaboration turned off, no
/// connection yet, an unreachable repository, a repository or subpath with
/// no domain, unresolved conflicts blocking a share, a forge that does not
/// stack proposals, a teaching refusal (`Refused`: a proposal number that
/// names no open layer, a chain that has to be pulled or withdrawn first) or
/// a proposal or conflict path that does not exist - stay
/// `invalid_params`-shaped. A refusal in particular must never land in the
/// server-error class: its whole content is the way out of the situation the
/// caller put themselves in, and an "internal error" verdict in front of it
/// tells the caller the opposite of what the message says. The two
/// organization-policy refusals sit in that same class for the same reason:
/// nothing is broken here, and the message names the page that clears it.
/// A GitHub App that is not installed on the repository joins them for the
/// same reason (its message is the install url), while an endpoint the
/// GitHub server does not offer is the server's state, not the caller's.
/// This match is exhaustive over `RemoteError` so a new variant must be
/// classified here rather than silently defaulting.
fn remote_to_error(e: RemoteError) -> ErrorData {
    let message = e.to_string();
    match e {
        RemoteError::Offline { .. }
        | RemoteError::RateLimited { .. }
        | RemoteError::AuthExpired { .. }
        | RemoteError::AuthPending
        | RemoteError::Api { .. }
        | RemoteError::WorkingTree { .. }
        | RemoteError::Credential { .. }
        | RemoteError::ServerCredential { .. }
        | RemoteError::AppCredential(_)
        | RemoteError::EndpointMissing { .. }
        | RemoteError::VaultUnavailable
        | RemoteError::VaultKeyMismatch { .. }
        | RemoteError::BaseUnavailable => ErrorData::internal_error(message, None),
        // This server's own files (a state file, a disk error): the text
        // names a server path, so it goes to the log only.
        RemoteError::Io(_) | RemoteError::State(_) => internal_tool_error(&e, None),
        RemoteError::NotEnabled
        | RemoteError::NotConnected
        | RemoteError::RepoNotFound { .. }
        | RemoteError::NotADomain { .. }
        | RemoteError::ConflictsPending { .. }
        | RemoteError::ProposalNotFound { .. }
        | RemoteError::NoWithdrawTarget { .. }
        | RemoteError::StacksUnsupported
        | RemoteError::NotFastForward { .. }
        | RemoteError::BranchProtected { .. }
        | RemoteError::Refused(_)
        | RemoteError::SsoAuthorizationRequired { .. }
        | RemoteError::OauthAppRestricted { .. }
        | RemoteError::AppNotInstalled { .. }
        | RemoteError::UserNotFound { .. }
        | RemoteError::ConflictNotFound { .. } => ErrorData::invalid_params(message, None),
    }
}

/// The domain an agent tool call names, for its log line: `domain`, or the
/// `domains` list joined with commas when there is no `domain` (`reflect`,
/// `evolve_engrams`), or nothing.
fn logged_domain(args: Option<&serde_json::Map<String, Value>>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    if let Some(domain) = args.get("domain").and_then(Value::as_str) {
        return domain.to_string();
    }
    args.get("domains")
        .and_then(Value::as_array)
        .map(|domains| {
            domains
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use rmcp::model::ErrorCode;

    use super::*;

    /// A log a test reads back: every line the scoped subscriber wrote.
    #[derive(Clone, Default)]
    struct Written(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Written {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Written {
        /// Installs a scoped subscriber that writes here, for this thread.
        fn capture() -> (Written, tracing::subscriber::DefaultGuard) {
            let written = Written::default();
            let sink = written.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || sink.clone())
                .finish();
            (written, tracing::subscriber::set_default(subscriber))
        }

        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    /// The metric and the count of a person's actions ask the same function
    /// whether a call failed. A question back is no error, and not finished.
    #[test]
    fn usage_takes_a_finished_call_for_done_and_no_other() {
        use rmcp::model::{CallToolResponse, CallToolResult, InputRequiredResult};

        let text = || vec![ContentBlock::text("text")];
        let answered = Ok(CallToolResponse::Complete(CallToolResult::success(text())));
        assert_eq!(tool_error(&answered), None);
        assert!(is_done(&answered));
        let failed = Ok(CallToolResponse::Complete(CallToolResult::error(text())));
        assert_eq!(tool_error(&failed), Some(ToolError::Result));
        assert!(!is_done(&failed));
        let refused = Err(ErrorData::invalid_params("no", None));
        assert_eq!(tool_error(&refused), Some(ToolError::Code(-32602)));
        assert!(!is_done(&refused));
        let question = Ok(CallToolResponse::InputRequired(
            InputRequiredResult::from_request_state("state"),
        ));
        assert_eq!(tool_error(&question), None);
        assert!(!is_done(&question));
    }

    /// The call a failure line names, as an HTTP request by `ada` gives it.
    fn ada_writes_into_eng() -> ToolCall {
        ToolCall {
            tool: "write_engram".to_string(),
            domain: "eng".to_string(),
            account: Some("ada".to_string()),
            client: Some("claude-code/2.1".to_string()),
            request_id: "3f9a1c0b7d2e4a58".to_string(),
            rpc_id: "7".to_string(),
        }
    }

    /// A failure on the server's side inside a tool call is one ERROR line
    /// with the tool, its domain, who called and the whole cause, path
    /// included; the caller reads the sentence with the request id, and no
    /// path.
    #[tokio::test]
    async fn an_internal_tool_error_is_logged_with_tool_domain_account_and_hides_the_path() {
        let (written, _guard) = Written::capture();
        let error = TOOL_CALL
            .scope(Arc::new(ada_writes_into_eng()), async {
                to_error(EngineError::Io {
                    path: "/srv/crystalline/eng/notes/a.md".to_string(),
                    source: std::io::Error::other("disk full"),
                })
            })
            .await;
        assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
        assert_eq!(
            error.message,
            "Something went wrong on the server. Report this request id to your \
             administrator: 3f9a1c0b7d2e4a58-7."
        );
        assert!(!error.message.contains("/srv"), "{}", error.message);
        let log = written.text();
        let line = log
            .lines()
            .find(|line| line.contains("tool failed"))
            .unwrap_or_else(|| panic!("no failure line: {log}"));
        assert!(line.contains("ERROR"), "{line}");
        for field in [
            "tool=\"write_engram\"",
            "domain=\"eng\"",
            "account=\"ada\"",
            "client=\"claude-code/2.1\"",
            "request_id=\"3f9a1c0b7d2e4a58\"",
            "rpc_id=\"7\"",
            "reported_id=\"3f9a1c0b7d2e4a58-7\"",
            "/srv/crystalline/eng/notes/a.md",
            "disk full",
        ] {
            assert!(line.contains(field), "{field} in {line}");
        }
    }

    /// A tool call that panics is logged with the tool, its domain, who
    /// called and what the panic said; the caller reads the sentence with
    /// the request id.
    #[tokio::test]
    async fn a_panicking_tool_call_names_the_tool() {
        let (written, _guard) = Written::capture();
        let stopped = tokio::spawn(async { panic!("the index went away") })
            .await
            .unwrap_err();
        let error = tool_stopped(stopped, &ada_writes_into_eng());
        assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
        assert!(
            error.message.contains("3f9a1c0b7d2e4a58-7."),
            "{}",
            error.message
        );
        let log = written.text();
        let line = log
            .lines()
            .find(|line| line.contains("a tool call stopped unexpectedly"))
            .unwrap_or_else(|| panic!("no failure line: {log}"));
        assert!(line.contains("ERROR"), "{line}");
        for field in [
            "tool=\"write_engram\"",
            "domain=\"eng\"",
            "account=\"ada\"",
            "request_id=\"3f9a1c0b7d2e4a58\"",
            "reported_id=\"3f9a1c0b7d2e4a58-7\"",
            "the index went away",
        ] {
            assert!(line.contains(field), "{field} in {line}");
        }
    }

    /// The agent tool-call log names the one `domain`, or the `domains` list
    /// of `reflect` and `evolve_engrams` when there is no `domain`.
    #[test]
    fn the_agent_call_log_names_domains_when_there_is_no_domain() {
        let args = |v: Value| v.as_object().cloned().unwrap();
        assert_eq!(
            logged_domain(Some(&args(serde_json::json!({"domain": "a"})))),
            "a"
        );
        assert_eq!(
            logged_domain(Some(&args(serde_json::json!({"domains": ["a", "b"]})))),
            "a,b"
        );
        assert_eq!(logged_domain(Some(&args(serde_json::json!({})))), "");
        assert_eq!(logged_domain(None), "");
    }

    /// A caller of `scope` with `account` and `client` as a door resolves
    /// them.
    fn caller_of(scope: Scope, account: Option<&str>, client: Option<&str>) -> Caller {
        Caller {
            run_loop: None,
            scope,
            account: account.map(str::to_string),
            client: client.map(str::to_string),
            holder: None,
            base: crate::web_url::WebBase::Unresolved,
        }
    }

    /// An agent of the loops writes as `<client> for agent:<name>` (on disk
    /// `<client>-for-agent:<name>`, once the engine folds the spaces), from its
    /// scope whatever `account` says, and a client cannot write that shape
    /// for a person: the join word goes from the client half, and no person
    /// may hold a login that starts with `agent:`.
    #[test]
    fn an_agent_writes_under_its_key() {
        let agent = Scope::Agent {
            name: "nightly".to_string(),
            loops: crate::rest::AgentLoops::Both,
            token_id: 1,
            token_expires_at: "2099-01-01T00:00:00Z".to_string(),
        };
        assert_eq!(
            caller_of(agent.clone(), None, Some("claude-code/2.0")).actor(),
            Some("claude-code/2.0 for agent:nightly".to_string())
        );
        assert_eq!(
            caller_of(agent.clone(), Some("nightly"), None).actor(),
            Some("agent for agent:nightly".to_string())
        );
        let person = Scope::User {
            account: "nightly".to_string(),
            admin: false,
        };
        assert_eq!(
            caller_of(person.clone(), Some("nightly"), Some("claude-code/2.0")).actor(),
            Some("claude-code/2.0 for nightly".to_string())
        );
        // A client naming itself the agent's shape still writes as the person.
        let forged = caller_of(person, Some("ada"), Some("x for agent:nightly")).actor();
        assert_eq!(forged, Some("x-agent:nightly for ada".to_string()));
        assert!(
            crystalline_identity::auth_store::normalize_new_account_name("agent:nightly").is_err()
        );
    }

    /// What a write records reads back as the client and the account it was
    /// for, in both spellings it is stored in: a thread entry's and
    /// `generated.by`'s. Where it cannot, it reads as nothing, and never as
    /// somebody else.
    #[test]
    fn a_composed_actor_reads_back_as_who_it_was_for() {
        use crystalline_engine::agent_name::{AgentName, WorksFor};

        let stored = |account: Option<&str>, client: &str| {
            let actor = compose_actor(account, Some(client)).unwrap();
            [
                crystalline_core::threads::sanitize_name(&actor),
                sanitize_actor(&actor),
            ]
        };
        let long = format!("{}/2.0", "long-client-".repeat(20));
        for (account, client, name) in [
            ("ada", "claude-code/2.0", "claude-code"),
            ("ada", "Some Client (beta)/2.0", "Some-Client"),
            ("ada", "tool for bob/1.0", "tool-bob"),
            ("bob-for-ada", "claude-code/2.0", "claude-code"),
            ("ada@corp.example", "claude-code/2.0", "claude-code"),
        ] {
            for text in stored(Some(account), client) {
                let read = AgentName::parse(&text).unwrap();
                assert_eq!(read.works_for, WorksFor::Login(account), "{text}");
                assert!(read.client.starts_with(name), "{text}: {read:?}");
                assert!(!read.client.contains('/'), "{text}: {read:?}");
            }
        }
        for text in stored(Some("agent:nightly"), "claude-code/2.0") {
            assert_eq!(
                AgentName::parse(&text).unwrap().works_for,
                WorksFor::Itself("nightly"),
                "{text}"
            );
        }
        for text in stored(None, "claude-code/2.0") {
            assert_eq!(
                AgentName::parse(&text).unwrap().display(None),
                "claude-code"
            );
        }
        // Cut to the longest name there is: the account is whole, and the
        // spelling with hyphens could be one long login.
        let [thread, by] = stored(Some("ada"), &long);
        assert_eq!(by.chars().count(), ACTOR_MAX_CHARS);
        assert_eq!(
            AgentName::parse(&thread).unwrap().works_for,
            WorksFor::Login("ada")
        );
        assert_eq!(AgentName::parse(&by), None);
        // A login that leaves no room for a client stands alone.
        let login = format!("{}-for-ada", "x".repeat(ACTOR_MAX_CHARS - 10));
        for text in stored(Some(&login), "claude-code/2.0") {
            assert_eq!(AgentName::parse(&text), None, "{text}");
        }
        // A colon a thread entry replaced can look like a second join.
        let [thread, _] = stored(Some("ada"), "x:for:bob");
        assert_eq!(thread, "x for bob for ada");
        assert_eq!(AgentName::parse(&thread), None);
    }

    /// A headless run may split, so both files of a split are noted for the
    /// run's pull request: the source it edited and the engram it created.
    #[test]
    fn a_split_receipt_notes_the_source_and_the_new_engram() {
        let receipt = json!({
            "domain": "eng",
            "source": { "permalink": "big", "path": "notes/big.md", "title": "Big" },
            "new": { "permalink": "part", "path": "notes/part.md", "title": "Part" },
            "moved_observations": [3],
            "moved_sections": [],
        });
        let noted = written_paths(&receipt);
        assert_eq!(
            noted,
            std::collections::BTreeMap::from([(
                "eng".to_string(),
                vec!["notes/big.md".to_string(), "notes/part.md".to_string()]
            )])
        );
    }

    /// A skill rename moves its files and a skill delete removes them, so a
    /// headless run's pull request carries every one of those paths too.
    #[test]
    fn written_paths_notes_moved_and_cascaded_skill_files() {
        let receipt = json!({
            "domain": "d",
            "path": "agent-skills/n.md",
            "skill_files_deleted": [{ "path": "assets/skills/n/a.sh" }],
            "skill_files_moved": [{ "from": "assets/skills/o/b.sh", "to": "assets/skills/n/b.sh" }],
        });
        let noted = written_paths(&receipt);
        assert_eq!(
            noted,
            std::collections::BTreeMap::from([(
                "d".to_string(),
                vec![
                    "agent-skills/n.md".to_string(),
                    "assets/skills/n/a.sh".to_string(),
                    "assets/skills/o/b.sh".to_string(),
                    "assets/skills/n/b.sh".to_string(),
                ]
            )])
        );
    }

    /// A move into another domain carries files: each written one is noted
    /// in the destination, each removed one in the source, so a headless
    /// run's pull request carries both.
    #[test]
    fn written_paths_notes_the_files_a_move_carried() {
        let receipt = json!({
            "from": { "domain": "a", "path": "agent-skills/n.md" },
            "to": { "domain": "b", "path": "agent-skills/n.md" },
            "files_carried": [
                {
                    "from": { "domain": "a", "path": "assets/skills/n/run.sh" },
                    "to": { "domain": "b", "path": "assets/skills/n/run.sh" },
                    "written": true,
                    "removed": true,
                },
                {
                    "from": { "domain": "a", "path": "assets/shared.png" },
                    "to": { "domain": "b", "path": "assets/shared.png" },
                    "written": true,
                    "removed": false,
                },
            ],
        });
        let noted = written_paths(&receipt);
        assert_eq!(
            noted,
            std::collections::BTreeMap::from([
                (
                    "a".to_string(),
                    vec![
                        "agent-skills/n.md".to_string(),
                        "assets/skills/n/run.sh".to_string(),
                    ]
                ),
                (
                    "b".to_string(),
                    vec![
                        "agent-skills/n.md".to_string(),
                        "assets/skills/n/run.sh".to_string(),
                        "assets/shared.png".to_string(),
                    ]
                ),
            ])
        );
    }

    /// The configure tool description is what a client searches to find the
    /// domain policy keys, so every `policy_registry` key must appear in it.
    #[test]
    fn configure_tool_description_names_every_policy_key() {
        let tool = McpServer::tool_router()
            .get("configure")
            .cloned()
            .expect("configure is registered");
        let description = tool.description.as_deref().unwrap_or_default().to_string();
        for spec in crystalline_core::policy_registry() {
            assert!(
                description.contains(spec.key),
                "configure's tool description does not name the policy key `{}`",
                spec.key
            );
        }
    }

    /// reflect refuses what it does not take, so the keys it takes must be
    /// exactly what its schema offers, plus the one flag kept out of it: a
    /// renamed or skipped field would otherwise refuse a valid argument.
    #[test]
    fn reflect_takes_exactly_the_keys_its_schema_offers() {
        let schema = serde_json::to_value(rmcp::schemars::schema_for!(ReflectParams)).unwrap();
        let mut offered: Vec<String> = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        offered.push("skip_unavailable".to_string());
        offered.sort();
        let mut taken = super::reflect_keys();
        taken.sort();
        assert_eq!(taken, offered);
    }

    /// A routed file read the server refused (a Reflection served by another
    /// instance, a right too low) is an input error with the server's words;
    /// a server out of reach is a server-side error.
    #[test]
    fn a_routed_file_refusal_is_an_input_error_in_the_servers_words() {
        use crate::route::RouteError;
        use crystalline_remote::RemoteFailure;
        let hosted = "this domain's Reflection is served by alpha; move it with crystalline serve --take-over";
        let refused = routed_file_error(RouteError::Source {
            source: "acme".into(),
            domain: "open".into(),
            failure: RemoteFailure::Refused(hosted.into()),
        });
        assert_eq!(refused.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(refused.message, hosted);
        let invalid = routed_file_error(RouteError::Source {
            source: "acme".into(),
            domain: "open".into(),
            failure: RemoteFailure::Invalid("no such file".into()),
        });
        assert_eq!(invalid.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(invalid.message, "no such file");
        let ours = routed_file_error(RouteError::Refused("too old".into()));
        assert_eq!(ours.code, ErrorCode::INVALID_PARAMS);
        let down = routed_file_error(RouteError::Source {
            source: "acme".into(),
            domain: "open".into(),
            failure: RemoteFailure::Unreachable {
                source: "acme".into(),
                url: "https://acme.test".into(),
                detail: "nothing accepts connections at that address".into(),
            },
        });
        assert_eq!(down.code, ErrorCode::INTERNAL_ERROR);
    }

    /// Every spelling `discard_changes` and `resolve_conflict` accept for the
    /// MANIFEST is caught, and an engram beside it is not.
    #[test]
    fn every_spelling_of_the_manifest_path_is_caught() {
        for raw in [
            "MANIFEST.md",
            "MANIFEST",
            "./MANIFEST.md",
            "/MANIFEST.md",
            " MANIFEST.md ",
            "manifest.md",
            "notes/../MANIFEST.md",
            ".\\MANIFEST.md",
        ] {
            assert!(names_manifest_path(raw), "{raw}");
        }
        for raw in ["notes/MANIFEST.md", "MANIFEST.md.bak", "notes/a.md", ""] {
            assert!(!names_manifest_path(raw), "{raw}");
        }
    }

    /// A policy key only an instance admin may change is refused to anyone
    /// else, set or unset; an owner key passes. No such key exists yet, so
    /// the registry here is a stand-in.
    #[test]
    fn an_admin_policy_key_is_refused_to_a_caller_who_is_not_an_admin() {
        let registry = [
            crystalline_core::PolicyKey {
                key: "guarded",
                kind: crystalline_core::PolicyKind::Choice,
                values: &["on", "off"],
                default: "off",
                meaning: "A stand-in key only an admin changes.",
                changed_by: crystalline_core::PolicyRole::Admin,
            },
            crystalline_core::PolicyKey {
                key: "sharing",
                kind: crystalline_core::PolicyKind::Choice,
                values: &["proposal", "direct"],
                default: "proposal",
                meaning: "A stand-in manager key.",
                changed_by: crystalline_core::PolicyRole::Manager,
            },
        ];
        let keys = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(
            admin_policy_refusal(&keys(&["sharing", "guarded"]), &registry, false).as_deref(),
            Some("only an instance admin may change `guarded`")
        );
        assert_eq!(
            admin_policy_refusal(&keys(&["guarded"]), &registry, true),
            None,
            "an admin may"
        );
        assert_eq!(
            admin_policy_refusal(&keys(&["sharing", "rules.E007"]), &registry, false),
            None,
            "an owner key and a rule override are the engine's to gate"
        );
    }

    /// A client name past [`AGENT_LABEL_CLIENT_CHARS`] is cut, and the cut
    /// carries a trailing `...` so it reads as a cut rather than as the
    /// whole of what the client reported. A name at or under the cap is
    /// untouched.
    #[test]
    fn display_client_marks_a_cut_name_as_cut() {
        let long = "x".repeat(AGENT_LABEL_CLIENT_CHARS + 10);
        let shown = display_client(&long).expect("a name of legible characters");
        assert!(
            shown.ends_with("..."),
            "a truncated name must say so: {shown}"
        );
        assert_eq!(
            shown.chars().count(),
            AGENT_LABEL_CLIENT_CHARS + 3,
            "the cap's characters plus the three that mark the cut: {shown}"
        );

        let exact = "y".repeat(AGENT_LABEL_CLIENT_CHARS);
        let shown = display_client(&exact).expect("a name of legible characters");
        assert_eq!(
            shown, exact,
            "a name at the cap exactly is not truncated and carries no mark"
        );
    }

    /// **Ruling M2.** On the tier where MCP authentication is off, nobody is
    /// authenticated and nothing is filed under a name - so however the client
    /// names itself, it gets no chip in anybody's strip.
    ///
    /// The half a caller chooses may only ever FOLLOW an account the server
    /// resolved. Letting it lead would put a name of the caller's choosing
    /// beside a person's own name in their own document, which is the one
    /// thing a participant strip must not be able to say.
    #[test]
    fn an_unauthenticated_caller_gets_no_chip_however_it_names_itself() {
        // What `peer_for` resolves on that tier: no gate identity at all,
        // and no draft identity either.
        let nobody = presence_identity(None, &Scope::Anonymous);
        assert!(nobody.is_none(), "the open tier holds nobody in particular");
        assert!(
            presence_label(nobody, display_client("Grace Hopper")).is_none(),
            "so there is nobody to put in the strip"
        );
        // An account is what earns one, and the harness then follows it.
        let peer = presence_label(
            presence_identity(Some("ada".to_string()), &Scope::Anonymous),
            display_client("claude-code/2.0"),
        )
        .expect("an authenticated caller is a peer");
        assert_eq!(peer.account, "ada");
        assert_eq!(peer.label, "ada (agent: claude-code/2.0)");
        let bare = presence_label(
            presence_identity(Some("ada".to_string()), &Scope::Anonymous),
            None,
        )
        .expect("an account is enough");
        assert_eq!(bare.label, "ada (agent)");
    }

    /// **A local agent is "you" in the strip, never the owner's filing name.**
    ///
    /// A stdio session has no gate to resolve an account, so the identity it
    /// acts with is the machine owner's - the name that session's drafts are
    /// filed under. Drawn as it stands, the only person who can be reading
    /// that strip is told somebody called `owner` is in their document, which
    /// is themselves. The word for that is "you", and the harness still
    /// follows it so two agents of one person are told apart.
    ///
    /// **The substitution is made where the two sources are still apart.** An
    /// account the gate resolved that happens to be named `owner` is a remote
    /// person like anybody else and keeps their own name; only the local
    /// session with no gate at all is you.
    #[test]
    fn a_local_sessions_agent_is_you_in_the_owners_own_strip() {
        let peer = presence_label(
            presence_identity(None, &Scope::Unrestricted),
            display_client("claude-code/2.0"),
        )
        .expect("a local session acts as somebody");
        assert_eq!(peer.label, "you (agent: claude-code/2.0)");
        assert_eq!(
            peer.account,
            crate::engine::OWNER_IDENTITY_NAME,
            "while presence stays keyed by the identity the work is filed under"
        );
        let bare = presence_label(presence_identity(None, &Scope::Unrestricted), None)
            .expect("an identity is enough");
        assert_eq!(bare.label, "you (agent)");

        let remote = presence_label(
            presence_identity(
                Some(crate::engine::OWNER_IDENTITY_NAME.to_string()),
                &Scope::Anonymous,
            ),
            None,
        )
        .expect("an authenticated account is a peer");
        assert_eq!(
            remote.label,
            format!("{} (agent)", crate::engine::OWNER_IDENTITY_NAME),
            "an account the gate resolved is never you, whatever it is called"
        );
    }

    /// A join a server object opened ends when THAT OBJECT ends - and only
    /// when the object is what holds it.
    ///
    /// The pin under ruling I1's first half: a stdio process and a legacy MCP
    /// session are each one `McpServer` for their whole life, so the object
    /// going away is the holder ending. Nothing else is ended by it: the same
    /// account's browser session is a different holder with a key of its own,
    /// which is what keeps an agent's ending out of a person's window.
    #[test]
    fn a_server_objects_joins_end_with_it_when_it_is_the_holder() {
        let registry = Arc::new(crate::join::Joins::default());
        let agents = crate::join::Join {
            account: "bob".to_string(),
            holder: crate::join::Holder::McpSession("session-1".to_string()),
            domain: "team".to_string(),
            path: "fresh.md".to_string(),
            owner: "alice".to_string(),
            expires_at: None,
        };
        let browsers = crate::join::Join {
            holder: crate::join::Holder::Browser("csrf-bob".to_string()),
            ..agents.clone()
        };
        let agent_key = registry.open(agents.clone()).unwrap();
        let browser_key = registry.open(browsers).unwrap();
        assert_ne!(agent_key, browser_key, "two holders, two keys");

        let session = SessionJoins::new(registry.clone());
        session.remember(&agents, agent_key.clone());
        session.remember(&agents, agent_key.clone());
        assert_eq!(session.lock().len(), 1, "one key, however often remembered");

        drop(session);
        assert_eq!(
            registry.get(&agent_key, "bob"),
            None,
            "the session ended, so its join did"
        );
        assert!(
            registry.get(&browser_key, "bob").is_some(),
            "and the person's browser is still inside the draft it joined"
        );
        assert!(registry.holds(
            "bob",
            &crate::join::Holder::Browser("csrf-bob".to_string()),
            "team",
            "alice",
            "fresh.md"
        ));
    }

    /// A stateless peer's join is not ended by the request that opened it.
    ///
    /// The pin under ruling I1's second half. On the streamable-HTTP transport
    /// a modern-era peer gets a fresh server object per POST, so this object's
    /// `Drop` runs at the end of the very call that presented the link.
    /// Nothing is remembered for a token identity, so nothing is ended, and
    /// the registry is where the next request finds the join.
    #[test]
    fn a_stateless_peers_join_is_not_ended_by_the_request_that_opened_it() {
        let registry = Arc::new(crate::join::Joins::default());
        let join = crate::join::Join {
            account: "bob".to_string(),
            holder: crate::join::Holder::Token("bob".to_string()),
            domain: "team".to_string(),
            path: "fresh.md".to_string(),
            owner: "alice".to_string(),
            expires_at: None,
        };
        let key = registry.open(join.clone()).unwrap();

        // The POST that presented the link.
        let first = SessionJoins::new(registry.clone());
        first.remember(&join, key.clone());
        assert!(
            first.lock().is_empty(),
            "a token identity's join is not this object's to end"
        );
        drop(first);
        assert!(
            registry.get(&key, "bob").is_some(),
            "so the join outlives the request that opened it"
        );

        // The next POST, a different object, finds it in the registry.
        let second = SessionJoins::new(registry.clone());
        assert_eq!(
            registry.held_by(
                "bob",
                &crate::join::Holder::Token("bob".to_string()),
                "team"
            ),
            vec![join],
            "which is where a stateless peer's second request looks"
        );
        drop(second);
    }

    /// A join another holder is holding is not this object's, whatever account
    /// it belongs to.
    ///
    /// Said from the browser's side: bob's browser is inside alice's draft, so
    /// the registry holds a join for his account - and bob's agent, which
    /// authenticates as bob, opened nothing and is therefore inside nothing.
    #[test]
    fn another_holders_join_is_not_this_objects() {
        let registry = Arc::new(crate::join::Joins::default());
        let browser = crate::join::Holder::Browser("csrf-bob".to_string());
        let browser_key = registry
            .open(crate::join::Join {
                account: "bob".to_string(),
                holder: browser.clone(),
                domain: "team".to_string(),
                path: "fresh.md".to_string(),
                owner: "alice".to_string(),
                expires_at: None,
            })
            .unwrap();
        let agent = SessionJoins::new(registry.clone());
        assert!(
            registry
                .held_by(
                    "bob",
                    &crate::join::Holder::Token("bob".to_string()),
                    "team"
                )
                .is_empty(),
            "the agent's holder opened nothing, so it is inside nothing"
        );
        assert!(
            registry.holds("bob", &browser, "team", "alice", "fresh.md"),
            "while the window that joined it is inside it"
        );
        drop(agent);
        assert!(
            registry.get(&browser_key, "bob").is_some(),
            "and an agent ending leaves a join it never opened alone"
        );
    }

    /// **The join is the server's word, at any position and any multiplicity.**
    ///
    /// The rule this pins is structural: whatever a client calls itself, the
    /// half that reaches the composition cannot contain `-for-`, so the shape
    /// `<client>-for-<account>` on disk can only have been written by a server
    /// that resolved an account. The `x-for-for-ada` case is the one a textual
    /// deletion gets wrong - one non-overlapping pass consumes the first join
    /// and re-joins its neighbours into a second one.
    #[test]
    fn no_client_name_survives_carrying_the_join() {
        for (client, expected) in [
            // The straightforward attempt, and the layered one.
            ("x-for-ada", "x-ada"),
            ("x-for-for-ada", "x-ada"),
            ("x-for-for-for-ada", "x-ada"),
            // Case is not a hiding place, even though the server's own join is
            // always lowercase.
            ("x-FOR-ada", "x-ada"),
            ("x-For-ada", "x-ada"),
            // The join at either end is not a join, and goes all the same.
            ("for-ada", "ada"),
            ("x-for", "x"),
            // Empty runs collapse with the words that made them, so a doubled
            // separator cannot smuggle one back in either.
            ("x-for--ada", "x-ada"),
            ("x--for--ada", "x-ada"),
            // A name that is nothing but the word leaves nothing, which
            // `compose_actor` reads as no client at all.
            ("for", ""),
            ("for-for", ""),
            // `for` inside a word is a word, not the join, and is untouched.
            ("waiting-forever/1.0", "waiting-forever/1.0"),
            ("xfor-ada", "xfor-ada"),
            ("x-fora-ada", "x-fora-ada"),
            // The ordinary case pays nothing.
            ("claude-code/2.0", "claude-code/2.0"),
        ] {
            let stripped = without_the_join(client);
            assert_eq!(stripped, expected, "stripping {client}");
            assert!(
                !stripped.contains("-for-"),
                "no client half may carry the join: {client} -> {stripped}"
            );
        }
    }

    /// One `inputResponses` map holding `value` under the `confirm` key.
    fn responses(value: Value) -> Option<rmcp::model::InputResponses> {
        let mut map = rmcp::model::InputResponses::new();
        map.insert(CONFIRM_KEY.to_string(), value);
        Some(map)
    }

    /// The removal question, byte for byte, for every kind and every count.
    ///
    /// These are the sentences a person reads before a removal, and a client
    /// may show only the first line of them, so the action and its object come
    /// first and the meaning of the two buttons closes every one.
    #[test]
    fn the_removal_question_reads_the_same_for_every_kind_and_count() {
        let question = |kind: &str, engrams: Value, unknown: bool| {
            remove_domain_question(&json!({
                "domain": "kb",
                "kind": kind,
                "engrams": engrams,
                "engrams_unknown": unknown,
                "drafts": [],
                "drafts_unknown": false,
                "files_kept": kind != "virtual",
            }))
        };
        let cases = [
            (
                "file",
                json!(4),
                false,
                "Remove the domain 'kb' (4 engrams) from Crystalline? Its files stay on disk. \
                 Adding the folder again brings them back. Accept removes it. Decline keeps \
                 everything.",
            ),
            (
                "file",
                json!(1),
                false,
                "Remove the domain 'kb' (1 engram) from Crystalline? Its files stay on disk. \
                 Adding the folder again brings them back. Accept removes it. Decline keeps \
                 everything.",
            ),
            (
                "file",
                Value::Null,
                false,
                "Remove the domain 'kb' from Crystalline? Its files stay on disk. Adding the \
                 folder again brings them back. Accept removes it. Decline keeps everything.",
            ),
            (
                "file",
                json!(0),
                false,
                "Remove the domain 'kb' from Crystalline? Its files stay on disk. Adding the \
                 folder again brings them back. Accept removes it. Decline keeps everything.",
            ),
            (
                "file",
                Value::Null,
                true,
                "Remove the domain 'kb' (engram count unknown) from Crystalline? Its files stay \
                 on disk. Adding the folder again brings them back. Accept removes it. Decline \
                 keeps everything.",
            ),
            (
                "team",
                json!(3),
                false,
                "Remove the team domain 'kb' (3 engrams) from this machine? The local folder and \
                 the GitHub repository stay as they are. To use it again, add it with the \
                 repository. Accept removes it. Decline keeps everything.",
            ),
            (
                "team",
                Value::Null,
                true,
                "Remove the team domain 'kb' (engram count unknown) from this machine? The local \
                 folder and the GitHub repository stay as they are. To use it again, add it with \
                 the repository. Accept removes it. Decline keeps everything.",
            ),
            (
                "virtual",
                json!(2),
                false,
                "Delete the domain 'kb' and its 2 engrams? They live only in the database, so \
                 this cannot be undone. Accept deletes it. Decline keeps everything.",
            ),
            (
                "virtual",
                json!(1),
                false,
                "Delete the domain 'kb' and its 1 engram? It lives only in the database, so \
                 this cannot be undone. Accept deletes it. Decline keeps everything.",
            ),
            (
                "virtual",
                Value::Null,
                false,
                "Delete the domain 'kb' and its engrams? They live only in the database, so this \
                 cannot be undone. Accept deletes it. Decline keeps everything.",
            ),
            (
                "virtual",
                Value::Null,
                true,
                "Delete the domain 'kb' and its engrams (engram count unknown)? They live only in \
                 the database, so this cannot be undone. Accept deletes it. Decline keeps \
                 everything.",
            ),
        ];
        for (kind, engrams, unknown, expected) in cases {
            assert_eq!(
                question(kind, engrams.clone(), unknown),
                expected,
                "{kind} with {engrams} (unknown: {unknown})"
            );
        }
    }

    /// Private drafts are the half of a removal nobody can get back, so the
    /// question names them per actor, and says so when it could not read them.
    #[test]
    fn the_removal_question_names_the_private_drafts_it_would_end() {
        let with = remove_domain_question(&json!({
            "domain": "kb",
            "kind": "file",
            "engrams": 4,
            "drafts": [
                { "actor": "alice", "entries": 2 },
                { "actor": "bob", "entries": 1 },
            ],
            "drafts_unknown": false,
            "files_kept": true,
        }));
        assert_eq!(
            with,
            "Remove the domain 'kb' (4 engrams) from Crystalline? Its files stay on disk. Adding \
             the folder again brings them back. It also ends 3 private drafts (alice 2, bob 1). \
             They cannot be brought back. Accept removes it. Decline keeps everything."
        );

        let unknown = remove_domain_question(&json!({
            "domain": "kb",
            "kind": "virtual",
            "engrams": 2,
            "drafts": [],
            "drafts_unknown": true,
            "files_kept": false,
        }));
        assert_eq!(
            unknown,
            "Delete the domain 'kb' and its 2 engrams? They live only in the database, so this \
             cannot be undone. Whether anyone has private drafts here could not be read. Accept \
             deletes it. Decline keeps everything."
        );
    }

    /// The box is checked before anybody touches it, and its words say what
    /// Accept does with it: a client that honours `default` shows it ticked,
    /// so Accept alone goes ahead.
    #[test]
    fn the_confirm_question_checks_the_box_by_default() {
        let asked = serde_json::to_value(confirm_question("Go?".to_string())).unwrap();
        let schema = &asked["inputRequests"][CONFIRM_KEY]["params"]["requestedSchema"];
        assert_eq!(
            schema["properties"][CONFIRM_KEY],
            json!({
                "type": "boolean",
                "title": "Yes, go ahead",
                "description": "Leave this checked and choose Accept to go ahead.",
                "default": true,
            }),
            "{asked}"
        );
        assert_eq!(schema["required"], json!([CONFIRM_KEY]), "{asked}");
        assert_eq!(
            asked["inputRequests"][CONFIRM_KEY]["params"]["message"],
            json!("Go?"),
            "{asked}"
        );
    }

    /// An accept is a yes unless it says no: the box starts checked, so a
    /// client that sends the accept without the property it never changed has
    /// said yes. An accept carrying anything but `true` under the key, a
    /// decline, a cancel and every shape that is not an accept are no.
    #[test]
    fn confirmed_reads_an_accept_without_the_property_as_yes() {
        let yes = [
            json!({ "action": "accept", "content": { "confirm": true } }),
            // The property left out, which a client that honours the default
            // and sends only what changed does.
            json!({ "action": "accept" }),
            json!({ "action": "accept", "content": {} }),
            json!({ "action": "accept", "content": null }),
            json!({ "action": "accept", "content": { "confirmed": false } }),
        ];
        for value in yes {
            assert_eq!(
                confirmed(&responses(value.clone())),
                Some(true),
                "an accept that does not say no confirms: {value}"
            );
        }

        let no = [
            // An accept that carries the property and does not say true.
            json!({ "action": "accept", "content": { "confirm": false } }),
            json!({ "action": "accept", "content": { "confirm": null } }),
            json!({ "action": "accept", "content": { "confirm": "true" } }),
            json!({ "action": "accept", "content": { "confirm": 1 } }),
            // The two refusals the specification names.
            json!({ "action": "decline" }),
            json!({ "action": "cancel", "content": { "confirm": true } }),
            // An action a later revision might add, which we have never heard
            // of and therefore must not read as consent.
            json!({ "action": "deferred", "content": { "confirm": true } }),
            // Shapes that are not an `ElicitResult` at all.
            json!({ "content": { "confirm": true } }),
            json!({ "action": null, "content": { "confirm": true } }),
            json!({ "action": ["accept"], "content": { "confirm": true } }),
            json!("accept"),
            json!(true),
            json!(null),
            json!([{ "action": "accept", "content": { "confirm": true } }]),
        ];
        for value in no {
            assert_eq!(
                confirmed(&responses(value.clone())),
                Some(false),
                "this answer is a no: {value}"
            );
        }

        // Round one: no answer at all, or an answer to some other question.
        assert_eq!(confirmed(&None), None, "no responses is round one");
        assert_eq!(
            confirmed(&Some(rmcp::model::InputResponses::new())),
            None,
            "an empty map is round one"
        );
        let mut elsewhere = rmcp::model::InputResponses::new();
        elsewhere.insert(
            "something_else".to_string(),
            json!({ "action": "accept", "content": { "confirm": true } }),
        );
        assert_eq!(
            confirmed(&Some(elsewhere)),
            None,
            "a yes filed under another key answers another question"
        );
    }

    /// The discard question, byte for byte: what each path gets, capped at
    /// ten, the review-mode clause, the guard and the two buttons.
    #[test]
    fn the_discard_question_reads_the_same_for_every_shape() {
        let changes: Vec<Value> = (0..12)
            .map(|i| {
                json!({
                    "path": format!("notes/{i}.md"),
                    "kind": match i % 3 {
                        0 => "added",
                        1 => "modified",
                        _ => "deleted",
                    },
                })
            })
            .collect();
        assert_eq!(
            discard_question("kb", &changes, false, false),
            "Undo 12 unshared changes in 'kb'? notes/0.md: your new file is deleted. \
             notes/1.md: the team's version comes back. notes/2.md: the deleted file comes back. \
             notes/3.md: your new file is deleted. notes/4.md: the team's version comes back. \
             notes/5.md: the deleted file comes back. notes/6.md: your new file is deleted. \
             notes/7.md: the team's version comes back. notes/8.md: the deleted file comes back. \
             notes/9.md: your new file is deleted. And 2 more. Nothing goes to GitHub. Edits \
             made after you looked are undone too. Accept undoes them. Decline keeps your \
             changes."
        );
        assert_eq!(
            discard_question("kb", &changes[1..2], true, false),
            "Undo 1 unshared change in 'kb'? notes/1.md: the team's version comes back. \
             Nothing goes to GitHub. A file edited after you looked is left as it is. Accept \
             undoes it. Decline keeps your change."
        );
        assert_eq!(
            discard_question("kb", &changes[..1], false, true),
            "Undo 1 unshared change in 'kb'? notes/0.md: your new file is deleted. Only your \
             own drafts are cleared. Nothing goes to GitHub. Edits made after you looked are \
             undone too. Accept undoes it. Decline keeps your change."
        );
    }

    #[test]
    fn transient_remote_errors_map_to_the_internal_error_class() {
        let cases = [
            RemoteError::offline("api.github.com", "connection refused"),
            RemoteError::RateLimited {
                reset: None,
                answer: None,
            },
            RemoteError::auth_expired(),
            RemoteError::AuthPending,
            RemoteError::api(502, "bad gateway".to_string()),
            RemoteError::Credential {
                detail: "locked".to_string(),
            },
            RemoteError::BaseUnavailable,
        ];
        for e in cases {
            let message = e.to_string();
            let err = remote_to_error(e);
            assert_eq!(
                err.code,
                ErrorCode::INTERNAL_ERROR,
                "{message} should not read as a client mistake"
            );
            assert_eq!(err.message, message, "the actionable message is verbatim");
        }
    }

    /// A failure of this server's own files (a state file, a disk error)
    /// names a server path: the caller reads the sentence with the id to
    /// report, and the text goes to the log.
    #[test]
    fn a_remote_state_or_io_failure_answers_the_sentence_and_not_the_path() {
        for e in [
            RemoteError::State("/var/lib/crystalline/origins/kb.json: corrupt".to_string()),
            RemoteError::Io(std::io::Error::other("/var/lib/crystalline/x: denied")),
        ] {
            let err = remote_to_error(e);
            assert_eq!(err.code, ErrorCode::INTERNAL_ERROR);
            assert!(!err.message.contains("/var/lib"), "{}", err.message);
            assert!(
                err.message.contains("Report this request id"),
                "{}",
                err.message
            );
        }
    }

    #[test]
    fn genuine_input_remote_errors_map_to_invalid_params() {
        let cases = [
            RemoteError::NotEnabled,
            RemoteError::NotConnected,
            RemoteError::RepoNotFound {
                repo: "acme/brand-knowledge".to_string(),
                answer: None,
            },
            // Carries a candidate so this loop's `assert_eq!(err.message,
            // message)` below actually exercises that the suggestion clause
            // reaches the MCP caller verbatim rather than being trimmed to
            // the refusal's first line.
            RemoteError::NotADomain {
                repo: "acme/brand-knowledge".to_string(),
                path: None,
                candidates: vec!["memory".to_string()],
                more_candidates: 0,
            },
            RemoteError::ConflictsPending { count: 2 },
            RemoteError::ProposalNotFound { number: 7 },
            RemoteError::StacksUnsupported,
            // A teaching refusal is a client mistake with the way out
            // attached: the caller named a proposal that is not an open
            // layer. Classing it as a server fault would tell them the
            // opposite of what its own text says.
            RemoteError::Refused(
                "proposal #9 is not an open layer of this domain; open layers: #3 (layer 1)"
                    .to_string(),
            ),
            RemoteError::ConflictNotFound {
                path: "notes/a.md".to_string(),
                open: vec![],
            },
            // An organization policy refusal is nobody's server fault: the
            // token works, and the message names the GitHub page that clears
            // it. An internal-error verdict in front of that would tell the
            // caller to wait out a failure they are meant to go and fix.
            RemoteError::SsoAuthorizationRequired {
                org: "acme".to_string(),
                url: "https://github.com/orgs/acme/sso?authorization_request=abc".to_string(),
            },
            RemoteError::OauthAppRestricted {
                org: "acme".to_string(),
            },
        ];
        for e in cases {
            let message = e.to_string();
            let err = remote_to_error(e);
            assert_eq!(err.code, ErrorCode::INVALID_PARAMS, "{message}");
            assert_eq!(err.message, message);
        }
    }

    #[test]
    fn to_error_routes_remote_through_the_same_class_split() {
        let err = to_error(EngineError::Remote(RemoteError::NotEnabled));
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);

        let err = to_error(EngineError::Remote(RemoteError::offline(
            "api.github.com",
            "connection refused",
        )));
        assert_eq!(err.code, ErrorCode::INTERNAL_ERROR);
    }

    #[test]
    fn is_collab_tool_recognizes_exactly_the_seven() {
        for name in COLLAB_TOOLS {
            assert!(is_collab_tool(name), "{name}");
        }
        // add_domain is write-gated, not collab-gated.
        assert!(!is_collab_tool("add_domain"));
        assert!(is_write_tool("add_domain"));
        assert!(!is_collab_tool("write_engram"));
        assert!(!is_collab_tool("search_engrams"));
    }

    /// The locked matrix, one row per (setting, resolved answer) pair. The
    /// second argument is never the connecting client: it is what the spawned
    /// process resolved from its `--harness` argument and this machine's
    /// receipt before the session started.
    /// The four gates a spawned process can resolve to: the default (serve
    /// everything), a hook installed but unverified, a verified harness that
    /// gets its skills as files, and a verified harness that gets them over
    /// MCP.
    const GATES: [HarnessGate; 4] = [
        HarnessGate {
            hook_installed: false,
            onboarding_verified: false,
            unattended: false,
            run_domain: None,
            run_loop: None,
            skill_delivery: None,
            skills_mcp_off: false,
        },
        HarnessGate {
            hook_installed: true,
            onboarding_verified: false,
            unattended: false,
            run_domain: None,
            run_loop: None,
            skill_delivery: Some(crystalline_core::SkillDelivery::Files),
            skills_mcp_off: false,
        },
        HarnessGate {
            hook_installed: true,
            onboarding_verified: true,
            unattended: false,
            run_domain: None,
            run_loop: None,
            skill_delivery: Some(crystalline_core::SkillDelivery::Files),
            skills_mcp_off: false,
        },
        HarnessGate {
            hook_installed: true,
            onboarding_verified: true,
            unattended: false,
            run_domain: None,
            run_loop: None,
            skill_delivery: Some(crystalline_core::SkillDelivery::Mcp),
            skills_mcp_off: false,
        },
    ];

    #[test]
    fn hidden_skills_surface_matches_the_locked_matrix() {
        let [serve, conditional, verified, verified_mcp] = GATES;
        for gate in GATES {
            assert!(
                !hidden_skills_surface(SkillsServe::Always, &gate),
                "true always serves, whoever spawned us"
            );
            assert!(
                hidden_skills_surface(SkillsServe::Never, &gate),
                "false never serves, whoever spawned us"
            );
        }
        assert!(
            hidden_skills_surface(SkillsServe::Auto, &verified),
            "auto plus a verified harness on files is the whole point of the feature"
        );
        assert!(
            !hidden_skills_surface(SkillsServe::Auto, &conditional),
            "a hook that is installed but unverified keeps the skills served"
        );
        assert!(
            !hidden_skills_surface(SkillsServe::Auto, &serve),
            "auto serves everyone else, which is every case we cannot resolve"
        );
        assert!(
            !hidden_skills_surface(SkillsServe::Auto, &verified_mcp),
            "a verified harness that gets its skills over MCP has no files to read"
        );
        assert!(
            hidden_skills_surface(
                SkillsServe::Auto,
                &HarnessGate {
                    skill_delivery: None,
                    ..verified.clone()
                }
            ),
            "an absent delivery hides as files do"
        );
    }

    /// The extension is offered always, except with `skills.serve` off or
    /// the harness's override off. The delivery only hides.
    #[test]
    fn the_extension_is_off_only_for_serve_off_or_override_off() {
        let [serve, _, verified, verified_mcp] = GATES;
        let override_off = HarnessGate {
            skills_mcp_off: true,
            ..verified.clone()
        };
        assert!(skills_extension_on(SkillsServe::Auto, &verified));
        assert!(skills_extension_on(SkillsServe::Auto, &verified_mcp));
        assert!(skills_extension_on(SkillsServe::Auto, &serve));
        assert!(!skills_extension_on(SkillsServe::Auto, &override_off));
        assert!(!skills_extension_on(SkillsServe::Never, &verified_mcp));
        assert!(!skills_extension_on(SkillsServe::Always, &override_off));
        assert!(skills_extension_on(SkillsServe::Always, &verified));
    }

    /// Only `auto` plus an installed hook shrinks the instructions, to the
    /// minimal pointer for a verified harness and the conditional one for an
    /// unverified hook: `false` gates skill serving, never onboarding. The
    /// delivery does not move the instructions.
    #[test]
    fn short_instructions_are_auto_and_an_installed_hook_only() {
        use InstructionsVariant::{Conditional, Full, Minimal};
        let [serve, conditional, verified, verified_mcp] = GATES;
        assert_eq!(instructions_variant(SkillsServe::Auto, verified), Minimal);
        assert_eq!(
            instructions_variant(SkillsServe::Auto, verified_mcp),
            Minimal
        );
        assert_eq!(
            instructions_variant(SkillsServe::Auto, conditional),
            Conditional
        );
        assert_eq!(instructions_variant(SkillsServe::Auto, serve), Full);
        for gate in GATES {
            assert_eq!(
                instructions_variant(SkillsServe::Always, gate.clone()),
                Full
            );
            assert_eq!(
                instructions_variant(SkillsServe::Never, gate.clone()),
                Full,
                "turning the skill surface off must not cost a client its routing block"
            );
        }
    }

    /// The two gates take the same inputs, so the surface and the
    /// instructions can never disagree about whether this deployment is
    /// already onboarded. They diverged once, when one keyed on the client's
    /// name and the other did not, and that divergence is what SEP-2567
    /// forbade.
    ///
    /// Since the gate became more than one fact the rule is no longer
    /// "hidden exactly when the instructions are short": a hook that is
    /// installed but unverified gets the short conditional instructions and
    /// keeps the surface, and a verified harness on MCP gets the minimal
    /// pointer and keeps it too. Under `auto` the surface is hidden exactly
    /// when the variant is `Minimal` and the skills do not come over MCP.
    #[test]
    fn the_surface_and_the_instructions_read_the_same_answer() {
        for gate in GATES {
            assert_eq!(
                hidden_skills_surface(SkillsServe::Auto, &gate),
                instructions_variant(SkillsServe::Auto, gate.clone())
                    == InstructionsVariant::Minimal
                    && gate.skill_delivery != Some(crystalline_core::SkillDelivery::Mcp),
                "auto decides both together for {gate:?}"
            );
        }
    }

    #[test]
    fn legacy_skill_uris_name_the_built_ins() {
        use crystalline_core::served_skill::legacy_built_in_skill_uri;
        for asset in SKILL_ASSETS {
            assert_eq!(
                legacy_skill_for_uri(&legacy_built_in_skill_uri(asset.name))
                    .unwrap()
                    .name,
                asset.name
            );
            assert!(is_built_in_skill_uri(&legacy_built_in_skill_uri(
                asset.name
            )));
        }
        assert!(legacy_skill_for_uri("skill://builtin/crystalline-routing/SKILL.md").is_none());
        assert!(is_built_in_skill_uri(
            "skill://builtin/crystalline-routing/SKILL.md"
        ));
        assert!(!is_built_in_skill_uri("skill://domain/builtin/x/SKILL.md"));
        assert!(legacy_skill_for_uri("skill://nonesuch/SKILL.md").is_none());
        assert!(legacy_skill_for_uri("skill://crystalline-routing").is_none());
        assert!(!is_built_in_skill_uri("https://example.com/SKILL.md"));
    }

    /// `origin_status`'s trim, over both proposal arrays at once.
    ///
    /// The bodies leaving is the assertion that earns this test: a status
    /// glance that carried reviewer comment text would spend a session's
    /// context on prose nobody asked for, and `update_domain` is the surface
    /// that returns it. The declined entry is the second half: the engine
    /// decorates only the open list with `amended_upstream`, so the trim has
    /// to supply the missing key rather than leave the two arrays different
    /// shapes.
    /// Task 13 fix round 1: only the `{domain, changes}` a server attaches
    /// is taken off a forwarded receipt; another `unshared` stays.
    #[test]
    fn take_unshared_takes_only_its_own_shape() {
        let mut ours = json!({ "domain": "d", "unshared": { "domain": "d", "changes": 2 } });
        assert_eq!(take_unshared(&mut ours), Some(("d".to_string(), 2)));
        assert!(ours.get("unshared").is_none(), "{ours}");
        let mut other = json!({ "domain": "d", "unshared": ["a.md", "b.md"] });
        assert_eq!(take_unshared(&mut other), None);
        assert_eq!(other["unshared"], json!(["a.md", "b.md"]), "{other}");
        let mut none = json!({ "domain": "d", "unshared": { "domain": "d", "changes": 0 } });
        assert_eq!(take_unshared(&mut none), None);
        assert!(none.get("unshared").is_none(), "{none}");
    }

    #[test]
    fn lean_origin_status_trims_both_proposal_arrays_to_the_nine_keys() {
        const LEAN_KEYS: [&str; 9] = [
            "number",
            "url",
            "title",
            "status",
            "review_state",
            "amended_upstream",
            "feedback_count",
            "updated_at",
            "position",
        ];

        let leaned = lean_origin_status(json!({
            "domains": [{
                "domain": "kb",
                "repo": "team/knowledge",
                "stack_number": Value::Null,
                "stack_wedged": [],
                "repair_pending": false,
                "stack_link_pending": false,
                "open_proposals": [{
                    "number": 7,
                    "url": "https://example.invalid/pull/7",
                    "branch": "crystalline/kb-7",
                    "title": "Refine alpha",
                    "status": "Open",
                    "review_state": "changes_requested",
                    "amended_upstream": true,
                    "files": [{ "path": "notes/a.md" }],
                    "feedback": [
                        { "author": "ana", "body": "needs a source" },
                        { "author": "bo", "body": "and a date" },
                    ],
                    "updated_at": "2026-08-21T10:00:00Z",
                }],
                // No `amended_upstream` here: the engine decorates the open
                // list only, so the trim has to default it.
                "declined_proposals": [{
                    "number": 4,
                    "url": "https://example.invalid/pull/4",
                    "branch": "crystalline/kb-4",
                    "title": "Superseded",
                    "status": "Declined",
                    "review_state": null,
                    "files": [],
                    "feedback": [{ "author": "cy", "body": "not this one" }],
                    "updated_at": "2026-08-20T09:00:00Z",
                }],
            }],
        }));

        let domain = &leaned["domains"][0];
        assert_eq!(domain["domain"], "kb", "the domain's own fields survive");
        assert_eq!(domain["repo"], "team/knowledge");

        let open = &domain["open_proposals"][0];
        let declined = &domain["declined_proposals"][0];
        for (label, entry) in [("open", open), ("declined", declined)] {
            let object = entry.as_object().unwrap_or_else(|| panic!("{label}"));
            let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let mut expected = LEAN_KEYS.to_vec();
            expected.sort_unstable();
            assert_eq!(keys, expected, "{label} carries exactly the lean keys");
            assert!(
                entry.get("feedback").is_none(),
                "{label} must not carry comment bodies: {entry}"
            );
            // The other fat fields go too, for the same reason.
            assert!(entry.get("files").is_none(), "{label}: {entry}");
            assert!(entry.get("branch").is_none(), "{label}: {entry}");
        }

        assert_eq!(open["number"], json!(7));
        assert_eq!(open["title"], "Refine alpha");
        assert_eq!(open["review_state"], "changes_requested");
        assert_eq!(open["feedback_count"], json!(2));
        assert_eq!(open["amended_upstream"], json!(true));
        assert_eq!(open["updated_at"], "2026-08-21T10:00:00Z");

        assert_eq!(declined["number"], json!(4));
        assert_eq!(declined["status"], "Declined");
        assert_eq!(declined["review_state"], Value::Null);
        assert_eq!(declined["feedback_count"], json!(1));
        assert_eq!(
            declined["amended_upstream"],
            json!(false),
            "a declined proposal the engine never decorated defaults to false"
        );

        // The chain position is the open list's own order, 1-based from the
        // bottom, so a caller reads "which layer is this" without a second
        // call. A declined proposal stands in no chain, so it carries the key
        // (one shape for both arrays) with nothing in it.
        assert_eq!(open["position"], json!(1));
        assert_eq!(declined["position"], Value::Null);

        // A domain with nothing stacked says nothing about stacks: the four
        // keys the engine always emits are dropped when they are quiet, which
        // is where this trim differs from `origin::status_report_json` on
        // purpose.
        let domain = domain.as_object().unwrap();
        for key in [
            "stack_number",
            "stack_wedged",
            "repair_pending",
            "stack_link_pending",
        ] {
            assert!(
                !domain.contains_key(key),
                "{key} is dropped while it is quiet: {domain:?}"
            );
        }
    }

    /// Who shared a layer is worth a line only when there is somebody to name.
    ///
    /// A mixed-author chain is what the key exists for, so it survives the
    /// trim; a null one says nothing a caller can act on, so it is dropped
    /// rather than spent - the same budget rule the quiet stack keys follow.
    #[test]
    fn lean_origin_status_keeps_an_author_and_drops_a_null_one() {
        let leaned = lean_origin_status(json!({
            "domains": [{
                "domain": "kb",
                "open_proposals": [
                    {
                        "number": 7,
                        "status": "Open",
                        "feedback": [],
                        "author_login": "alice",
                    },
                    { "number": 8, "status": "Open", "feedback": [], "author_login": null },
                    // A record from before proposals named their author at all.
                    { "number": 9, "status": "Open", "feedback": [] },
                ],
            }],
        }));

        let open = &leaned["domains"][0]["open_proposals"];
        assert_eq!(open[0]["author_login"], "alice");
        for index in [1, 2] {
            assert!(
                open[index].get("author_login").is_none(),
                "an unnamed author costs no key: {}",
                open[index]
            );
        }
    }

    /// The other half of the stack trim: a domain that really is stacked
    /// keeps every key that carries a fact, and every open layer numbers
    /// itself bottom-up.
    ///
    /// `stack_number` null beside a real position is the degraded chain, not
    /// an unstacked domain - the layers exist and are simply not grouped yet -
    /// so it drops out here while `stack_link_pending` stays to carry the
    /// debt. A reader keys off `position`, never off a stack number it may
    /// not have.
    #[test]
    fn lean_origin_status_keeps_the_stack_keys_that_carry_a_fact() {
        let leaned = lean_origin_status(json!({
            "domains": [{
                "domain": "kb",
                "stack_number": 42,
                "stack_wedged": [4],
                "repair_pending": true,
                "stack_link_pending": false,
                "open_proposals": [
                    { "number": 7, "feedback": [], "status": "Open" },
                    { "number": 8, "feedback": [], "status": "Open" },
                ],
            }, {
                "domain": "degraded",
                "stack_number": Value::Null,
                "stack_wedged": [],
                "repair_pending": false,
                "stack_link_pending": true,
                "open_proposals": [{ "number": 11, "feedback": [], "status": "Open" }],
            }],
        }));

        let stacked = &leaned["domains"][0];
        assert_eq!(stacked["stack_number"], json!(42));
        assert_eq!(stacked["stack_wedged"], json!([4]));
        assert_eq!(stacked["repair_pending"], json!(true));
        assert!(
            stacked
                .as_object()
                .unwrap()
                .get("stack_link_pending")
                .is_none(),
            "a paid link says nothing: {stacked}"
        );
        assert_eq!(stacked["open_proposals"][0]["position"], json!(1));
        assert_eq!(stacked["open_proposals"][1]["position"], json!(2));

        let degraded = &leaned["domains"][1];
        assert!(
            degraded.as_object().unwrap().get("stack_number").is_none(),
            "an unlinked chain names no stack number: {degraded}"
        );
        assert_eq!(degraded["stack_link_pending"], json!(true));
        assert_eq!(degraded["open_proposals"][0]["position"], json!(1));
    }

    /// A kept branch is a fact a caller relays, so it stays; an empty list
    /// says nothing and goes, like the quiet stack keys.
    #[test]
    fn lean_origin_status_keeps_a_kept_branch_and_drops_an_empty_list() {
        let leaned = lean_origin_status(json!({
            "domains": [{
                "domain": "kb",
                "kept_branches": [{ "branch": "crystalline/share-1", "message": "Branch crystalline/share-1 is kept: ..." }],
            }, {
                "domain": "quiet",
                "kept_branches": [],
            }],
        }));
        assert_eq!(
            leaned["domains"][0]["kept_branches"][0]["branch"],
            json!("crystalline/share-1")
        );
        assert!(
            leaned["domains"][1]
                .as_object()
                .unwrap()
                .get("kept_branches")
                .is_none(),
            "{leaned}"
        );
    }

    /// Her own draft conflicts, with both texts, and `drafts_merged` reach the
    /// agent whole: the trim leaves them as the engine gave them, an empty
    /// `drafts_merged` included, since its presence says the domain reviews.
    #[test]
    fn lean_origin_status_keeps_her_draft_conflicts_and_merges() {
        let domain = json!({
            "domain": "team",
            "conflicts": [
                { "id": "0a1b2c3d", "path": "folder.md", "kind": "EditEdit" },
                {
                    "id": "d1234567", "path": "plan.md", "kind": "EditEdit", "draft": true,
                    "moved_from": null, "other": null, "file": false,
                    "base": "start", "local": "hers", "upstream": "the team's",
                },
            ],
            "drafts_merged": [],
            "conflicts_unreadable_reason": "a sentence",
        });
        let leaned = lean_origin_status(json!({ "domains": [domain.clone()] }));
        assert_eq!(leaned["domains"][0], domain);
    }

    /// A payload with no `domains` array, and one whose entries carry no
    /// proposal arrays, pass through untouched rather than gaining empty keys.
    #[test]
    fn lean_origin_status_leaves_a_payload_with_nothing_to_trim_alone() {
        let bare = json!({ "domains": [] });
        assert_eq!(lean_origin_status(bare.clone()), bare);

        let no_arrays = json!({ "domains": [{ "domain": "kb", "conflicts": [] }] });
        assert_eq!(lean_origin_status(no_arrays.clone()), no_arrays);

        let not_a_report = json!({ "error": "offline" });
        assert_eq!(lean_origin_status(not_a_report.clone()), not_a_report);
    }

    /// The listing gate's full matrix, both inputs. `github.enabled` off hides
    /// the six whatever the mode is and never hides `configure`; on top of
    /// that read-only hides the write set, so an enabled read-only instance
    /// shows the two collaboration tools it still exempts and nothing else.
    #[test]
    fn hidden_collab_tool_matches_the_locked_matrix() {
        // github off: the six are hidden whatever the mode is.
        for read_only in [false, true] {
            for name in COLLAB_TOOLS.iter().filter(|n| **n != "configure") {
                assert!(hidden_collab_tool(name, read_only, false), "{name}");
            }
        }
        assert!(
            !hidden_collab_tool("configure", false, false),
            "a writable default install still lists the enable path"
        );
        assert!(
            hidden_collab_tool("configure", true, false),
            "read-only hides configure on its own gate, unchanged"
        );

        // github on, writable: all seven.
        for name in COLLAB_TOOLS {
            assert!(!hidden_collab_tool(name, false, true), "{name}");
        }

        // github on, read-only: the two exempt reads only.
        for name in ["update_domain", "origin_status"] {
            assert!(!hidden_collab_tool(name, true, true), "{name}");
        }
        for name in COLLAB_WRITE_TOOLS {
            assert!(hidden_collab_tool(name, true, true), "{name}");
        }
    }

    /// The listing and the refusal cannot disagree about which tools the
    /// setting governs: whatever the github gate withholds is exactly what
    /// refuses when a stale client calls it anyway.
    #[test]
    fn the_github_listing_gate_and_the_refusal_name_the_same_tools() {
        for name in COLLAB_TOOLS {
            assert_eq!(
                hidden_collab_tool(name, false, false),
                refused_collab_tool(name, false),
                "{name}"
            );
        }
    }

    /// The call-time half: `github.enabled` off refuses everything but
    /// `configure`, which is exempt because it is how the setting is turned
    /// on. On it, nothing is refused.
    #[test]
    fn refused_collab_tool_matches_the_locked_github_matrix() {
        assert!(!refused_collab_tool("configure", false));
        for name in [
            "share_changes",
            "update_domain",
            "origin_status",
            "resolve_conflict",
            "withdraw_proposal",
            "discard_changes",
        ] {
            assert!(refused_collab_tool(name, false), "{name}");
        }
        for name in COLLAB_TOOLS {
            assert!(!refused_collab_tool(name, true), "{name}");
        }
    }

    /// `provision` splits the same way: read-only hides it, and an
    /// undeclared instance refuses the three actions that would otherwise
    /// report a success that reconciled nothing.
    #[test]
    fn provision_gating_splits_between_the_listing_and_the_call() {
        assert!(hidden_provision_tool(true));
        assert!(!hidden_provision_tool(false));

        let status = ProvisionAction::Status;
        let apply = ProvisionAction::Apply;
        let allow = ProvisionAction::Allow {
            domain: "eng".to_string(),
        };
        let deny = ProvisionAction::Deny {
            domain: "eng".to_string(),
        };
        let take = ProvisionAction::Take {
            domain: "eng".to_string(),
            artifacts: vec!["skills/tide-tables".to_string()],
        };
        let skip = ProvisionAction::Skip {
            domain: "eng".to_string(),
            artifacts: vec!["skills/tide-tables".to_string()],
        };
        assert!(
            !refused_provision_action(&status, false),
            "an empty report is the answer, not a refusal"
        );
        for action in [&apply, &allow, &deny, &take, &skip] {
            assert!(refused_provision_action(action, false), "{action:?}");
        }
        for action in [&status, &apply, &allow, &deny, &take, &skip] {
            assert!(!refused_provision_action(action, true), "{action:?}");
        }
    }

    /// The four decision actions, each on the domain `eng`.
    fn provision_decisions() -> [ProvisionAction; 4] {
        let domain = || "eng".to_string();
        let artifacts = || vec!["skills/tide-tables".to_string()];
        [
            ProvisionAction::Allow { domain: domain() },
            ProvisionAction::Deny { domain: domain() },
            ProvisionAction::Take {
                domain: domain(),
                artifacts: artifacts(),
            },
            ProvisionAction::Skip {
                domain: domain(),
                artifacts: artifacts(),
            },
        ]
    }

    fn provision_member() -> Scope {
        Scope::User {
            account: "ada".to_string(),
            admin: false,
        }
    }

    fn provision_agent() -> Scope {
        Scope::Agent {
            name: "helper".to_string(),
            loops: crate::rest::AgentLoops::Both,
            token_id: 1,
            token_expires_at: "2099-01-01T00:00:00Z".to_string(),
        }
    }

    /// A member's decision needs no role; an agent's is refused with the
    /// reason it never decides; `apply`, and every decision by anybody
    /// else, asks the instance-change gate; `status` asks nothing.
    #[test]
    fn the_provision_role_gate_lets_a_member_decide_for_itself() {
        let decisions = provision_decisions();
        let member = provision_member();
        let agent = provision_agent();
        let gated = || Some("gated");
        for action in &decisions {
            assert_eq!(provision_role_refusal(action, &member, gated), None);
            assert_eq!(
                provision_role_refusal(action, &agent, || panic!("an agent asks no role")),
                Some(AGENT_DECIDES_NOTHING),
                "{action:?}"
            );
        }
        for scope in [&member, &agent] {
            assert_eq!(
                provision_role_refusal(&ProvisionAction::Apply, scope, gated),
                Some("gated")
            );
        }
        let others = [
            Scope::User {
                account: "boss".to_string(),
                admin: true,
            },
            Scope::Anonymous,
            Scope::Unrestricted,
        ];
        for scope in &others {
            for action in decisions.iter().chain([&ProvisionAction::Apply]) {
                assert_eq!(
                    provision_role_refusal(action, scope, gated),
                    Some("gated"),
                    "{scope:?} {action:?}"
                );
            }
        }
        for scope in others.iter().chain([&member, &agent]) {
            assert_eq!(
                provision_role_refusal(&ProvisionAction::Status, scope, || {
                    panic!("status asks no gate")
                }),
                None
            );
        }
    }

    /// A run never changes a decision, whoever it runs as: a member's own
    /// decision is refused with the run refusal, and so is an admin's even
    /// where the role would let it through. An agent is told it never
    /// decides; `status` still reads.
    #[tokio::test]
    async fn a_run_never_changes_a_provisioning_decision() {
        let limit = crystalline_engine::read_limit::Limit {
            unattended: true,
            ..Default::default()
        };
        crystalline_engine::read_limit::within(Some(limit), async {
            let member = provision_member();
            let admin = Scope::User {
                account: "boss".to_string(),
                admin: true,
            };
            let passes = || None;
            for action in provision_decisions()
                .iter()
                .chain([&ProvisionAction::Apply])
            {
                for scope in [&member, &admin, &Scope::Unrestricted] {
                    assert_eq!(
                        provision_role_refusal(action, scope, passes),
                        Some(RUN_INSTANCE_REFUSAL),
                        "{scope:?} {action:?}"
                    );
                }
            }
            for action in &provision_decisions() {
                assert_eq!(
                    provision_role_refusal(action, &provision_agent(), passes),
                    Some(AGENT_DECIDES_NOTHING)
                );
            }
            assert_eq!(
                provision_role_refusal(&ProvisionAction::Status, &member, passes),
                None
            );
        })
        .await;
        // The one text reaches a member's own decision and `apply` too, so it
        // names both and does not call a member's decision the instance's.
        for word in ["record or apply a provisioning decision", "owner's"] {
            assert!(RUN_INSTANCE_REFUSAL.contains(word), "{word}");
        }
    }

    /// The refusal a caller reads has to name what to change; a listed tool
    /// that fails opaquely is worse than a hidden one.
    #[test]
    fn the_call_time_refusals_name_what_to_change() {
        let github = RemoteError::NotEnabled.to_string();
        assert!(github.contains("github.enabled"), "{github}");
        assert!(github.contains("configure"), "{github}");
        assert!(
            PROVISION_NOT_DECLARED.contains("## Provisioning"),
            "{PROVISION_NOT_DECLARED}"
        );
        assert!(
            PROVISION_NOT_DECLARED.contains("status"),
            "{PROVISION_NOT_DECLARED}"
        );
    }

    /// The refusal a non-admin agent reads names every class of change it
    /// gates, provisioning included: a message that names two of three leaves
    /// somebody refused on `provision apply` reading a sentence about
    /// something else.
    #[test]
    fn the_instance_admin_refusal_names_provisioning_too() {
        assert!(
            INSTANCE_ADMIN_ONLY.contains("domains registered on it"),
            "{INSTANCE_ADMIN_ONLY}"
        );
        assert!(
            INSTANCE_ADMIN_ONLY.contains("settings"),
            "{INSTANCE_ADMIN_ONLY}"
        );
        assert!(
            INSTANCE_ADMIN_ONLY.contains("provision"),
            "the third class is the one the message forgot: {INSTANCE_ADMIN_ONLY}"
        );
    }

    #[test]
    fn the_configure_hint_rides_only_a_root_manifest_while_configure_is_listed() {
        let manifest = || json!({ "permalink": "manifest", "path": "MANIFEST.md" });
        let mut listed = manifest();
        attach_configure_hint(&mut listed, true);
        assert_eq!(listed["configure"], CONFIGURE_MANIFEST_HINT);
        let mut hidden = manifest();
        attach_configure_hint(&mut hidden, false);
        assert!(hidden.get("configure").is_none());
        let mut nested = json!({ "permalink": "manifest", "path": "notes/MANIFEST.md" });
        attach_configure_hint(&mut nested, true);
        assert!(nested.get("configure").is_none(), "only the domain root's");
        let mut title_only = json!({ "permalink": "manifest", "path": "manifest.md" });
        attach_configure_hint(&mut title_only, true);
        assert!(
            title_only.get("configure").is_none(),
            "a title is not the root file"
        );
    }

    /// An engine with one connected source, `team`, mounting its domain
    /// `handbook` here as `corp`, and nothing else; the temp dir it lives in.
    async fn engine_with_a_mount() -> (tempfile::TempDir, Arc<Engine>) {
        use crystalline_remote::{
            Cached, CredentialKind, MountRecord, ROUTING_FILE, SourceRecord, update_sources,
            write_cached,
        };
        let tmp = tempfile::tempdir().unwrap();
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Arc::new(Engine::new(
            Arc::new(crystalline_index::StoreLock::new(store)),
            crystalline_core::config::GlobalConfig::default(),
            None,
            None,
        ));
        let remote = tmp.path().join("remote");
        let record = SourceRecord {
            url: "http://127.0.0.1:9".to_string(),
            name: "team".to_string(),
            account: "keeper".to_string(),
            kind: CredentialKind::Token,
            token_endpoint: None,
            revocation_endpoint: None,
            connected_at: crystalline_core::time::now(),
            mounts: vec![MountRecord {
                remote: "handbook".into(),
                local: "corp".into(),
            }],
            domains: None,
            from_env: false,
        };
        write_cached(
            &record.host_dir(&remote),
            ROUTING_FILE,
            &Cached {
                account: "keeper".into(),
                etag: "e".into(),
                fetched_at: crystalline_core::time::now(),
                data: json!({ "read_only": false, "domains": [{ "name": "handbook", "bullets": [], "origin": null }] }),
                last_failure: None,
            },
        )
        .unwrap();
        update_sources(&remote, |file| {
            file.upsert(record.clone());
            Ok(())
        })
        .unwrap();
        engine.set_sources(Arc::new(crystalline_remote::SourceSet::load(
            remote,
            engine.local_domains(),
            |_| None,
        )));
        (tmp, engine)
    }

    /// Plan correction 7, pinned for runs: a run over MCP on HTTP is never
    /// routed, not even to a mounted domain its limit admits; the same run on
    /// stdio is. The chokepoint answers both.
    #[tokio::test]
    async fn a_run_over_http_is_never_routed() {
        use crate::route::RunRouting;
        let (_tmp, engine) = engine_with_a_mount().await;
        let limit = crystalline_engine::read_limit::Limit {
            writes: Some(vec!["notes".to_string()]),
            unattended: true,
            mounts: Some(["corp".to_string()].into()),
            ..Default::default()
        };
        let read = json!({ "identifier": "crystalline://corp/guides/a" });
        crystalline_engine::read_limit::within(Some(limit), async {
            let stdio = McpServer::new(engine.clone());
            assert_eq!(stdio.routing("read_engram", &read), RunRouting::Route);
            assert!(stdio.reaches_mounts());
            let http = McpServer::new_http(engine.clone());
            assert_eq!(http.routing("read_engram", &read), RunRouting::Local);
            assert_eq!(
                http.routing("search_engrams", &json!({})),
                RunRouting::Local
            );
            assert!(!http.reaches_mounts());
            assert!(http.mount_args("read_engram", &read).is_none());
        })
        .await;
        // Without a limit HTTP still never routes (decision D8).
        let http = McpServer::new_http(engine.clone());
        assert_eq!(http.routing("read_engram", &read), RunRouting::Local);
    }

    /// The chokepoint under a run's limit: a read of an admitted mount
    /// routes, one of a mount it does not admit is refused with the sentence
    /// that names its server, a write and any other act on a server are
    /// refused, and a call that names only this machine stays here.
    #[tokio::test]
    async fn a_runs_calls_route_only_as_reads_of_admitted_mounts() {
        use crate::route::RunRouting;
        let (_tmp, engine) = engine_with_a_mount().await;
        let stdio = McpServer::new(engine.clone());
        let run = |mounts: Option<&[&str]>| crystalline_engine::read_limit::Limit {
            writes: Some(vec!["notes".to_string()]),
            unattended: true,
            mounts: mounts.map(|m| m.iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        };
        let read = json!({ "identifier": "guides/a", "domain": "corp" });
        crystalline_engine::read_limit::within(Some(run(Some(&["corp"]))), async {
            assert_eq!(stdio.routing("read_engram", &read), RunRouting::Route);
            assert_eq!(
                stdio.routing("search_engrams", &json!({ "query": "x" })),
                RunRouting::Route
            );
            assert_eq!(
                stdio.routing(
                    "write_engram",
                    &json!({ "domain": "corp", "title": "t", "content": "c" })
                ),
                RunRouting::Refused(crate::route::RUN_WRITES_ONLY.to_string())
            );
            for (tool, args) in [
                ("share_changes", json!({ "domain": "corp" })),
                ("update_domain", json!({ "domain": "corp" })),
                ("configure", json!({ "domain": "corp" })),
                ("configure", json!({ "server": "team" })),
                (
                    "add_domain",
                    json!({ "name": "x", "virtual": true, "server": "team" }),
                ),
                ("provision", json!({ "action": "allow", "domain": "corp" })),
            ] {
                assert_eq!(
                    stdio.routing(tool, &args),
                    RunRouting::Refused(crate::route::RUN_SERVER_REFUSAL.to_string()),
                    "{tool} {args}"
                );
            }
            assert_eq!(
                stdio.routing("reflect", &json!({ "domains": ["corp"] })),
                RunRouting::Refused(
                    "'corp' comes from team; a run reads it but does not reflect or evolve it"
                        .into()
                ),
                "a sweep stays a run's own work list"
            );
            assert_eq!(
                stdio.routing(crate::EVOLVE_TOOL_NAME, &json!({ "domains": ["corp"] })),
                RunRouting::Refused(
                    "'corp' comes from team; a run reads it but does not reflect or evolve it"
                        .into()
                ),
            );
            assert_eq!(stdio.routing("reflect", &json!({})), RunRouting::Local);
            assert_eq!(
                stdio.routing(
                    "write_engram",
                    &json!({ "domain": "notes", "title": "t", "content": "c" })
                ),
                RunRouting::Local
            );
        })
        .await;
        crystalline_engine::read_limit::within(Some(run(None)), async {
            assert_eq!(
                stdio.routing("read_engram", &read),
                RunRouting::Refused("'corp' comes from team; this run may not reach it".into())
            );
            assert_eq!(
                stdio.routing("search_engrams", &json!({ "query": "x" })),
                RunRouting::Local,
                "a run that admits nothing searches this machine only"
            );
            assert_eq!(
                stdio.routing("reflect", &json!({ "domains": ["corp"] })),
                RunRouting::Refused("'corp' comes from team; this run may not reach it".into()),
                "a sweep of a mount the run does not reach says so"
            );
            assert!(!stdio.reaches_mounts());
        })
        .await;
    }
}
