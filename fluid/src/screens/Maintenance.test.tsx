/**
 * Maintenance: what the knowledge needs next.
 *
 * The screen is a report rather than a workbench, and everything pinned here
 * follows from that. The queue arrives ranked and is drawn under the catalog's
 * own four families, so a reader sees the shape of the backlog rather than a
 * flat hundred rows. A finding names the engram it fired on and links there,
 * because the usual thing to do about one is to go and read the engram - and a
 * finding with no engram behind it says its subject in plain text instead,
 * rather than being dropped and counted. A judgment finding says what it is on
 * its face: a question for a person, never a change to apply. And an empty
 * queue is good news, so it is never dressed as a failure - the one thing on
 * this screen that must never wear an alert.
 *
 * The writes it does offer are pinned to the same rule. Looking records
 * nothing: acknowledging, un-acknowledging and deleting an orphaned attachment
 * each go out on a press and on nothing else, and what an acknowledgment
 * silences is counted under the queue whether or not anybody asks to see it.
 */

import {
  act,
  fireEvent,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import { defined } from "../test/assert";
import type { Answer } from "../test/harness";
import {
  answersFor,
  meResponse,
  renderApp,
  userFixture,
} from "../test/harness";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

const apiMock = vi.mocked(api);

/** One sweep with a finding in each family, in the engine's own shape. */
function evolvePayload(overrides: Record<string, unknown> = {}) {
  return {
    scope: {
      domains: ["eng", "ops"],
      families: [],
      rules: [],
      min_priority: null,
      today: "2026-08-17",
    },
    engrams_scanned: 42,
    unparsed: 0,
    total: 3,
    page: 1,
    limit: 100,
    count: 3,
    families: [
      { family: "temporal", findings: 1 },
      { family: "structure", findings: 1 },
      { family: "redundancy", findings: 1 },
    ],
    queue: [
      {
        n: 1,
        priority: 90,
        rule: "V005",
        class: "mechanical",
        domain: "eng",
        permalink: "notes/old-way",
        title: "The old way",
        line: null,
        finding: "supersedes target still current",
        evidence: "supersedes eng/new-way; new-way is stable",
        fix: "retire the old engram and wire superseded_by",
      },
      {
        n: 2,
        priority: 80,
        rule: "V201",
        class: "judgment",
        domain: "ops",
        permalink: "runbooks/restart",
        title: "Restarting the daemon",
        line: 12,
        finding: "near-duplicate content",
        evidence: "0.91 overlap with ops/runbooks/restart-service",
        fix: "merge into the richer engram and supersede the other",
      },
      {
        n: 3,
        priority: 55,
        rule: "V101",
        class: "mechanical",
        domain: "eng",
        permalink: "alpha",
        title: "Alpha",
        line: 7,
        finding: "live reference to retired",
        evidence: "links_to eng/old-way, which is deprecated",
        fix: "repoint at the successor named in the evidence",
      },
    ],
    actions: [
      { rule: "V005", instruction: "Complete the retirement in both halves." },
      { rule: "V101", instruction: "Repoint it at the successor." },
      { rule: "V201", instruction: "Merge into the richest one." },
    ],
    acknowledged: {
      total: 0,
      by_family: { temporal: 0, structure: 0, redundancy: 0 },
    },
    guidance: "This queue changes nothing by itself.",
    truncations: [],
    ...overrides,
  };
}

/** An orphaned attachment: the subject is the file, so there is no engram. */
function orphanFinding() {
  return {
    n: 4,
    priority: 55,
    rule: "V108",
    class: "judgment",
    domain: "eng",
    permalink: "",
    title: "assets/2026/08/orphan.png",
    line: null,
    finding: "no engram references or claims this attachment",
    evidence: "12 KiB, image/png; no engram references or claims it",
    fix: "delete assets/2026/08/orphan.png or analyze it into an engram",
  };
}

/** A sweep whose structure family holds an anchorless finding as well. */
function orphanPayload() {
  const base = evolvePayload();
  return evolvePayload({
    total: 4,
    count: 4,
    families: [
      { family: "temporal", findings: 1 },
      { family: "structure", findings: 2 },
      { family: "redundancy", findings: 1 },
    ],
    queue: [...base.queue, orphanFinding()],
    actions: [
      ...base.actions,
      { rule: "V108", instruction: "Delete it, or analyze it into an engram." },
    ],
  });
}

/** One acknowledgment holding a finding out of the queue. */
function suppressedPayload() {
  return evolvePayload({
    acknowledged: {
      total: 1,
      by_family: { temporal: 0, structure: 1, redundancy: 0 },
    },
  });
}

/** The same sweep, asked for the silenced finding as well. */
function includingSuppressedPayload() {
  const base = evolvePayload();
  return evolvePayload({
    total: 4,
    count: 4,
    families: [
      { family: "temporal", findings: 1 },
      { family: "structure", findings: 2 },
      { family: "redundancy", findings: 1 },
    ],
    queue: [
      ...base.queue,
      {
        n: 4,
        priority: 45,
        rule: "V104",
        class: "mechanical",
        domain: "eng",
        permalink: "beta",
        title: "Beta",
        line: null,
        finding: "orphan",
        evidence: "no inbound or outbound reference",
        fix: "link it into the neighbourhood its tags suggest",
        acknowledged: true,
        ack_note: "a deliberate island",
      },
    ],
    acknowledged: {
      total: 1,
      by_family: { temporal: 0, structure: 1, redundancy: 0 },
    },
  });
}

/**
 * One engram raising two semantic-twin findings, which is the only shape where
 * the engram and the rule do not name the finding: each row carries the pair it
 * fired on, and that pair is what an acknowledgment has to be given for.
 */
function twinPayload() {
  const base = evolvePayload();
  return evolvePayload({
    total: 5,
    count: 5,
    families: [
      { family: "temporal", findings: 1 },
      { family: "structure", findings: 1 },
      { family: "redundancy", findings: 1 },
      { family: "meaning", findings: 2 },
    ],
    queue: [
      ...base.queue,
      {
        n: 4,
        priority: 75,
        rule: "V301",
        class: "judgment",
        domain: "eng",
        permalink: "hub",
        title: "Hub",
        line: null,
        finding: "semantic twin of eng/first",
        evidence: "lead-vector cosine 0.94 at or above 0.88; twin: eng/first",
        fix: "read both then merge and supersede or link and acknowledge",
        scope: "eng/first, eng/hub",
      },
      {
        n: 5,
        priority: 75,
        rule: "V301",
        class: "judgment",
        domain: "eng",
        permalink: "hub",
        title: "Hub",
        line: null,
        finding: "semantic twin of eng/second",
        evidence: "lead-vector cosine 0.91 at or above 0.88; twin: eng/second",
        fix: "read both then merge and supersede or link and acknowledge",
        scope: "eng/hub, eng/second",
      },
    ],
    actions: [
      ...base.actions,
      { rule: "V301", instruction: "Read both, then merge or link them." },
    ],
  });
}

/** The same hub with one of its two pairs already silenced. */
function acknowledgedTwinPayload() {
  const twins = twinPayload();
  return evolvePayload({
    ...twins,
    queue: twins.queue.map((finding) =>
      finding.rule === "V301" && finding.n === 4
        ? {
            ...finding,
            acknowledged: true,
            ack_note: "distinct, linked",
            ack_scope: "eng/first, eng/hub",
          }
        : finding,
    ),
  });
}

/** One possible contradiction between two engrams, in the engine's own shape. */
function contradictionPayload() {
  return evolvePayload({
    total: 1,
    count: 1,
    families: [{ family: "meaning", findings: 1 }],
    queue: [
      {
        n: 1,
        priority: 85,
        rule: "V302",
        class: "judgment",
        domain: "eng",
        permalink: "ci-runtime",
        title: "CI runtime",
        line: 7,
        finding:
          'Possible contradiction: line 7 of "CI runtime" and line 5 of "Node version" read as contradicting at probability 0.91, line similarity 0.90, and 1 more line pair',
        evidence:
          "eng/ci-runtime line 7; eng/node-version line 5; probability 0.91; similarity 0.90; model mdeberta-v3-base-xnli-2mil7",
        fix: "read both then supersede the older (valid_to set to the real date), correct the stale line or acknowledge V302",
        scope: "eng/ci-runtime, eng/node-version, aaaa, bbbb",
        counterpart: "node-version",
        counterpart_title: "Node version",
        counterpart_line: 5,
        probability: 0.91,
        similarity: 0.9,
        line_text: "The build uses Node 20",
        counterpart_line_text: "The build uses Node 18",
        more_line_pairs: 1,
      },
    ],
    actions: [
      {
        rule: "V302",
        summary: "possible contradiction",
        instruction:
          "The model read these two observations as contradicting each other.",
      },
    ],
    acknowledged: {
      total: 0,
      by_family: { temporal: 0, structure: 0, redundancy: 0, meaning: 0 },
    },
  });
}

/** A sweep whose acknowledgment was given for evidence that has since moved. */
function stalePayload() {
  const base = evolvePayload();
  return evolvePayload({
    queue: base.queue.map((finding) =>
      finding.rule === "V101"
        ? { ...finding, ack_stale: true, ack_note: "lineage citation, keep" }
        : finding,
    ),
  });
}

/**
 * A sweep whose result did not fit the page it was asked for.
 *
 * The engine ranks the whole result and answers a page of it, and its family
 * counts are over the whole result rather than over the page - which is the one
 * arrangement where a heading's count and the tally's count for the same word
 * are both right and different.
 */
function cappedPayload() {
  return evolvePayload({
    total: 250,
    limit: 100,
    families: [
      { family: "temporal", findings: 120 },
      { family: "structure", findings: 80 },
      { family: "redundancy", findings: 50 },
    ],
  });
}

/**
 * A sweep that found nothing at all.
 *
 * Takes overrides for the same reason `evolvePayload` does: a cap can fire
 * with an empty page (V302's pair cap is the case in point), and that is a
 * different question from what the queue itself holds.
 */
function cleanPayload(overrides: Record<string, unknown> = {}) {
  return evolvePayload({
    total: 0,
    count: 0,
    families: [],
    queue: [],
    actions: [],
    ...overrides,
  });
}

/**
 * The registered domains, which is where the filter's choices come from.
 *
 * `archive` is the point of it: it has nothing in the sweep below, and it is
 * still offered, because a domain whose work never ranks into the page is
 * exactly the domain somebody needs to be able to ask about.
 */
function listing() {
  return {
    behavior: ["Search before answering from memory."],
    domains: [
      { name: "archive", kind: "file", engrams: 9, when_to_use: [] },
      { name: "eng", kind: "file", engrams: 4, when_to_use: [] },
      { name: "ops", kind: "file", engrams: 2, when_to_use: [] },
    ],
  };
}

/** The app, signed in, with whatever this test wants `/evolve` to answer. */
function serve(routes: Record<string, Answer> = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture() }),
      "/domains": listing,
      "/evolve": () => evolvePayload(),
      ...routes,
    }),
  );
}

