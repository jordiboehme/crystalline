/**
 * The history of a page beside it: nothing is asked before the reader opens
 * it, a version is loaded only when it is opened, and a restore is one
 * confirmed save that never writes over a page that moved.
 */

import {
  QueryClient,
  QueryClientProvider,
  focusManager,
} from "@tanstack/react-query";
import {
  act,
  createEvent,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import { DOMAINS_QUERY_KEY, fetchDomains, readListing } from "../api/domains";
import {
  readReflectionStatus,
  reflectionStatusKey,
} from "../api/reflectionDomains";
import { formatInstant } from "../format";
import { createQueryClient } from "../query/client";
import type { Answer } from "../test/harness";
import { answersFor } from "../test/harness";
import { repeatEnter } from "../test/heldEnter";
import { ThemeProvider } from "../theme/ThemeProvider";
import { HistorySection } from "./HistorySection";
import type { HistorySectionProps } from "./HistorySection";
import { Tooltips } from "./primitives";

vi.setConfig({ testTimeout: 20_000 });
vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});
const apiMock = vi.mocked(api);

const LIST = "/domains/eng/history";
const VERSION = "/domains/eng/history/version";
const RESTORE = "/domains/eng/history/restore";
const AT = "2026-12-21T13:02:00Z";

function row(commit: string, overrides: Record<string, unknown> = {}) {
  return {
    commit,
    at: AT,
    authors: ["Anna A", "Jordi"],
    server_backup: false,
    message: null,
    url: `https://github.com/acme/kb/commit/${commit}`,
    ...overrides,
  };
}

function list(overrides: Record<string, unknown> = {}) {
  return {
    connected: true,
    versions: [
      row("c3"),
      row("c2", {
        at: "2026-12-18T08:40:00Z",
        authors: ["Jordi"],
        message: "Add backup section",
      }),
      row("c1", { authors: [], server_backup: true }),
    ],
    more: false,
    newer_here: false,
    ...overrides,
  };
}

function version(overrides: Record<string, unknown> = {}) {
  return {
    commit: "c2",
    text: "# Title\n\nthe old words\n",
    before: "# Title\n\nthe first words\n",
    added: 1,
    removed: 2,
    writer: "Anna A",
    restorable: true,
    ...overrides,
  };
}

/** What a version that was read says beside its changes. */
const COUNTS = "1 line added, 2 lines removed";

const failing = (status: number, detail: string, retryAfter?: number) => () => {
  throw new ApiProblem(status, "title", detail, {}, true, {
    retryAfter: retryAfter ?? null,
  });
};

const ENGRAM = { kind: "engram", address: "guides/deploy" } as const;
const PAGE = { kind: "reflection", address: "arch/db.md" } as const;

/** The listing with the row of `eng`, as the frame of the page read it. */
const listed = (row: Record<string, unknown>) => (client: QueryClient) => {
  client.setQueryData(
    DOMAINS_QUERY_KEY,
    readListing({ domains: [{ name: "eng", kind: "file", ...row }] }),
  );
};

function mount(
  routes: Record<string, Answer> = {},
  props: Partial<HistorySectionProps> = {},
  {
    client = new QueryClient(),
    seed = listed({ history: true }),
  }: { client?: QueryClient; seed?: (client: QueryClient) => void } = {},
) {
  apiMock.mockImplementation(
    answersFor({
      [LIST]: () => list(),
      [VERSION]: () => version(),
      [RESTORE]: () => ({ checksum: "new" }),
      ...routes,
    }),
  );
  seed(client);
  const onChanged = vi.fn();
  const view = render(
    <QueryClientProvider client={client}>
      <ThemeProvider>
        <Tooltips>
          <HistorySection
            domain="eng"
            page={ENGRAM}
            checksum="sum-1"
            mayEdit
            saves="edit"
            onChanged={onChanged}
            {...props}
          />
        </Tooltips>
      </ThemeProvider>
    </QueryClientProvider>,
  );
  return { ...view, client, onChanged };
}

const calls = (route: string) =>
  apiMock.mock.calls.filter(([path]) => path.split("?")[0] === route);
const toggle = () => screen.getByRole("button", { name: "History" });
const rows = () =>
  screen
    .getAllByRole("button")
    .filter((b) => b.getAttribute("aria-haspopup") === "dialog");

