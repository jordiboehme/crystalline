/**
 * Taking a Reflection over, in the danger zone of a domain's settings: who
 * sees it, what the opened question loads and says, how a running takeover is
 * followed, and what each step offers. Mounted through the settings screen,
 * because what is drawn follows the signed-in account.
 */

import { onlineManager } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import type { MeResponse, Role } from "../api/model";
import type { Answer } from "../test/harness";
import {
  answersFor,
  domainsResponse,
  meResponse,
  renderApp,
  userFixture,
} from "../test/harness";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

const apiMock = vi.mocked(api);

const TAKEOVER = "/domains/eng/reflection/takeover";
const PREVIEW = `${TAKEOVER}?preview=true`;
const RESOLVE = `${TAKEOVER}/resolve`;
const TAKE_OVER = "Take over the Reflection";
const RESTORE = "Restore the Reflection from GitHub";

type Json = Record<string, unknown>;

/** The status as the route answers it, for a domain another server holds. */
function status(overrides: Json = {}): Json {
  return {
    step: "none",
    mode: "take_over",
    refusal: null,
    number: null,
    url: null,
    old_home: null,
    files: 0,
    set_aside: null,
    finished_at: null,
    last_error: null,
    next_try: null,
    can_cancel: false,
    ...overrides,
  };
}

function previewOf(overrides: Json = {}): Json {
  return {
    ...status(),
    files: 48,
    // A restore is only offered where the home is this server.
    home:
      overrides.mode === "restore"
        ? "https://new.example.com"
        : "https://old.example.com",
    new_home: "https://new.example.com",
    evolve_moves: true,
    evolve_home: "https://old.example.com",
    backup_at: "2026-12-21T14:02:00Z",
    only_here: ["draft-plan.md"],
    differs: ["roadmap.md"],
    too_large: [{ path: "assets/demo.mp4", bytes: 12582912 }],
    direct: false,
    ...overrides,
  };
}

const WAITING = status({
  step: "waiting_merge",
  number: 7,
  url: "https://github.com/acme/kb/pull/7",
  old_home: "https://old.example.com",
  can_cancel: true,
});
const DONE = status({
  step: "done",
  mode: "restore",
  files: 48,
  finished_at: "2026-12-21T14:30:00Z",
  set_aside: "/data/origins/eng/reflections-set-aside/2026-12-21",
});
const HELD = status({ step: "backup_held", mode: "restore" });

/** What the server answers now; a test changes it while the page is open. */
let now: Json;
let preview: () => unknown;

function serve({
  role = "admin",
  me = {},
  owner = null,
  routes = {},
}: {
  role?: Role;
  me?: Partial<MeResponse>;
  owner?: string | null;
  routes?: Record<string, Answer>;
} = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () =>
        meResponse({ user: userFixture({ name: "ada", role }), ...me }),
      "/domains": domainsResponse,
      "/domains/eng/manifest": () => ({ domain: "eng", markdown: "# eng\n" }),
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "/",
        folders: [],
        engrams: [],
      }),
      "/vocabulary": () => ({ domain: "eng", tags: [] }),
      "/domains/eng/members": () => ({
        owner,
        visibility: owner === null ? "shared" : "private",
        members: [],
      }),
      [TAKEOVER]: (path) => (path === PREVIEW ? preview() : now),
      ...routes,
    }),
  );
}

/** How often the app sent this, by method and full path. */
function count(method: string, path: string): number {
  return apiMock.mock.calls.filter(
    ([sent, init]) => sent === path && (init?.method ?? "GET") === method,
  ).length;
}

async function zone(): Promise<HTMLElement> {
  return screen.findByRole("region", { name: "Danger zone" });
}

/** The part this file is about, once its status has landed. */
async function part(): Promise<HTMLElement> {
  return screen.findByRole("region", { name: "Home of the Reflection" });
}

function step(): HTMLElement {
  return screen.getByRole("group", { name: "Reflection takeover of eng" });
}

function button(name: string): HTMLElement {
  return screen.getByRole("button", { name });
}

/** Open the question and wait for the preview's text. */
async function arm(label = TAKE_OVER): Promise<void> {
  await part();
  await userEvent.click(button(label));
  await screen.findByText("The backup is checked. This will happen:");
}

function answer(next: Json): Answer {
  return (path, init) => {
    if (path === PREVIEW) {
      return preview();
    }
    if (init?.method !== undefined && init.method !== "GET") {
      now = next;
    }
    return now;
  };
}

function refusing(method: string, problem: ApiProblem): Answer {
  return (path, init) => {
    if (path === PREVIEW) {
      return preview();
    }
    if (init?.method === method) {
      throw problem;
    }
    return now;
  };
}