/** Serve the sweep, open the screen and wait for the queue to land. */
async function open(routes: Record<string, Answer> = {}): Promise<void> {
  serve(routes);
  renderApp("/maintenance");
  await screen.findByRole("heading", {
    name: "Maintenance",
  });
}

/** Every path the app asked for, in order. */
function requested(): string[] {
  return apiMock.mock.calls.map((call) => call[0]);
}

/** Just the sweeps. */
function sweeps(): string[] {
  return requested().filter((path) => path.startsWith("/evolve"));
}

/** One family's section, once it has been drawn. */
function section(name: RegExp): Promise<HTMLElement> {
  return screen.findByRole("region", { name });
}

/** The findings of a section. */
function rows(region: HTMLElement): HTMLElement[] {
  return within(region).getAllByRole("listitem");
}

/** The JSON body a write went out with. */
function sentBody(init: RequestInit | undefined): unknown {
  const body = init?.body;
  if (typeof body !== "string") {
    throw new Error("expected the write to carry a JSON body");
  }
  return JSON.parse(body) as unknown;
}

/** The disclosure panel a "How to work this" button controls. */
function panelOf(disclose: HTMLElement): HTMLElement {
  const id = disclose.getAttribute("aria-controls");
  const panel = id === null ? null : document.getElementById(id);
  if (panel === null) {
    throw new Error("expected the disclosure to control a panel");
  }
  return panel;
}

/** The finding row a piece of its text sits in. */
function rowOf(text: HTMLElement): HTMLElement {
  const row = text.closest("li");
  if (row === null) {
    throw new Error("expected that text to sit inside a finding row");
  }
  return row;
}

/** The domain filter. */
function domainFilter(): HTMLSelectElement {
  return screen.getByLabelText<HTMLSelectElement>("Domain");
}

/** One of the family chips. */
function familyChip(name: string): HTMLElement {
  return screen.getByRole("button", { name, pressed: false });
}

/** The sweep the app asked for last. */
function lastSweep(): string {
  const asked = sweeps();
  const last = asked.at(-1);
  if (last === undefined) {
    throw new Error("expected the screen to have swept at least once");
  }
  return last;
}

beforeEach(() => {
  apiMock.mockReset();
});

describe("the maintenance screen", () => {
  it("groups the queue by family, in the catalog's own order", async () => {
    await open();

    // Scoped to the screen: the frame's sidebar heads its domain listing with
    // a second-level heading of its own.
    const body = await screen.findByRole("main");
    const headings = (
      await within(body).findAllByRole("heading", { level: 2 })
    ).map((heading) => heading.textContent ?? "");
    expect(headings).toHaveLength(3);
    expect(headings[0]).toMatch(/^Temporal/);
    expect(headings[1]).toMatch(/^Structure/);
    expect(headings[2]).toMatch(/^Redundancy/);
    // One finding under each, which is what the ranked queue held.
    expect(rows(await section(/^Temporal/))).toHaveLength(1);
    expect(rows(await section(/^Structure/))).toHaveLength(1);
    expect(rows(await section(/^Redundancy/))).toHaveLength(1);
  });

  it("draws a priority badge and a class chip on every finding", async () => {
    await open();

    const [row] = rows(await section(/^Temporal/));

    // Each chip says what it is a value of, for a reader who hears the row
    // rather than seeing three coloured blocks in a line.
    expect(row).toHaveTextContent("Priority 90");
    expect(row).toHaveTextContent("Rule V005");
    expect(row).toHaveTextContent("Finding class mechanical");
    expect(row).toHaveTextContent("supersedes target still current");
    // The judgment finding says what it is, on its face: it is a question for
    // a person rather than a change to apply.
    const [judgment] = rows(await section(/^Redundancy/));
    expect(judgment).toHaveTextContent("judgment");
  });

  it("links a finding to the engram it fired on", async () => {
    await open();

    const temporal = await section(/^Temporal/);
    const link = within(temporal).getByRole("link", { name: "The old way" });

    // Built the way every link to an engram is built, so a multi-segment
    // permalink keeps its slashes rather than becoming one escaped segment.
    expect(link).toHaveAttribute("href", "/d/eng/e/notes/old-way");
  });

  it("offers the per-rule instruction where the rule fired", async () => {
    await open();

    const temporal = await section(/^Temporal/);
    const disclose = within(temporal).getByRole("button", {
      name: /how to work this/i,
    });
    expect(disclose).toHaveAttribute("aria-expanded", "false");
    // Drawn and hidden rather than absent: the button names this element at
    // all times, so the element is there at all times.
    expect(
      within(temporal).getByText("Complete the retirement in both halves."),
    ).not.toBeVisible();

    await userEvent.click(disclose);

    expect(
      await within(temporal).findByText(
        "Complete the retirement in both halves.",
      ),
    ).toBeVisible();
    expect(disclose).toHaveAttribute("aria-expanded", "true");
    // A sweep that sends no summary gets no heading line invented for it: the
    // panel is the instruction and nothing else.
    expect(panelOf(disclose).textContent).toBe(
      "Complete the retirement in both halves.",
    );
  });

  it("heads the instruction with the catalog's own summary of the rule", async () => {
    // The summary is the rule in four words and the instruction is the
    // paragraph under it. Both come off the wire, so neither is derived from
    // the other and the heading is the catalog's wording rather than a
    // truncation of the body.
    await open({
      "/evolve": () =>
        evolvePayload({
          actions: [
            {
              rule: "V005",
              summary: "supersedes target still current",
              instruction: "Complete the retirement in both halves.",
            },
          ],
        }),
    });

    const temporal = await section(/^Temporal/);
    const disclose = within(temporal).getByRole("button", {
      name: /how to work this/i,
    });
    // Folded away, the heading is as unreadable as the paragraph under it.
    // The catalog says the rule in the same words the row's finding line does,
    // and the heading of the rule's group says them too.
    const [overTheGroup, onTheRow, inThePanel] = within(temporal).getAllByText(
      "supersedes target still current",
    );
    expect(overTheGroup).toBeVisible();
    expect(onTheRow).toBeVisible();
    expect(inThePanel).not.toBeVisible();

    await userEvent.click(disclose);

    const panel = panelOf(disclose);
    expect(
      within(panel).getByText("supersedes target still current"),
    ).toBeVisible();
    expect(
      within(panel).getByText("Complete the retirement in both halves."),
    ).toBeVisible();
  });

  it("keeps the engine's guidance behind one button above the queue", async () => {
    await open();
    await section(/^Temporal/);

    // The legend the class chips are shorthand for. It belongs to the sweep
    // rather than to a row, so it is said once rather than on every finding -
    // `getByText` is the assertion that it is exactly once.
    const guidance = screen.getByText("This queue changes nothing by itself.");
    expect(guidance).not.toBeVisible();
    const disclose = screen.getByRole("button", {
      name: "How to work this: the whole queue",
    });
    expect(disclose).toHaveAttribute("aria-expanded", "false");
    expect(panelOf(disclose)).toContainElement(guidance);

    await userEvent.click(disclose);

    expect(disclose).toHaveAttribute("aria-expanded", "true");
    expect(guidance).toBeVisible();
    expect(disclose).toHaveFocus();
  });

  it("re-sweeps the server when a domain is chosen", async () => {
    await open();
    await section(/^Temporal/);
    const before = sweeps().length;

    await userEvent.selectOptions(domainFilter(), "ops");

    // The whole of the fix: the engine ranks and caps the result, so filtering
    // the page that came back could only ever show the part of ops that
    // already survived somebody else's ranking. It is asked again, scoped.
    await waitFor(() => {
      expect(sweeps().length).toBeGreaterThan(before);
    });
    expect(lastSweep()).toContain("domains=ops");
  });

  it("marks the queue busy while the re-scoped sweep is still running", async () => {
    let asked = 0;
    let land: (() => void) | null = null;
    await open({
      "/evolve": () => {
        asked += 1;
        if (asked === 1) {
          return evolvePayload();
        }
        // The second sweep is held open, which is the window this is about:
        // the heaviest read the API has, with a filter already reading as
        // chosen above rows that answer a different question.
        return new Promise((resolve) => {
          land = () => {
            resolve(evolvePayload());
          };
        });
      },
    });
    await section(/^Temporal/);

    await userEvent.selectOptions(domainFilter(), "ops");

    // The previous answer stays drawn - the controls have to stay under the
    // reader's hand - and says out loud that it is not the answer yet.
    await waitFor(() => {
      expect(screen.getByText(/engrams swept/)).toHaveAttribute(
        "aria-busy",
        "true",
      );
    });
    expect(
      defined(screen.getByText("The old way").closest("[aria-busy]")),
    ).toHaveAttribute("aria-busy", "true");

    await act(async () => {
      land?.();
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(screen.getByText(/engrams swept/)).toHaveAttribute(
        "aria-busy",
        "false",
      );
    });
  });

  it("offers every registered domain, not only the ones on the page", async () => {
    await open();
    await section(/^Temporal/);

    // `archive` has no finding in this sweep at all. It is on offer anyway:
    // the choices come from the domain listing, and a domain whose work never
    // ranks into the page is exactly the one worth asking about.
    const options = within(domainFilter())
      .getAllByRole("option")
      .map((option) => option.textContent);
    expect(options).toEqual(["Every domain", "archive", "eng", "ops"]);
  });

  it("lets the domain select shrink below its longest option", async () => {
    await open();
    await section(/^Temporal/);

    expect(domainFilter()).toHaveClass("min-w-0", "flex-1");
    expect(domainFilter().parentElement).toHaveClass("min-w-0", "max-w-full");
  });

  it("breaks a long domain name and every other word of a finding", async () => {
    const name = "harbormasterlogbook".repeat(4).slice(0, 64);
    const [first] = evolvePayload().queue;
    await open({
      "/evolve": () =>
        evolvePayload({
          guidance: name,
          truncations: [name],
          queue: [{ ...first, domain: name, evidence: `about ${name}` }],
        }),
    });
    const temporal = await section(/^Temporal/);
    const caption = within(temporal).getByText(name);
    expect(caption.closest("li")).toHaveClass("wrap-anywhere");
    // The guidance, which is folded.
    expect(screen.getByText(name, { selector: "p" })).toHaveClass(
      "wrap-anywhere",
    );
    expect(screen.getByText(/^Some domains were capped/)).toHaveClass(
      "wrap-anywhere",
    );
  });

  it("re-sweeps the server when a family is chosen", async () => {
    await open();
    await section(/^Temporal/);
    const before = sweeps().length;

    await userEvent.click(familyChip("Temporal"));

    // Same reason as the domain filter, and the reported one: a capped page
    // ranked across every family can hold one temporal finding while the
    // engine's own count says eight.
    await waitFor(() => {
      expect(sweeps().length).toBeGreaterThan(before);
    });
    expect(lastSweep()).toContain("families=temporal");
    expect(
      screen.getByRole("button", { name: "Temporal", pressed: true }),
    ).toBeVisible();
  });

  it("asks about no family in particular until one is pressed", async () => {
    await open();
    await section(/^Temporal/);

    // Nothing pressed is every family, which is what the engine reads an empty
    // filter as: the parameter is left off rather than sent empty.
    expect(lastSweep()).not.toContain("families=");
  });

  it("counts what is drawn, and names the whole queue as the whole queue", async () => {
    await open();

    // Nothing capped and nothing filtered: the page IS the queue, so the
    // family counts need no qualifier - they are the counts above the rows.
    expect(
      await screen.findByText(
        "42 engrams swept, 3 findings. Temporal 1, Structure 1, Redundancy 1.",
      ),
    ).toBeVisible();
  });

  it("says a capped page is a page, and what the whole of it holds", async () => {
    await open({ "/evolve": cappedPayload });

    // The heading over the temporal rows counts one finding; the breakdown
    // counts 120. Both are right, and the prefix is what keeps the same word
    // carrying two numbers from reading as a contradiction.
    expect(
      await screen.findByText(
        "42 engrams swept, 3 of 250 findings. Everything waiting: Temporal 120, Structure 80, Redundancy 50.",
      ),
    ).toBeVisible();
    expect(
      (await screen.findByRole("heading", { name: /^Temporal/ })).textContent,
    ).toMatch(/1 finding/);
  });

  it("counts the scoped sweep, with no second smaller number beside it", async () => {
    await open();
    await section(/^Temporal/);

    await userEvent.selectOptions(domainFilter(), "ops");
    await waitFor(() => {
      expect(lastSweep()).toContain("domains=ops");
    });

    // The filters are inputs to the sweep, so what came back IS the result for
    // the scope somebody chose. There is no page-versus-filter gap left to
    // narrate, and narrating one would invent a base nobody asked about.
    expect(
      await screen.findByText(
        "42 engrams swept, 3 findings. Temporal 1, Structure 1, Redundancy 1.",
      ),
    ).toBeVisible();
  });

  it("does not sweep again when the window comes back", async () => {
    await open();
    await section(/^Temporal/);
    const before = sweeps().length;

    // The sweep is the heaviest read this API has, and this screen is a
    // snapshot with a Refresh button on it: alt-tabbing back to a page left
    // open is not somebody asking for it again.
    window.dispatchEvent(new Event("visibilitychange"));
    document.dispatchEvent(new Event("visibilitychange"));
    window.dispatchEvent(new Event("focus"));
    // Flushed rather than merely awaited: a refetch that should not have
    // started has to be given every chance to reach the stub, or the count
    // below passes by being taken too early.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    expect(sweeps()).toHaveLength(before);
  });

  it("says an empty queue is good news rather than a failure", async () => {
    // Wrapped rather than passed bare: `cleanPayload` now takes overrides, and
    // a route handler is called with the path as its first argument.
    await open({ "/evolve": () => cleanPayload() });

    expect(await screen.findByText(/nothing is waiting/i)).toBeVisible();
    // The one thing on this screen that must never wear an alert.
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("sweeps again when asked to", async () => {
    await open();
    await section(/^Temporal/);
    const before = sweeps().length;

    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));

    await waitFor(() => {
      expect(sweeps().length).toBeGreaterThan(before);
    });
  });

  it("names any cap that fired, quietly, under the queue", async () => {
    await open({
      "/evolve": () =>
        evolvePayload({ truncations: ["eng - findings capped at 200"] }),
    });

    expect(
      await screen.findByText(/eng - findings capped at 200/),
    ).toBeVisible();
  });

  it("names a cap even when the queue it capped is otherwise empty", async () => {
    // V302's pair cap can leave nothing in the page at all - the note that
    // some pairs were not scored yet, or that the model is blocked, still has
    // to be said, or a reader sees good news that is really an incomplete
    // sweep. Both strings are the engine's own
    // (crates/index/src/sweep/contradictions.rs), not invented for this test.
    await open({
      "/evolve": () =>
        cleanPayload({
          truncations: [
            "V302: 3 related pairs not scored yet (the daemon scores them after embedding)",
            "V302: related pairs not counted: the contradiction model could not be loaded (crystalline status and crystalline doctor say why; setting evolve.contradictions again or restarting the daemon retries)",
          ],
        }),
    });

    expect(await screen.findByText(/nothing is waiting/i)).toBeVisible();
    expect(
      await screen.findByText(/3 related pairs not scored yet/),
    ).toBeVisible();
    expect(
      screen.getByText(/contradiction model could not be loaded/),
    ).toBeVisible();
  });

  it("says the server's own words when the sweep fails", async () => {
    await open({
      "/evolve": () => {
        throw new ApiProblem(403, "forbidden", "this account may not sweep");
      },
    });

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "this account may not sweep",
    );
  });
});