async function open() {
  await userEvent.click(toggle());
}
async function openVersion(index = 1) {
  await open();
  await screen.findByText("Add backup section");
  await userEvent.click(rows()[index] as HTMLElement);
  return screen.findByRole("dialog");
}
async function confirm(dialog: HTMLElement) {
  await userEvent.click(
    await within(dialog).findByRole("button", { name: "Restore this version" }),
  );
  await userEvent.click(
    within(dialog).getByRole("button", { name: "Yes, restore it" }),
  );
}

/** Every event comes a second after the one before, as from a slow reader. */
let clock = 0;
const eventTime = vi.spyOn(Event.prototype, "timeStamp", "get");
beforeEach(() => {
  apiMock.mockReset();
  localStorage.clear();
  eventTime.mockImplementation(() => (clock += 1000));
});

describe("the list", () => {
  it("asks for nothing until it is opened, and for no version then", async () => {
    mount();
    expect(toggle()).toHaveAttribute("aria-expanded", "false");
    act(() => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
    });
    expect(apiMock).not.toHaveBeenCalled();

    await open();
    expect(toggle()).toHaveAttribute("aria-expanded", "true");
    await screen.findByText("Add backup section");
    expect(calls(LIST)).toHaveLength(1);

    act(() => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
    });
    await new Promise((done) => setTimeout(done, 20));
    expect(calls(LIST)).toHaveLength(1);
    expect(calls(VERSION)).toHaveLength(0);
    focusManager.setFocused(undefined);
  });

  it("shows local date and time, the authors or the server, and a message where there is one", async () => {
    mount();
    await open();
    await screen.findByText("Add backup section");
    const [first, second, third] = rows();
    expect(first).toHaveTextContent(formatInstant(AT));
    expect(first).toHaveTextContent("Anna A, Jordi");
    expect(second).toHaveTextContent("Add backup section");
    expect(third).toHaveTextContent("Server backup");
  });

  it("copes with a row without time and author", async () => {
    mount({
      [LIST]: () => list({ versions: [row("c9", { at: null, authors: [] })] }),
    });
    await open();
    const button = await screen.findByRole("button", { name: /No date/ });
    expect(button).toHaveTextContent("Someone");
  });

  it("loads one more page for Show older, and focuses its first row", async () => {
    mount({
      [LIST]: (path) =>
        path.includes("page=2")
          ? list({ versions: [row("c3"), row("b1", { message: "Oldest" })] })
          : list({ more: true }),
    });
    await open();
    await userEvent.click(
      await screen.findByRole("button", { name: "Show older" }),
    );
    await screen.findByText("Oldest");
    // The commit both pages held is one row.
    expect(rows()).toHaveLength(4);
    expect(rows()[3]).toHaveFocus();
    expect(calls(LIST).map(([path]) => path)).toEqual([
      expect.stringContaining("page=1"),
      expect.stringContaining("page=2"),
    ]);
    expect(screen.queryByRole("button", { name: "Show older" })).toBeNull();
  });

  it("stops at the last page the server lists", async () => {
    mount({
      [LIST]: (path) => {
        const n = new URLSearchParams(path.split("?")[1]).get("page") ?? "";
        return list({ more: true, versions: [row(`p${n}`)] });
      },
    });
    await open();
    for (let shown = 1; shown < 100; shown += 1) {
      fireEvent.click(
        await screen.findByRole("button", { name: "Show older" }),
      );
      await waitFor(() => {
        expect(rows()).toHaveLength(shown + 1);
      });
    }
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: /older/ })).toBeNull();
    });
    expect(calls(LIST)).toHaveLength(100);
  }, 60_000);

  it("is not read again when everything is", async () => {
    const { client } = mount();
    await openVersion();
    await screen.findByText(COUNTS);
    await act(() => client.invalidateQueries());
    expect(calls(LIST)).toHaveLength(1);
    expect(calls(VERSION)).toHaveLength(1);
  });

  it("keeps the region of its news in the page while it is empty", async () => {
    const { container } = mount();
    await open();
    await screen.findByText("Add backup section");
    const news = container.querySelector("[aria-live]");
    expect(news).toBeEmptyDOMElement();
    expect(news).not.toHaveClass("empty:hidden");
    await userEvent.click(rows()[1] as HTMLElement);
    await confirm(await screen.findByRole("dialog"));
    await waitFor(() => {
      expect(news).toHaveTextContent("The page has the old text again.");
    });
    expect(news).toBeInTheDocument();
  });

  it("keeps the rows when Show older fails, and tries that page again", async () => {
    let fail = true;
    mount({
      [LIST]: (path) => {
        if (!path.includes("page=2")) return list({ more: true });
        if (fail) failing(503, "GitHub is away.")();
        return list({ versions: [row("b1", { message: "Oldest" })] });
      },
    });
    await open();
    await userEvent.click(
      await screen.findByRole("button", { name: "Show older" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "GitHub is away.",
    );
    expect(rows()).toHaveLength(3);
    fail = false;
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByText("Oldest");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("says that the page has newer changes, and why it is held", async () => {
    mount({ [LIST]: () => list({ newer_here: true, held: "It is held." }) });
    await open();
    expect(
      await screen.findByText(
        "This page has changes that are not in this history yet.",
      ),
    ).toBeVisible();
    expect(screen.getByText("It is held.")).toBeVisible();
  });

  it("says so when there is no version, and when the domain is not connected", async () => {
    const first = mount({ [LIST]: () => list({ versions: [] }) });
    await open();
    expect(
      await screen.findByText("This history has no version yet."),
    ).toBeVisible();
    first.unmount();
    mount({
      [LIST]: () => ({ connected: false, versions: [], more: false }),
    });
    await open();
    expect(
      await screen.findByText(/^This domain is not connected to GitHub/),
    ).toBeVisible();
  });

  it("says in a sentence what failed, without asking on its own again", async () => {
    let fail = true;
    mount({
      [LIST]: () => {
        if (fail) failing(503, "limited", 700)();
        return list();
      },
    });
    await open();
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Try again in 12 minutes.",
    );
    expect(calls(LIST)).toHaveLength(1);
    fail = false;
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByText("Add backup section");
  });
});

describe("where the section is", () => {
  const status = (row: Record<string, unknown>) => (client: QueryClient) => {
    client.setQueryData(
      reflectionStatusKey("eng"),
      readReflectionStatus({ state: "on", home: "here", ...row }, "eng"),
    );
  };
  const nothing = () => undefined;

  it.each([
    ["an engram where the listing says no", ENGRAM, listed({ history: false })],
    ["an engram where an older server says nothing", ENGRAM, listed({})],
    ["an engram before the listing is there", ENGRAM, nothing],
    [
      "an engram where only the Reflection has one",
      ENGRAM,
      status({ history: true }),
    ],
    ["a page where the status says no", PAGE, status({ history: false })],
    ["a page where an older server says nothing", PAGE, status({})],
    ["a page before the status is there", PAGE, nothing],
  ])("is absent for %s, without a request", (_, page, seed) => {
    mount({}, { page }, { seed });
    expect(screen.queryByRole("button", { name: "History" })).toBeNull();
    expect(apiMock).not.toHaveBeenCalled();
  });

  it("is there for a page where the status says yes, whatever the listing holds", () => {
    mount({}, { page: PAGE }, { seed: status({ history: true }) });
    expect(toggle()).toBeVisible();
    expect(apiMock).not.toHaveBeenCalled();
  });

  it("follows the listing when it arrives", async () => {
    const { client } = mount(
      {
        "/domains": () => ({
          domains: [{ name: "eng", kind: "file", history: true }],
        }),
      },
      {},
      { seed: nothing },
    );
    expect(screen.queryByRole("button", { name: "History" })).toBeNull();
    await act(() =>
      client.fetchQuery({
        queryKey: DOMAINS_QUERY_KEY,
        queryFn: fetchDomains,
      }),
    );
    expect(
      await screen.findByRole("button", { name: "History" }),
    ).toBeVisible();
  });
});

describe("one version", () => {
  it("shows its changes, the counts, the writer and the commit", async () => {
    mount();
    const dialog = await openVersion();
    await within(dialog).findByText(COUNTS);
    expect(calls(VERSION).map(([path]) => path)).toEqual([
      expect.stringMatching(/engram=guides%2Fdeploy&page=1&commit=c2$/),
    ]);
    // The version was made by Jordi. Who wrote the text belongs to the text.
    expect(within(dialog).queryByText(/^Written by/)).toBeNull();
    expect(
      within(dialog).getByRole("link", { name: "Open the commit on GitHub" }),
    ).toHaveAttribute("href", "https://github.com/acme/kb/commit/c2");
    const changes = within(dialog).getByRole("button", { name: "Changes" });
    expect(changes).toHaveAttribute("aria-pressed", "true");
    await waitFor(() => {
      expect(dialog.querySelector(".cm-deletedChunk")).not.toBeNull();
    });
    expect(dialog.querySelector(".cm-mergeView")).toBeNull();
    expect(
      within(dialog).getByRole("region", { name: "Changes in this version" }),
    ).toHaveAttribute("tabindex", "0");

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Full text" }),
    );
    expect(
      within(dialog).getByRole("region", { name: "Text of this version" }),
    ).toHaveTextContent("the old words");
    expect(within(dialog).getByText("Written by Anna A")).toBeVisible();
    expect(within(dialog).queryByText(COUNTS)).toBeNull();
    // The changes keep their place, out of sight and out of reach.
    expect(dialog.querySelector(".cm-content")).not.toBeVisible();
    expect(
      within(dialog).queryByRole("region", { name: "Changes in this version" }),
    ).toBeNull();
  });

  it("does not name the writer twice", async () => {
    mount();
    const dialog = await openVersion(0);
    await userEvent.click(
      await within(dialog).findByRole("button", { name: "Full text" }),
    );
    expect(within(dialog).getByText("Anna A, Jordi")).toBeVisible();
    expect(within(dialog).queryByText(/^Written by/)).toBeNull();
  });

  it("folds the lines far from a change", async () => {
    const page = (word: string) =>
      [...Array.from({ length: 30 }, (_, n) => `Line ${String(n)}`), word].join(
        "\n",
      );
    mount({
      [VERSION]: () => version({ before: page("old"), text: page("new") }),
    });
    const dialog = await openVersion();
    expect(
      await within(dialog).findByText("27 unchanged lines"),
    ).toBeInTheDocument();
    expect(dialog).not.toHaveTextContent("Line 3");
  });

  it("links to no address that is not a web address", async () => {
    mount({
      [LIST]: () =>
        list({
          versions: [
            row("c2", {
              message: "Add backup section",
              url: "javascript:alert(1)",
            }),
          ],
        }),
    });
    const dialog = await openVersion(0);
    await within(dialog).findByText(COUNTS);
    expect(within(dialog).queryByRole("link")).toBeNull();
  });

  it("shows the oldest version as its full text and says so", async () => {
    mount({
      [VERSION]: () => version({ before: null, added: 3, removed: 0 }),
    });
    const dialog = await openVersion(2);
    expect(
      await within(dialog).findByText(
        "This is the oldest version in this history.",
      ),
    ).toBeVisible();
    expect(
      within(dialog).getByRole("region", { name: "Text of this version" }),
    ).toHaveTextContent("the old words");
    expect(
      within(dialog).queryByRole("button", { name: "Changes" }),
    ).toBeNull();
  });

  it("does not call a page that came back the oldest version", async () => {
    mount({ [VERSION]: () => version({ before: null, added: 3, removed: 0 }) });
    const dialog = await openVersion(1);
    expect(
      await within(dialog).findByText(
        "The page was not on GitHub in the version before.",
      ),
    ).toBeVisible();
  });

  it("claims nothing about the last row while older ones are not loaded", async () => {
    mount({
      [LIST]: () => list({ more: true }),
      [VERSION]: () => version({ before: null, added: 3, removed: 0 }),
    });
    const dialog = await openVersion(2);
    expect(
      await within(dialog).findByText(
        "There is no text before this version to compare it with.",
      ),
    ).toBeVisible();
    expect(within(dialog).queryByText(/first version|on GitHub in/)).toBeNull();
  });

  it("shows why a text is missing", async () => {
    mount({
      [VERSION]: () =>
        version({
          text: null,
          before: null,
          added: null,
          removed: null,
          writer: null,
          restorable: false,
          note: "This version is too large to be shown.",
        }),
    });
    const dialog = await openVersion();
    expect(
      await within(dialog).findByText("This version is too large to be shown."),
    ).toBeVisible();
    expect(within(dialog).queryByRole("region")).toBeNull();
    expect(within(dialog).queryByText(/first version/)).toBeNull();
  });

  it("shows the text beside the note when only the one before is missing", async () => {
    mount({
      [VERSION]: () =>
        version({
          before: null,
          added: null,
          removed: null,
          note: "The version before cannot be shown.",
        }),
    });
    const dialog = await openVersion();
    await within(dialog).findByText("The version before cannot be shown.");
    expect(within(dialog).getByRole("region")).toHaveTextContent(
      "the old words",
    );
    expect(within(dialog).queryByText(/first version/)).toBeNull();
  });

  it("says that nothing changed in a version with the same text", async () => {
    mount({
      [VERSION]: () =>
        version({
          before: "# Title\n\nthe old words\n",
          added: 0,
          removed: 0,
        }),
    });
    const dialog = await openVersion();
    expect(
      await within(dialog).findByText(
        "The text is the same as in the version before.",
      ),
    ).toBeVisible();
  });

  it("takes the focus, closes on Escape and gives the focus back to its row", async () => {
    mount();
    await open();
    await screen.findByText("Add backup section");
    const opener = rows()[1] as HTMLElement;
    opener.focus();
    await userEvent.keyboard("{Enter}");
    const dialog = await screen.findByRole("dialog");
    await waitFor(() => {
      expect(dialog).toContainElement(document.activeElement as HTMLElement);
    });
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(opener).toHaveFocus();
  });

  it("an Enter held on its row presses nothing while it loads or has failed", async () => {
    let fail: (cause: Error) => void = () => undefined;
    mount({
      [VERSION]: () =>
        new Promise((_resolve, reject) => {
          fail = reject;
        }),
    });
    await open();
    await screen.findByText("Add backup section");
    rows()[1]?.focus();
    await userEvent.setup().keyboard("{Enter>}");
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("Loading the version")).toBeVisible();
    expect(dialog).toContainElement(document.activeElement as HTMLElement);
    expect(repeatEnter()).toBe(false);
    act(() => {
      fail(new ApiProblem(400, "title", "no such version"));
    });
    (await within(dialog).findByRole("button", { name: "Try again" })).focus();
    expect(repeatEnter()).toBe(false);
  });

  it("explains a failure and tries again", async () => {
    let fail = true;
    mount({
      [VERSION]: () => {
        if (fail) failing(404, "no such version of this page")();
        return version();
      },
    });
    const dialog = await openVersion();
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      /version/,
    );
    fail = false;
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Try again" }),
    );
    await within(dialog).findByText(COUNTS);
  });
});

