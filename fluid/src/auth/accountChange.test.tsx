/**
 * One tab, two people: what the first one read is gone before anything is
 * drawn for the second one, whichever way the second one came in. The same
 * person who signs in again keeps everything.
 */

import type { QueryClient } from "@tanstack/react-query";
import { focusManager } from "@tanstack/react-query";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useLayoutEffect } from "react";
import type { NavigateFunction } from "react-router";
import {
  BrowserRouter,
  MemoryRouter,
  useLocation,
  useNavigate,
} from "react-router";
import { beforeEach, describe, expect, it, vi } from "vitest";

import App from "../App";
import { ApiProblem, api, setCsrfToken } from "../api/client";
import type { HeldJoin } from "../api/draftLinks";
import { heldJoin, rememberJoin } from "../api/draftLinks";
import type { Answer } from "../test/harness";
import {
  answersFor,
  domainsResponse,
  heldAnswer,
  meResponse,
  userFixture,
} from "../test/harness";
import {
  clearUploadNotices,
  reportOrphanUpload,
  uploadNotices,
} from "../uploadNotices";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

/** Every query client the app made, to look into its caches. */
const clients: QueryClient[] = [];
vi.mock("../query/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../query/client")>();
  return {
    ...actual,
    createQueryClient: () => {
      const client = actual.createQueryClient();
      clients.push(client);
      return client;
    },
  };
});

const apiMock = vi.mocked(api);

/** Who the server says is here: an account, the anonymous viewer, nobody. */
type Who = "ada" | "bob" | "anonymous" | null;
let who: Who = "ada";
let needsSetup = false;
/** What the server answers for the list of domains, each account its own. */
let domains: Answer = () => undefined;

const ADAS = "adas-secret-domain";

function listOf(name: string) {
  const answer = domainsResponse();
  return {
    ...answer,
    domains: answer.domains.map((row) => ({ ...row, name })),
  };
}

const EVERY: Record<string, Answer> = {
  "/auth/me": () =>
    who === "anonymous"
      ? meResponse({ anonymous: true })
      : who === null
        ? meResponse({ needs_setup: needsSetup })
        : meResponse({
            user: userFixture({ name: who, display: who }),
            csrf: `csrf-${who}`,
          }),
  "/auth/login": (_path, init) => {
    who = (JSON.parse(init?.body as string) as { name: "ada" | "bob" }).name;
    return { csrf: `csrf-${who}`, user: userFixture({ name: who }) };
  },
  "/auth/setup": () => {
    who = "bob";
    return { csrf: "csrf-bob", user: userFixture({ name: "bob" }) };
  },
  "/auth/logout": () => {
    who = null;
    return { ok: true };
  },
  "/auth/providers": () => ({
    local: true,
    oidc: { enabled: true, name: "Contoso" },
  }),
  "/invites/confirm": () => ({
    inviter: "olga",
    inviter_display: "Olga",
    domain: "team",
    level: "editor",
    role: "none",
    expires_at: "2026-11-30T12:00:00Z",
    sign_in: "local",
    local_allowed: true,
  }),
  "/invites/redeem": () => {
    who = "bob";
    return {
      outcome: "redeemed",
      created: true,
      domain: "team",
      level: "editor",
      csrf: "csrf-bob",
      user: userFixture({ name: "bob" }),
    };
  },
  "/domains": (path, init) => domains(path, init),
};

let go: NavigateFunction = () => undefined;
let address = "";

function Address() {
  const { pathname, search } = useLocation();
  const navigate = useNavigate();
  useLayoutEffect(() => {
    go = navigate;
    address = `${pathname}${search}`;
  });
  return null;
}

function mount(entry: string) {
  return render(
    <MemoryRouter initialEntries={[entry]}>
      <App />
      <Address />
    </MemoryRouter>,
  );
}

/** What the window does when it gets the focus: it reads everything again. */
function readAgain() {
  act(() => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    focusManager.setFocused(undefined);
  });
}

/** What the app keeps of its mutations, as text. */
function mutations(): string {
  const all = clients.at(-1)?.getMutationCache().getAll() ?? [];
  return JSON.stringify(
    all.map((one) => [one.state.variables, one.state.data]),
  );
}

/** Both caches of the app as text, the names of the queries among it. */
function cached(): string {
  const all = clients.at(-1)?.getQueryCache().getAll() ?? [];
  const queries = all.map((one) => [one.queryKey, one.state.data]);
  return JSON.stringify(queries) + mutations();
}

/** Every text that was ever on the page from now on. */
function watchPage(): () => string {
  let seen = document.body.textContent;
  const observer = new MutationObserver(() => {
    seen += `\n${document.body.textContent}`;
  });
  observer.observe(document.body, {
    subtree: true,
    childList: true,
    characterData: true,
  });
  return () => {
    observer.disconnect();
    return seen;
  };
}