beforeEach(() => {
  apiMock.mockReset();
  localStorage.clear();
  now = status();
  preview = () => previewOf();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("who sees the takeover", () => {
  it("draws nothing for a domain without a mode", async () => {
    now = status({ mode: null });
    serve();
    renderApp("/d/eng/settings");
    await zone();
    await waitFor(() => {
      expect(count("GET", TAKEOVER)).toBe(1);
    });
    expect(
      screen.queryByRole("region", { name: "Home of the Reflection" }),
    ).toBeNull();
  });

  it("asks nothing for an owner who is no instance admin, who keeps the danger zone", async () => {
    serve({ role: "editor", owner: "ada" });
    renderApp("/d/eng/settings");
    const card = await zone();
    expect(
      await within(card).findByRole("button", { name: "Unregister domain" }),
    ).toBeVisible();
    expect(
      screen.queryByRole("region", { name: "Home of the Reflection" }),
    ).toBeNull();
    expect(
      apiMock.mock.calls.filter(([path]) => path.startsWith(TAKEOVER)),
    ).toEqual([]);
  });

  it("names the button by the mode", async () => {
    serve();
    const first = renderApp("/d/eng/settings");
    await part();
    expect(button(TAKE_OVER)).toBeVisible();
    expect(screen.queryByRole("button", { name: RESTORE })).toBeNull();
    first.unmount();

    now = status({ mode: "restore" });
    renderApp("/d/eng/settings");
    await part();
    expect(button(RESTORE)).toBeVisible();
    expect(screen.queryByRole("button", { name: TAKE_OVER })).toBeNull();
  });

  it("shuts the button with the server's refusal as its reason, also to the eye", async () => {
    const refusal =
      "'eng' has open sync conflicts; resolve them first: MANIFEST.md";
    now = status({ refusal });
    serve();
    renderApp("/d/eng/settings");
    const region = await part();
    expect(button(TAKE_OVER)).toHaveAttribute("aria-disabled", "true");
    expect(button(TAKE_OVER)).toHaveAccessibleDescription(refusal);
    expect(within(region).getByRole("status")).toHaveTextContent(refusal);
    await userEvent.click(button(TAKE_OVER));
    expect(screen.queryByLabelText("Type eng to confirm")).toBeNull();
    expect(count("GET", PREVIEW)).toBe(0);
  });

  it("is shut on a read-only instance", async () => {
    serve({ me: { read_only: true } });
    renderApp("/d/eng/settings");
    await part();
    expect(button(TAKE_OVER)).toHaveAccessibleDescription(
      "This instance is read only, so nothing here can be changed.",
    );
  });

  it("says why the status could not be read", async () => {
    serve({
      routes: {
        [TAKEOVER]: () => {
          throw new ApiProblem(409, "conflict", "the disk is not mounted");
        },
      },
    });
    renderApp("/d/eng/settings");
    expect(await screen.findByText("the disk is not mounted")).toBeVisible();
  });
});

describe("the question before a takeover", () => {
  it("loads the preview only once it is opened, and not again on window focus", async () => {
    serve();
    renderApp("/d/eng/settings");
    await part();
    expect(count("GET", PREVIEW)).toBe(0);
    await arm();
    expect(count("GET", PREVIEW)).toBe(1);
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    // The plain status is asked again, so the event did arrive.
    await waitFor(() => {
      expect(count("GET", TAKEOVER)).toBe(2);
    });
    expect(count("GET", PREVIEW)).toBe(1);

    // A new question is checked again rather than answered from the last one.
    await userEvent.click(button("Keep"));
    expect(button(TAKE_OVER)).toHaveFocus();
    await arm();
    expect(count("GET", PREVIEW)).toBe(2);
  });

  it("says what a takeover by pull request does", async () => {
    serve();
    renderApp("/d/eng/settings");
    await arm();
    const region = await part();
    const row = (label: string) =>
      within(region).getByText(label, { selector: "dt" }).nextElementSibling;
    expect(row("Home now")).toHaveTextContent("https://old.example.com");
    expect(row("New home")).toHaveTextContent(
      "https://new.example.com (this server)",
    );
    expect(row("Backup")).toHaveTextContent(
      /^2026-12-2\d \d\d:\d\d - 48 files$/,
    );
    expect(row("Evolve")).toHaveTextContent("moves here too");
    expect(row("How")).toHaveTextContent(
      "opens a pull request; the restore starts after the merge",
    );
    expect(
      within(
        within(region).getByRole("list", { name: "Not in the backup" }),
      ).getByText("draft-plan.md"),
    ).toBeVisible();
    expect(
      within(
        within(region).getByRole("list", { name: "Different in the backup" }),
      ).getByText("roadmap.md"),
    ).toBeVisible();
    expect(
      within(region).getByRole("list", {
        name: "Too large to restore, stays on GitHub",
      }),
    ).toHaveTextContent("assets/demo.mp4 (12 MiB)");
    expect(region).toHaveTextContent(/If the old server still runs, stop it/);
  });

  it("says what stays: evolve elsewhere, a direct commit, a time nobody knows, no files", async () => {
    preview = () =>
      previewOf({
        evolve_moves: false,
        evolve_home: "https://third.example.com",
        backup_at: null,
        only_here: [],
        differs: [],
        too_large: [],
        direct: true,
      });
    serve();
    renderApp("/d/eng/settings");
    await arm();
    const region = await part();
    expect(region).toHaveTextContent("stays on https://third.example.com");
    expect(region).toHaveTextContent("time not known - 48 files");
    expect(region).toHaveTextContent("commits to the connected branch");
    expect(region).toHaveTextContent("No file here will be set aside.");
    expect(within(region).queryByRole("list")).toBeNull();
  });

  it("leaves the homes and the old server out of a restore", async () => {
    now = status({ mode: "restore" });
    preview = () =>
      previewOf({
        mode: "restore",
        home: "https://new.example.com",
        evolve_moves: false,
      });
    serve();
    renderApp("/d/eng/settings");
    await arm(RESTORE);
    const region = await part();
    expect(region).toHaveTextContent("also pages changed since then");
    expect(region).not.toHaveTextContent("Home now");
    expect(region).not.toHaveTextContent("Evolve");
    expect(region).not.toHaveTextContent("old server");
  });

  it("restores nothing while GitHub names another server as the home", async () => {
    now = status({ mode: "restore" });
    preview = () =>
      previewOf({ mode: "restore", home: "https://third.example.com" });
    serve();
    renderApp("/d/eng/settings");
    const region = await part();
    await userEvent.click(button(RESTORE));
    const says =
      "On GitHub, the home of this Reflection is https://third.example.com and not this server. Sync or share this domain first, so that both name the same home.";
    await waitFor(() => {
      expect(region).toHaveTextContent(says);
    });
    expect(region).not.toHaveTextContent("This will happen");
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    const confirm = button("Confirm restore");
    expect(confirm).toHaveAttribute("aria-disabled", "true");
    expect(confirm).toHaveAccessibleDescription(says);
    await userEvent.click(confirm);
    expect(count("POST", TAKEOVER)).toBe(0);
  });

  it("folds a long list of files behind its count, and keeps the question open while it is read", async () => {
    preview = () =>
      previewOf({
        only_here: Array.from({ length: 60 }, (_, i) => `page-${String(i)}.md`),
      });
    serve();
    renderApp("/d/eng/settings");
    await arm();
    const summary = screen.getByText("Not in the backup: 60 files");
    expect(screen.getByText("page-59.md")).not.toBeVisible();
    await userEvent.click(summary);
    expect(screen.getByText("page-59.md")).toBeVisible();
    expect(screen.getByLabelText("Type eng to confirm")).toBeVisible();
  });

  it("starts only with the check done and the exact name typed", async () => {
    let checked: (value: unknown) => void = () => {};
    preview = () =>
      new Promise((resolve) => {
        checked = resolve;
      });
    serve({
      routes: {
        [TAKEOVER]: answer(status({ step: "changing_home", can_cancel: true })),
      },
    });
    renderApp("/d/eng/settings");
    await part();
    await userEvent.click(button(TAKE_OVER));
    const field = screen.getByLabelText("Type eng to confirm");
    expect(field).toHaveFocus();
    await userEvent.type(field, "eng");
    const confirm = button("Confirm takeover");
    expect(confirm).toHaveAttribute("aria-disabled", "true");
    expect(confirm).toHaveAccessibleDescription(
      "The backup is still being checked.",
    );
    await userEvent.click(confirm);
    expect(count("POST", TAKEOVER)).toBe(0);

    await act(async () => {
      checked(previewOf());
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(confirm).toHaveAttribute("aria-disabled", "false");
    });
    await userEvent.clear(field);
    await userEvent.type(field, "Eng");
    await userEvent.click(confirm);
    expect(count("POST", TAKEOVER)).toBe(0);
    await userEvent.clear(field);
    await userEvent.type(field, "eng");
    await userEvent.click(confirm);
    expect(count("POST", TAKEOVER)).toBe(1);
  });

  it("shows the server's sentence when the preview fails, and checks again on request", async () => {
    const sentence =
      "GitHub holds no backup of the Reflection of 'eng', so there is nothing to restore";
    preview = () => {
      throw new ApiProblem(500, "internal error", sentence);
    };
    serve();
    renderApp("/d/eng/settings");
    await part();
    await userEvent.click(button(TAKE_OVER));
    expect(await screen.findByRole("alert")).toHaveTextContent(sentence);
    expect(count("GET", PREVIEW)).toBe(1);
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    expect(button("Confirm takeover")).toHaveAttribute("aria-disabled", "true");
    preview = () => previewOf();
    await userEvent.click(button("Check again"));
    expect(
      await screen.findByText("The backup is checked. This will happen:"),
    ).toHaveFocus();
    expect(button("Confirm takeover")).toHaveAttribute(
      "aria-disabled",
      "false",
    );
  });
});

describe("the caption below the button", () => {
  it("is there while the question is closed, not under the preview", async () => {
    serve();
    renderApp("/d/eng/settings");
    const caption = /^Makes this server the home of the Reflection/;
    await part();
    expect(await screen.findByText(caption)).toBeVisible();
    await arm();
    expect(screen.queryByText(caption)).toBeNull();
    await userEvent.click(button("Keep"));
    expect(screen.getByText(caption)).toBeVisible();
  });
});

describe("an open question whose answer changes", () => {
  /** What a change event or a window focus does: the status is read again. */
  function look() {
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
  }

  it("closes when the action behind it becomes another one", async () => {
    serve();
    renderApp("/d/eng/settings");
    await arm();
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    now = status({ mode: "restore" });
    look();
    await screen.findByRole("button", { name: RESTORE });
    expect(screen.queryByLabelText("Type eng to confirm")).toBeNull();
    expect(screen.queryByRole("button", { name: /^Confirm/ })).toBeNull();
    expect(button(RESTORE)).toHaveFocus();

    // The new question is checked for itself, with an empty field.
    preview = () => previewOf({ mode: "restore" });
    await arm(RESTORE);
    expect(count("GET", PREVIEW)).toBe(2);
    expect(screen.getByLabelText("Type eng to confirm")).toHaveValue("");
  });

  it("does not offer a confirm under the preview of another action", async () => {
    serve();
    renderApp("/d/eng/settings");
    await part();
    // The home moved, and only the preview knows it.
    preview = () => {
      now = status({ mode: "restore" });
      return previewOf({ mode: "restore" });
    };
    await userEvent.click(button(TAKE_OVER));
    await screen.findByRole("button", { name: RESTORE });
    expect(screen.queryByRole("button", { name: /^Confirm/ })).toBeNull();
    expect(count("POST", TAKEOVER)).toBe(0);
  });
});

describe("a start", () => {
  it("says that it works, cannot be pressed twice, and hands the focus to the step", async () => {
    let started: (value: unknown) => void = () => {};
    serve({
      routes: {
        [TAKEOVER]: (path, init) => {
          if (path === PREVIEW) {
            return preview();
          }
          return init?.method === "POST"
            ? new Promise((resolve) => {
                started = resolve;
              })
            : now;
        },
      },
    });
    renderApp("/d/eng/settings");
    await arm();
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    await userEvent.keyboard("{Tab}{Enter}");
    const working = button(`${TAKE_OVER} (working...)`);
    expect(working).toHaveAttribute("aria-disabled", "true");
    expect(await part()).toHaveTextContent(
      /checks the backup before it starts/,
    );
    await userEvent.click(working);
    expect(screen.queryByLabelText("Type eng to confirm")).toBeNull();
    expect(count("POST", TAKEOVER)).toBe(1);

    now = status({ step: "changing_home", can_cancel: true });
    await act(async () => {
      started(now);
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(step()).toHaveFocus();
    });
    expect(within(step()).getByRole("status")).toHaveTextContent(
      "Changing the home",
    );
    expect(screen.queryByRole("button", { name: /Take over/ })).toBeNull();
  });

  it("shows a refused start beside its button, once, without a second try", async () => {
    const sentence =
      "this server has no public address other servers know it by";
    serve({
      routes: {
        [TAKEOVER]: refusing(
          "POST",
          new ApiProblem(500, "internal error", sentence),
        ),
      },
    });
    renderApp("/d/eng/settings");
    await arm();
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    await userEvent.click(button("Confirm takeover"));
    expect(await screen.findByRole("alert")).toHaveTextContent(sentence);
    expect(count("POST", TAKEOVER)).toBe(1);
    expect(button(TAKE_OVER)).toHaveAccessibleDescription(sentence);
    expect(button(TAKE_OVER)).toHaveFocus();
    // Asking again takes the old failure away.
    await arm();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it.each([
    [TAKE_OVER, "Confirm takeover", "take_over", "https://old.example.com"],
    [TAKE_OVER, "Confirm takeover", "take_over", null],
    [RESTORE, "Confirm restore", "restore", "https://new.example.com"],
  ])(
    "sends what the preview said: %s, %s, %s from %s",
    async (label, press, mode, home) => {
      now = status({ mode });
      preview = () => previewOf({ mode, home });
      serve({ routes: { [TAKEOVER]: answer(WAITING) } });
      renderApp("/d/eng/settings");
      await arm(label);
      await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
      await userEvent.click(button(press));
      await waitFor(() => {
        expect(count("POST", TAKEOVER)).toBe(1);
      });
      const sent = apiMock.mock.calls.find(
        ([, init]) => init?.method === "POST",
      );
      expect(JSON.parse(sent?.[1]?.body as string)).toEqual({ mode, home });
    },
  );

  it("is not kept for later while the browser is offline", async () => {
    const lost = new ApiProblem(0, "network error", "No network.");
    serve({ routes: { [TAKEOVER]: refusing("POST", lost) } });
    renderApp("/d/eng/settings");
    await arm();
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    try {
      act(() => {
        onlineManager.setOnline(false);
      });
      await userEvent.click(button("Confirm takeover"));
      expect(await screen.findByRole("alert")).toHaveTextContent(
        /answer of the server did not arrive/,
      );
      expect(count("POST", TAKEOVER)).toBe(1);
    } finally {
      act(() => {
        onlineManager.setOnline(true);
      });
    }
    expect(count("POST", TAKEOVER)).toBe(1);
  });
});

describe("the steps", () => {
  it("links the pull request while it waits, and cancels", async () => {
    now = WAITING;
    serve({ routes: { [TAKEOVER]: answer(status({ step: "declined" })) } });
    renderApp("/d/eng/settings");
    await part();
    expect(within(step()).getByRole("status")).toHaveTextContent(
      "Waiting for the merge",
    );
    expect(
      within(step()).getByRole("link", { name: "Pull request #7" }),
    ).toHaveAttribute("href", "https://github.com/acme/kb/pull/7");
    expect(screen.queryByRole("button", { name: TAKE_OVER })).toBeNull();
    await userEvent.click(button("Cancel"));
    expect(count("DELETE", TAKEOVER)).toBe(1);
    expect(await screen.findByText(/Nothing was replaced/)).toBeVisible();
    expect(step()).toHaveFocus();
    expect(button(TAKE_OVER)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  });

  it("offers no cancel where the server has nothing to cancel", async () => {
    now = status({
      step: "changing_home",
      last_error: "MANIFEST.md of 'eng' has a sync conflict",
    });
    serve();
    renderApp("/d/eng/settings");
    await part();
    expect(step()).toHaveTextContent(
      "MANIFEST.md of 'eng' has a sync conflict",
    );
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  });

  it("ties a refused cancel to its button", async () => {
    const sentence = "GitHub cannot say right now; try again later";
    now = WAITING;
    serve({
      routes: {
        [TAKEOVER]: refusing(
          "DELETE",
          new ApiProblem(409, "conflict", sentence),
        ),
      },
    });
    renderApp("/d/eng/settings");
    await part();
    await userEvent.click(button("Cancel"));
    expect(await screen.findByRole("alert")).toHaveTextContent(sentence);
    expect(button("Cancel")).toHaveAccessibleDescription(sentence);

    // Once the takeover is over, the old failure says nothing any more.
    now = DONE;
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await screen.findByText("Files restored");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it.each([
    ["the next step", status({ step: "restoring", mode: "restore" })],
    ["the same step", { ...WAITING, can_cancel: false }],
  ])(
    "hands the focus to the step when a refused cancel is gone with %s",
    async (_what, landed) => {
      now = WAITING;
      serve({
        routes: {
          [TAKEOVER]: (_path, init) => {
            if (init?.method === "DELETE") {
              now = landed;
              throw new ApiProblem(409, "conflict", "it is merged already");
            }
            // The refusal is on screen before the status tells why.
            return now === landed
              ? new Promise((resolve) => {
                  setTimeout(() => {
                    resolve(landed);
                  }, 30);
                })
              : now;
          },
        },
      });
      renderApp("/d/eng/settings");
      await part();
      await userEvent.click(button("Cancel"));
      await waitFor(() => {
        expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
      });
      expect(step()).toHaveFocus();
    },
  );

  it("leaves the focus alone when a step moves long after a refused press", async () => {
    now = WAITING;
    serve({
      routes: {
        [TAKEOVER]: refusing(
          "DELETE",
          new ApiProblem(409, "conflict", "try again later"),
        ),
      },
    });
    renderApp("/d/eng/settings");
    await part();
    await userEvent.click(button("Cancel"));
    await screen.findByRole("alert");
    await waitFor(() => {
      expect(count("GET", TAKEOVER)).toBe(2);
    });
    await act(async () => {
      await Promise.resolve();
    });
    now = DONE;
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await screen.findByText("Files restored");
    expect(step()).not.toHaveFocus();
  });

  it("leaves the focus alone when a step changes by itself", async () => {
    now = WAITING;
    serve();
    renderApp("/d/eng/settings");
    await part();
    button("Cancel").focus();
    await userEvent.click(document.body);
    expect(document.body).toHaveFocus();
    now = DONE;
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await screen.findByText("Files restored");
    expect(document.body).toHaveFocus();
  });

  it("names the reason and the next try of a step that failed", async () => {
    now = status({
      step: "restoring",
      mode: "restore",
      last_error: "could not reach GitHub",
      next_try: "2026-12-21T12:05:00Z",
    });
    serve();
    renderApp("/d/eng/settings");
    await part();
    expect(within(step()).getByRole("status")).toHaveTextContent(
      "Not done yet. Reason: could not reach GitHub",
    );
    expect(step()).toHaveTextContent(/Next try: 2026-12-2\d \d\d:\d\d/);
  });

  it("says why a takeover ended, and that a record cannot be read, and offers a new start", async () => {
    now = status({ step: "declined", last_error: "another home is named" });
    serve();
    const first = renderApp("/d/eng/settings");
    await part();
    expect(step()).toHaveTextContent("Reason: another home is named");
    expect(step()).not.toHaveTextContent("Not done yet");
    expect(button(TAKE_OVER)).toBeVisible();
    first.unmount();

    now = status({ step: null, last_error: "the record cannot be read" });
    renderApp("/d/eng/settings");
    await part();
    expect(step()).toHaveTextContent("Reason: the record cannot be read");
    expect(button(TAKE_OVER)).toBeVisible();
  });

  it("asks to choose only where the choices are", async () => {
    now = HELD;
    serve();
    const first = renderApp("/d/eng/settings");
    await part();
    expect(step()).toHaveTextContent("Choose which one to keep.");
    first.unmount();

    now = { ...HELD, mode: "take_over" };
    renderApp("/d/eng/settings");
    await part();
    expect(step()).toHaveTextContent("Backup on hold");
    expect(step()).not.toHaveTextContent("Choose");
    expect(button(TAKE_OVER)).toBeVisible();
  });

  it("says nothing of a finished takeover that a later home makes false", async () => {
    now = { ...DONE, mode: "take_over" };
    serve();
    renderApp("/d/eng/settings");
    await part();
    expect(within(step()).getByRole("status")).toHaveTextContent(
      "The last takeover or restore is finished.",
    );
    expect(button(TAKE_OVER)).toBeVisible();
  });

  it("names both halves of a change of the home", async () => {
    now = status({ step: "changing_home" });
    serve();
    renderApp("/d/eng/settings");
    await part();
    expect(within(step()).getByRole("status")).toHaveTextContent(
      "The change must be on GitHub and on this server before the restore starts.",
    );
  });

  it("shows files, time and the old folder once it is done", async () => {
    now = DONE;
    serve();
    renderApp("/d/eng/settings");
    await part();
    const fact = (label: string) =>
      within(step()).getByText(label, { selector: "dt" }).nextElementSibling;
    expect(fact("Files restored")).toHaveTextContent("48");
    expect(fact("Finished")).toHaveTextContent(/^2026-12-2\d \d\d:\d\d$/);
    expect(fact("Old folder on the server")).toHaveTextContent(
      "/data/origins/eng/reflections-set-aside/2026-12-21",
    );
    expect(button(RESTORE)).toBeVisible();
  });

  it("does not split a path for who copies it", async () => {
    now = DONE;
    serve();
    renderApp("/d/eng/settings");
    await part();
    const path = screen.getByText(
      (_, element) =>
        element?.tagName === "DD" &&
        element.textContent ===
          "/data/origins/eng/reflections-set-aside/2026-12-21",
    );
    expect(path.querySelectorAll("wbr").length).toBeGreaterThan(3);
  });

  it("keeps showing one that runs while the Reflection is switched off", async () => {
    now = {
      ...WAITING,
      mode: null,
      last_error: "the Reflection is switched off",
    };
    serve();
    renderApp("/d/eng/settings");
    await part();
    expect(step()).toHaveTextContent("the Reflection is switched off");
    expect(button("Cancel")).toBeVisible();
  });

  it.each([
    ["Restore again", "restore_again", "Restoring", /set aside, not deleted/],
    [
      "Keep this server's copy",
      "keep_here",
      "Done",
      /removes every page there that this server does not have/,
    ],
  ])("settles a held backup with %s", async (label, choice, chip, does) => {
    now = HELD;
    const next =
      choice === "keep_here"
        ? status({ step: "done", mode: "restore" })
        : status({ step: "restoring", mode: "restore" });
    serve({
      routes: {
        [RESOLVE]: () => {
          now = next;
          return now;
        },
      },
    });
    renderApp("/d/eng/settings");
    await part();
    expect(within(step()).getByRole("status")).toHaveTextContent(
      "Backup on hold",
    );
    // One restore is enough: the choice is it.
    expect(screen.queryByRole("button", { name: RESTORE })).toBeNull();
    expect(button(label)).toHaveAccessibleDescription(does);
    await userEvent.click(button(label));
    if (choice === "keep_here") {
      await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
      await userEvent.click(button("Confirm replacing the backup"));
    }
    await waitFor(() => {
      expect(within(step()).getAllByRole("status")[0]).toHaveTextContent(chip);
    });
    const sent = apiMock.mock.calls.find(([path]) => path === RESOLVE);
    expect(sent?.[1]).toEqual({
      method: "POST",
      body: JSON.stringify({ choice }),
    });
    expect(step()).toHaveFocus();
  });

  it("asks before this server's copy replaces the backup", async () => {
    now = HELD;
    serve({ routes: { [RESOLVE]: () => status({ step: "done" }) } });
    renderApp("/d/eng/settings");
    await part();
    const keep = button("Keep this server's copy");
    await userEvent.click(keep);
    expect(count("POST", RESOLVE)).toBe(0);
    expect(step()).toHaveTextContent(
      "The next backup removes every page from the backup on GitHub that is not here. If this server has no pages, it removes all of them.",
    );
    expect(screen.getByLabelText("Type eng to confirm")).toHaveFocus();
    const confirm = button("Confirm replacing the backup");
    expect(confirm).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(confirm);
    expect(count("POST", RESOLVE)).toBe(0);

    await userEvent.click(button("Cancel"));
    expect(screen.queryByLabelText("Type eng to confirm")).toBeNull();
    expect(keep).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await userEvent.keyboard("{Escape}");
    expect(keep).toHaveFocus();
    expect(keep).toHaveAttribute("aria-expanded", "false");
    expect(count("POST", RESOLVE)).toBe(0);
  });

  it("does not ask again by itself after the server refused the choice", async () => {
    now = HELD;
    serve({
      routes: {
        [RESOLVE]: () => {
          throw new ApiProblem(409, "t", "GitHub does not answer", {}, true);
        },
      },
    });
    renderApp("/d/eng/settings");
    await part();
    const keep = button("Keep this server's copy");
    await userEvent.click(keep);
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    await userEvent.click(button("Confirm replacing the backup"));
    await waitFor(() => {
      expect(keep).toHaveAccessibleDescription(/GitHub does not answer/);
    });
    expect(keep).toHaveFocus();
    expect(screen.queryByLabelText("Type eng to confirm")).toBeNull();
  });

  it("shuts both choices while the server refuses them", async () => {
    now = { ...HELD, refusal: "the old folder is being put back" };
    serve();
    renderApp("/d/eng/settings");
    await part();
    for (const label of ["Restore again", "Keep this server's copy"]) {
      expect(button(label)).toHaveAttribute("aria-disabled", "true");
      expect(button(label)).toHaveAccessibleDescription(
        /the old folder is being put back/,
      );
      await userEvent.click(button(label));
    }
    expect(count("POST", RESOLVE)).toBe(0);
  });
});

describe("following a takeover", () => {
  /** Mount with the clock held, so the polls are counted rather than awaited. */
  async function mounted() {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    serve({
      routes: {
        "/domains/eng/reflection": () => ({ domain: "eng", state: "on" }),
      },
    });
    const view = renderApp("/d/eng/settings");
    await part();
    return view;
  }
  async function pass(ms: number) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ms);
    });
  }

  it("polls while the server works, slower while a person has to merge, and stops when it is done", async () => {
    now = status({ step: "changing_home" });
    await mounted();
    let before = count("GET", TAKEOVER);
    await pass(6_100);
    expect(count("GET", TAKEOVER) - before).toBeGreaterThanOrEqual(2);

    now = WAITING;
    await pass(2_100);
    expect(step()).toHaveTextContent("Waiting for the merge");
    before = count("GET", TAKEOVER);
    await pass(10_000);
    expect(count("GET", TAKEOVER)).toBe(before);
    now = status({ step: "restoring", mode: "restore" });
    await pass(6_000);
    expect(step()).toHaveTextContent("Restoring");

    const manifests = count("GET", "/domains/eng/manifest");
    const states = count("GET", "/domains/eng/reflection");
    now = DONE;
    await pass(2_100);
    expect(step()).toHaveTextContent("Files restored");
    // The new home is in the MANIFEST and in the Reflection's own state.
    await pass(100);
    expect(count("GET", "/domains/eng/manifest")).toBeGreaterThan(manifests);
    expect(count("GET", "/domains/eng/reflection")).toBeGreaterThan(states);
    before = count("GET", TAKEOVER);
    await pass(60_000);
    expect(count("GET", TAKEOVER)).toBe(before);
    expect(count("GET", PREVIEW)).toBe(0);
  });

  it.each(["none", "declined", "backup_held", null])(
    "does not poll at %s",
    async (settled) => {
      now = status({ step: settled });
      await mounted();
      const before = count("GET", TAKEOVER);
      await pass(60_000);
      expect(count("GET", TAKEOVER)).toBe(before);
    },
  );

  it("keeps the last step through an answer that failed, and goes on asking", async () => {
    now = status({ step: "restoring", mode: "restore" });
    await mounted();
    let down = true;
    const working = apiMock.getMockImplementation();
    apiMock.mockImplementation((path, init) =>
      down && path === TAKEOVER
        ? Promise.reject(new ApiProblem(503, "busy", "the server restarts"))
        : (working?.(path, init) as Promise<never>),
    );
    // The poll and its one retry.
    await pass(3_500);
    expect(step()).toHaveTextContent("Restoring");
    expect(screen.getByText("the server restarts")).toBeVisible();
    down = false;
    now = DONE;
    await pass(4_000);
    expect(step()).toHaveTextContent("Files restored");
    expect(screen.queryByText("the server restarts")).toBeNull();
  });

  /** Pressing with the clock held. */
  const user = () =>
    userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });

  /** Fail every POST the way `problem` says; the status still answers. */
  function losing(problem: ApiProblem) {
    const answers = apiMock.getMockImplementation();
    apiMock.mockImplementation((path, init) =>
      init?.method === "POST"
        ? Promise.reject(problem)
        : (answers?.(path, init) as Promise<never>),
    );
  }

  const LOST = new ApiProblem(
    0,
    "network error",
    "Could not reach the server.",
  );
  const PROXY = new ApiProblem(
    504,
    "The server answered 504",
    "A proxy.",
    {},
    false,
  );
  const UNKNOWN = /answer of the server did not arrive/;

  async function startLost(problem: ApiProblem, label = TAKE_OVER) {
    losing(problem);
    const press = user();
    await press.click(button(label));
    await screen.findByText("The backup is checked. This will happen:");
    await press.type(screen.getByLabelText("Type eng to confirm"), "eng");
    await press.click(screen.getByRole("button", { name: /^Confirm/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent(UNKNOWN);
  }

  it.each([
    ["a lost connection", LOST],
    ["a proxy that stopped waiting", PROXY],
    [
      "a proxy that found no server",
      new ApiProblem(503, "The server answered 503", "A proxy.", {}, false),
    ],
    [
      "a proxy that answers in JSON",
      new ApiProblem(504, "timeout", "upstream timed out"),
    ],
  ])(
    "finds a start that took effect behind %s, and forgets the failure for good",
    async (_what, problem) => {
      await mounted();
      await startLost(problem);
      // The server still checks the backup: the status says nothing yet.
      await pass(30_000);
      expect(screen.getByRole("alert")).toHaveTextContent(UNKNOWN);

      now = status({ step: "restoring", mode: "restore" });
      await pass(6_000);
      expect(step()).toHaveTextContent("Restoring");
      expect(screen.queryByRole("alert")).toBeNull();
      now = DONE;
      await pass(3_000);
      expect(button(RESTORE)).toHaveAccessibleDescription("");
      expect(screen.queryByRole("alert")).toBeNull();
    },
  );

  it("does not bring a failure back when the step it was pressed at comes again", async () => {
    now = DONE;
    preview = () => previewOf({ mode: "restore" });
    await mounted();
    await startLost(LOST, RESTORE);
    now = status({ step: "restoring", mode: "restore" });
    await pass(6_000);
    now = DONE;
    await pass(3_000);
    expect(step()).toHaveTextContent("Files restored");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("notices a restore that began and ended between two looks", async () => {
    now = DONE;
    preview = () => previewOf({ mode: "restore" });
    await mounted();
    await startLost(LOST, RESTORE);
    const manifests = count("GET", "/domains/eng/manifest");
    now = { ...DONE, finished_at: "2026-12-21T15:00:00Z" };
    await pass(6_000);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(count("GET", "/domains/eng/manifest")).toBeGreaterThan(manifests);
  });

  it("finds a choice that took effect although its answer was lost", async () => {
    now = HELD;
    await mounted();
    losing(LOST);
    await user().click(button("Restore again"));
    expect(await screen.findByRole("alert")).toHaveTextContent(UNKNOWN);
    now = status({ step: "restoring", mode: "restore" });
    await pass(6_000);
    expect(step()).toHaveTextContent("Restoring");
    expect(screen.queryByRole("alert")).toBeNull();
    now = DONE;
    await pass(3_000);
    expect(step()).toHaveTextContent("Files restored");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("goes on looking while the question is open again", async () => {
    await mounted();
    await startLost(LOST);
    await user().click(button(TAKE_OVER));
    await screen.findByText("The backup is checked. This will happen:");
    expect(screen.getByRole("alert")).toHaveTextContent(UNKNOWN);
    now = status({ step: "restoring", mode: "restore" });
    await pass(6_000);
    expect(step()).toHaveTextContent("Restoring");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("does not say that nothing changed when the server could not be asked", async () => {
    await mounted();
    await startLost(LOST);
    apiMock.mockImplementation(() => Promise.reject(LOST));
    await pass(11 * 60_000);
    const said = screen
      .getAllByRole("alert")
      .map((alert) => alert.textContent)
      .join(" ");
    expect(said).toContain("could not be asked");
    expect(said).not.toContain("nothing has changed");

    serve({ routes: { "/domains/eng/reflection": () => ({ state: "on" }) } });
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await pass(100);
    expect(screen.getByRole("alert")).toHaveTextContent("nothing has changed");
  });

  it.each([
    ["the reader went on while the page looked", true],
    ["the page gave up looking", false],
  ])("leaves the focus alone after %s", async (_what, moves) => {
    await mounted();
    await startLost(LOST);
    if (moves) {
      await user().click(document.body);
      expect(document.body).toHaveFocus();
    } else {
      await pass(11 * 60_000);
    }
    now = status({ step: "restoring", mode: "restore" });
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await pass(6_000);
    expect(step()).toHaveTextContent("Restoring");
    expect(step()).not.toHaveFocus();
  });

  it("hands the focus to the step a lost start led to", async () => {
    await mounted();
    await startLost(LOST);
    expect(button(TAKE_OVER)).toHaveFocus();
    now = status({ step: "restoring", mode: "restore" });
    await pass(6_000);
    expect(step()).toHaveFocus();
  });

  it("stops looking after a while and says so", async () => {
    await mounted();
    await startLost(LOST);
    await pass(11 * 60_000);
    expect(screen.getByRole("alert")).toHaveTextContent(
      "nothing has changed since then",
    );
    const before = count("GET", TAKEOVER);
    await pass(60_000);
    expect(count("GET", TAKEOVER)).toBe(before);
  });

  it("does not look for a start the server refused", async () => {
    await mounted();
    losing(new ApiProblem(409, "conflict", "open sync conflicts"));
    const press = user();
    await press.click(button(TAKE_OVER));
    await screen.findByText("The backup is checked. This will happen:");
    await press.type(screen.getByLabelText("Type eng to confirm"), "eng");
    await press.click(button("Confirm takeover"));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "open sync conflicts",
    );
    await pass(100);
    const before = count("GET", TAKEOVER);
    await pass(60_000);
    expect(count("GET", TAKEOVER)).toBe(before);
  });

  it("opens the choices by itself once the old folder is back", async () => {
    now = { ...HELD, refusal: "the old folder is being put back" };
    await mounted();
    expect(button("Restore again")).toHaveAttribute("aria-disabled", "true");
    now = HELD;
    await pass(6_000);
    expect(button("Restore again")).toHaveAttribute("aria-disabled", "false");
    const before = count("GET", TAKEOVER);
    await pass(60_000);
    expect(count("GET", TAKEOVER)).toBe(before);
  });

  it("stops when the card goes away", async () => {
    now = status({ step: "restoring", mode: "restore" });
    const view = await mounted();
    view.unmount();
    const before = count("GET", TAKEOVER);
    await pass(30_000);
    expect(count("GET", TAKEOVER)).toBe(before);
  });
});
