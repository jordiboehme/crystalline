/**
 * The login screen is the one place a person meets an API failure head on, so
 * what the server said has to arrive intact: the problem detail is product
 * copy, written server-side, and is shown word for word rather than
 * paraphrased into a house message that says less.
 */

import type { QueryClient } from "@tanstack/react-query";
import { defaultScheduler, notifyManager } from "@tanstack/react-query";
import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api, navigateTo, setCsrfToken } from "../api/client";
import type { LoginResponse } from "../api/model";
import {
  answersFor,
  domainsResponse,
  meResponse,
  renderApp,
  userFixture,
} from "../test/harness";
import { defined } from "../test/assert";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return {
    ...actual,
    api: vi.fn(),
    navigateTo: vi.fn(),
    setCsrfToken: vi.fn(),
  };
});

/** The client the app built, for the test that reads its cache. */
const built = vi.hoisted(() => ({ client: null as QueryClient | null }));

vi.mock("../query/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../query/client")>();
  return {
    ...actual,
    createQueryClient: () => (built.client = actual.createQueryClient()),
  };
});

/** What the app keeps about every change it has sent. */
function kept(): string {
  return JSON.stringify(built.client?.getMutationCache().getAll() ?? []);
}

const apiMock = vi.mocked(api);
const setCsrfTokenMock = vi.mocked(setCsrfToken);
const navigateToMock = vi.mocked(navigateTo);

function serve(routes: Record<string, () => unknown>) {
  apiMock.mockImplementation(answersFor(routes));
}

/** How many times the capability probe was read. */
function probeCount(): number {
  return apiMock.mock.calls.filter(([path]) => path === "/auth/me").length;
}

/** Fill both fields and submit. */
async function signIn(name = "ada", password = "hunter2") {
  const user = userEvent.setup();
  await user.type(await screen.findByLabelText("Name"), name);
  await user.type(screen.getByLabelText("Password"), password);
  await user.click(screen.getByRole("button", { name: "Log in" }));
  return user;
}

beforeEach(() => {
  apiMock.mockReset();
  setCsrfTokenMock.mockReset();
  navigateToMock.mockReset();
});

/** A nonce of the shape the server mints: 64 lowercase hex characters. */
const NONCE = "a1".repeat(32);

describe("a single-use GitHub link that sent the browser here to sign in", () => {
  it("opens the link again once the person is signed in", async () => {
    let signedIn = false;
    serve({
      "/auth/me": () =>
        signedIn ? meResponse({ user: userFixture() }) : meResponse(),
      "/auth/login": (): LoginResponse => {
        signedIn = true;
        return { csrf: "sess", user: userFixture() };
      },
      "/domains": domainsResponse,
    });

    renderApp(`/login?github_link=${NONCE}`);
    await signIn();

    await waitFor(() =>
      expect(navigateToMock).toHaveBeenCalledWith(
        `/api/v1/github/link/go?n=${NONCE}`,
      ),
    );
  });

  it("carries the link through single sign-on as return_to", async () => {
    serve({
      "/auth/me": () => meResponse(),
      "/auth/providers": () => ({
        local: true,
        oidc: { enabled: true, name: "Contoso" },
      }),
    });

    renderApp(`/login?github_link=${NONCE}`);

    const button = await screen.findByRole("link", {
      name: "Sign in with Contoso",
    });
    expect(button).toHaveAttribute(
      "href",
      `/api/v1/auth/oidc/login?return_to=%2Fapi%2Fv1%2Fgithub%2Flink%2Fgo%3Fn%3D${NONCE}`,
    );
  });

  it("goes nowhere else for a value that is not a nonce", async () => {
    let signedIn = false;
    serve({
      "/auth/me": () =>
        signedIn ? meResponse({ user: userFixture() }) : meResponse(),
      "/auth/login": (): LoginResponse => {
        signedIn = true;
        return { csrf: "sess", user: userFixture() };
      },
      "/domains": domainsResponse,
    });

    renderApp("/login?github_link=%2F%2Fevil.example");
    await signIn();

    expect(await screen.findByRole("heading", { name: "Home" })).toBeVisible();
    expect(navigateToMock).not.toHaveBeenCalled();
  });
});

