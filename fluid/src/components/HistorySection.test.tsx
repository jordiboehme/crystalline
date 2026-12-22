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
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { GITHUB_STATUS_KEY, syncStatusKey } from "../api/admin";
import { ApiProblem, api } from "../api/client";
import { DOMAINS_QUERY_KEY } from "../api/domains";
import { reflectionStatusKey } from "../api/reflectionDomains";
import { AuthContext } from "../auth/AuthContext";
import type { AuthValue } from "../auth/AuthContext";
import { formatInstant } from "../format";
import type { Answer } from "../test/harness";
import { answersFor } from "../test/harness";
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

const failing = (status: number, detail: string, retryAfter?: number) => () => {
  throw new ApiProblem(status, "title", detail, {}, true, {
    retryAfter: retryAfter ?? null,
  });
};

function mount(
  routes: Record<string, Answer> = {},
  props: Partial<HistorySectionProps> = {},
  {
    anonymous = false,
    canAdminister = false,
    seed,
  }: {
    anonymous?: boolean;
    canAdminister?: boolean;
    seed?: (client: QueryClient) => void;
  } = {},
) {
  apiMock.mockImplementation(
    answersFor({
      [LIST]: () => list(),
      [VERSION]: () => version(),
      [RESTORE]: () => ({ checksum: "new" }),
      ...routes,
    }),
  );
  const client = new QueryClient();
  seed?.(client);
  const onChanged = vi.fn();
  const auth = {
    user: null,
    capabilities: { anonymous, canAdminister },
  } as unknown as AuthValue;
  const view = render(
    <QueryClientProvider client={client}>
      <ThemeProvider>
        <AuthContext value={auth}>
          <Tooltips>
            <HistorySection
              domain="eng"
              page={{ kind: "engram", address: "guides/deploy" }}
              checksum="sum-1"
              mayEdit
              saves="edit"
              onChanged={onChanged}
              {...props}
            />
          </Tooltips>
        </AuthContext>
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

beforeEach(() => {
  apiMock.mockReset();
  localStorage.clear();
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
        "This page has changes that are not on GitHub yet.",
      ),
    ).toBeVisible();
    expect(screen.getByText("It is held.")).toBeVisible();
  });

  it("says so when there is no version, and when the domain is not connected", async () => {
    const first = mount({ [LIST]: () => list({ versions: [] }) });
    await open();
    expect(
      await screen.findByText("There is no version on GitHub yet."),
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
  it("is absent for a visitor who is not signed in", () => {
    mount({}, {}, { anonymous: true });
    expect(screen.queryByRole("button", { name: "History" })).toBeNull();
  });

  const listing = (kind: string) => (client: QueryClient) => {
    client.setQueryData(DOMAINS_QUERY_KEY, {
      domains: [{ name: "eng", kind }],
      mounted: [],
      behavior: [],
    });
  };
  it.each<[string, (client: QueryClient) => void]>([
    ["a virtual domain", listing("virtual")],
    [
      "a domain whose Reflection is local",
      (client) => {
        client.setQueryData(reflectionStatusKey("eng"), {
          state: "on",
          home: "local",
          governance: "crystalline",
        });
      },
    ],
    [
      "an instance with GitHub off",
      (client) => {
        client.setQueryData(GITHUB_STATUS_KEY, { enabled: false });
      },
    ],
  ])("is absent for %s, without a request", (_, seed) => {
    mount({}, {}, { seed, canAdminister: true });
    expect(screen.queryByRole("button", { name: "History" })).toBeNull();
    expect(apiMock).not.toHaveBeenCalled();
  });

  it("is absent where the sync status said the domain has no origin", async () => {
    const { client } = mount();
    expect(toggle()).toBeVisible();
    await act(async () => {
      await client
        .fetchQuery({
          queryKey: syncStatusKey("eng"),
          queryFn: failing(404, "no origin"),
          retry: false,
        })
        .catch(() => undefined);
    });
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: "History" })).toBeNull();
    });
  });

  it("waits for a sync status that is on its way", async () => {
    let answer: (value: unknown) => void = () => undefined;
    mount(
      {},
      {},
      {
        seed: (client) => {
          void client.fetchQuery({
            queryKey: syncStatusKey("eng"),
            queryFn: () =>
              new Promise((resolve) => {
                answer = resolve;
              }),
          });
        },
      },
    );
    expect(screen.queryByRole("button", { name: "History" })).toBeNull();
    act(() => {
      answer({});
    });
    expect(
      await screen.findByRole("button", { name: "History" }),
    ).toBeVisible();
  });

  it("is there for a Reflection whose home is here", () => {
    mount(
      {},
      {},
      {
        seed: (client) => {
          client.setQueryData(reflectionStatusKey("eng"), {
            state: "on",
            home: "here",
            governance: "crystalline",
          });
        },
      },
    );
    expect(toggle()).toBeVisible();
  });
});