/**
 * The queue for somebody who is not looking at it.
 *
 * A page of a hundred rows drawn from one component is where identical
 * accessible names come from, and "How to work this" said thirty times is a
 * list of buttons nobody can choose between. Each disclosure is named by the
 * finding it belongs to, it says which panel it opens, and pressing the one
 * control that reloads the page leaves the keyboard where it was.
 */
describe("working the queue from the keyboard", () => {
  it("names each disclosure by the finding it belongs to", async () => {
    await open();
    await section(/^Temporal/);

    const body = await screen.findByRole("main");
    const names = within(body)
      .getAllByRole("button", { name: /how to work this/i })
      .map((button) => button.getAttribute("aria-label"));

    // The rule and its subject, in the families' own order: three names, all
    // different, each one enough to choose by.
    expect(names.filter((name) => name !== null)).toEqual([
      "How to work this: V005 on The old way",
      "How to work this: V101 on Alpha",
      "How to work this: V201 on Restarting the daemon",
    ]);
  });

  it("points the disclosure at the panel it opens", async () => {
    await open();

    const temporal = await section(/^Temporal/);
    const disclose = within(temporal).getByRole("button", {
      name: /how to work this/i,
    });
    const panelId = disclose.getAttribute("aria-controls");
    expect(panelId).not.toBeNull();

    await userEvent.click(disclose);

    // Everything the disclosure opened sits inside the element it names, the
    // heading line included, so following the control lands on the whole
    // panel rather than on the paragraph at the bottom of it.
    await within(temporal).findByText(
      "Complete the retirement in both halves.",
    );
    expect(panelOf(disclose)).toContainElement(
      within(temporal).getByText("Complete the retirement in both halves."),
    );
  });

  it("keeps the panel in the document while it is folded away", async () => {
    // An `aria-controls` that names nothing is a broken reference rather than
    // a closed one: a reader who follows it lands nowhere, and some clients
    // read the dangling id as a control that does not work at all. So the
    // panel is drawn whenever the button names it and the `hidden` attribute
    // is what folds it away.
    await open();

    const temporal = await section(/^Temporal/);
    const disclose = within(temporal).getByRole("button", {
      name: /how to work this/i,
    });

    expect(panelOf(disclose)).toHaveAttribute("hidden");
    expect(panelOf(disclose)).not.toBeVisible();

    await userEvent.click(disclose);

    expect(panelOf(disclose)).not.toHaveAttribute("hidden");
    expect(panelOf(disclose)).toBeVisible();

    await userEvent.click(disclose);

    // Closing folds it back rather than taking it out of the document again.
    expect(panelOf(disclose)).toHaveAttribute("hidden");
    expect(disclose).toHaveAttribute("aria-expanded", "false");
  });

  it("keeps Refresh under the keyboard while the sweep it asked for runs", async () => {
    // The second sweep is held open, so the state under test is a state the
    // test is standing in rather than one it hopes to catch.
    let land = () => {};
    const landed = new Promise<void>((resolve) => {
      land = resolve;
    });
    let holding = false;
    await open({
      "/evolve": async () => {
        if (holding) {
          await landed;
        }
        return evolvePayload();
      },
    });
    await section(/^Temporal/);
    const refresh = screen.getByRole("button", { name: "Refresh" });
    const before = sweeps().length;
    holding = true;

    await userEvent.click(refresh);

    // It used to disable itself for the length of the sweep, which in a
    // browser takes the focus off it and leaves the keyboard on the document -
    // and this is the only control in the header, so there is nothing next to
    // land on. It says it is busy instead and stays where it was.
    await waitFor(() => {
      expect(sweeps().length).toBeGreaterThan(before);
    });
    expect(refresh).toBeEnabled();
    expect(refresh).toHaveAttribute("aria-busy", "true");
    expect(refresh).toHaveFocus();

    land();

    await waitFor(() => {
      expect(refresh).toHaveAttribute("aria-busy", "false");
    });
    expect(refresh).toHaveFocus();
  });
});

/**
 * A finding that names no engram.
 *
 * Several rules are about a domain rather than about any one engram - an
 * orphaned attachment, a drifted tag vocabulary - and they arrive with an
 * empty permalink. They used to be counted and never drawn, which is a queue
 * that says four and shows three. The subject is still shown, as the plain
 * text it is: a link to an engram that does not exist would be the very thing
 * the finding is about.
 */
