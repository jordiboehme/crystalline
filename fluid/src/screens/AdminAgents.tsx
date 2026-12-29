/**
 * Administration > Agents: the identities scheduled reflect and evolve runs
 * on another machine use, each with its own tokens.
 *
 * An agent is made with its first token. A token is shown once, in a field
 * with a copy button, and lives only in this screen's state: Done or leaving
 * the page takes it away for good. An agent holds at most two live tokens,
 * so a new one can be issued before the old one is revoked; the server
 * refuses a third in its own sentence.
 *
 * Agents work only with `auth.mcp` on. The list says whether it is, from the
 * same setting the server checks a new agent against, so the page says so at
 * the top and holds the create button back with that reason.
 *
 * Runs are not shown here. Run records live per domain, so the last run of an
 * agent would cost one request per domain; a domain's automation card shows
 * them.
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Fragment, useId, useRef, useState } from "react";

import {
  AGENTS_KEY,
  createAgent,
  fetchAgents,
  issueAgentToken,
  removeAgent,
  revokeAgentToken,
} from "../api/agents";
import { problemDetail } from "../api/client";
import type { Agent, AgentLoops, AgentToken } from "../api/model";
import { useAuth } from "../auth/AuthContext";
import {
  DestructiveAction,
  READ_ONLY_REASON,
} from "../components/DestructiveAction";
import {
  BUTTON,
  CONTROL_HEIGHT,
  FIELD,
  readiness,
} from "../components/primitives";
import { plural } from "../format";
import { focusAfterRemoval } from "../focusLeft";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { usePageTitle } from "../usePageTitle";
import type { Notice } from "./accounts";
import { focusRefused, problemOf } from "./accounts";
import {
  Answer,
  AnswerRow,
  Labelled,
  NoticeLine,
  PageHeader,
  ShownOnce,
  TableInstant,
} from "./AdminParts";
import { useMutationOnce } from "../query/useMutationOnce";

/** What the create button says while `auth.mcp` is off. */
const NEEDS_AUTH_MCP =
  "Agents work only with auth.mcp on, and it is off on this instance.";

/**
 * What the page says instead on an instance that only listens on this
 * machine (loopback or no HTTP at all): there `auth.mcp` is off on purpose,
 * and agents are for a shared server.
 */
const LOCAL_ONLY =
  "Agents are for a shared server. This instance only listens on this machine.";

/** A live token that ends within this many days is marked. */
const WARN_DAYS = 14;

const DAY_MS = 24 * 60 * 60 * 1000;

const LOOPS: readonly { value: AgentLoops; label: string }[] = [
  { value: "both", label: "Reflect and evolve" },
  { value: "reflect", label: "Reflect" },
  { value: "evolve", label: "Evolve" },
];

const PRIMARY = `${CONTROL_HEIGHT} whitespace-nowrap ${BUTTON.primary}`;
const SECONDARY = `${CONTROL_HEIGHT} whitespace-nowrap ${BUTTON.secondary}`;
const HINT = "text-xs text-slate-500 dark:text-slate-400";

/**
 * A token shown once. It keeps what it belongs to, so it goes when that token
 * is revoked or its agent is removed.
 */
interface ShownToken {
  agent: string;
  id: number;
  label: string;
  token: string;
}