/** Ada on a search, whose session then ends. */
async function adaGoes() {
  mount("/search?q=plan");
  await waitFor(() => {
    expect(document.body.textContent).toContain(ADAS);
  });
  who = null;
  readAgain();
  await screen.findByLabelText("Name");
  expect(document.body.textContent).not.toContain(ADAS);
}

async function signIn(name: string) {
  await userEvent.type(await screen.findByLabelText("Name"), name);
  await userEvent.type(screen.getByLabelText("Password"), "a long password");
  await userEvent.click(screen.getByRole("button", { name: "Log in" }));
}

beforeEach(() => {
  who = "ada";
  needsSetup = false;
  domains = () => {
    if (who === null) throw new ApiProblem(401, "unauthorized", "log in first");
    return listOf(who === "ada" ? ADAS : "for-everybody");
  };
  sessionStorage.clear();
  localStorage.clear();
  clearUploadNotices();
  vi.mocked(setCsrfToken).mockReset();
  apiMock.mockReset();
  apiMock.mockImplementation(answersFor(EVERY));
});

describe("another person in the same tab", () => {
  it("signs in and finds nothing of the earlier one, on the home screen", async () => {
    await adaGoes();
    const seen = watchPage();
    await signIn("bob");
    expect(await screen.findByRole("heading", { name: "Home" })).toBeVisible();
    await waitFor(() => {
      expect(document.body.textContent).toContain("for-everybody");
    });
    expect(address).toBe("/");
    expect(seen()).not.toContain(ADAS);
    expect(cached()).not.toContain(ADAS);
    expect(cached()).not.toContain('csrf-bob","user":{"name":"ada');
  });

  it("makes the first account and finds nothing of the earlier one", async () => {
    needsSetup = true;
    await adaGoes();
    const seen = watchPage();
    await userEvent.type(await screen.findByLabelText("Name"), "bob");
    await userEvent.type(screen.getByLabelText("Password"), "a long password");
    await userEvent.type(
      screen.getByLabelText("Confirm password"),
      "a long password",
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Create admin account" }),
    );
    expect(await screen.findByRole("heading", { name: "Home" })).toBeVisible();
    expect(address).toBe("/");
    expect(seen()).not.toContain(ADAS);
    expect(cached()).not.toContain(ADAS);
  });

  it("takes an invite and finds nothing of the earlier one", async () => {
    await adaGoes();
    act(() => {
      void go("/invite#cin_token");
    });
    const seen = watchPage();
    await userEvent.type(
      await screen.findByLabelText("Choose a login name"),
      "bob",
    );
    await userEvent.type(
      screen.getByLabelText("Choose a password"),
      "a long password",
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Create account and join" }),
    );
    // The page of the invite itself stays, with what it says.
    expect(await screen.findByRole("status")).toHaveTextContent(
      "You joined team as editor.",
    );
    await waitFor(() => {
      expect(cached()).not.toContain(ADAS);
    });
    expect(cached()).not.toContain('csrf-bob","domain');
    expect(screen.getByRole("status")).toHaveTextContent(
      "You joined team as editor.",
    );
    expect(seen()).not.toContain(ADAS);
  });

  it("signs in on the page of an invite, which asks for nothing twice", async () => {
    await adaGoes();
    act(() => {
      void go("/invite#cin_token");
    });
    await userEvent.type(await screen.findByLabelText("Name"), "bob");
    await userEvent.type(screen.getByLabelText("Password"), "a long password");
    await userEvent.click(
      screen.getByRole("button", { name: "Sign in and join" }),
    );
    expect(await screen.findByRole("status")).toHaveTextContent("You joined");
    expect(
      apiMock.mock.calls.filter(([path]) => path === "/invites/confirm"),
    ).toHaveLength(1);
    expect(cached()).not.toContain(ADAS);
  });

  it("signs in from another tab, and this one leaves the open page", async () => {
    mount("/search?q=plan");
    await waitFor(() => {
      expect(document.body.textContent).toContain(ADAS);
    });
    who = "bob";
    readAgain();
    expect(await screen.findByRole("heading", { name: "Home" })).toBeVisible();
    expect(address).toBe("/");
    expect(document.body.textContent).not.toContain(ADAS);
    expect(cached()).not.toContain(ADAS);
    // From here on every page is this person's own.
    act(() => {
      void go("/search?q=mine");
    });
    expect(
      await screen.findByRole("heading", { name: /search/i }),
    ).toBeTruthy();
    expect(address).toBe("/search?q=mine");
  });

  it("is the anonymous viewer after a session that ended", async () => {
    mount("/");
    await waitFor(() => {
      expect(document.body.textContent).toContain(ADAS);
    });
    const slow = heldAnswer();
    domains = async () => {
      await slow.answer;
      return listOf("for-everybody");
    };
    who = "anonymous";
    readAgain();
    await screen.findByRole("button", { name: /Viewing anonymously/ });
    expect(document.body.textContent).not.toContain(ADAS);
    slow.release();
    await waitFor(() => {
      expect(document.body.textContent).toContain("for-everybody");
    });
    expect(cached()).not.toContain(ADAS);
  });

  it("does not get an answer that was asked for by the earlier one", async () => {
    const late = heldAnswer();
    domains = async () => {
      if (who !== "ada") return listOf("for-everybody");
      await late.answer;
      return listOf(ADAS);
    };
    mount("/");
    await screen.findByRole("button", { name: "ada" });
    who = "bob";
    readAgain();
    await waitFor(() => {
      expect(document.body.textContent).toContain("for-everybody");
    });
    const seen = watchPage();
    late.release();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(seen()).not.toContain(ADAS);
    expect(cached()).not.toContain(ADAS);
  });

  it("reads an error and never the old text when the read fails", async () => {
    await adaGoes();
    domains = () => {
      throw new ApiProblem(500, "internal", "the index is rebuilding");
    };
    const seen = watchPage();
    await signIn("bob");
    await waitFor(
      () => {
        expect(document.body.textContent).toContain("the index is rebuilding");
      },
      { timeout: 5000 },
    );
    expect(seen()).not.toContain(ADAS);
  });

  it("opens a page of the earlier one only by its address", async () => {
    await adaGoes();
    // Back in the browser, still signed out, is the earlier person's page.
    act(() => {
      void go("/d/eng/settings");
    });
    await signIn("bob");
    expect(await screen.findByRole("heading", { name: "Home" })).toBeVisible();
    expect(address).toBe("/");
  });

  it("sees no upload notice and no joined draft of the earlier one", async () => {
    await adaGoes();
    act(() => {
      reportOrphanUpload(["plan.png"], "Alpha", "the server went away");
      rememberJoin(JOIN);
    });
    await signIn("bob");
    await screen.findByRole("heading", { name: "Home" });
    expect(uploadNotices()).toEqual([]);
    expect(heldJoin()).toBeNull();
    expect(screen.queryByText(/working in/)).toBeNull();
  });
});