describe("a finding with no engram behind it", () => {
  it("names its subject in plain text rather than as a link", async () => {
    await open({ "/evolve": orphanPayload });

    const structure = await section(/^Structure/);
    const [, orphan] = rows(structure);

    expect(orphan).toHaveTextContent("assets/2026/08/orphan.png");
    expect(
      within(structure).queryByRole("link", {
        name: "assets/2026/08/orphan.png",
      }),
    ).toBeNull();
    // Counted and drawn: the tally and the rows agree.
    expect(
      await screen.findByText(
        "42 engrams swept, 4 findings. Temporal 1, Structure 2, Redundancy 1.",
      ),
    ).toBeVisible();
  });

  it("offers no acknowledgment, because there is nowhere to record one", async () => {
    await open({ "/evolve": orphanPayload });

    const [, orphan] = rows(await section(/^Structure/));

    // An acknowledgment lives in an engram's frontmatter. This finding has no
    // engram, so the action would be a button with nowhere to write.
    expect(
      within(defined(orphan, "the orphan row")).queryByRole("button", {
        name: /acknowledge/i,
      }),
    ).toBeNull();
  });

  it("deletes an orphaned attachment once the file has been named", async () => {
    const removals: (RequestInit | undefined)[] = [];
    await open({
      "/evolve": orphanPayload,
      "/domains/eng/files/assets/2026/08/orphan.png": (_path, init) => {
        removals.push(init);
        return undefined;
      },
    });
    const before = sweeps().length;
    const orphan = defined(
      rows(await section(/^Structure/))[1],
      "the orphan row",
    );

    await userEvent.click(
      within(orphan).getByRole("button", { name: "Delete attachment" }),
    );

    // The confirm names the file, because deleting bytes is irreversible.
    expect(orphan).toHaveTextContent(/Delete assets\/2026\/08\/orphan\.png\?/);

    await userEvent.click(
      within(orphan).getByRole("button", { name: "Delete" }),
    );

    await waitFor(() => {
      expect(removals).toHaveLength(1);
    });
    expect(removals[0]?.method).toBe("DELETE");
    // The exact path the sweep named, read off the row's own field rather than
    // off whatever the row is drawn with.
    expect(
      requested().filter((path) => path.startsWith("/domains/eng/files/")),
    ).toEqual(["/domains/eng/files/assets/2026/08/orphan.png"]);
    // The queue it was drawn from is stale the moment the file is gone.
    await waitFor(() => {
      expect(sweeps().length).toBeGreaterThan(before);
    });
  });

  it("offers no delete for an orphan row that names no path", async () => {
    // The display title has a fallback chain - it ends at the domain name -
    // and the delete deliberately has none. A row with no path names no file,
    // so the irreversible action is simply not there rather than aimed at
    // `eng` because that is what the heading says.
    const pathless = { ...orphanFinding() };
    delete (pathless as { title?: string }).title;
    const base = evolvePayload();
    await open({
      "/evolve": () =>
        evolvePayload({
          total: 4,
          count: 4,
          families: [
            { family: "temporal", findings: 1 },
            { family: "structure", findings: 2 },
            { family: "redundancy", findings: 1 },
          ],
          queue: [...base.queue, pathless],
        }),
    });

    const orphan = defined(
      rows(await section(/^Structure/))[1],
      "the orphan row",
    );
    expect(orphan).toHaveTextContent("eng");
    expect(
      within(orphan).queryByRole("button", { name: "Delete attachment" }),
    ).toBeNull();
  });

  it("asks before it deletes, and takes no for an answer", async () => {
    const removals: unknown[] = [];
    await open({
      "/evolve": orphanPayload,
      "/domains/eng/files/assets/2026/08/orphan.png": () => {
        removals.push(true);
        return undefined;
      },
    });
    const orphan = defined(
      rows(await section(/^Structure/))[1],
      "the orphan row",
    );

    await userEvent.click(
      within(orphan).getByRole("button", { name: "Delete attachment" }),
    );
    await userEvent.click(
      within(orphan).getByRole("button", { name: "Cancel" }),
    );

    expect(removals).toEqual([]);
    expect(
      within(orphan).getByRole("button", { name: "Delete attachment" }),
    ).toBeVisible();
  });
});

/**
 * Acknowledging: ruling a finding intentional so future sweeps stop raising
 * it, without the queue ever shrinking quietly.
 *
 * Viewing still records nothing. Every write on this screen is a button
 * somebody pressed, and what those writes silence is said out loud underneath
 * the queue with a way to look at it.
 */
describe("acknowledging a finding", () => {
  it("posts the engram, the rule and the note somebody typed, then sweeps again", async () => {
    const acks: (RequestInit | undefined)[] = [];
    await open({
      "/domains/eng/evolve/ack": (_path, init) => {
        acks.push(init);
        return undefined;
      },
    });
    const before = sweeps().length;
    const row = defined(rows(await section(/^Temporal/))[0], "the first row");

    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );
    await userEvent.type(
      within(row).getByLabelText(/why is this intentional/i),
      "the lineage citation is deliberate",
    );
    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );

    await waitFor(() => {
      expect(acks).toHaveLength(1);
    });
    expect(sentBody(acks[0])).toEqual({
      permalink: "notes/old-way",
      rule: "V005",
      note: "the lineage citation is deliberate",
    });
    expect(acks[0]?.method).toBe("POST");
    await waitFor(() => {
      expect(sweeps().length).toBeGreaterThan(before);
    });
  });

  it("takes an acknowledgment with no note at all", async () => {
    const acks: (RequestInit | undefined)[] = [];
    await open({
      "/domains/eng/evolve/ack": (_path, init) => {
        acks.push(init);
        return undefined;
      },
    });
    const row = defined(rows(await section(/^Temporal/))[0], "the first row");

    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );
    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );

    await waitFor(() => {
      expect(acks).toHaveLength(1);
    });
    expect(sentBody(acks[0])).toEqual({
      permalink: "notes/old-way",
      rule: "V005",
    });
  });

  it("gives the acknowledgment for the pair the clicked row fired on", async () => {
    const acks: (RequestInit | undefined)[] = [];
    await open({
      "/evolve": twinPayload,
      "/domains/eng/evolve/ack": (_path, init) => {
        acks.push(init);
        return undefined;
      },
    });
    // The second of the hub's two twin rows. Naming the rule alone would leave
    // the server to pick, and it picks the first - so the pair a reader read
    // and the pair their note lands on would be different ones.
    const row = defined(rows(await section(/^Meaning/))[1], "the second twin");
    expect(row).toHaveTextContent("twin: eng/second");

    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );
    await userEvent.type(
      within(row).getByLabelText(/why is this intentional/i),
      "distinct, linked",
    );
    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );

    await waitFor(() => {
      expect(acks).toHaveLength(1);
    });
    expect(sentBody(acks[0])).toEqual({
      permalink: "hub",
      rule: "V301",
      note: "distinct, linked",
      scope: "eng/hub, eng/second",
    });
  });

  it("draws a V302 row with the counterpart linked and the probability, and acknowledges the pair of lines", async () => {
    const acks: (RequestInit | undefined)[] = [];
    await open({
      "/evolve": contradictionPayload,
      "/domains/eng/evolve/ack": (_path, init) => {
        acks.push(init);
        return undefined;
      },
    });
    const row = defined(
      rows(await section(/^Meaning/))[0],
      "the possible contradiction",
    );
    expect(row).toHaveTextContent("read as contradicting at probability 0.91");
    const lines = within(row).getByRole("list", { name: "The two lines" });
    const items = within(lines).getAllByRole("listitem");
    expect(items).toHaveLength(2);
    expect(items[0]).toHaveTextContent(
      'CI runtime line 7: "The build uses Node 20"',
    );
    expect(items[1]).toHaveTextContent(
      'Node version line 5: "The build uses Node 18"',
    );
    // Mutation caught: the row's own engram linked a second time in the
    // list. The row header already links it, and two links of one name in
    // one row are noise for a screen reader.
    expect(within(items[0]!).queryByRole("link")).toBeNull();
    expect(
      within(row).getAllByRole("link", { name: "CI runtime" }),
    ).toHaveLength(1);
    expect(
      within(row).getByRole("link", { name: "CI runtime" }),
    ).toHaveAttribute("href", "/d/eng/e/ci-runtime");
    expect(
      within(items[1]!).getByRole("link", { name: "Node version" }),
    ).toHaveAttribute("href", "/d/eng/e/node-version");
    expect(row).toHaveTextContent(
      "Read as contradicting, line similarity 0.90, and 1 more line pair. A model's reading, never a verdict.",
    );
    // The chip, named for a screen reader and drawn as the bare number.
    expect(within(row).getByText("Probability")).toBeInTheDocument();
    expect(within(row).getByText("0.91")).toBeInTheDocument();

    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );
    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );
    await waitFor(() => {
      expect(acks).toHaveLength(1);
    });
    // Empty is omitted rather than sent, same as every other row: `ackBody`
    // drops a note that trims to nothing.
    expect(sentBody(acks[0])).toEqual({
      permalink: "ci-runtime",
      rule: "V302",
      scope: "eng/ci-runtime, eng/node-version, aaaa, bbbb",
    });
  });

  it("takes back the one pair, not every pair the rule holds", async () => {
    const removals: (RequestInit | undefined)[] = [];
    await open({
      "/evolve": acknowledgedTwinPayload,
      "/domains/eng/evolve/ack": (_path, init) => {
        removals.push(init);
        return undefined;
      },
    });
    const row = defined(
      rows(await section(/^Meaning/))[0],
      "the silenced twin",
    );

    await userEvent.click(
      within(row).getByRole("button", { name: /^Unacknowledge: / }),
    );

    await waitFor(() => {
      expect(removals).toHaveLength(1);
    });
    expect(removals[0]?.method).toBe("DELETE");
    expect(sentBody(removals[0])).toEqual({
      permalink: "hub",
      rule: "V301",
      scope: "eng/first, eng/hub",
    });
  });

  it("says the server's own words when an acknowledgment is refused", async () => {
    await open({
      "/domains/eng/evolve/ack": () => {
        throw new ApiProblem(403, "forbidden", "this instance is read only");
      },
    });
    const row = defined(rows(await section(/^Temporal/))[0], "the first row");

    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );
    await userEvent.click(
      within(row).getByRole("button", { name: /^Acknowledge: / }),
    );

    expect(await within(row).findByRole("alert")).toHaveTextContent(
      "this instance is read only",
    );
  });

  it("offers a reader nothing to press", async () => {
    await open({
      "/auth/me": () => meResponse({ user: userFixture({ role: "viewer" }) }),
    });
    await section(/^Temporal/);

    // The server would refuse it, and a button that only ever fails is worse
    // than no button.
    expect(screen.queryByRole("button", { name: /acknowledge/i })).toBeNull();
  });
});

/**
 * What the acknowledgments silenced: a number under the queue, and a way to
 * look at what it stands for.
 */