export default function AdminAgents() {
  usePageTitle("Agents");
  const queryClient = useQueryClient();
  const { capabilities } = useAuth();
  // The name of the agent removed last: its own card is gone, so the list
  // says it. Every other answer stands in the card that asked.
  const [removed, setRemoved] = useState<string | null>(null);
  // The first tokens of new agents. They are shown with the form and not in
  // the agent's card: that card comes with the next read of the list, and a
  // token must not depend on it. Kept here, because the card can end one.
  const [made, setMade] = useState<ShownToken[]>([]);

  const agents = useQuery({ queryKey: AGENTS_KEY, queryFn: fetchAgents });
  // Unknown until the list answers, and held back until then, so a fast
  // press cannot meet the server's refusal the page was about to show.
  const authMcp = agents.data?.auth_mcp ?? false;
  // With `auth.mcp` off, why: an instance that only serves this machine is
  // no fault, one that listens on the network had it turned off.
  const offReason = agents.data?.listens_on_network
    ? NEEDS_AUTH_MCP
    : LOCAL_ONLY;
  const createReason = capabilities.readOnly
    ? READ_ONLY_REASON
    : authMcp || agents.data === undefined
      ? undefined
      : offReason;

  const refresh = () =>
    refreshAfterWrite(queryClient, { queryKey: AGENTS_KEY });

  const rows = agents.data?.agents ?? [];
  // A removed agent's card goes with the buttons that removed it, so the
  // focus goes to the list's heading instead of falling to the page body.
  const listHeading = useRef<HTMLHeadingElement | null>(null);

  return (
    <div className="flex max-w-4xl flex-col gap-6">
      <PageHeader title="Agents">
        Identities for scheduled reflect and evolve runs on another machine.
        Each agent has its own tokens.
      </PageHeader>

      {agents.data !== undefined && (
        <p className={HINT}>
          MCP sign-in: auth.mcp {agents.data.auth_mcp_source}
        </p>
      )}

      {agents.data !== undefined &&
        !agents.data.auth_mcp &&
        !agents.data.listens_on_network && (
          <div
            role="note"
            aria-label="This instance is not shared"
            className="rounded border border-slate-300 bg-slate-50 px-3 py-2 text-sm text-slate-700 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-200"
          >
            <p>{LOCAL_ONLY}</p>
          </div>
        )}

      {agents.data !== undefined &&
        !agents.data.auth_mcp &&
        agents.data.listens_on_network && (
          <div
            role="note"
            aria-label="auth.mcp is off"
            className="flex flex-col gap-1 rounded border border-amber-300 bg-amber-50 px-3 py-2 text-sm text-amber-900 dark:border-amber-800 dark:bg-amber-950 dark:text-amber-100"
          >
            <p>
              {NEEDS_AUTH_MCP} Until it is on, no agent token opens anything.
            </p>
            <p>
              Turn it on with{" "}
              <code className="font-mono">
                crystalline config set auth.mcp true
              </code>
              . After a change, restart the server.
            </p>
          </div>
        )}

      <CreateAgent
        waiting={agents.data === undefined}
        disabledReason={createReason}
        made={made}
        onMade={(token) => {
          setMade((old) => [token, ...old]);
        }}
        onDone={(token) => {
          setMade((old) => old.filter((one) => one !== token));
        }}
        onCreated={() => {
          // The new agent can have the name of the one removed last.
          setRemoved(null);
          void refresh();
        }}
      />

      <section aria-labelledby="agents-list" className="flex flex-col gap-4">
        <h2
          id="agents-list"
          ref={listHeading}
          tabIndex={-1}
          className="scroll-mt-20 text-section focus:outline-none"
        >
          Agents on this instance
        </h2>
        {removed !== null && (
          <Answer notice={{ kind: "done", text: `Removed ${removed}.` }} />
        )}
        {agents.error && (
          <NoticeLine
            kind="problem"
            text={problemDetail(agents.error)}
            error={agents.error}
          />
        )}
        {agents.isPending ? (
          <p className="text-sm text-muted">Loading...</p>
        ) : rows.length === 0 && !agents.error ? (
          <p className="text-sm text-muted">No agents yet.</p>
        ) : (
          <ul className="flex flex-col gap-4">
            {rows.map((agent) => (
              <li key={agent.name} id={agentRowId(agent.name)}>
                <AgentCard
                  agent={agent}
                  readOnly={capabilities.readOnly}
                  onIssued={() => void refresh()}
                  onRevoked={(id) => {
                    setMade((old) =>
                      old.filter(
                        (one) => one.agent !== agent.name || one.id !== id,
                      ),
                    );
                    void refresh();
                  }}
                  onRemoving={() => {
                    setRemoved(null);
                    return made
                      .filter((one) => one.agent === agent.name)
                      .map((one) => one.id);
                  }}
                  onRemoved={(ended) => {
                    setRemoved(agent.name);
                    setMade((old) =>
                      old.filter(
                        (one) =>
                          one.agent !== agent.name || !ended.includes(one.id),
                      ),
                    );
                    focusAfterRemoval(
                      agentRowId(agent.name),
                      listHeading.current,
                    );
                    void refresh();
                  }}
                />
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}

/** The form that makes an agent and its first token. */
function CreateAgent({
  waiting,
  disabledReason,
  made,
  onMade,
  onDone,
  onCreated,
}: {
  /** The list has not answered yet, so whether agents work is unknown. */
  waiting: boolean;
  disabledReason: string | undefined;
  /** The tokens still shown, the newest first. */
  made: ShownToken[];
  onMade: (token: ShownToken) => void;
  onDone: (token: ShownToken) => void;
  onCreated: () => void;
}) {
  const ids = useId();
  const [name, setName] = useState("");
  const [display, setDisplay] = useState("");
  const [loops, setLoops] = useState<AgentLoops>("both");
  const [label, setLabel] = useState("");
  const [days, setDays] = useState("90");
  const nameInput = useRef<HTMLInputElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const [problem, setProblem] = useState<Notice | null>(null);
  const create = useMutationOnce({
    // Never retried: a POST that committed and then lost its answer would
    // make a second token nobody ever sees.
    retry: false,
    onMutate: () => {
      setProblem(null);
    },
    // The token goes to the page's state and is not returned, so it never
    // sits in the mutation cache.
    mutationFn: async () => {
      const created = await createAgent({
        name: name.trim(),
        display: display.trim() === "" ? null : display.trim(),
        loops,
        label: label.trim() === "" ? null : label.trim(),
        expires_days: Number(days),
      });
      onMade({ ...created.token, agent: created.agent.name });
    },
    onSuccess: () => {
      onCreated();
      setName("");
      setDisplay("");
      setLoops("both");
      setLabel("");
      setDays("90");
    },
    onError: (error: Error) => {
      setProblem(problemOf(error));
      // The name is taken, or still holds drafts.
      focusRefused(nameInput.current, error, 409);
    },
  });
  const disabled = waiting || disabledReason !== undefined || create.isPending;
  return (
    <section
      aria-labelledby={`${ids}-title`}
      className="flex flex-col gap-3 rounded border border-slate-200 p-4 dark:border-slate-800"
    >
      <h2 id={`${ids}-title`} className="text-section">
        Add an agent
      </h2>
      <form
        className="flex flex-col gap-3"
        onSubmit={(event) => {
          event.preventDefault();
          if (disabled || name.trim() === "") return;
          create.mutate();
        }}
      >
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
          <Labelled label="Name">
            {(id) => (
              <input
                id={id}
                ref={nameInput}
                required
                autoComplete="off"
                readOnly={create.isPending}
                value={name}
                onChange={(event) => {
                  setName(event.target.value);
                }}
                className={FIELD}
              />
            )}
          </Labelled>
          <Labelled label="Display name">
            {(id) => (
              <input
                id={id}
                autoComplete="off"
                readOnly={create.isPending}
                value={display}
                placeholder="Same as the name"
                onChange={(event) => {
                  setDisplay(event.target.value);
                }}
                className={FIELD}
              />
            )}
          </Labelled>
          <Labelled label="Loops">
            {(id) => (
              <select
                id={id}
                value={loops}
                onChange={(event) => {
                  setLoops(event.target.value as AgentLoops);
                }}
                className={FIELD}
              >
                {LOOPS.map((loop) => (
                  <option key={loop.value} value={loop.value}>
                    {loop.label}
                  </option>
                ))}
              </select>
            )}
          </Labelled>
          <Labelled label="First token label">
            {(id) => (
              <input
                id={id}
                autoComplete="off"
                readOnly={create.isPending}
                value={label}
                placeholder="The day it is issued"
                onChange={(event) => {
                  setLabel(event.target.value);
                }}
                className={FIELD}
              />
            )}
          </Labelled>
          <Labelled label="Token life in days">
            {(id) => (
              <input
                id={id}
                type="number"
                min={1}
                max={365}
                required
                readOnly={create.isPending}
                value={days}
                onChange={(event) => {
                  setDays(event.target.value);
                }}
                className={FIELD}
              />
            )}
          </Labelled>
        </div>
        <p className={HINT}>
          The name goes into commits and run records. A token lives 1 to 365
          days.
        </p>
        <Answer notice={problem} />
        <div className="flex flex-wrap items-center gap-2">
          <button
            ref={addButton}
            type="submit"
            {...readiness(
              waiting || disabledReason !== undefined,
              create.isPending,
            )}
            aria-describedby={
              disabledReason !== undefined ? `${ids}-reason` : undefined
            }
            className={PRIMARY}
          >
            Add agent
          </button>
          {disabledReason !== undefined && (
            <span id={`${ids}-reason`} className={HINT}>
              {disabledReason}
            </span>
          )}
        </div>
      </form>
      {made.map((one) => (
        <NewToken
          key={one.token}
          said={`Added ${one.agent}.`}
          label={`Token for ${one.agent}`}
          token={one.token}
          onDone={() => {
            onDone(one);
            addButton.current?.focus();
          }}
        />
      ))}
    </section>
  );
}

/** A token shown once, with what was done and how the runner sends it. */
function NewToken({
  said,
  label,
  token,
  onDone,
}: {
  said: string;
  label: string;
  token: string;
  onDone: () => void;
}) {
  return (
    <div className="flex flex-col gap-2">
      <Answer notice={{ kind: "done", text: said }} />
      <ShownOnce
        label={label}
        copyLabel="Copy the token"
        value={token}
        note={
          <p className="text-sm">
            The runner sends it as{" "}
            <code className="font-mono">Authorization: Bearer</code>, for
            example in{" "}
            <code className="font-mono">CRYSTALLINE_REMOTE_TOKEN</code>.
          </p>
        }
        onDone={onDone}
      />
    </div>
  );
}

/** Milliseconds from now until `iso`; null when it does not parse. */
function timeLeft(iso: string, now: number): number | null {
  const at = new Date(iso).getTime();
  if (Number.isNaN(at)) return null;
  return at - now;
}

/** How a loops value reads. */
function loopsWords(loops: AgentLoops): string {
  return LOOPS.find((loop) => loop.value === loops)?.label ?? loops;
}

/** The row of an agent in the list, for the focus when it goes. */
function agentRowId(name: string): string {
  return `agent-row-${name}`;
}

/** One agent: who it is, its tokens, a new token and its removal. */
function AgentCard({
  agent,
  readOnly,
  onIssued,
  onRevoked,
  onRemoving,
  onRemoved,
}: {
  agent: Agent;
  readOnly: boolean;
  onIssued: () => void;
  /** Told the id of the token that ended. */
  onRevoked: (id: number) => void;
  /**
   * The remove is being sent. Answers the tokens the form shows that end with
   * the agent: one made under the same name before the answer is not of them.
   */
  onRemoving: () => number[];
  onRemoved: (ended: number[]) => void;
}) {
  const ids = useId();
  const [label, setLabel] = useState("");
  const [days, setDays] = useState("90");
  // One answer at a time, drawn beside what asked: the form, the remove, the
  // row of the token (its id), or the head once that row lost its buttons.
  const [answer, setAnswer] = useState<{
    at: "head" | "issue" | "remove" | number;
    notice: Notice;
  } | null>(null);
  const answerAt = (at: "head" | "issue" | "remove") =>
    answer?.at === at ? answer.notice : null;
  const [issued, setIssued] = useState<ShownToken[]>([]);
  const issueButton = useRef<HTMLButtonElement>(null);
  const issue = useMutationOnce({
    retry: false,
    onMutate: () => {
      setAnswer(null);
    },
    mutationFn: async () => {
      const made = await issueAgentToken(agent.name, {
        label: label.trim() === "" ? null : label.trim(),
        expires_days: Number(days),
      });
      setIssued((old) => [{ ...made, agent: agent.name }, ...old]);
    },
    onSuccess: () => {
      onIssued();
      setLabel("");
      setDays("90");
    },
    onError: (error: Error) => {
      setAnswer({ at: "issue", notice: problemOf(error) });
    },
  });
  // A revoked token keeps its row but loses its buttons, so the focus goes
  // to the agent's heading instead of falling to the page body.
  const heading = useRef<HTMLHeadingElement | null>(null);
  const revoke = useMutation({
    mutationFn: (token: AgentToken) => revokeAgentToken(agent.name, token.id),
    onMutate: () => {
      setAnswer(null);
    },
    onSuccess: (_done, token) => {
      focusAfterRemoval(`${ids}-token-${token.id}`, heading.current);
      setAnswer({
        at: "head",
        notice: {
          kind: "done",
          text: `Revoked ${token.label} of ${agent.name}.`,
        },
      });
      setIssued((old) => old.filter((one) => one.id !== token.id));
      onRevoked(token.id);
    },
    onError: (error: Error, token) => {
      setAnswer({ at: token.id, notice: problemOf(error) });
    },
  });
  const remove = useMutation({
    mutationFn: () => removeAgent(agent.name),
    onMutate: () => {
      setAnswer(null);
      // The ids only: the mutation cache keeps what this returns.
      return [...issued.map((one) => one.id), ...onRemoving()];
    },
    onSuccess: (_done, _none, ended) => {
      // The card stays when an agent of the same name is there again.
      setIssued((old) => old.filter((one) => !ended.includes(one.id)));
      onRemoved(ended);
    },
    onError: (error: Error) => {
      setAnswer({ at: "remove", notice: problemOf(error) });
    },
  });
  // Read once when the card mounts: a day is the unit, so a page left open
  // for hours marks a token a little late at worst.
  const [now] = useState(() => Date.now());
  const issueDisabled = readOnly || issue.isPending;
  // An ended token has nothing left to do, so it waits behind a count.
  const live = agent.tokens.filter((token) => token.state === "live");
  const ended = agent.tokens.filter((token) => token.state !== "live");
  const [endedOpen, setEndedOpen] = useState(false);
  const tokenRow = (token: AgentToken) => {
    const left = timeLeft(token.expires_at, now);
    // The exact time decides, so 13.2 days left is marked; the
    // sentence rounds up to whole days.
    const soon =
      token.state === "live" && left !== null && left < WARN_DAYS * DAY_MS;
    const days = left === null ? 0 : Math.ceil(left / DAY_MS);
    return (
      <Fragment key={token.id}>
        <tr
          id={`${ids}-token-${token.id}`}
          className="border-t border-slate-200 align-top dark:border-slate-800"
        >
          <td className="min-w-22 py-2 pr-3 wrap-anywhere">{token.label}</td>
          <td className="py-2 pr-3">{stateWords(token.state)}</td>
          <td className="py-2 pr-3">
            <TableInstant value={token.expires_at} />
            {soon && (
              <span className="mt-0.5 block text-xs text-amber-800 dark:text-amber-200">
                {days <= 1 ? "Ends within a day." : `Ends in ${days} days.`}
              </span>
            )}
            {/* On a phone, instead of the column. */}
            <span className="mt-0.5 block text-xs text-ink-3 sm:hidden">
              {token.last_used ? (
                <>
                  Last used <TableInstant value={token.last_used} />
                </>
              ) : (
                "Never used"
              )}
            </span>
          </td>
          <td className="py-2 pr-3 whitespace-nowrap max-sm:hidden">
            {token.last_used ? (
              <TableInstant value={token.last_used} />
            ) : (
              "Never"
            )}
          </td>
          <td className="py-2">
            {token.state === "live" && (
              <DestructiveAction
                label="Revoke"
                ariaLabel={`Revoke ${token.label} (token ${token.id})`}
                confirmLabel="Confirm revoke"
                confirmAriaLabel={`Confirm revoke of token ${token.id}`}
                pending={revoke.isPending && revoke.variables.id === token.id}
                disabledReason={readOnly ? READ_ONLY_REASON : undefined}
                onConfirm={() => {
                  revoke.mutate(token);
                }}
              />
            )}
          </td>
        </tr>
        {answer?.at === token.id && (
          <AnswerRow notice={answer.notice} columns={5} />
        )}
      </Fragment>
    );
  };
  return (
    <section
      aria-labelledby={`${ids}-name`}
      className="flex flex-col gap-3 rounded border border-slate-200 p-4 dark:border-slate-800"
    >
      <header className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <h3
          id={`${ids}-name`}
          ref={heading}
          tabIndex={-1}
          className="scroll-mt-20 text-base font-semibold wrap-anywhere focus:outline-none"
        >
          {agent.display}
        </h3>
        <code className="font-mono text-sm wrap-anywhere text-ink-3">
          {agent.name}
        </code>
        <span className="text-sm text-ink-3">
          Loops: {loopsWords(agent.loops)}
        </span>
        {agent.disabled && (
          <span className="text-sm text-red-700 dark:text-red-300">
            Disabled
          </span>
        )}
      </header>

      <Answer notice={answerAt("head")} />

      {agent.tokens.length === 0 ? (
        <p className="text-sm text-muted">No tokens.</p>
      ) : (
        <div className="@container relative overflow-x-auto">
          <table className="w-full text-left text-sm">
            <caption className="sr-only">Tokens of {agent.name}</caption>
            <thead className={HINT}>
              <tr>
                <th scope="col" className="py-1 pr-3 font-normal">
                  Label
                </th>
                <th scope="col" className="py-1 pr-3 font-normal">
                  State
                </th>
                <th scope="col" className="py-1 pr-3 font-normal">
                  Expires
                </th>
                <th scope="col" className="py-1 pr-3 font-normal max-sm:hidden">
                  Last used
                </th>
                <th scope="col" className="py-1 font-normal">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {live.map(tokenRow)}
              {live.length === 0 && (
                <tr className="border-t border-slate-200 dark:border-slate-800">
                  <td colSpan={5} className="py-2 text-muted">
                    No live token.
                  </td>
                </tr>
              )}
              {ended.length > 0 && (
                <tr className="border-t border-slate-200 dark:border-slate-800">
                  <td colSpan={5} className="py-2">
                    <button
                      type="button"
                      aria-expanded={endedOpen}
                      aria-controls={`${ids}-ended`}
                      onClick={() => {
                        setEndedOpen(!endedOpen);
                      }}
                      className={BUTTON.secondary}
                    >
                      {plural(ended.length, "ended token", "ended tokens")}
                    </button>
                  </td>
                </tr>
              )}
            </tbody>
            {ended.length > 0 && (
              <tbody id={`${ids}-ended`} hidden={!endedOpen}>
                {ended.map(tokenRow)}
              </tbody>
            )}
          </table>
        </div>
      )}

      <form
        aria-label={`New token for ${agent.name}`}
        className="flex flex-wrap items-end gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (issueDisabled) return;
          issue.mutate();
        }}
      >
        <Labelled label="Token label">
          {(id) => (
            <input
              id={id}
              autoComplete="off"
              readOnly={issue.isPending}
              value={label}
              placeholder="The day it is issued"
              onChange={(event) => {
                setLabel(event.target.value);
              }}
              className={`max-w-full ${FIELD}`}
            />
          )}
        </Labelled>
        <Labelled label="Life in days">
          {(id) => (
            <input
              id={id}
              type="number"
              min={1}
              max={365}
              required
              readOnly={issue.isPending}
              value={days}
              onChange={(event) => {
                setDays(event.target.value);
              }}
              className={`w-24 max-w-full ${FIELD}`}
            />
          )}
        </Labelled>
        <Answer notice={answerAt("issue")} />
        <button
          ref={issueButton}
          type="submit"
          aria-label={`Issue a token for ${agent.name}`}
          {...readiness(readOnly, issue.isPending)}
          className={SECONDARY}
        >
          Issue token
        </button>
      </form>
      {issued.map((one) => (
        <NewToken
          key={one.token}
          said={`Issued a token for ${agent.name}.`}
          label={
            issued.length > 1
              ? `Token for ${agent.name} (${one.label}, token ${String(one.id)})`
              : `Token for ${agent.name}`
          }
          token={one.token}
          onDone={() => {
            setIssued((old) => old.filter((other) => other !== one));
            issueButton.current?.focus();
          }}
        />
      ))}
      <p className={HINT}>
        Two tokens can be live at once, so a new one can start before the old
        one is revoked.
      </p>

      <div className="flex flex-col gap-1 border-t border-slate-200 pt-3 dark:border-slate-800">
        <p className={HINT}>
          Removing the agent ends its tokens and discards its drafts.
        </p>
        <DestructiveAction
          label="Remove"
          ariaLabel={`Remove ${agent.name}`}
          confirmLabel="Confirm remove"
          confirmAriaLabel={`Confirm remove of ${agent.name}`}
          pending={remove.isPending}
          disabledReason={readOnly ? READ_ONLY_REASON : undefined}
          onConfirm={() => {
            remove.mutate();
          }}
        />
        <Answer notice={answerAt("remove")} />
      </div>
    </section>
  );
}

/** How a token's state reads. */
function stateWords(state: AgentToken["state"]): string {
  switch (state) {
    case "live":
      return "Live";
    case "expired":
      return "Expired";
    case "revoked":
      return "Revoked";
    default:
      return state;
  }
}