describe("one version", () => {
  it("shows its changes, the counts, the writer and the commit", async () => {
    mount();
    const dialog = await openVersion();
    await within(dialog).findByText("1 line added, 2 lines removed");
    expect(calls(VERSION).map(([path]) => path)).toEqual([
      expect.stringMatching(/engram=guides%2Fdeploy&page=1&commit=c2$/),
    ]);
    expect(within(dialog).getByText("Written by Anna A")).toBeVisible();
    expect(
      within(dialog).getByRole("link", { name: "Open the commit on GitHub" }),
    ).toHaveAttribute("href", "https://github.com/acme/kb/commit/c2");
    const changes = within(dialog).getByRole("button", { name: "Changes" });
    expect(changes).toHaveAttribute("aria-pressed", "true");
    await waitFor(() => {
      expect(dialog.querySelector(".cm-deletedChunk")).not.toBeNull();
    });
    expect(dialog.querySelector(".cm-mergeView")).toBeNull();

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Full text" }),
    );
    expect(
      within(dialog).getByRole("region", { name: "Text of this version" }),
    ).toHaveTextContent("the old words");
    expect(dialog.querySelector(".cm-content")).toBeNull();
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
    await within(dialog).findByText("Written by Anna A");
    expect(within(dialog).queryByRole("link")).toBeNull();
  });

  it("shows the first version as its full text and says so", async () => {
    mount({
      [VERSION]: () => version({ before: null, added: 3, removed: 0 }),
    });
    const dialog = await openVersion(2);
    expect(
      await within(dialog).findByText("This is the first version of the page."),
    ).toBeVisible();
    expect(
      within(dialog).getByRole("region", { name: "Text of this version" }),
    ).toHaveTextContent("the old words");
    expect(
      within(dialog).queryByRole("button", { name: "Changes" }),
    ).toBeNull();
  });

  it("does not call a page that came back its first version", async () => {
    mount({ [VERSION]: () => version({ before: null, added: 3, removed: 0 }) });
    const dialog = await openVersion(1);
    expect(
      await within(dialog).findByText(
        "The page was not on GitHub in the version before.",
      ),
    ).toBeVisible();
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
    await within(dialog).findByText("Written by Anna A");
  });
});

describe("a restore", () => {
  it("is not offered where the server or the page says no", async () => {
    const first = mount({ [VERSION]: () => version({ restorable: false }) });
    let dialog = await openVersion();
    await within(dialog).findByText("Written by Anna A");
    expect(
      within(dialog).queryByRole("button", { name: /Restore/ }),
    ).toBeNull();
    first.unmount();
    mount({}, { mayEdit: false });
    dialog = await openVersion();
    await within(dialog).findByText("Written by Anna A");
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

  it("warns that text which is not on GitHub is not in the history", async () => {
    mount({ [LIST]: () => list({ newer_here: true }) });
    const dialog = await openVersion();
    await userEvent.click(
      await within(dialog).findByRole("button", {
        name: "Restore this version",
      }),
    );
    expect(
      within(dialog).getByRole("group", { name: /Restore/ }),
    ).toHaveTextContent(/not on GitHub yet, so this history does not keep it/);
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
    await within(dialog).findByText("Written by Anna A");
    view.rerender(
      <QueryClientProvider client={view.client}>
        <ThemeProvider>
          <AuthContext
            value={
              {
                user: null,
                capabilities: { anonymous: false, canAdminister: false },
              } as unknown as AuthValue
            }
          >
            <Tooltips>
              <HistorySection
                domain="eng"
                page={{ kind: "engram", address: "guides/deploy" }}
                checksum="sum-2"
                mayEdit
                saves="edit"
                onChanged={view.onChanged}
              />
            </Tooltips>
          </AuthContext>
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
});