describe("a restore", () => {
  it("is not offered where the server or the page says no", async () => {
    const first = mount({ [VERSION]: () => version({ restorable: false }) });
    let dialog = await openVersion();
    await within(dialog).findByText(COUNTS);
    expect(
      within(dialog).queryByRole("button", { name: /Restore/ }),
    ).toBeNull();
    first.unmount();
    mount({}, { mayEdit: false });
    dialog = await openVersion();
    await within(dialog).findByText(COUNTS);
    expect(
      within(dialog).queryByRole("button", { name: /Restore/ }),
    ).toBeNull();
  });

  it("asks once, saves with the checksum of the page, and reads both again", async () => {
    const { onChanged } = mount();
    const dialog = await openVersion();
    await userEvent.click(
      await within(dialog).findByRole("button", {
        name: "Restore this version",
      }),
    );
    expect(calls(RESTORE)).toHaveLength(0);
    const question = within(dialog).getByRole("group", {
      name: "Restore this version?",
    });
    expect(question).toHaveTextContent(/new edit by you/);
    expect(question).toHaveTextContent(/Nothing is removed from the history\./);
    const yes = within(question).getByRole("button", {
      name: "Yes, restore it",
    });
    expect(yes).toHaveFocus();
    expect(question).toHaveAccessibleDescription(
      "The old text becomes a new edit by you. Nothing is removed from the history.",
    );
    // The question stands where the buttons were: one way back, one forward.
    for (const name of ["Close", "Restore this version"]) {
      expect(within(dialog).queryByRole("button", { name })).toBeNull();
    }
    await userEvent.click(yes);
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(JSON.parse(calls(RESTORE)[0]?.[1]?.body as string)).toEqual({
      engram: "guides/deploy",
      page: 1,
      commit: "c2",
      expected_checksum: "sum-1",
    });
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(
      await screen.findByText("The page has the old text again."),
    ).toBeVisible();
    await waitFor(() => {
      expect(calls(LIST)).toHaveLength(2);
    });
    expect(rows()[1]).toHaveFocus();
  });

  it("is answered by keyboard, but not by the rest of a double click", async () => {
    mount();
    const dialog = await openVersion();
    (
      await within(dialog).findByRole("button", {
        name: "Restore this version",
      })
    ).focus();
    await userEvent.keyboard("{Enter}");
    const yes = within(dialog).getByRole("button", { name: "Yes, restore it" });
    expect(yes).toHaveFocus();
    fireEvent.click(yes, { detail: 2 });
    // A restore that was sent would say so on the button.
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(calls(RESTORE)).toHaveLength(0);
    expect(yes).toHaveAttribute("aria-disabled", "false");
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(calls(RESTORE)).toHaveLength(1);
  });

  describe("the time of the answer", () => {
    // The clicks say themselves when they came, so the tests need no speed.
    const click = (button: HTMLElement, timeStamp: number) => {
      const event = createEvent.click(button, { detail: 1 });
      Object.defineProperty(event, "timeStamp", { value: timeStamp });
      fireEvent(button, event);
    };
    const ask = async (timeStamp: number) => {
      mount();
      const dialog = await openVersion();
      click(
        await within(dialog).findByRole("button", {
          name: "Restore this version",
        }),
        timeStamp,
      );
      return within(dialog).getByRole("button", { name: "Yes, restore it" });
    };
    const sleep = (ms: number) =>
      act(() => new Promise((resolve) => setTimeout(resolve, ms)));
    const sent = () =>
      waitFor(() => {
        expect(calls(RESTORE)).toHaveLength(1);
      });

    it("is not in the first half second after the question", async () => {
      const yes = await ask(1000);
      click(yes, 1000);
      click(yes, 1499);
      // A restore that was sent would say so on the button.
      await sleep(50);
      expect(calls(RESTORE)).toHaveLength(0);
      expect(yes).toHaveAttribute("aria-disabled", "false");
      click(yes, 1500);
      await sent();
    });

    it.each([
      ["no time", 1000, 0],
      ["a time before the question", 1000, 999],
      ["a time, and the question has none", 0, 1000],
    ])("counts a click with %s", async (_, asked, answered) => {
      click(await ask(asked), answered);
      await sent();
    });

    it("is measured where no click has a time", async () => {
      const yes = await ask(0);
      await sleep(600);
      click(yes, 0);
      await sent();
    });
  });

  it("goes back to the button on Cancel and writes nothing", async () => {
    mount();
    const dialog = await openVersion();
    await userEvent.click(
      await within(dialog).findByRole("button", {
        name: "Restore this version",
      }),
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Cancel" }),
    );
    expect(
      within(dialog).getByRole("button", { name: "Restore this version" }),
    ).toHaveFocus();
    expect(calls(RESTORE)).toHaveLength(0);
  });

  it.each([
    ["draft" as const, /becomes your draft/],
    ["own-draft" as const, /replaces the text of your draft/],
  ])("says what happens to a draft (%s)", async (saves, words) => {
    mount({}, { saves });
    const dialog = await openVersion();
    await userEvent.click(
      await within(dialog).findByRole("button", {
        name: "Restore this version",
      }),
    );
    expect(
      within(dialog).getByRole("group", { name: /Restore/ }),
    ).toHaveTextContent(words);
  });

  it("warns that the text of now cannot be brought back from the history", async () => {
    mount({ [LIST]: () => list({ newer_here: true }) });
    const dialog = await openVersion();
    await userEvent.click(
      await within(dialog).findByRole("button", {
        name: "Restore this version",
      }),
    );
    expect(
      within(dialog).getByRole("group", { name: /Restore/ }),
    ).toHaveTextContent(
      "The text the page has now is not in this history yet, so you cannot bring it back from here.",
    );
  });

  it("says that the text of now may be missing where the server does not say", async () => {
    // A reader who may not curate a Reflection page. It is the same for every
    // page, so nobody learns from it that one is held back.
    mount(
      { [LIST]: () => list({ newer_here: undefined }) },
      { page: PAGE, saves: "edit" },
      {
        seed: (client) => {
          client.setQueryData(
            reflectionStatusKey("eng"),
            readReflectionStatus(
              { state: "on", home: "here", history: true },
              "eng",
            ),
          );
        },
      },
    );
    const dialog = await openVersion();
    expect(screen.queryByText(/has changes that are not in this/)).toBeNull();
    await userEvent.click(
      await within(dialog).findByRole("button", {
        name: "Restore this version",
      }),
    );
    expect(
      within(dialog).getByRole("group", { name: /Restore/ }),
    ).toHaveAccessibleDescription(
      "The old text becomes a new edit by you. Nothing is removed from the history. The text the page has now may not be in this history yet. Copy it first if you want to keep it.",
    );
  });

  it.each([
    [412, "stale edit"],
    [409, "stale edit: expected a, found b"],
  ])(
    "explains a page that changed (%s) and offers to load it again",
    async (status, detail) => {
      const { onChanged } = mount({ [RESTORE]: failing(status, detail) });
      const dialog = await openVersion();
      await confirm(dialog);
      expect(await within(dialog).findByRole("alert")).toHaveTextContent(
        "The page changed since you opened this version. Nothing was restored.",
      );
      expect(calls(RESTORE)).toHaveLength(1);
      expect(onChanged).not.toHaveBeenCalled();
      expect(
        within(dialog).queryByRole("button", { name: "Yes, restore it" }),
      ).toBeNull();
      await userEvent.click(
        within(dialog).getByRole("button", { name: "Load the page again" }),
      );
      expect(onChanged).toHaveBeenCalledTimes(1);
      await waitFor(() => {
        expect(screen.queryByRole("dialog")).toBeNull();
      });
      expect(screen.queryByText("The page has the old text again.")).toBeNull();
    },
  );

  it("compares with the page as it was when the version was opened", async () => {
    const view = mount({ [RESTORE]: failing(412, "stale edit") });
    const dialog = await openVersion();
    await within(dialog).findByText(COUNTS);
    view.rerender(
      <QueryClientProvider client={view.client}>
        <ThemeProvider>
          <Tooltips>
            <HistorySection
              domain="eng"
              page={ENGRAM}
              checksum="sum-2"
              mayEdit
              saves="edit"
              onChanged={view.onChanged}
            />
          </Tooltips>
        </ThemeProvider>
      </QueryClientProvider>,
    );
    await confirm(screen.getByRole("dialog"));
    expect(JSON.parse(calls(RESTORE)[0]?.[1]?.body as string)).toMatchObject({
      expected_checksum: "sum-1",
    });
  });

  it("shows another refusal in the server's words and keeps the question", async () => {
    mount({ [RESTORE]: failing(422, "the page is retired") });
    const dialog = await openVersion();
    await confirm(dialog);
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "the page is retired",
    );
    expect(
      within(dialog).getByRole("button", { name: "Yes, restore it" }),
    ).toBeEnabled();
  });

  it("says when the open editor holds text that collides", async () => {
    mount({ [RESTORE]: () => ({ checksum: "n", room: "conflict" }) });
    await confirm(await openVersion());
    expect(await screen.findByText(/unsaved text in the editor/)).toBeVisible();
  });

  it("is sent once, and a lost answer claims nothing", async () => {
    let first = true;
    const { onChanged } = mount(
      {
        [RESTORE]: () => {
          // The first one was saved, so a second would be stale.
          if (first) {
            first = false;
            failing(0, "the server did not answer")();
          }
          failing(412, "stale edit")();
        },
      },
      {},
      { client: createQueryClient() },
    );
    const dialog = await openVersion();
    await confirm(dialog);
    const alert = await within(dialog).findByRole(
      "alert",
      {},
      { timeout: 5_000 },
    );
    expect(alert).toHaveTextContent(/not known whether this version was/);
    expect(alert).not.toHaveTextContent(/Nothing was restored/);
    expect(calls(RESTORE)).toHaveLength(1);
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Load the page again" }),
    );
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it("keeps the dialog open while it runs, and shows a failure after the wait", async () => {
    let fail: (error: Error) => void = () => undefined;
    mount({
      [RESTORE]: () =>
        new Promise((_, reject) => {
          fail = reject;
        }),
    });
    const dialog = await openVersion();
    await confirm(dialog);
    const cancel = within(dialog).getByRole("button", { name: "Cancel" });
    await waitFor(() => {
      expect(cancel).toHaveAttribute("aria-disabled", "true");
    });
    await userEvent.click(cancel);
    await userEvent.keyboard("{Escape}");
    const overlay = document.querySelector(".fixed.inset-0") as HTMLElement;
    fireEvent.pointerDown(overlay);
    fireEvent.click(overlay);
    expect(screen.getByRole("dialog")).toBe(dialog);
    expect(
      within(dialog).getByRole("button", { name: "Restoring" }),
    ).toBeVisible();

    act(() => {
      fail(new ApiProblem(422, "title", "the page is retired"));
    });
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "the page is retired",
    );
    expect(cancel).toHaveAttribute("aria-disabled", "false");
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
  });
});