describe("the acknowledged findings", () => {
  it("says nothing at all when nothing is silenced", async () => {
    await open();
    await section(/^Temporal/);

    expect(screen.queryByText(/staying quiet/i)).toBeNull();
  });

  it("counts what is staying quiet, and shows it on request", async () => {
    await open({
      "/evolve": (path) =>
        path.includes("include_acknowledged=true")
          ? includingSuppressedPayload()
          : suppressedPayload(),
    });

    expect(
      await screen.findByText("1 acknowledged finding is staying quiet."),
    ).toBeVisible();
    // Nothing is fetched to say it: the count rides the ordinary sweep.
    expect(sweeps().some((path) => path.includes("include_acknowledged"))).toBe(
      false,
    );

    await userEvent.click(screen.getByRole("button", { name: "Show them" }));

    await waitFor(() => {
      expect(
        sweeps().some((path) => path.includes("include_acknowledged=true")),
      ).toBe(true);
    });
    const structure = await section(/^Structure/);
    const row = rowOf(await within(structure).findByText("Beta"));
    expect(row).toHaveTextContent("a deliberate island");
    // The chip and the ground say it, and nothing on the row is faded.
    expect(within(row).getByText("acknowledged")).toBeVisible();
    expect(row).toHaveClass("bg-sunken");
    expect(row.className).not.toContain("opacity-");
    expect(
      within(row).getByRole("button", { name: /^Unacknowledge: / }),
    ).toBeVisible();
    // The tally counts what is drawn, and everything is drawn: no prefix.
    expect(
      await screen.findByText(
        "42 engrams swept, 4 findings. Temporal 1, Structure 2, Redundancy 1.",
      ),
    ).toBeVisible();
  });

  it("takes an acknowledgment back and sweeps again", async () => {
    const removals: (RequestInit | undefined)[] = [];
    await open({
      "/evolve": (path) =>
        path.includes("include_acknowledged=true")
          ? includingSuppressedPayload()
          : suppressedPayload(),
      "/domains/eng/evolve/ack": (_path, init) => {
        removals.push(init);
        return undefined;
      },
    });
    await userEvent.click(
      await screen.findByRole("button", { name: "Show them" }),
    );
    const row = rowOf(await screen.findByText("Beta"));
    const before = sweeps().length;

    await userEvent.click(
      within(row).getByRole("button", { name: /^Unacknowledge: / }),
    );

    await waitFor(() => {
      expect(removals).toHaveLength(1);
    });
    expect(removals[0]?.method).toBe("DELETE");
    expect(sentBody(removals[0])).toEqual({
      permalink: "beta",
      rule: "V104",
    });
    await waitFor(() => {
      expect(sweeps().length).toBeGreaterThan(before);
    });
  });
});

/**
 * An acknowledgment given for evidence that has since changed.
 *
 * It is neither silenced nor forgotten: the finding comes back saying that
 * somebody ruled it intentional and that the thing they ruled on has moved.
 */
describe("an acknowledgment that no longer matches", () => {
  it("says so on the finding, with the note it was given with", async () => {
    await open({ "/evolve": stalePayload });

    const row = defined(rows(await section(/^Structure/))[0], "the stale row");

    expect(row).toHaveTextContent(
      /acknowledged earlier, but the evidence changed/i,
    );
    expect(row).toHaveTextContent("lineage citation, keep");
  });

  it("offers re-acknowledging as the action, which is the same write", async () => {
    const acks: (RequestInit | undefined)[] = [];
    await open({
      "/evolve": stalePayload,
      "/domains/eng/evolve/ack": (_path, init) => {
        acks.push(init);
        return undefined;
      },
    });
    const row = defined(rows(await section(/^Structure/))[0], "the stale row");

    await userEvent.click(
      within(row).getByRole("button", { name: /^Re-acknowledge: / }),
    );
    // The note it was given with is the note to keep or to correct, so it is
    // offered rather than asked for again.
    expect(within(row).getByLabelText(/why is this intentional/i)).toHaveValue(
      "lineage citation, keep",
    );
    await userEvent.click(
      within(row).getByRole("button", { name: /^Re-acknowledge: / }),
    );

    await waitFor(() => {
      expect(acks).toHaveLength(1);
    });
    expect(acks[0]?.method).toBe("POST");
    expect(sentBody(acks[0])).toEqual({
      permalink: "alpha",
      rule: "V101",
      note: "lineage citation, keep",
    });
  });
});

/**
 * The way in. A read-only report about the whole instance belongs in the frame
 * beside the other whole-instance screens, and it is offered to every role
 * because there is nothing here to refuse.
 */
describe("the way to the maintenance screen", () => {
  it("stands in the frame, for every role", async () => {
    serve({
      "/auth/me": () => meResponse({ user: userFixture({ role: "viewer" }) }),
      "/activity": () => ({ timeframe: "7d", count: 0, engrams: [] }),
    });

    renderApp("/");
    await screen.findByRole("heading", { name: "Home" });

    await userEvent.click(
      await screen.findByRole("button", { name: "Ada Lovelace" }),
    );
    const link = await screen.findByRole("menuitem", { name: "Maintenance" });
    expect(link).toHaveAttribute("href", "/maintenance");

    await userEvent.click(link);

    expect(
      await screen.findByRole("heading", {
        name: "Maintenance",
      }),
    ).toBeVisible();
  });
});

describe("the last maintenance runs", () => {
  const LOOP = {
    last_run: null,
    running: null,
    left_for_person: 0,
    judgment_waiting: 0,
    delivery: null,
  };
  const ago = (hours: number) =>
    new Date(Date.now() - hours * 3600 * 1000).toISOString();
  const ran = (judgment: number) => ({
    reflect: LOOP,
    evolve: {
      ...LOOP,
      judgment_waiting: judgment,
      last_run: {
        started_at: ago(5),
        ended_at: ago(5),
        runner: "n8n",
        account: null,
        outcome: "done",
        done: 2,
        left: 0,
        judgment_waiting: judgment,
        summary: "",
        pr_url: null,
      },
    },
  });

  it("says when each domain was last maintained and counts judgment from the queue", async () => {
    await open({
      "/domains/eng/automation": () => ({ reflect: null, evolve: LOOP }),
      "/domains/ops/automation": () => ran(0),
    });
    const list = await screen.findByRole("list", {
      name: "Last maintenance runs",
    });
    const items = within(list).getAllByRole("listitem");
    expect(items).toHaveLength(1);
    // The one judgment finding of ops comes from the sweep already loaded.
    expect(items[0]).toHaveTextContent(
      "ops: Last maintained 5 hours ago by n8n: done. 1 finding waits for a person.",
    );
    // The last run only: no request that sweeps a domain again.
    expect(requested()).toContain(
      "/domains/ops/automation?loop=evolve&counts=false",
    );
  });

  it("calls the count a lower bound when the page is partial, and leaves out a zero", async () => {
    await open({
      "/evolve": () => evolvePayload({ total: 50 }),
      "/domains/eng/automation": () => ran(0),
      "/domains/ops/automation": () => ran(0),
    });
    const list = await screen.findByRole("list", {
      name: "Last maintenance runs",
    });
    const items = within(list).getAllByRole("listitem");
    expect(items).toHaveLength(2);
    expect(items[1]).toHaveTextContent(
      "ops: Last maintained 5 hours ago by n8n: done. At least 1 finding waits for a person.",
    );
    // eng has no judgment finding on this partial page: no claim of zero.
    expect(items[0]).toHaveTextContent(
      /^eng: Last maintained 5 hours ago by n8n: done\.$/,
    );
  });

  it("says what a run used on a line of its own", async () => {
    const used = ran(0);
    await open({
      "/domains/eng/automation": () => ran(0),
      "/domains/ops/automation": () => ({
        ...used,
        evolve: {
          ...used.evolve,
          last_run: {
            ...used.evolve.last_run,
            usage: [
              {
                model: "claude-sonnet-5-6",
                input: 100_000,
                output: 20_000,
                cost_microusd: 420_000,
                billing: "api",
              },
            ],
          },
        },
      }),
    });
    const list = await screen.findByRole("list", {
      name: "Last maintenance runs",
    });
    const items = within(list).getAllByRole("listitem");
    // What it used stands beside the run, before what waits for a person.
    expect(items[1]).toHaveTextContent(
      /Last maintained 5 hours ago by n8n: done\. The run used 120,000 tokens, about \$0\.42\.( \d|$)/,
    );
    // A run without usage says nothing about it.
    expect(items[0]).not.toHaveTextContent(/token/);
  });

  it("shows nothing when no domain was ever maintained", async () => {
    await open();
    await section(/^Temporal/);
    expect(
      screen.queryByRole("list", { name: "Last maintenance runs" }),
    ).toBeNull();
  });
});

/** A read the server could not answer. */
function broken(): never {
  throw new ApiProblem(500, "internal", "the read failed");
}

/** Long enough for the one retry a 500 gets. */
const LATE = { timeout: 4000 };

describe("maintenance reads that failed", () => {
  it("says the domain list could not be read", async () => {
    await open({ "/domains": broken });
    const main = screen.getByRole("main");
    // The sidebar beside it announces the same failure.
    expect(
      await within(main).findByText("The domains could not be read.", {}, LATE),
    ).not.toHaveAttribute("role");
  });

  it("claims nothing about a clean sweep once the sweep failed", async () => {
    let fail = false;
    await open({ "/evolve": () => (fail ? broken() : cleanPayload()) });
    await screen.findByText(/nothing is waiting/i);
    fail = true;
    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(await screen.findByRole("alert", {}, LATE)).toBeInTheDocument();
    expect(screen.queryByText(/nothing is waiting/i)).toBeNull();
  });

  it("says calmly that an account without a domain has nothing to look after", async () => {
    await open({
      "/domains": () => ({ behavior: [], domains: [] }),
      "/evolve": () => {
        throw new ApiProblem(
          404,
          "not found",
          "no domain here is visible to this account, so there is nothing to sweep",
        );
      },
    });
    expect(
      await screen.findByText(
        "You have no domain here, so there is nothing to look after.",
      ),
    ).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByText(/HTTP 404/)).toBeNull();
  });

  it("keeps the error for a domain in the filter that is gone", async () => {
    await open({
      "/evolve": (path) => {
        if (path.includes("domains=")) {
          throw new ApiProblem(404, "not found", "domain 'ops' not registered");
        }
        return evolvePayload();
      },
    });
    await section(/^Temporal/);
    await userEvent.selectOptions(domainFilter(), "ops");
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "domain 'ops' not registered",
    );
    expect(screen.queryByText(/You have no domain here/)).toBeNull();
  });

  it("shows a 404 that is not the server's own as an error", async () => {
    await open({
      "/evolve": () => {
        throw new ApiProblem(
          404,
          "Not Found",
          "the proxy knows no such path",
          {},
          false,
        );
      },
    });
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "the proxy knows no such path",
    );
    expect(screen.queryByText(/You have no domain here/)).toBeNull();
  });

  it("drops the old findings when a refresh says there is no domain any more", async () => {
    let gone = false;
    await open({
      "/evolve": () => {
        if (gone) {
          throw new ApiProblem(404, "not found", "no domain here is visible");
        }
        return evolvePayload();
      },
    });
    await section(/^Temporal/);
    gone = true;
    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(
      await screen.findByText(/You have no domain here/, {}, LATE),
    ).toBeVisible();
    expect(screen.queryByRole("region", { name: /^Temporal/ })).toBeNull();
    expect(screen.queryByLabelText("Domain")).toBeNull();
  });
});