const JOIN: HeldJoin = {
  key: "k",
  account: "ada",
  domain: "team",
  path: "plan.md",
  owner: "olga",
  permalink: "plan",
};

/** The probe answers with a problem of this status from now on. */
function probeFails(status: number, detail = "no") {
  apiMock.mockImplementation(
    answersFor({
      ...EVERY,
      "/auth/me": () => {
        throw new ApiProblem(status, "problem", detail);
      },
    }),
  );
  readAgain();
}

/** The probe answers for this account from now on. */
function probeAnswers(name: "ada" | "bob") {
  who = name;
  apiMock.mockImplementation(answersFor(EVERY));
  readAgain();
}

/** Long enough for the two tries a server error gets. */
async function settle() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 2500));
  });
}

describe("a refused probe", () => {
  beforeEach(async () => {
    mount("/search?q=plan");
    await waitFor(() => {
      expect(document.body.textContent).toContain(ADAS);
    });
  });

  it("is not undone by a server that is away", async () => {
    probeFails(401);
    await screen.findByLabelText("Name");
    const seen = watchPage();
    probeFails(502);
    await settle();
    expect(screen.getByLabelText("Name")).toBeVisible();
    expect(seen()).not.toContain(ADAS);
  });

  it.each([
    { status: 403, heading: "This account is disabled" },
    { status: 409, heading: /no account/i },
  ])(
    "takes the page away, with or without a 401 before it: $status",
    async ({ status, heading }) => {
      probeFails(status, "ask an administrator");
      expect(
        await screen.findByRole("heading", { name: heading }),
      ).toBeTruthy();
      expect(document.body.textContent).not.toContain(ADAS);
      probeFails(401);
      await screen.findByLabelText("Name");
      const seen = watchPage();
      probeFails(status, "ask an administrator");
      expect(
        await screen.findByRole("heading", { name: heading }),
      ).toBeTruthy();
      expect(seen()).not.toContain(ADAS);
    },
  );

  it("costs the same person nothing when they come back", async () => {
    probeFails(403);
    await screen.findByRole("heading", { name: "This account is disabled" });
    const slow = heldAnswer();
    domains = async () => {
      await slow.answer;
      return listOf(ADAS);
    };
    probeAnswers("ada");
    await waitFor(() => {
      expect(document.body.textContent).toContain(ADAS);
    });
    expect(address).toBe("/search?q=plan");
    slow.release();
  });

  it("does not leave its page to the next person", async () => {
    probeFails(403);
    await screen.findByRole("heading", { name: "This account is disabled" });
    const seen = watchPage();
    probeAnswers("bob");
    expect(await screen.findByRole("heading", { name: "Home" })).toBeVisible();
    expect(address).toBe("/");
    expect(seen()).not.toContain(ADAS);
    expect(cached()).not.toContain(ADAS);
  });

  it("is not what a server that is away is", async () => {
    probeFails(502);
    await settle();
    expect(document.body.textContent).toContain(ADAS);
    expect(address).toBe("/search?q=plan");
  });
});