describe("the login screen", () => {
  it("introduces the app here, and nowhere else", async () => {
    serve({ "/auth/me": () => meResponse() });

    renderApp("/login");

    // The way in is where the app gets to say what it is for; every screen
    // after it belongs to the reader's own work. `Home.test` holds the other
    // half of this: the same line must not reappear there.
    expect(
      await screen.findByText(
        "mind-meld your fluid thoughts with your AI's crystalline intelligence",
      ),
    ).toBeVisible();
  });

  it("names the product and the interface, in that order", async () => {
    serve({ "/auth/me": () => meResponse() });

    renderApp("/login");

    // Which product, then which of its faces. The wordmark is real text
    // rather than the terminal banner's block letters, so it survives being
    // listened to; the heading stays the name of this interface.
    expect(await screen.findByText("CRYSTALLINE")).toBeVisible();
    expect(screen.getByRole("heading", { name: "Fluid" })).toBeVisible();
  });

  it("offers the provider's own button beside the credentials form", async () => {
    serve({
      "/auth/me": () => meResponse(),
      "/auth/providers": () => ({
        local: true,
        oidc: { enabled: true, name: "Contoso" },
      }),
    });

    renderApp("/login");

    // Labelled with the provider's own name, so somebody told "sign in with
    // Contoso" reads the word they were told. A link rather than a button:
    // what follows is a redirect to the provider's own domain and a redirect
    // back, which a background fetch would walk invisibly.
    const button = await screen.findByRole("link", {
      name: "Sign in with Contoso",
    });
    expect(button).toHaveAttribute("href", "/api/v1/auth/oidc/login");
    // And the local form is still the way in it always was: single sign-on is
    // layered over local accounts, never in place of them.
    expect(screen.getByLabelText("Name")).toBeVisible();
    expect(screen.getByRole("button", { name: "Log in" })).toBeVisible();
  });

  it("draws no provider button on an instance that has none", async () => {
    serve({
      "/auth/me": () => meResponse(),
      "/auth/providers": () => ({ local: true, oidc: { enabled: false } }),
    });

    renderApp("/login");

    await screen.findByLabelText("Name");
    expect(screen.queryByRole("link", { name: /sign in with/i })).toBeNull();
  });

  it("the provider link carries the intended destination as return_to", async () => {
    serve({
      "/auth/me": () => meResponse(),
      "/auth/providers": () => ({
        local: true,
        oidc: { enabled: true, name: "Contoso" },
      }),
    });

    // Not `/login` directly: this is the OAuth consent screen `RequireAuth`
    // intercepted, and the destination it carries along is what the button
    // has to echo as `return_to`, so a provider sign-in started from here
    // comes back to the exact pending authorization rather than the home
    // screen.
    renderApp("/authorize?request=req-1");

    const button = await screen.findByRole("link", {
      name: "Sign in with Contoso",
    });
    expect(button).toHaveAttribute(
      "href",
      "/api/v1/auth/oidc/login?return_to=%2Fauthorize%3Frequest%3Dreq-1",
    );
  });

  it("carries no return_to when nothing redirected here", async () => {
    serve({
      "/auth/me": () => meResponse(),
      "/auth/providers": () => ({
        local: true,
        oidc: { enabled: true, name: "Contoso" },
      }),
    });

    renderApp("/login");

    const button = await screen.findByRole("link", {
      name: "Sign in with Contoso",
    });
    expect(button).toHaveAttribute("href", "/api/v1/auth/oidc/login");
  });

  it("carries no return_to when the interrupted journey was already the home screen", async () => {
    serve({
      // Anonymous stays false: an identity-less request to `/` is exactly
      // what `RequireAuth` intercepts and sends here with `from` set, so
      // this is the "root, but via an interrupted journey" case - distinct
      // from the direct-visit case above, where `from` is unset entirely.
      "/auth/me": () => meResponse(),
      "/auth/providers": () => ({
        local: true,
        oidc: { enabled: true, name: "Contoso" },
      }),
    });

    renderApp("/");

    const button = await screen.findByRole("link", {
      name: "Sign in with Contoso",
    });
    // The destination is `/`, the server's own default, so there is nothing
    // for `return_to` to add - this is the bare href the e2e smoke test
    // pins for a plain sign-in.
    expect(button).toHaveAttribute("href", "/api/v1/auth/oidc/login");
  });

  it("shows the server's own words when the credentials are refused", async () => {
    serve({
      "/auth/me": () => meResponse(),
      "/auth/login": () => {
        throw new ApiProblem(
          401,
          "unauthorized",
          "the name or password is wrong",
        );
      },
    });

    renderApp("/login");
    await signIn();

    expect(
      await screen.findByText("the name or password is wrong"),
    ).toBeVisible();
  });

  it("never lets the password into the mutation cache", async () => {
    let refuse = true;
    const whileSent: string[] = [];
    serve({
      "/auth/me": () =>
        refuse ? meResponse() : meResponse({ user: userFixture() }),
      "/auth/login": (): LoginResponse => {
        whileSent.push(kept());
        if (refuse) {
          throw new ApiProblem(401, "unauthorized", "the password is wrong");
        }
        return { csrf: "sess", user: userFixture() };
      },
      "/domains": domainsResponse,
    });
    renderApp("/login");
    const user = await signIn();
    await screen.findByText("the password is wrong");
    expect(kept()).toContain("the password is wrong");
    expect(kept()).not.toContain("hunter2");

    refuse = false;
    await user.click(screen.getByRole("button", { name: "Log in" }));
    await screen.findByRole("heading", { name: "Home" });
    expect(whileSent).toHaveLength(2);
    expect(whileSent.join("") + kept()).not.toContain("hunter2");
    // The second try sent it again.
    const bodies = apiMock.mock.calls
      .filter(([path]) => path === "/auth/login")
      .map(([, init]) => init?.body);
    expect(bodies).toEqual([bodies[0], bodies[0]]);
    expect(bodies[0]).toContain("hunter2");
  });

  it("does not re-probe the identity when login itself is refused", async () => {
    serve({
      "/auth/me": () => meResponse(),
      "/auth/login": () => {
        throw new ApiProblem(
          401,
          "unauthorized",
          "the name or password is wrong",
        );
      },
    });

    renderApp("/login");
    await signIn();

    await screen.findByText("the name or password is wrong");
    // Nobody had a session to expire: a refused login is not that, and the
    // recovery re-probe would be asking a question already answered.
    expect(probeCount()).toBe(1);
  });

  it("Log in stays focused while it runs and sends once", async () => {
    let release = () => {};
    const pending = new Promise<never>((_resolve, reject) => {
      release = () => {
        reject(
          new ApiProblem(401, "unauthorized", "the name or password is wrong"),
        );
      };
    });
    serve({
      "/auth/me": () => meResponse(),
      "/auth/login": () => pending,
    });
    const sent = () =>
      apiMock.mock.calls.filter(([path]) => path === "/auth/login").length;

    renderApp("/login");
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText("Name"), "ada");
    const password = screen.getByLabelText("Password");
    await user.type(password, "hunter2");
    const submit = screen.getByRole("button", { name: "Log in" });
    submit.focus();
    // Twice before the page is drawn again, then twice while it waits.
    const form = defined(submit.closest("form") ?? undefined, "form");
    act(() => {
      form.requestSubmit();
      form.requestSubmit();
    });
    await waitFor(() => {
      expect(submit).toHaveAttribute("aria-disabled", "true");
    });
    expect(submit).toHaveFocus();
    await user.keyboard("{Enter}{Enter}");
    // Enter in a field sends the form too.
    await user.type(password, "{Enter}");
    expect(sent()).toBe(1);

    submit.focus();
    release();
    await waitFor(() => {
      expect(submit).not.toHaveAttribute("aria-disabled");
    });
    expect(submit).toHaveFocus();
    expect(submit).toBeEnabled();
    // And it sends again.
    await user.keyboard("{Enter}");
    await waitFor(() => {
      expect(sent()).toBe(2);
    });
  });

  it("feeds the session's token to the client and enters the app", async () => {
    let signedIn = false;
    serve({
      "/auth/me": () =>
        signedIn
          ? meResponse({ user: userFixture(), csrf: "sess" })
          : meResponse(),
      "/auth/login": (): LoginResponse => {
        signedIn = true;
        return { csrf: "sess", user: userFixture() };
      },
      "/domains": domainsResponse,
    });

    renderApp("/login");
    await signIn();

    expect(await screen.findByRole("heading", { name: "Home" })).toBeVisible();
    expect(setCsrfTokenMock).toHaveBeenCalledWith("sess");
  });

  it("returns to the screen that sent you here", async () => {
    let signedIn = false;
    serve({
      "/auth/me": () =>
        signedIn ? meResponse({ user: userFixture() }) : meResponse(),
      "/auth/login": (): LoginResponse => {
        signedIn = true;
        return { csrf: "sess", user: userFixture() };
      },
      "/domains": domainsResponse,
      // The domain screen behind the gate reads these; without them it would
      // render its not-found state and this test would be asserting on the
      // wrong screen.
      "/domains/eng/manifest": () => ({ domain: "eng", markdown: "" }),
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "/",
        folders: [],
        engrams: [],
      }),
      "/vocabulary": () => ({ domain: "eng", tags: [] }),
    });

    // Landing on a domain while signed out bounces to the login screen, which
    // has to remember where the browser was going.
    renderApp("/d/eng");
    await signIn();

    expect(
      await screen.findByRole("heading", { level: 1, name: "eng" }),
    ).toBeVisible();
  });

  it("does not leave the login screen until the auth context actually knows who you are", async () => {
    let signedIn = false;
    serve({
      "/auth/me": () =>
        signedIn ? meResponse({ user: userFixture() }) : meResponse(),
      "/auth/login": (): LoginResponse => {
        signedIn = true;
        return { csrf: "sess", user: userFixture() };
      },
      "/domains": domainsResponse,
      "/domains/eng/manifest": () => ({ domain: "eng", markdown: "" }),
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "/",
        folders: [],
        engrams: [],
      }),
      "/vocabulary": () => ({ domain: "eng", tags: [] }),
    });

    // The engram view's own address rather than the domain's: the domain's
    // address waits for the Reflection status before it draws anything, and
    // that answer lands after the held notifications below are let through.
    // Keep /engrams here: on /d/eng this test would hang on the loader.
    renderApp("/d/eng/engrams");
    // Let the initial bounce to /login settle on the real scheduler first -
    // taking it over before the boot probe has delivered would strand that
    // too, and there would be nothing on screen to sign in from.
    await screen.findByLabelText("Name");

    // `notifyManager` (query-core, re-exported from `@tanstack/react-query`)
    // is what carries a query's data from the cache to the React component
    // subscribed to it, and its default scheduler is `setTimeout(fn, 0)` - a
    // real macrotask, one tick behind the plain promise chain a mutation's
    // `onSuccess` runs on. That gap is the whole mechanism this test pins.
    // Holding every callback instead of running it freezes the gap open
    // for as long as the test wants, rather than racing to catch it once.
    const held: Array<() => void> = [];
    notifyManager.setScheduler((callback) => {
      held.push(callback);
    });
    // Held across the whole attempt on purpose: whether THIS node is still
    // the one in the document, rather than merely whether an element with
    // the same role and label is, is what tells a stale bounce apart from
    // never having left. A round trip through the destination and back
    // repaints a screen that looks identical - same heading absent, same
    // button present - but does it by unmounting this login form and
    // mounting a second one, which detaches this exact node. That is the
    // same shape of check `toBeVisible` failed with on the original bug,
    // turned around to name the cause instead of only catching the symptom.
    const nameField = screen.getByLabelText("Name");
    try {
      const user = userEvent.setup();
      await user.type(nameField, "ada");
      await user.type(screen.getByLabelText("Password"), "hunter2");
      await user.click(screen.getByRole("button", { name: "Log in" }));

      // Drain microtasks only. `login()`'s own chain - the login POST,
      // `setCsrfToken`, `invalidateQueries`'s refetch of the probe - is
      // plain async/await with no timer anywhere in it, so by now it has
      // fully resolved; nothing queued through the swapped scheduler has
      // been allowed to run yet.
      for (let i = 0; i < 30; i++) {
        await Promise.resolve();
      }

      // The red this proves: on the code this test ships against, the auth
      // context has not told anyone anything yet, so the browser has not
      // moved from the login screen - this exact form is still mounted.
      // Restore the imperative `navigate(destination, { replace: true })`
      // this task removed from `onSuccess` and this fails here: that call
      // runs on the same microtask chain the loop above just drained, ahead
      // of every scheduler callback, so the route has already changed to
      // the destination and `RequireAuth` has already read the still-stale
      // signed-out `user` there and bounced back - unmounting this form and
      // mounting a second one that looks the same but is not this node.
      expect(nameField.isConnected).toBe(true);
      expect(
        screen.queryByRole("heading", { level: 1, name: "eng" }),
      ).toBeNull();
      expect(
        screen.getByRole("button", { name: "Log in" }),
      ).toBeInTheDocument();

      // Now let every held notification through, including any a delivery
      // schedules in turn, so the me-query's refetched data reaches React.
      await act(async () => {
        while (held.length > 0) {
          const queued = held.splice(0, held.length);
          for (const callback of queued) {
            callback();
          }
          await Promise.resolve();
        }
      });
    } finally {
      // Unconditional: a scheduler that only ever queues and never delivers
      // would silently poison every test that runs after this one in the
      // same worker, so this has to run even if an assertion above throws.
      notifyManager.setScheduler(defaultScheduler);
    }

    expect(
      await screen.findByRole("heading", { level: 1, name: "eng" }),
    ).toBeVisible();
    expect(screen.queryByRole("button", { name: "Log in" })).toBeNull();
  });
});