/** `count` findings of one rule on engrams called `<name> 1`, `<name> 2`. */
function findingsOf(
  rule: string,
  count: number,
  name: string,
  over: Record<string, unknown> = {},
) {
  return Array.from({ length: count }, (_, index) => ({
    priority: 60,
    rule,
    class: "mechanical",
    domain: "eng",
    permalink: `${name.toLowerCase()}-${String(index + 1)}`,
    title: `${name} ${String(index + 1)}`,
    line: null,
    finding: "a reference without a target",
    evidence: "links_to eng/nowhere",
    fix: "repoint it",
    ...over,
  }));
}

/** A sweep of exactly these findings, ranked in the order given. */
function sweepOf(
  findings: readonly object[],
  over: Record<string, unknown> = {},
) {
  return evolvePayload({
    total: findings.length,
    count: findings.length,
    families: [{ family: "structure", findings: findings.length }],
    queue: findings.map((finding, index) => ({ n: index + 1, ...finding })),
    actions: [
      { rule: "V102", summary: "broken reference", instruction: "Repoint it." },
      { rule: "V104", summary: "orphan", instruction: "Link it." },
    ],
    ...over,
  });
}

/** The findings of one rule, in the list its heading names. */
function ruleRows(name: RegExp): HTMLElement[] {
  return within(screen.getByRole("list", { name })).getAllByRole("listitem");
}

/** What the drawn findings of a rule are about, in order. */
function ruleTitles(name: RegExp): (string | null)[] {
  return ruleRows(name).map(
    (row) => within(row).getAllByRole("link")[0]?.textContent ?? null,
  );
}

const BROKEN = /^V102 broken reference/;

describe("a long queue", () => {
  it("groups the findings of a family by rule, five of each", async () => {
    await open({
      "/evolve": () =>
        sweepOf([
          ...findingsOf("V102", 12, "Beta"),
          ...findingsOf("V104", 2, "Gamma"),
        ]),
    });
    const structure = await section(/^Structure/);

    const headings = within(structure).getAllByRole("heading", { level: 3 });
    expect(headings.map((heading) => heading.textContent)).toEqual([
      "V102 broken reference 12 findings",
      "V104 orphan 2 findings",
    ]);
    expect(ruleTitles(BROKEN)).toEqual([1, 2, 3, 4, 5].map((n) => `Beta ${n}`));
    expect(ruleRows(/^V104/)).toHaveLength(2);
    // A group that fits has nothing to open.
    expect(
      within(structure).getAllByRole("button", { name: /^Show/ }),
    ).toHaveLength(1);
  });

  it("opens a group and puts the focus on the first finding that was folded", async () => {
    await open({ "/evolve": () => sweepOf(findingsOf("V102", 12, "Beta")) });
    const toggle = await screen.findByRole("button", {
      name: "Show all 12: V102 broken reference",
    });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(
      document.getElementById(toggle.getAttribute("aria-controls") ?? ""),
    ).toBe(screen.getByRole("list", { name: BROKEN }));

    await userEvent.click(toggle);

    expect(ruleRows(BROKEN)).toHaveLength(12);
    // Its place on the page: where the button was, the sixth finding is now.
    expect(ruleRows(BROKEN)[5]).toHaveFocus();

    const less = screen.getByRole("button", {
      name: "Show the first 5: V102 broken reference",
    });
    expect(less).toHaveAttribute("aria-expanded", "true");
    await userEvent.click(less);
    expect(ruleRows(BROKEN)).toHaveLength(5);
    expect(less).toHaveFocus();
  });

  it("keeps a group open when the list is read again", async () => {
    await open({ "/evolve": () => sweepOf(findingsOf("V102", 7, "Beta")) });
    await userEvent.click(
      await screen.findByRole("button", { name: /^Show all 7/ }),
    );
    const before = sweeps().length;
    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => {
      expect(sweeps().length).toBeGreaterThan(before);
    });
    expect(ruleRows(BROKEN)).toHaveLength(7);
  });

  it("says when only the first findings are shown", async () => {
    await open({
      "/evolve": () => sweepOf(findingsOf("V102", 100, "Beta"), { total: 101 }),
    });
    const note = await screen.findByText(
      "The first 100 findings are shown, and a group counts only these. Choose a domain or a family to see what comes after them.",
    );
    // Over the groups, because it is about their numbers.
    expect(
      note.compareDocumentPosition(await section(/^Structure/)) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    // The advice names only what can still narrow the queue.
    await userEvent.selectOptions(domainFilter(), "eng");
    expect(
      await screen.findByText(/these\. Choose a family to see/),
    ).toBeVisible();
    await userEvent.click(familyChip("Structure"));
    expect(
      await screen.findByText(
        "The first 100 findings are shown, and a group counts only these. The rest follows as these are settled.",
      ),
    ).toBeVisible();
  });

  it("says nothing of the kind when all of them are there", async () => {
    await open();
    await section(/^Temporal/);
    expect(screen.queryByText(/^The first/)).toBeNull();
  });

  it("has the switch for acknowledged findings above the queue", async () => {
    await open({ "/evolve": suppressedPayload });
    const toggle = await screen.findByRole("button", { name: "Show them" });
    const first = await section(/^Temporal/);
    expect(
      toggle.compareDocumentPosition(first) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });
});

describe("long evidence", () => {
  /** Give every element three visible lines of `height` px of text. */
  function layOut(height: number) {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(48);
    vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(
      height,
    );
  }
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("is three lines with a button for the rest", async () => {
    layOut(400);
    await open({ "/evolve": () => sweepOf(findingsOf("V102", 1, "Beta")) });
    const evidence = await screen.findByText("links_to eng/nowhere");
    expect(evidence).toHaveClass("line-clamp-3");

    const toggle = screen.getByRole("button", {
      name: "Show all evidence: V102 on Beta 1",
    });
    expect(toggle).toHaveTextContent(/^Show all$/);
    expect(toggle).toHaveAttribute("aria-controls", evidence.id);
    await userEvent.click(toggle);
    expect(evidence).not.toHaveClass("line-clamp-3");
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(toggle).toHaveFocus();
    await userEvent.click(toggle);
    expect(evidence).toHaveClass("line-clamp-3");
  });

  it("has no button when it fits", async () => {
    layOut(48);
    await open({ "/evolve": () => sweepOf(findingsOf("V102", 1, "Beta")) });
    await screen.findByText("links_to eng/nowhere");
    expect(screen.queryByRole("button", { name: /^Show/ })).toBeNull();
  });
});

/** A promise and the call that settles it. */
function gate(): { wait: Promise<void>; open: () => void } {
  let open = () => {};
  const wait = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { wait, open };
}

/** What a settled finding leaves on the page until the queue is read again. */
describe("a settled finding", () => {
  const acknowledge = (title: string) =>
    screen.getByRole("button", { name: `Acknowledge: V102 on ${title}` });
  const link = (title: string) => screen.queryByRole("link", { name: title });
  /** Two findings, and reads that wait once the first one is acknowledged. */
  function slow(count = 2) {
    let done = false;
    const later = gate();
    const all = findingsOf("V102", count, "Beta");
    return {
      later,
      routes: {
        "/evolve": async (path: string) => {
          if (done) await later.wait;
          const shown = path.includes("include_acknowledged=true");
          const left = all.filter(
            (finding) => !done || finding.permalink !== "beta-1",
          );
          return shown
            ? sweepOf(
                all.map((finding) => ({
                  ...finding,
                  acknowledged: done && finding.permalink === "beta-1",
                })),
                { acknowledged: { total: 1, by_family: {} } },
              )
            : left.length === 0
              ? cleanPayload()
              : sweepOf(left, { acknowledged: { total: 1, by_family: {} } });
        },
        "/domains/eng/evolve/ack": () => {
          done = true;
          return undefined;
        },
      } satisfies Record<string, Answer>,
    };
  }

  it("stays away while a new filter is on its way", async () => {
    const server = slow();
    await open(server.routes);
    await section(/^Structure/);
    await userEvent.click(acknowledge("Beta 1"));
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(link("Beta 1")).toBeNull();
    });

    // The rows of the old filter stand in until the new one answers.
    await userEvent.selectOptions(domainFilter(), "eng");
    expect(link("Beta 2")).toBeVisible();
    expect(link("Beta 1")).toBeNull();
  });

  it("stays away in a filter that was read before", async () => {
    const server = slow();
    await open(server.routes);
    await section(/^Structure/);
    await userEvent.selectOptions(domainFilter(), "eng");
    await waitFor(() => {
      expect(lastSweep()).toContain("eng");
    });
    await waitFor(() => {
      expect(link("Beta 1")?.closest("[aria-busy=true]")).toBeNull();
    });
    await userEvent.click(acknowledge("Beta 1"));
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(link("Beta 1")).toBeNull();
    });

    // The older answer for every domain is still kept, and still holds it.
    await userEvent.selectOptions(domainFilter(), "");
    expect(link("Beta 2")).toBeVisible();
    expect(link("Beta 1")).toBeNull();
  });

  it("is not brought back by a read that began before the write", async () => {
    const all = findingsOf("V102", 2, "Beta");
    const before = gate();
    let written = false;
    await open({
      "/evolve": async (path) => {
        const read = written ? all.slice(1) : all;
        // The read of one domain takes its time.
        if (path.includes("eng")) await before.wait;
        return sweepOf(read);
      },
      "/domains/eng/evolve/ack": () => {
        written = true;
        return undefined;
      },
    });
    await section(/^Structure/);
    await userEvent.selectOptions(domainFilter(), "eng");
    await userEvent.selectOptions(domainFilter(), "");
    await userEvent.click(acknowledge("Beta 1"));
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(link("Beta 1")).toBeNull();
    });

    // Now it lands, with the finding still in it.
    await act(async () => {
      before.open();
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    await userEvent.selectOptions(domainFilter(), "eng");
    await waitFor(() => {
      expect(link("Beta 2")?.closest("[aria-busy=true]")).toBeNull();
    });
    expect(link("Beta 2")).toBeVisible();
    expect(link("Beta 1")).toBeNull();
  });

  it("is off the count of the last runs too", async () => {
    const later = gate();
    let written = false;
    const all = findingsOf("V102", 2, "Beta", { class: "judgment" });
    await open({
      "/evolve": async () => {
        if (written) await later.wait;
        return sweepOf(all);
      },
      "/domains/eng/evolve/ack": () => {
        written = true;
        return undefined;
      },
      "/domains/eng/automation": () => ({
        reflect: null,
        evolve: {
          last_run: {
            started_at: "2026-10-01T10:00:00Z",
            ended_at: "2026-10-01T10:00:00Z",
            runner: "n8n",
            account: null,
            outcome: "done",
            done: 2,
            left: 0,
            judgment_waiting: 2,
            summary: "",
            pr_url: null,
          },
        },
      }),
    });
    expect(await screen.findByText(/2 findings wait for/)).toBeVisible();
    await userEvent.click(acknowledge("Beta 1"));
    await userEvent.keyboard("{Enter}");
    expect(await screen.findByText(/1 finding waits for/)).toBeVisible();
    expect(screen.getByText(/swept, 1 finding\./)).toBeVisible();
  });

  it("is back when a later read still has it", async () => {
    await open({
      // A read takes longer than the clock's smallest step.
      "/evolve": async () => {
        await new Promise((resolve) => setTimeout(resolve, 20));
        return sweepOf(findingsOf("V102", 2, "Beta"));
      },
      "/domains/eng/evolve/ack": () => undefined,
    });
    await section(/^Structure/);
    await userEvent.click(acknowledge("Beta 1"));
    await userEvent.keyboard("{Enter}");
    // The read after it says what is waiting, whatever was pressed.
    expect(await screen.findByRole("link", { name: "Beta 1" })).toBeVisible();
  });

  it("is off the tally at once, and the last one leaves a line", async () => {
    const server = slow(1);
    await open(server.routes);
    await section(/^Structure/);
    expect(screen.getByText(/1 finding\. Structure 1/)).toBeVisible();
    await userEvent.click(acknowledge("Beta 1"));
    await userEvent.keyboard("{Enter}");

    expect(
      await screen.findByText(
        "Every finding shown here is settled. The queue is being read again.",
      ),
    ).toBeVisible();
    expect(screen.getByText(/swept, 0 findings\.$/)).toBeVisible();
    act(() => {
      server.later.open();
    });
    expect(await screen.findByText(/^Nothing is waiting/)).toBeVisible();
    expect(screen.queryByText(/^Every finding shown here/)).toBeNull();
  });

  it("is marked at once while acknowledged findings are shown", async () => {
    const server = slow();
    await open(server.routes);
    await userEvent.click(
      await screen.findByRole("button", { name: "Show them" }),
    );
    await waitFor(() => {
      expect(lastSweep()).toContain("include_acknowledged=true");
    });
    await waitFor(() => {
      expect(link("Beta 1")?.closest("[aria-busy=true]")).toBeNull();
    });
    await userEvent.click(acknowledge("Beta 1"));
    await userEvent.keyboard("on purpose{Enter}");

    // No read has answered since.
    expect(
      await screen.findByText("Ruled intentional: on purpose"),
    ).toBeVisible();
    const row = rowOf(screen.getByRole("link", { name: "Beta 1" }));
    expect(within(row).getByText("acknowledged")).toBeVisible();
    expect(
      within(row).getByRole("button", {
        name: "Unacknowledge: V102 on Beta 1",
      }),
    ).toBeVisible();
    expect(screen.getByRole("heading", { name: BROKEN })).toHaveTextContent(
      "2 findings, 1 acknowledged",
    );
  });
});