it("an address with a hash typed after another person took over stays", async () => {
  history.replaceState(null, "", "/search?q=plan");
  render(
    <BrowserRouter>
      <App />
      <Address />
    </BrowserRouter>,
  );
  await waitFor(() => {
    expect(document.body.textContent).toContain(ADAS);
  });
  who = "bob";
  readAgain();
  await screen.findByRole("heading", { name: "Home" });
  // What the browser does for a hash changed by hand: an entry without a
  // state, which the router gives the same key as the first page.
  act(() => {
    history.pushState(null, "", "/search?q=mine#x");
    window.dispatchEvent(new PopStateEvent("popstate", { state: null }));
  });
  await screen.findByRole("heading", { name: /search/i });
  expect(address).toBe("/search?q=mine");
  history.replaceState(null, "", "/");
});

describe("a joined draft after a reload", () => {
  it.each([
    { here: "bob" as const, kept: false },
    { here: "ada" as const, kept: true },
  ])("of ada is kept for $here: $kept", async ({ here, kept }) => {
    rememberJoin(JOIN);
    who = here;
    mount("/");
    await screen.findByRole("heading", { name: "Home" });
    expect(heldJoin() !== null).toBe(kept);
    expect(screen.queryByText(/working in olga/) !== null).toBe(kept);
  });
});

describe("the same person again", () => {
  it("keeps the page and what was read, drawn before the new answer", async () => {
    await adaGoes();
    act(() => {
      reportOrphanUpload(["plan.png"], "Alpha", "the server went away");
      rememberJoin(JOIN);
    });
    const slow = heldAnswer();
    domains = async () => {
      await slow.answer;
      return listOf(ADAS);
    };
    await signIn("ada");
    await waitFor(() => {
      expect(document.body.textContent).toContain(ADAS);
    });
    expect(address).toBe("/search?q=plan");
    expect(uploadNotices()).toHaveLength(1);
    expect(heldJoin()).toEqual(JOIN);
    slow.release();
  });
});

describe("a page that waits over single sign-on", () => {
  /** Ada's session ended; somebody presses the provider's button. */
  async function throughProvider() {
    await adaGoes();
    const link = await screen.findByRole("link", {
      name: "Sign in with Contoso",
    });
    // The provider may bring back anybody, so the page is not in the address.
    expect(link).toHaveAttribute(
      "href",
      "/api/v1/auth/oidc/login?return_to=%2Flogin",
    );
    link.addEventListener("click", (event) => {
      event.preventDefault();
    });
    await userEvent.click(link);
  }

  it.each([
    { back: "ada" as const, lands: "/search?q=plan" },
    { back: "bob" as const, lands: "/" },
  ])("is opened for its own account only: $back", async ({ back, lands }) => {
    await throughProvider();
    who = back;
    // The provider's redirect loads the app anew.
    document.body.innerHTML = "";
    const { unmount } = mount("/login");
    await waitFor(() => {
      expect(address).toBe(lands);
    });
    expect(sessionStorage.length).toBe(0);
    unmount();
  });
});

describe("a log out", () => {
  async function logOut() {
    mount("/search?q=plan");
    await waitFor(() => {
      expect(document.body.textContent).toContain(ADAS);
    });
    act(() => {
      reportOrphanUpload(["plan.png"], "Alpha", "the server went away");
      rememberJoin(JOIN);
    });
    vi.mocked(setCsrfToken).mockClear();
    await userEvent.click(screen.getByRole("button", { name: "ada" }));
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Log out" }),
    );
  }

  it("that worked takes everything of the account", async () => {
    await logOut();
    await screen.findByLabelText("Name");
    expect(cached()).not.toContain(ADAS);
    expect(uploadNotices()).toEqual([]);
    expect(heldJoin()).toBeNull();
  });

  it("that failed keeps the token, the page and what was read", async () => {
    apiMock.mockImplementation(
      answersFor({
        ...EVERY,
        "/auth/logout": () => {
          throw new ApiProblem(0, "network error", "no answer");
        },
      }),
    );
    await logOut();
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The log out did not work.",
    );
    expect(setCsrfToken).not.toHaveBeenCalledWith(null);
    expect(address).toBe("/search?q=plan");
    expect(cached()).toContain(ADAS);
    expect(uploadNotices()).toHaveLength(1);
    expect(heldJoin()).toEqual(JOIN);
  });
});