describe("a question about a finding", () => {
  it("is not answered by the held key that asked it", async () => {
    let written = 0;
    await open({
      "/evolve": orphanPayload,
      "/domains/eng/evolve/ack": () => {
        written += 1;
        return undefined;
      },
      "/domains/eng/files/assets/2026/08/orphan.png": () => {
        written += 1;
        return undefined;
      },
    });
    await section(/^Structure/);
    // jsdom sends no click for a repeated key by itself, so what counts is
    // that the browser is told to do nothing with it.
    const held = () =>
      fireEvent.keyDown(document.activeElement ?? document.body, {
        key: "Enter",
        repeat: true,
      });
    await userEvent.click(
      screen.getByRole("button", { name: "Delete attachment" }),
    );
    expect(screen.getByRole("button", { name: "Delete" })).toHaveFocus();
    expect(held()).toBe(false);
    await userEvent.keyboard("{Escape}");

    await userEvent.click(
      screen.getByRole("button", { name: "Acknowledge: V101 on Alpha" }),
    );
    const note = screen.getByLabelText(/why is this intentional/i);
    expect(note).toHaveFocus();
    expect(held()).toBe(false);
    // A held letter still writes.
    expect(fireEvent.keyDown(note, { key: "a", repeat: true })).toBe(true);
    expect(fireEvent.keyDown(note, { key: "Enter" })).toBe(true);
    expect(written).toBe(0);
  });

  it("keeps its finding on the page when the group folds or its rank falls", async () => {
    const all = findingsOf("V102", 8, "Beta");
    let ranked = all;
    await open({ "/evolve": () => sweepOf(ranked) });
    await userEvent.click(
      await screen.findByRole("button", { name: /^Show all 8/ }),
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Acknowledge: V102 on Beta 7" }),
    );
    await userEvent.type(
      screen.getByLabelText(/why is this intentional/i),
      "half a",
    );
    await userEvent.click(
      screen.getByRole("button", { name: /^Show the first 5/ }),
    );
    expect(ruleTitles(BROKEN)).toEqual(
      [1, 2, 3, 4, 5, 7].map((n) => `Beta ${n}`),
    );
    expect(screen.getByLabelText(/why is this intentional/i)).toHaveValue(
      "half a",
    );

    // Opening goes to the first one that was folded, the sixth.
    await userEvent.click(screen.getByRole("button", { name: /^Show all 8/ }));
    expect(rowOf(screen.getByRole("link", { name: "Beta 6" }))).toHaveFocus();
    await userEvent.click(
      screen.getByRole("button", { name: /^Show the first 5/ }),
    );

    // Given up, it stays until the group is folded again: the focus is on it.
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    const asked = screen.getByRole("button", {
      name: "Acknowledge: V102 on Beta 7",
    });
    expect(asked).toHaveFocus();
    await userEvent.click(screen.getByRole("button", { name: /^Show all 8/ }));
    await userEvent.click(
      screen.getByRole("button", { name: /^Show the first 5/ }),
    );
    expect(ruleRows(BROKEN)).toHaveLength(5);

    // And one of the first five falls behind them in the next read.
    await userEvent.click(
      screen.getByRole("button", { name: "Acknowledge: V102 on Beta 1" }),
    );
    ranked = [...all.slice(1), ...all.slice(0, 1)];
    act(() => {
      screen.getByRole("button", { name: "Refresh" }).click();
    });
    await waitFor(() => {
      expect(ruleTitles(BROKEN)).toEqual(
        [2, 3, 4, 5, 6, 1].map((n) => `Beta ${n}`),
      );
    });
    expect(screen.getByLabelText(/why is this intentional/i)).toHaveFocus();
  });

  it("does not offer to fold a group whose open question keeps all of it", async () => {
    await open({ "/evolve": () => sweepOf(findingsOf("V102", 6, "Beta")) });
    await userEvent.click(
      await screen.findByRole("button", { name: /^Show all 6/ }),
    );
    const fold = screen.getByRole("button", { name: /^Show the first 5/ });
    expect(fold).toHaveAttribute("aria-disabled", "false");
    await userEvent.click(
      screen.getByRole("button", { name: "Acknowledge: V102 on Beta 6" }),
    );
    // The question keeps the sixth, so there is nothing to fold.
    expect(fold).toHaveAttribute("aria-disabled", "true");
    expect(fold).toHaveAccessibleDescription(
      "Answer or cancel the open question first.",
    );
    // On the page too, not only for a screen reader.
    expect(
      screen.getByText("Answer or cancel the open question first."),
    ).not.toHaveClass("sr-only");
    fold.focus();
    await userEvent.keyboard("{Enter}");
    expect(ruleRows(BROKEN)).toHaveLength(6);
    expect(fold).toHaveFocus();
    expect(screen.queryByRole("button", { name: /^Show all 6/ })).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(fold).toHaveAttribute("aria-disabled", "false");
    await userEvent.click(fold);
    expect(ruleRows(BROKEN)).toHaveLength(5);
    expect(screen.getByRole("button", { name: /^Show all 6/ })).toHaveFocus();
  });

  it("names the other half of a pair", async () => {
    await open({ "/evolve": twinPayload });
    await section(/^Meaning/);
    for (const name of [
      "Acknowledge: V301 on Hub with eng/first",
      "Acknowledge: V301 on Hub with eng/second",
      "How to work this: V301 on Hub with eng/first",
    ]) {
      expect(screen.getByRole("button", { name })).toBeVisible();
    }
  });

  it("names the other engram of a contradiction by its title", async () => {
    await open({ "/evolve": contradictionPayload });
    expect(
      await screen.findByRole("button", {
        name: "Acknowledge: V302 on CI runtime with Node version",
      }),
    ).toBeVisible();
  });
});

/**
 * Working down a group with the keyboard: the focus never falls to the page.
 */
describe("the focus while findings are acknowledged", () => {
  /** A server that forgets a finding once it is acknowledged. */
  function working(findings: Record<string, unknown>[]) {
    let left = findings;
    let hold: Promise<void> | null = null;
    let release = () => {};
    return {
      holdReads() {
        hold = new Promise<void>((resolve) => {
          release = resolve;
        });
      },
      release() {
        hold = null;
        release();
      },
      drop(permalink: string) {
        left = left.filter((finding) => finding.permalink !== permalink);
      },
      routes: {
        "/evolve": async () => {
          if (hold) await hold;
          return left.length === 0 ? cleanPayload() : sweepOf(left);
        },
        "/domains/eng/evolve/ack": (_path: string, init?: RequestInit) => {
          const body = sentBody(init) as { permalink: string };
          left = left.filter((f) => f.permalink !== body.permalink);
          return undefined;
        },
      } satisfies Record<string, Answer>,
    };
  }

  const ackButton = (title: string) =>
    screen.getByRole("button", { name: `Acknowledge: V102 on ${title}` });
  const row = (title: string) =>
    rowOf(screen.getByRole("link", { name: title }));

  it("starts in the note, sends with Enter and goes on to the next finding", async () => {
    const server = working(findingsOf("V102", 3, "Beta"));
    await open(server.routes);
    await section(/^Structure/);

    await userEvent.click(ackButton("Beta 1"));
    expect(screen.getByLabelText(/why is this intentional/i)).toHaveFocus();
    await userEvent.keyboard("on purpose{Enter}");

    await waitFor(() => {
      expect(row("Beta 2")).toHaveFocus();
    });
    expect(screen.queryByRole("link", { name: "Beta 1" })).toBeNull();
    // And the next read, which ranks the rest anew, does not take it away.
    await waitFor(() => {
      expect(screen.getByText(/2 findings\. Structure 2/)).toBeVisible();
    });
    expect(row("Beta 2")).toHaveFocus();
  });

  it("gives the focus back on Cancel and on Escape", async () => {
    await open(working(findingsOf("V102", 2, "Beta")).routes);
    await section(/^Structure/);

    await userEvent.click(ackButton("Beta 1"));
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(ackButton("Beta 1")).toHaveFocus();

    await userEvent.keyboard("{Enter}");
    expect(screen.getByLabelText(/why is this intentional/i)).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    expect(ackButton("Beta 1")).toHaveFocus();
  });

  it("goes to the finding that moves up into a folded group", async () => {
    const server = working(findingsOf("V102", 7, "Beta"));
    await open(server.routes);
    await section(/^Structure/);

    await userEvent.click(ackButton("Beta 5"));
    // The sweep is slow: the finding goes at once and the sixth moves up.
    server.holdReads();
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(row("Beta 6")).toHaveFocus();
    });
    expect(ruleTitles(BROKEN)).toEqual([1, 2, 3, 4, 6].map((n) => `Beta ${n}`));

    // The one after it while the first read still runs.
    await userEvent.click(ackButton("Beta 6"));
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(row("Beta 7")).toHaveFocus();
    });
    act(() => {
      server.release();
    });
    await waitFor(() => {
      expect(screen.getByText(/5 findings\. Structure 5/)).toBeVisible();
    });
    expect(row("Beta 7")).toHaveFocus();
  });

  it("goes past a finding that is gone when the list is read again", async () => {
    const server = working(findingsOf("V102", 3, "Beta"));
    await open(server.routes);
    await section(/^Structure/);

    await userEvent.click(ackButton("Beta 1"));
    // Somebody else settles the second one in the meantime.
    server.drop("beta-2");
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(screen.queryByRole("link", { name: "Beta 2" })).toBeNull();
    });
    await waitFor(() => {
      expect(row("Beta 3")).toHaveFocus();
    });
  });

  it("goes on when a read takes the row away before its write answers", async () => {
    let answer = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const server = working(findingsOf("V102", 3, "Beta"));
    await open({
      ...server.routes,
      "/domains/eng/evolve/ack": async (path, init) => {
        // Written at once, and the answer takes its time.
        server.routes["/domains/eng/evolve/ack"](path, init);
        await answered;
      },
    });
    await section(/^Structure/);
    await userEvent.click(ackButton("Beta 1"));
    await userEvent.keyboard("{Enter}");
    const refresh = screen.getByRole("button", { name: "Refresh" });
    // Not a person's press: the read of the finding before this one.
    act(() => {
      refresh.click();
    });
    await waitFor(() => {
      expect(screen.queryByRole("link", { name: "Beta 1" })).toBeNull();
    });
    act(() => {
      answer();
    });
    await waitFor(() => {
      expect(row("Beta 2")).toHaveFocus();
    });
  });

  it("goes to the group's heading after the last one of the group", async () => {
    await open(working(findingsOf("V102", 3, "Beta")).routes);
    await section(/^Structure/);

    await userEvent.click(ackButton("Beta 3"));
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(screen.getByRole("heading", { name: BROKEN })).toHaveFocus();
    });
  });

  it("goes to the family's heading when the group is empty", async () => {
    await open(
      working([
        ...findingsOf("V102", 1, "Beta"),
        ...findingsOf("V104", 1, "Gamma"),
      ]).routes,
    );
    await section(/^Structure/);

    await userEvent.click(ackButton("Beta 1"));
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(screen.getByRole("heading", { name: /^Structure/ })).toHaveFocus();
    });
  });

  it("goes to the page's heading when nothing is left", async () => {
    await open(working(findingsOf("V102", 1, "Beta")).routes);
    await section(/^Structure/);

    await userEvent.click(ackButton("Beta 1"));
    await userEvent.keyboard("{Enter}");
    await screen.findByText(/nothing is waiting/i);
    expect(screen.getByRole("heading", { level: 1 })).toHaveFocus();
  });

  it("leaves the focus with somebody who went on", async () => {
    let land = () => {};
    const landed = new Promise<void>((resolve) => {
      land = resolve;
    });
    const server = working(findingsOf("V102", 2, "Beta"));
    await open({
      ...server.routes,
      "/domains/eng/evolve/ack": async (path, init) => {
        await landed;
        return server.routes["/domains/eng/evolve/ack"](path, init);
      },
    });
    await section(/^Structure/);
    await userEvent.click(ackButton("Beta 1"));
    await userEvent.keyboard("{Enter}");
    domainFilter().focus();
    act(() => {
      land();
    });
    await waitFor(() => {
      expect(screen.queryByRole("link", { name: "Beta 1" })).toBeNull();
    });
    expect(domainFilter()).toHaveFocus();
  });

  it("sends once, and keeps the focus in the form of a refused one", async () => {
    let sent = 0;
    let refuse = () => {};
    await open({
      "/evolve": () => sweepOf(findingsOf("V102", 2, "Beta")),
      "/domains/eng/evolve/ack": () => {
        sent += 1;
        return new Promise((_resolve, reject) => {
          refuse = () => {
            reject(new ApiProblem(409, "Conflict", "it changed"));
          };
        });
      },
    });
    await section(/^Structure/);
    await userEvent.click(ackButton("Beta 1"));
    await userEvent.keyboard("why{Enter}{Enter}");
    expect(sent).toBe(1);
    act(() => {
      refuse();
    });
    expect(await screen.findByRole("alert")).toHaveTextContent("it changed");
    const note = screen.getByLabelText(/why is this intentional/i);
    expect(note).toHaveValue("why");
    expect(note).toHaveFocus();
  });

  it("stays on a finding that is taken back", async () => {
    let acknowledged = true;
    await open({
      "/evolve": (path) =>
        path.includes("include_acknowledged=true")
          ? sweepOf(findingsOf("V102", 2, "Beta", { acknowledged }), {
              acknowledged: { total: acknowledged ? 2 : 0, by_family: {} },
            })
          : cleanPayload({ acknowledged: { total: 2, by_family: {} } }),
      "/domains/eng/evolve/ack": () => {
        acknowledged = false;
        return undefined;
      },
    });
    await userEvent.click(
      await screen.findByRole("button", { name: "Show them" }),
    );
    await userEvent.click(
      await screen.findByRole("button", {
        name: "Unacknowledge: V102 on Beta 1",
      }),
    );
    await waitFor(() => {
      expect(ackButton("Beta 1")).toBeVisible();
    });
    expect(row("Beta 1")).toHaveFocus();
  });

  it("can be answered again at once after a finding is taken back", async () => {
    let written = 0;
    const later = gate();
    await open({
      "/evolve": async (path) => {
        if (written > 0) await later.wait;
        return path.includes("include_acknowledged=true")
          ? sweepOf(findingsOf("V102", 2, "Beta", { acknowledged: true }), {
              acknowledged: { total: 2, by_family: {} },
            })
          : cleanPayload({ acknowledged: { total: 2, by_family: {} } });
      },
      "/domains/eng/evolve/ack": () => {
        written += 1;
        return undefined;
      },
    });
    await userEvent.click(
      await screen.findByRole("button", { name: "Show them" }),
    );
    await userEvent.click(
      await screen.findByRole("button", {
        name: "Unacknowledge: V102 on Beta 1",
      }),
    );
    // The queue is still being read, and the new question works.
    await waitFor(() => {
      expect(ackButton("Beta 1")).toBeVisible();
    });
    await userEvent.click(ackButton("Beta 1"));
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByLabelText(/why is this intentional/i)).toBeNull();
    await userEvent.click(ackButton("Beta 1"));
    await userEvent.keyboard("again{Enter}");
    expect(await screen.findByText("Ruled intentional: again")).toBeVisible();
    expect(written).toBe(2);
  });

  it("opens the group for the next finding while acknowledged ones are shown", async () => {
    const all = findingsOf("V102", 7, "Beta");
    const done = new Set<string>();
    await open({
      "/evolve": () =>
        sweepOf(
          all.map((finding) => ({
            ...finding,
            acknowledged: done.has(finding.permalink),
          })),
          { acknowledged: { total: 1, by_family: {} } },
        ),
      "/domains/eng/evolve/ack": (_path, init) => {
        done.add((sentBody(init) as { permalink: string }).permalink);
        return undefined;
      },
    });
    await userEvent.click(
      await screen.findByRole("button", { name: "Show them" }),
    );
    await userEvent.click(ackButton("Beta 5"));
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(row("Beta 6")).toHaveFocus();
    });
    expect(row("Beta 5")).toHaveTextContent("acknowledged");
    expect(ruleRows(BROKEN)).toHaveLength(7);
  });

  it("moves on after an attachment is deleted, and back when it is kept", async () => {
    let gone = false;
    await open({
      "/evolve": () => (gone ? evolvePayload() : orphanPayload()),
      "/domains/eng/files/assets/2026/08/orphan.png": () => {
        gone = true;
        return undefined;
      },
    });
    await section(/^Structure/);
    const opener = () =>
      screen.getByRole("button", { name: "Delete attachment" });
    await userEvent.click(opener());
    expect(screen.getByRole("button", { name: "Delete" })).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    expect(opener()).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(screen.getByRole("heading", { name: /^Structure/ })).toHaveFocus();
    });
  });
});
