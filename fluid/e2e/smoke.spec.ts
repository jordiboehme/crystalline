/**
 * The browser smoke: the paths a unit test cannot reach.
 *
 * Everything asserted here needs something jsdom does not have. A real login
 * against a real daemon over a real cookie; a mermaid fence that has to become
 * an SVG rather than a mocked promise; a deep link typed into the address bar,
 * which is the static server's SPA fallback and the app's per-segment permalink
 * encoding meeting for the first time; a search answered by the index rather
 * than by a fixture; a graph canvas that only a browser with layout can draw;
 * and a keyboard shortcut delivered by the browser itself; two browsers
 * co-editing one engram over a real websocket, which needs two of everything
 * jsdom has one of; and a domain's archive saved by the browser and handed
 * straight back through a file input, which is a download and an upload of the
 * same bytes with no test double anywhere between them.
 *
 * The domain behind it is `e2e/fixtures/domain`, copied to a scratch directory
 * and registered by `e2e/run-smoke.sh`, which is also what seeds the accounts
 * these tests sign in with. Every title, permalink and tag asserted on below is
 * a line in one of those files.
 */

import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import type { Page } from "@playwright/test";
import { expect, test } from "@playwright/test";

/** The account and the domain `run-smoke.sh` set up. Kept in step with it. */
const USER = process.env.FLUID_E2E_USER ?? "smoke";
const PASSWORD = process.env.FLUID_E2E_PASSWORD ?? "smoke-password";
const DOMAIN = process.env.FLUID_E2E_DOMAIN ?? "fluid-smoke";

/** The second account the same script seeds: the other half of a room. */
const PEER = process.env.FLUID_E2E_PEER ?? "peer";
const PEER_PASSWORD = process.env.FLUID_E2E_PEER_PASSWORD ?? "peer-password";

/**
 * The path the app is served under: `""` at the root, `/crystalline` in the
 * run `run-smoke.sh` makes under a path. An API request goes under it, since
 * the session cookie is scoped to it, and so does the header's home link.
 */
const BASE_PATH = process.env.FLUID_E2E_BASE_PATH ?? "";

/** The engram three folders down, whose permalink is a path rather than a word. */
const DEEP_PERMALINK = "notes/deep/gamma";

/** The domain whose MANIFEST starts with `read_only: on`. */
const LOCKED_DOMAIN = process.env.FLUID_E2E_LOCKED_DOMAIN ?? "smoke-archive";

/**
 * The domain the last journey registers, fills and unregisters.
 *
 * Its folder lands under the domains root `run-smoke.sh` pins into the scratch
 * directory, so the whole of it goes when that directory does.
 */
const RESTORE_DOMAIN = "smoke-restore";

/**
 * Sign in, and land on the home screen.
 *
 * The unauthenticated app redirects to the login screen on its own, so this
 * starts at the root: what it proves on the way past is that the gate holds.
 *
 * The account defaults to the one every other test signs in as, so only the
 * two-browser journey ever passes the peer's.
 */
async function signIn(
  page: Page,
  name: string = USER,
  password: string = PASSWORD,
): Promise<void> {
  await page.goto("./");
  await expect(page).toHaveURL((url) => url.pathname === `${BASE_PATH}/login`);

  await page.getByLabel("Name", { exact: true }).fill(name);
  await page.getByLabel("Password", { exact: true }).fill(password);
  await page.getByRole("button", { name: "Log in" }).click();

  await expect(
    page.getByRole("heading", { name: "Home", level: 1 }),
  ).toBeVisible();
}

/**
 * The engram page's own title.
 *
 * By its id: the header's h1 is the page's single rendering of the title
 * (a body H1 that repeats it is folded by the reader), and the id is the
 * one the article is labelled by, so it is the title by contract.
 */
function engramTitle(page: Page) {
  return page.locator("h1#engram-title");
}

/** Open one engram of the fixture domain, by its address. */
async function openEngram(page: Page, title: string): Promise<void> {
  // By address, not through the home's recent list: specs that ran earlier in
  // the same daemon edit other engrams and push this one off that list.
  const permalink = title.toLowerCase().replace(/\s+/g, "-");
  await page.goto(`d/${DOMAIN}/e/${permalink}`);
  await expect(engramTitle(page)).toHaveText(title);
}

/**
 * The row of presence chips beside a session buffer.
 *
 * Scoped by the list's own accessible name rather than reached for by the name
 * on a chip, because a display name is not a unique string on this screen: the
 * account is called `smoke` and so are the domain and one of the fixture's
 * tags, and the remote caret carries its owner's name in a hover label that is
 * in the DOM from the moment the caret is. The list is where the room's roster
 * lives, so it is the only place worth asserting a roster against.
 */
function presence(page: Page) {
  return page.getByRole("list", { name: /^In this session:/ });
}

test.beforeEach(async ({ page }) => {
  await signIn(page);
});

test("the home screen lists the fixture domain", async ({ page }) => {
  const card = page
    .locator("main")
    .getByRole("link", { name: DOMAIN, exact: true });
  await expect(card).toBeVisible();

  // The sidebar reads the same listing, so a domain missing from one of the two
  // is a different bug from a domain missing from both.
  await expect(
    page.getByRole("navigation", { name: "Domains" }).getByRole("link", {
      name: new RegExp(`^${DOMAIN}`),
    }),
  ).toBeVisible();
});

test("the sidebar collapse control is desktop only", async ({ page }) => {
  // Below the medium breakpoint the sidebar is a drawer the top bar's own
  // disclosure opens and shuts, and the fold control has no rail to fold
  // into. It must render at a wide viewport and stay off the page at a
  // phone one; a jsdom test cannot see this because there is no Tailwind
  // cascade in jsdom.
  //
  // The drawer is closed by default below the breakpoint, which already
  // hides the whole sidebar and would make this assertion pass whether or
  // not the collapse control itself is gated correctly. The disclosure is
  // opened first so the control is actually on screen and the assertion
  // exercises the thing it is meant to guard.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("./");
  await page.getByRole("button", { name: "Domains", exact: true }).click();
  await expect(page.getByRole("navigation", { name: "Domains" })).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Collapse the sidebar" }),
  ).toBeHidden();
  // The drawer has its own way shut, in its head.
  await expect(
    page.getByRole("button", { name: "Close the sidebar" }),
  ).toBeVisible();

  await page.setViewportSize({ width: 1280, height: 900 });
  await expect(
    page.getByRole("button", { name: "Collapse the sidebar" }),
  ).toBeVisible();
});

test("the avatar menu reaches the Handbook and the shortcut map and gives focus back", async ({
  page,
}) => {
  await page.goto("./");
  const avatar = page.locator("header button.avatar");
  await avatar.click();
  const handbook = page.getByRole("menuitem", {
    name: "Handbook (opens in a new tab)",
  });
  await expect(handbook).toHaveAttribute(
    "href",
    "https://jordiboehme.github.io/crystalline/",
  );
  await page.keyboard.press("Escape");
  await expect(avatar).toBeFocused();

  // A menu item opens a dialog: twice, so the second open is served from the
  // cached chunk. Escape must hand focus back to the avatar and leave the
  // page clickable (Radix sets pointer-events: none on the body while a menu
  // and a dialog overlap, and a mishandled close can leave it there).
  for (let round = 0; round < 2; round += 1) {
    await avatar.click();
    await page.getByRole("menuitem", { name: /^Keyboard shortcuts/ }).click();
    await expect(
      page.getByRole("dialog", { name: /keyboard shortcuts/i }),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("dialog")).toBeHidden();
    await expect(avatar).toBeFocused();
    await expect(page.locator("body")).not.toHaveCSS("pointer-events", "none");
  }
});

test("the Display choices change the page and keep the avatar menu open", async ({
  page,
}) => {
  await page.goto("./");
  await page.locator("header button.avatar").click();
  const menu = page.getByRole("menu");
  await menu
    .getByRole("group", { name: "Theme" })
    .getByRole("menuitemradio", { name: "Dark" })
    .click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await expect(menu).toBeVisible();
  await menu
    .getByRole("group", { name: "Text size" })
    .getByRole("menuitemradio", { name: "Large" })
    .click();
  await expect(menu).toBeVisible();
  await expect(page.getByRole("main", { includeHidden: true })).toHaveAttribute(
    "data-text",
    "large",
  );

  // Both are remembered: a reload comes back dark and large.
  await page.reload();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await expect(page.getByRole("main")).toHaveAttribute("data-text", "large");
});

/**
 * Measure the top bar the way a reader sees it: the boxes of the controls, not
 * the header's scrollWidth, which a squeezed flex row never grows.
 */
async function topBarBoxes(page: Page, width: number) {
  await page.setViewportSize({ width, height: 780 });
  await expect(page.locator("header button.avatar")).toBeVisible();
  // Wait for the new width to be the page's own and for two frames to lay
  // out under it, so the boxes below are read after the resize rather than
  // just before it (a failure here that does not repeat is a read that came
  // early, not a layout that settled late).
  await page.waitForFunction((w) => window.innerWidth === w, width);
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            resolve();
          });
        });
      }),
  );
  return page.evaluate(() => {
    const row = document.querySelector("header > div");
    const field =
      document.querySelector<HTMLInputElement>("input[type=search]");
    // Below the large breakpoint the field is hidden and an icon that opens
    // the palette stands in for it.
    const input = field && field.getClientRects().length > 0 ? field : null;
    const icon = document.querySelector('[aria-label="Open search"]');
    const style = input ? getComputedStyle(input) : null;
    const typing = input
      ? input.clientWidth -
        parseFloat(style!.paddingLeft) -
        parseFloat(style!.paddingRight)
      : 0;
    const accountButton = row?.lastElementChild ?? null;
    const account = accountButton?.getBoundingClientRect();
    const viewport = document.documentElement.clientWidth;
    // The sidebar is a drawer below `md`: its collapse control is drawn only
    // in the column, so whether that control has a box says which frame this is.
    const collapse = document.querySelector(
      '[aria-label="Collapse the sidebar"]',
    );
    return {
      viewport,
      rowOverflow: row ? row.scrollWidth - row.clientWidth : 0,
      accountRight: account ? account.right : null,
      hasSearch: input !== null,
      hasSearchIcon: icon !== null && icon.getClientRects().length > 0,
      modes: document.querySelector('header nav[aria-label="Domain view"]')
        ? "bar"
        : document.querySelector('nav[aria-label="Domain view"]')
          ? "row"
          : "none",
      typing,
      // What a failure needs to say which number moved.
      innerWidth: window.innerWidth,
      scrollbar: window.innerWidth - viewport,
      wide: window.matchMedia("(min-width: 48rem)").matches,
      drawer: !collapse || collapse.getClientRects().length === 0,
      typingSlack: typing - 40,
      accountSlack: account ? viewport - account.right : null,
      accountText:
        accountButton?.getAttribute("aria-label") ??
        accountButton?.textContent ??
        null,
      children: row
        ? [...row.children].map((c) => {
            const r = c.getBoundingClientRect();
            return {
              name: c.getAttribute("aria-label") ?? c.textContent,
              left: Math.round(r.left),
              width: Math.round(r.width),
            };
          })
        : [],
    };
  });
}

/** The domain whose Reflection is on, so the bar carries the mode switch. */
const PAGES_DOMAIN = process.env.FLUID_E2E_REFLECTION_DOMAIN ?? "smoke-pages";

for (const inDomain of [false, true]) {
  for (const width of [360, 768, 1024]) {
    test(`the top bar fits ${width} px ${inDomain ? "inside a domain with both modes" : "on the home screen"}`, async ({
      page,
    }) => {
      if (inDomain) {
        await page.goto(`d/${PAGES_DOMAIN}`);
        // The switch draws itself from a read of its own; wait for it.
        await expect(
          page.getByRole("navigation", { name: "Domain view" }),
        ).toBeVisible();
      }
      const boxes = await topBarBoxes(page, width);
      await test.info().attach("boxes", {
        body: JSON.stringify(boxes),
        contentType: "application/json",
      });
      expect(boxes.rowOverflow).toBeLessThanOrEqual(0);
      expect(boxes.accountRight!).toBeLessThanOrEqual(boxes.viewport);
      // The field from the large breakpoint up, the icon below it.
      expect(boxes.hasSearch).toBe(width >= 1024);
      expect(boxes.hasSearchIcon).toBe(width < 1024);
      // The mode switch sits in the bar from the medium breakpoint up and in
      // a row of its own under it on a phone; outside a domain, nowhere.
      expect(boxes.modes).toBe(
        inDomain ? (width >= 768 ? "bar" : "row") : "none",
      );
    });
  }
}

for (const share of [false, true]) {
  for (const width of [360, 640, 767, 768, 1024]) {
    test(`the top bar fits ${width} px${share ? " with Share and a long name" : ""}`, async ({
      page,
    }) => {
      if (share) {
        // Share shows for an admin once GitHub is on; the status is a
        // read, so a canned answer is enough and nothing is written.
        await page.route("**/api/v1/settings/github", (route) =>
          route.fulfill({ json: { enabled: true, connected: false } }),
        );
        // A long display name, to squeeze the account button. The real answer
        // is read once, up front, through the page's own cookies, and every
        // `/auth/me` after that gets the edited copy. Fetching it inside the
        // handler raced the reload below: a request the old page still had
        // in flight was disposed with the page, and reading its body threw
        // "Response has been disposed".
        const me = await page.request.get(`${BASE_PATH}/api/v1/auth/me`);
        expect(me.ok()).toBe(true);
        const body = (await me.json()) as {
          user?: { display: string } | null;
        };
        expect(body.user).toBeTruthy();
        body.user!.display = "Bartholomew Featherstonehaugh-Smythe";
        await page.route("**/api/v1/auth/me", (route) =>
          route.fulfill({ json: body }),
        );
        await page.reload();
        await expect(
          page.getByRole("button", { name: "Share changes" }),
        ).toBeVisible();
      }
      const boxes = await topBarBoxes(page, width);
      await test.info().attach("boxes", {
        body: JSON.stringify(boxes),
        contentType: "application/json",
      });
      expect(boxes.hasSearch || boxes.hasSearchIcon).toBe(true);
      expect(boxes.accountRight).not.toBeNull();
      expect(boxes.accountRight!).toBeLessThanOrEqual(boxes.viewport);
      expect(boxes.rowOverflow).toBeLessThanOrEqual(0);
      // The room left to type in, where there is a field: the box minus its
      // padding. 40 px is about five characters, the least that still reads
      // as a field.
      //
      // Headless hides the scrollbar, which a visible one takes 15 px of the
      // width from: the field is checked with that scrollbar counted, so a
      // layout that only fits without it fails here too.
      const SCROLLBAR = 15;
      if (boxes.hasSearch) {
        expect(boxes.typing - SCROLLBAR).toBeGreaterThanOrEqual(40);
      }
      if (share) {
        // A refetch the app starts while the page closes must not fail the
        // test from a canned handler that has nothing left to answer.
        await page.unrouteAll({ behavior: "ignoreErrors" });
      }
    });
  }
}

// `run-smoke.sh` changes this domain's declared name by hand once the daemon
// is up, which leaves a rename question for the domain page to ask.
const RENAMED_DOMAIN = process.env.FLUID_E2E_RENAMED_DOMAIN ?? "smoke-rename";

test("the domain page asks about a rename the MANIFEST made, and keeping the links closes it", async ({
  page,
}) => {
  await page.goto(`d/${RENAMED_DOMAIN}`);

  // The daemon's watcher sees the hand edit some seconds after the script
  // makes it, and the page reads the question when it opens: reload until the
  // question is there, for as long as the watcher may take.
  await expect(async () => {
    await page.reload();
    await expect(
      page.getByText(
        `This domain was renamed from ${RENAMED_DOMAIN} to smoke-moved in its MANIFEST.`,
      ),
    ).toBeVisible({ timeout: 2_000 });
  }).toPass({ timeout: 30_000 });
  await expect(
    page.getByRole("button", { name: "Finish the rename" }),
  ).toBeVisible();

  await page.getByRole("button", { name: "Keep links as they are" }).click();

  await expect(page.getByText(/^This domain was renamed from/)).toBeHidden();
  await expect(
    page.getByRole("button", { name: "Keep links as they are" }),
  ).toBeHidden();
});

test("the Rename dialog opens from the domain page and can be cancelled", async ({
  page,
}) => {
  await page.goto(`d/${DOMAIN}`);

  // "Rename domain" is the launcher, a row of the front page's More actions
  // menu; the smoke signs in as the admin `run-smoke.sh` creates through
  // setup, who sees it on every domain here.
  await page.getByRole("button", { name: "More actions" }).click();
  await page.getByRole("menuitem", { name: "Rename domain" }).click();

  const dialog = page.getByRole("dialog", { name: "Rename domain" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByLabel("New name")).toBeVisible();
  await expect(
    dialog.getByRole("checkbox", { name: "This machine only" }),
  ).toBeVisible();
  // The confirm button is named "Rename", not "Rename domain": `exact` is
  // what keeps this locator from also matching the launcher that opened it.
  await expect(
    dialog.getByRole("button", { name: "Rename", exact: true }),
  ).toBeVisible();

  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toBeHidden();
  await expect(
    page.getByRole("heading", { level: 1, name: DOMAIN }),
  ).toBeVisible();
});

test("the same rename dialog also opens from the policies card's 'Change name'", async ({
  page,
}) => {
  await page.goto(`d/${DOMAIN}/settings`);

  // A second launcher for the one dialog above, not a second dialog: the
  // accessible name is distinct from the menu's own "Rename domain" so
  // this test can address it on its own. The policies live on the domain's
  // settings screen.
  const policies = page.getByRole("region", { name: "Domain policies" });
  await policies.getByRole("button", { name: "Change name" }).click();

  const dialog = page.getByRole("dialog", { name: "Rename domain" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByLabel("New name")).toBeVisible();

  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toBeHidden();
});

test("the profile links GitHub through the App when one is configured", async ({
  page,
}) => {
  // The scratch daemon has no GitHub App, so the profile keeps the older
  // identity card: the real link read says so.
  await page.goto("profile");
  await expect(
    page.getByRole("heading", { name: "GitHub identity" }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Connect with GitHub" }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Connect GitHub" }),
  ).toHaveCount(0);

  // With an App, the link card. GitHub's consent page cannot be reached from
  // here, so the start answers an authorize url that is the callback's own
  // landing: the whole-page navigation is real, and so is the landing.
  let linked = false;
  await page.route("**/api/v1/me/github-link", (route) =>
    route.fulfill({
      json: {
        linked,
        login: linked ? "smoke-gh" : null,
        github_id: linked ? 501 : null,
        host: linked ? "github.com" : null,
        linked_at: linked ? "2026-10-28T09:12:44Z" : null,
        token_live: linked,
        pending: null,
        error: null,
        app_configured: true,
      },
    }),
  );
  await page.route("**/api/v1/me/github-link/start", (route) => {
    linked = true;
    return route.fulfill({
      json: {
        authorize_url: new URL("profile?github=linked", page.url()).href,
      },
    });
  });
  await page.reload();
  await page.getByRole("button", { name: "Connect GitHub" }).click();

  await expect(page.getByText("Your GitHub account is linked.")).toBeVisible();
  await expect(page.getByText("Linked to @smoke-gh")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Unlink GitHub" }),
  ).toBeVisible();
  // The landing is read once and taken out of the address.
  await expect(page).toHaveURL((url) => !url.search.includes("github="));
});

test("an admin creates the GitHub App with a real form post to GitHub", async ({
  page,
}) => {
  // The scratch daemon has no App and no public url, so the real answer to
  // the manifest request is a refusal. GitHub's page cannot be reached from
  // here either, so both are canned: what is real is the form the browser
  // posts, and the landing GitHub sends it back to.
  await page.route("**/api/v1/settings/github/app/manifest", (route) =>
    route.fulfill({
      json: {
        post_url: "https://github.example/settings/apps/new?state=s1",
        manifest: { name: "Crystalline smoke", public: false },
        state: "s1",
      },
    }),
  );
  let posted: string | null = null;
  await page.route("https://github.example/**", (route) => {
    posted = route.request().postData();
    return route.fulfill({
      contentType: "text/html",
      body: "<!doctype html><title>GitHub</title><p>New GitHub App</p>",
    });
  });
  await page.goto("settings/github");
  await expect(page.getByRole("heading", { name: "GitHub App" })).toBeVisible();
  await page.getByRole("button", { name: "Create GitHub App" }).click();

  await expect(page.getByText("New GitHub App")).toBeVisible();
  const form = new URLSearchParams(posted ?? "");
  expect(JSON.parse(form.get("manifest") ?? "null")).toEqual({
    name: "Crystalline smoke",
    public: false,
  });

  // Back from GitHub with the App stored: the install button, and the
  // landing read once and taken out of the address.
  await page.route("**/api/v1/settings/github", (route) =>
    route.fulfill({
      json: {
        enabled: true,
        connected: true,
        user: null,
        token_store: "GitHub App",
        pending: null,
        error: null,
        app: {
          app_id: 7,
          slug: "crystalline-smoke",
          source: "file",
          install_url:
            "https://github.example/apps/crystalline-smoke/installations/new",
          webhook_secret_set: false,
          error: null,
        },
      },
    }),
  );
  await page.goto("settings/github?app=created");
  await expect(
    page.getByRole("link", { name: "Install on repositories" }),
  ).toHaveAttribute(
    "href",
    "https://github.example/apps/crystalline-smoke/installations/new",
  );
  await expect(page.getByText(/The GitHub App is created/)).toBeVisible();
  await expect(page).toHaveURL((url) => !url.search.includes("app="));
});

test("an unlinked editor opens the share dialog on an App instance and sees the link fix", async ({
  page,
}) => {
  // The daemon here has no App, so the answers an App instance gives this
  // person are canned, each in the shape the routes send: the report with
  // `may_share` false and no admin keys, the plan refused with the link
  // sentence, and no identity on file.
  const me = await page.request.get(`${BASE_PATH}/api/v1/auth/me`);
  expect(me.ok()).toBe(true);
  const body = (await me.json()) as {
    user?: { role: string } | null;
    can_share?: boolean;
  };
  body.user!.role = "editor";
  body.can_share = true;
  await page.route("**/api/v1/auth/me", (route) =>
    route.fulfill({ json: body }),
  );
  await page.route(`**/api/v1/domains/${DOMAIN}/sync`, (route) =>
    route.fulfill({
      json: {
        domain: DOMAIN,
        mode: "github",
        repo: "acme/knowledge",
        branch: "main",
        base_commit: "9f3c1a2",
        behind: false,
        local_changes: 1,
        last_checked: "2026-10-09T08:00:00Z",
        probe_error: null,
        may_share: false,
        connection: {
          connected: true,
          user: null,
          token_store: "keyring",
          share_identity: "personal",
          share_identity_default: true,
        },
        open_proposals: [],
        declined_proposals: [],
        conflicts: [],
      },
    }),
  );
  const refusal =
    "You have not linked your GitHub account yet. GitHub decides who may change this domain, so link yours in your profile, under GitHub identity.";
  await page.route(`**/api/v1/domains/${DOMAIN}/sync/changes`, (route) =>
    route.fulfill({
      status: 403,
      contentType: "application/problem+json",
      body: JSON.stringify({
        type: "about:blank",
        title: "forbidden",
        status: 403,
        detail: refusal,
      }),
    }),
  );
  await page.route("**/api/v1/me/github-identity", (route) =>
    route.fulfill({
      json: {
        account: "smoke",
        connected: false,
        login: null,
        connected_at: null,
        token_store: null,
        pending: null,
        error: null,
        warning: null,
      },
    }),
  );
  await page.route("**/api/v1/me/github-link", (route) =>
    route.fulfill({
      json: {
        linked: false,
        login: null,
        github_id: null,
        host: null,
        linked_at: null,
        token_live: false,
        pending: null,
        error: null,
        app_configured: true,
        share_identity: "personal",
      },
    }),
  );

  await page.goto(`d/${DOMAIN}`);
  await page.getByRole("button", { name: "Share changes" }).first().click();
  const dialog = page.getByRole("dialog", { name: /share/i });
  await expect(dialog.getByText(refusal)).toBeVisible();
  const fix = dialog.getByRole("link", { name: "Connect GitHub to share" });
  await expect(fix).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Share" })).toHaveCount(0);
  await expect(dialog).not.toContainText("crystalline ");
  await expect(dialog).not.toContainText("share_identity");

  await fix.click();
  await expect(page).toHaveURL(/\/profile/);
  await expect(
    page.getByText(
      "The GitHub account your shared work is opened under. Link it once, and what you share from this instance carries your GitHub name.",
    ),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Connect GitHub" }),
  ).toBeVisible();
});

test("a refused direct share offers to share as a proposal", async ({
  page,
}) => {
  // The fixture domain has no team origin, so the team answers are canned:
  // a direct domain whose branch refuses the commit, then takes a proposal.
  await page.route("**/api/v1/settings/github", (route) =>
    route.fulfill({ json: { enabled: true, connected: true } }),
  );
  await page.route(`**/api/v1/domains/${DOMAIN}/sync`, (route) =>
    route.fulfill({
      json: {
        domain: DOMAIN,
        mode: "github",
        repo: "acme/knowledge",
        branch: "main",
        base_commit: "9f3c1a2",
        behind: false,
        local_changes: 1,
        last_checked: "2026-10-09T08:00:00Z",
        probe_error: null,
        sharing: "direct",
        connection: { connected: true, user: "octo", token_store: "file" },
        // One open proposal, as the unit tests' sync answer has: it is
        // what puts the Proposals card on the screen.
        open_proposals: [
          {
            number: 4,
            url: "https://github.com/acme/knowledge/pull/4",
            title: "Refine 2 engrams",
            status: "Open",
            review_state: null,
            amended_upstream: false,
            feedback: [],
            updated_at: null,
          },
        ],
        declined_proposals: [],
        conflicts: [],
      },
    }),
  );
  await page.route(`**/api/v1/domains/${DOMAIN}/sync/changes`, (route) =>
    route.fulfill({
      json: {
        action: "commit",
        branch: "main",
        sharing: "direct",
        repo: "acme/knowledge",
        effective_title: "Share 1 new engram",
        changes: [{ path: "notes/a.md", kind: "added", last_author: null }],
      },
    }),
  );
  const bodies: Record<string, unknown>[] = [];
  await page.route(`**/api/v1/domains/${DOMAIN}/sync/share`, (route) => {
    // The dialog reads the share job on this path with a GET when it opens:
    // no share has run, so there is none.
    if (route.request().method() === "GET") {
      return route.fulfill({
        status: 404,
        contentType: "application/problem+json",
        body: JSON.stringify({
          type: "about:blank",
          status: 404,
          title: "Not Found",
          detail: "No share has run for this domain.",
        }),
      });
    }
    const body = route.request().postDataJSON() as Record<string, unknown>;
    bodies.push(body);
    return route.fulfill({
      json:
        body.as_proposal === true
          ? {
              outcome: "proposed",
              number: 12,
              url: "https://github.com/acme/knowledge/pull/12",
              summary: "Share 1 new engram",
            }
          : {
              outcome: "branch_protected",
              branch: "main",
              message: "Changes must be made through a pull request.",
              guidance:
                "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Share the same changes as a proposal instead: share_changes with as_proposal: true (crystalline origin share --proposal).",
              fallback: "proposal",
            },
    });
  });

  await page.goto(`d/${DOMAIN}`);
  const card = page.getByRole("region", { name: "Proposals" });
  await card.getByRole("button", { name: "Share changes" }).click();
  const dialog = page.getByRole("dialog", { name: /share/i });
  await dialog.getByRole("button", { name: "Commit to main" }).click();
  await expect(
    dialog.getByText(
      "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Share the same changes as a proposal instead.",
    ),
  ).toBeVisible();
  await dialog.getByRole("button", { name: "Share as a proposal" }).click();
  await expect(dialog.getByRole("link", { name: "#12" })).toBeVisible();
  expect(bodies).toHaveLength(2);
  expect(bodies[1]).toMatchObject({ as_proposal: true });
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

/** The reviewing domain `run-smoke.sh` set up, and its base snapshot. */
const REVIEW_DOMAIN = process.env.FLUID_E2E_REVIEW_DOMAIN ?? "drafting-desk";
const REVIEW_STATE = process.env.FLUID_E2E_REVIEW_STATE ?? "";
const REVIEW_ROOT = process.env.FLUID_E2E_REVIEW_ROOT ?? "";

/**
 * Play the team: write `text` as the team's copy of `path` in the base
 * snapshot, its stamp in the state and the file in the folder, which is what
 * a pull leaves. The daemon reads the snapshot from disk on every question,
 * and its watcher indexes the folder's file.
 */
function teamWrites(path: string, text: string): string {
  const bytes = Buffer.from(text, "utf8");
  writeFileSync(join(REVIEW_STATE, "base", path), bytes);
  writeFileSync(join(REVIEW_ROOT, path), bytes);
  const file = join(REVIEW_STATE, "state.json");
  const state = JSON.parse(readFileSync(file, "utf8")) as {
    files: Record<string, { sha256: string; size: number }>;
  };
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  state.files[path] = { sha256, size: bytes.length };
  writeFileSync(file, JSON.stringify(state, null, 2));
  return sha256;
}

test("a person settles a draft conflict in the browser", async ({
  page,
}, testInfo) => {
  // Real all the way down: three drafts written through the API, the team's
  // change written where a pull would leave it, and the three settled in the
  // dialog against the daemon's own draft routes. Each browser has its own
  // three pages, since both run against one daemon.
  expect(REVIEW_STATE, "run-smoke.sh names the base snapshot").not.toBe("");
  expect(REVIEW_ROOT, "run-smoke.sh names the folder").not.toBe("");
  const prefix = `notes/${testInfo.project.name}`;
  const paths = [`${prefix}-one.md`, `${prefix}-two.md`, `${prefix}-three.md`];
  const me = await page.request.get(`${BASE_PATH}/api/v1/auth/me`);
  const csrf = ((await me.json()) as { csrf: string }).csrf;
  const api = `${BASE_PATH}/api/v1/domains/${REVIEW_DOMAIN}`;
  const starts: Record<string, string> = {};
  for (const path of paths) {
    const permalink = path.replace(/\.md$/, "");
    const read = await page.request.get(`${api}/engrams/${permalink}`);
    expect(read.ok(), await read.text()).toBeTruthy();
    const detail = (await read.json()) as { content: string };
    starts[path] = detail.content;
    const saved = await page.request.put(`${api}/engrams/${permalink}`, {
      headers: {
        "X-CSRF-Token": csrf,
        "If-Match": read.headers().etag ?? "",
      },
      data: {
        content: detail.content.replace(
          `The start of ${path}.`,
          `My line in ${path}.`,
        ),
      },
    });
    expect(saved.ok(), await saved.text()).toBeTruthy();
  }
  const shown: Record<string, string> = {};
  for (const path of paths) {
    const start = starts[path] ?? "";
    shown[path] = teamWrites(
      path,
      start.replace(`The start of ${path}.`, `The team's line in ${path}.`),
    );
  }
  // The list the notice reads, straight from the daemon.
  const listed = await page.request.get(`${api}/drafts/conflicts`);
  expect(listed.ok(), await listed.text()).toBeTruthy();
  const list = (await listed.json()) as {
    conflicts: { path: string; kind: string }[];
    settle_note: string | null;
  };
  expect(list.settle_note).toBeNull();
  for (const path of paths) {
    expect(list.conflicts).toContainEqual(
      expect.objectContaining({ path, kind: "EditEdit" }),
    );
  }

  const bodies: Record<string, unknown>[] = [];
  page.on("request", (request) => {
    if (request.method() === "POST" && request.url().endsWith("/resolve")) {
      bodies.push(request.postDataJSON() as Record<string, unknown>);
    }
  });
  await page.goto(`d/${REVIEW_DOMAIN}`);
  const notice = page.getByRole("region", { name: "Your drafts" });
  await expect(notice).toContainText(
    `${String(list.conflicts.length)} of your drafts do not fit with the team's text. Settle them before you share.`,
  );

  const settle = async (path: string) => {
    await notice.getByRole("button", { name: path }).click();
    const dialog = page.getByRole("dialog", { name: "Settle conflict" });
    await expect(dialog.getByText("Your draft", { exact: true })).toBeVisible();
    await expect(
      dialog.getByText("The team's text", { exact: true }),
    ).toBeVisible();
    await expect(dialog.getByText(`My line in ${path}.`)).toBeVisible();
    await expect(dialog.getByText(`The team's line in ${path}.`)).toBeVisible();
    await expect(dialog).toHaveAccessibleDescription(
      `You and the team changed the same lines of ${path}.`,
    );
    return dialog;
  };
  const [one, two, three] = paths as [string, string, string];

  let dialog = await settle(one);
  await dialog.getByRole("button", { name: "Keep mine" }).click();
  await expect(dialog).toBeHidden();

  dialog = await settle(two);
  await dialog.getByRole("button", { name: "Take theirs" }).click();
  await expect(dialog).toBeHidden();

  dialog = await settle(three);
  await dialog.getByRole("button", { name: "Edit merged" }).click();
  const merged = dialog.getByLabel("Merged content");
  const mergedText = (starts[three] ?? "").replace(
    `The start of ${three}.`,
    "My line and the team's line.",
  );
  await merged.fill(mergedText);
  await dialog.getByRole("button", { name: "Save merged" }).click();
  await expect(dialog).toBeHidden();

  // Each named the team side it was shown, so a newer one would be refused.
  expect(bodies).toEqual([
    { resolution: "mine", expected_upstream_sha256: shown[one] },
    { resolution: "theirs", expected_upstream_sha256: shown[two] },
    {
      resolution: "merged",
      content: mergedText,
      expected_upstream_sha256: shown[three],
    },
  ]);
  // What the daemon holds now: her text, the team's, and the merge.
  const reads = async (path: string) => {
    const read = await page.request.get(
      `${api}/engrams/${path.replace(/\.md$/, "")}`,
    );
    expect(read.ok(), await read.text()).toBeTruthy();
    return ((await read.json()) as { content: string }).content;
  };
  expect(await reads(one)).toContain(`My line in ${one}.`);
  // Her draft ended: she reads the folder, once its watcher indexed it.
  await expect.poll(() => reads(two)).toContain(`The team's line in ${two}.`);
  expect(await reads(three)).toContain("My line and the team's line.");
  const left = await page.request.get(`${api}/drafts/conflicts`);
  const after = (await left.json()) as { conflicts: { path: string }[] };
  for (const path of paths) {
    expect(after.conflicts.map((conflict) => conflict.path)).not.toContain(
      path,
    );
  }
  if (after.conflicts.length === 0) {
    await expect(notice).toBeHidden();
  }
});

test("an undeclared MANIFEST section explains itself and can be started", async ({
  page,
}) => {
  // The fixture MANIFEST declares Scope and When to Use and nothing else, so
  // Tag aliases is the box with nothing in it. What it says and the example it
  // shows are the server's own registry, which is the half a jsdom test cannot
  // reach: there the payload is a fixture, here it is the daemon. The
  // configuration sections are started from the domain's settings screen.
  await page.goto(`d/${DOMAIN}/settings`);
  const aliases = page.getByRole("region", { name: "Tag aliases" });
  await expect(
    aliases.getByText(/Spellings that fold into one canonical tag/),
  ).toBeVisible();

  await aliases.getByRole("button", { name: "Add Tag Aliases" }).click();

  // The editor, with the section appended to the buffer and nothing saved.
  await expect(
    page.getByRole("heading", { name: `Editing ${DOMAIN} MANIFEST` }),
  ).toBeVisible();
  await expect(page.getByLabel("MANIFEST source")).toContainText(
    "## Tag Aliases",
  );
  await expect(page.getByText("Unsaved changes")).toBeVisible();
});

test("a changed domain name in the MANIFEST editor asks what it means", async ({
  page,
}) => {
  // The three answers on a real buffer. The saves and the rename are answered
  // here rather than by the daemon: a rename would move the domain every
  // later test reads, and what this proves is the dialog and what each button
  // sends, not the engine's rename.
  const puts: Record<string, unknown>[] = [];
  const renames: Record<string, unknown>[] = [];
  await page.route(`**/api/v1/domains/${DOMAIN}/manifest`, async (route) => {
    if (route.request().method() !== "PUT") {
      return route.fallback();
    }
    const body = route.request().postDataJSON() as Record<string, unknown>;
    puts.push(body);
    return route.fulfill({ json: { markdown: body.markdown, checksum: "x" } });
  });
  await page.route(`**/api/v1/domains/${DOMAIN}/rename`, (route) => {
    renames.push(route.request().postDataJSON() as Record<string, unknown>);
    return route.fulfill({
      json: {
        domain: "renamed-smoke",
        previous: DOMAIN,
        local_only: false,
        manifest_written: true,
        manifest_draft: false,
        rewritten: [],
        left_behind: [],
        aliases: [DOMAIN],
        shadows: [],
      },
    });
  });
  const dialogName = "You changed the domain name";
  const typeName = async () => {
    await page.goto(`d/${DOMAIN}/manifest/edit`);
    const editor = page.getByLabel("MANIFEST source");
    await editor.click();
    await page.keyboard.press("ControlOrMeta+Home");
    await page.keyboard.press("End");
    await page.keyboard.type("\ndomain_name: renamed-smoke");
    await expect(page.getByText("Unsaved changes")).toBeVisible();
    await page.getByRole("button", { name: "Save", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: dialogName });
    await expect(dialog).toBeVisible();
    await expect(
      dialog.getByText(
        `The MANIFEST now says renamed-smoke instead of ${DOMAIN}.`,
      ),
    ).toBeVisible();
    expect(puts).toHaveLength(0);
    return { editor, dialog };
  };

  // Undo: the old name goes back into the buffer and nothing is saved.
  const first = await typeName();
  const editor = first.editor;
  let dialog = first.dialog;
  await dialog.getByRole("button", { name: "Undo the name change" }).click();
  await expect(editor).not.toContainText("renamed-smoke");
  await expect(editor).toContainText(`domain_name: ${DOMAIN}`);
  expect(puts).toHaveLength(0);

  // Save without renaming: the text as typed, with rename: keep.
  dialog = (await typeName()).dialog;
  await dialog.getByRole("button", { name: "Save without renaming" }).click();
  await expect(page.getByText("Saved", { exact: true })).toBeVisible();
  expect(puts).toHaveLength(1);
  expect(puts[0]).toMatchObject({ rename: "keep" });
  expect(String(puts[0]?.markdown)).toContain("domain_name: renamed-smoke");
  expect(renames).toHaveLength(0);

  // Rename the domain: saved under the old name, then renamed, then the
  // engram view of the new name.
  puts.length = 0;
  dialog = (await typeName()).dialog;
  await dialog.getByRole("button", { name: "Rename the domain" }).click();
  await expect(page).toHaveURL(/\/d\/renamed-smoke/);
  expect(puts).toHaveLength(1);
  expect(puts[0]).not.toHaveProperty("rename");
  expect(String(puts[0]?.markdown)).toContain(`domain_name: ${DOMAIN}`);
  expect(renames).toEqual([{ name: "renamed-smoke", local_only: false }]);
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("an engram renders its mermaid fence as a diagram", async ({ page }) => {
  await openEngram(page, "Lantern Protocol");

  // Mermaid names the SVG after the element it rendered into, so this is the
  // diagram itself rather than any other picture on the page. A fence mermaid
  // refuses falls back to a <pre> of its source, which this would not match.
  await expect(page.locator('article svg[id^="mermaid-"]')).toBeVisible();
});

test("an engram draws no HTML comment, and a heading first in a quote or an item sits at its top", async ({
  page,
}) => {
  await openEngram(page, "Lantern Protocol");
  const article = page.locator("main article").first();
  await expect(article).toContainText("The light stays lit");
  await expect(article).not.toContainText("sources:");
  await expect(article).not.toContainText("checked in March");
  await expect(article).not.toContainText("<!--");
  const top = (name: string) =>
    article
      .getByRole("heading", { name })
      .evaluate((el) => getComputedStyle(el).marginTop);
  // The first thing in a quote or a list item has no space above it, as
  // before the print sheet grouped headings; a heading of the page keeps its.
  expect(await top("Night handover")).toBe("0px");
  expect(await top("Sign the log")).toBe("0px");
  expect(await top("Observations")).not.toBe("0px");
});

test("a multi-segment permalink loads from the address bar", async ({
  page,
}) => {
  await page.goto(`d/${DOMAIN}/e/${DEEP_PERMALINK}`);

  await expect(engramTitle(page)).toHaveText("Deep Gamma Note");
  // The trail is where the address the URL carried is echoed now, one crumb
  // per folder rather than the permalink as one string. Scoped to the screen:
  // the body of this fixture quotes its own permalink in a code span, so an
  // unscoped match would be a race between the two.
  const trail = page
    .locator("main")
    .getByRole("navigation", { name: "Breadcrumb" });
  await expect(trail).toContainText("deep");
  await expect(trail.getByText("Deep Gamma Note")).toBeVisible();

  // The base tag must not turn an in-page link into a trip to the home page.
  const before = new URL(page.url()).pathname;
  const jump = page.locator("main").getByRole("link", { name: "observations" });
  await expect(jump).toHaveAttribute("href", `${before}#observations`);
  await jump.click();
  expect(new URL(page.url()).pathname).toBe(before);
  expect(new URL(page.url()).hash).toBe("#observations");
  await expect(engramTitle(page)).toHaveText("Deep Gamma Note");

  // Nor may it break a diagram's arrowheads: each edge names its marker by a
  // fragment, `url(#...)`, which has to resolve inside this page and not
  // against the base. The marker has to exist in the same SVG, and the
  // computed style has to point at it rather than at another document.
  const diagram = page.locator('article svg[id^="mermaid-"]');
  await expect(diagram).toBeVisible();
  const markers = await diagram.evaluate((svg) =>
    Array.from(svg.querySelectorAll("path[marker-end]")).map((path) => {
      const attribute = path.getAttribute("marker-end") ?? "";
      const id = /^url\(#(.+)\)$/.exec(attribute)?.[1] ?? "";
      return {
        attribute,
        found:
          id !== "" &&
          svg.querySelector(`marker[id="${CSS.escape(id)}"]`) !== null,
        computed: getComputedStyle(path).markerEnd,
        id,
      };
    }),
  );
  expect(markers.length).toBeGreaterThan(0);
  for (const marker of markers) {
    expect(marker.found, marker.attribute).toBe(true);
    expect(marker.computed).not.toBe("none");
    expect(marker.computed).toBe(`url("#${marker.id}")`);
  }
});

test("a search finds an engram by what is in it", async ({ page }) => {
  await page
    .getByRole("searchbox", { name: "Search", exact: true })
    .fill("Lantern");
  await page.keyboard.press("Enter");

  await expect(page).toHaveURL(/\/search\?q=Lantern/);
  await expect(
    page.getByRole("link", { name: /^Lantern Protocol, / }),
  ).toBeVisible();
});

test("a read-only domain shows its lock and offers no edit until the owner switches it off", async ({
  page,
}) => {
  await page.goto(`d/${LOCKED_DOMAIN}`);
  await expect(page.getByText("read-only", { exact: true })).toBeVisible();
  // Exact: the policies card's sr-only reasons hold the same words inside
  // the longer sentence, one per disabled select.
  await expect(
    page.getByText(
      "its owner or a manager switches read_only off in the domain policies",
      {
        exact: true,
      },
    ),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "New engram" })).toHaveCount(0);

  await page.getByRole("link", { name: /^Ledger, / }).click();
  await expect(engramTitle(page)).toHaveText("Ledger");
  await expect(page.getByText("read-only", { exact: true })).toBeVisible();
  await expect(page.getByRole("link", { name: "Edit" })).toHaveCount(0);

  // The owner (the smoke's admin) switches it off in the domain policies,
  // on the domain's settings screen...
  await page.goto(`d/${LOCKED_DOMAIN}/settings`);
  const policies = page.getByRole("region", { name: "Domain policies" });
  const lock = policies.getByRole("combobox", { name: "read_only" });
  await lock.selectOption("off");
  await expect(lock).toHaveValue("off");
  await page.goto(`d/${LOCKED_DOMAIN}`);
  await expect(page.getByRole("button", { name: "New engram" })).toBeVisible();
  await expect(page.getByText("read-only", { exact: true })).toHaveCount(0);

  // ...and on again, which asks first, so the journey ends as it started.
  await page.goto(`d/${LOCKED_DOMAIN}/settings`);
  await lock.selectOption("on");
  await policies.getByRole("button", { name: "Turn on read-only" }).click();
  await expect(lock).toHaveValue("on");
  await page.goto(`d/${LOCKED_DOMAIN}`);
  await expect(page.getByText("read-only", { exact: true })).toBeVisible();
});

test("the neighborhood graph draws a canvas", async ({ page }) => {
  await openEngram(page, "Lantern Protocol");

  // The switches live in the details rail's Explore block.
  const explore = page.getByRole("region", { name: "Explore" });
  await explore.getByRole("button", { name: "Show the neighborhood" }).click();
  // The drawing arrives with a lazy chunk, so the canvas is what says the
  // renderer both loaded and attached.
  await expect(page.locator("canvas").first()).toBeVisible();
  // The same neighborhood in text sits behind a disclosure, closed to begin
  // with, so the picture is the answer on the screen and the reading of it is
  // one click away.
  await page.getByRole("button", { name: "Edges as text" }).click();
  await expect(
    page.getByRole("list", { name: "Connections in this neighborhood" }),
  ).toBeVisible();

  // And the same neighborhood on its own screen, which is a different route
  // reading the same payload.
  await page.getByRole("link", { name: "Open the full view" }).click();
  await expect(page).toHaveURL(/\/graph\?anchor=/);
  await expect(page.locator("canvas").first()).toBeVisible();
});

test("the command palette opens on the keyboard and jumps", async ({
  page,
}) => {
  // ControlOrMeta is Cmd on a Mac and Ctrl elsewhere, which is exactly the pair
  // the palette listens for.
  await page.keyboard.press("ControlOrMeta+k");

  const palette = page.getByPlaceholder(
    "Jump to a domain, or find an engram by title",
  );
  await expect(palette).toBeVisible();

  await palette.fill(DOMAIN);
  await page.getByRole("option", { name: new RegExp(`^${DOMAIN}`) }).click();

  await expect(page).toHaveURL(new RegExp(`/d/${DOMAIN}$`));
  await expect(
    page.getByRole("heading", { name: DOMAIN, level: 1 }),
  ).toBeVisible();
});

test("the command palette recovers when its chunk fails once", async ({
  page,
}) => {
  // The first request for the palette's chunk is refused, as a dropped
  // connection would; every later one goes through.
  let refused = 0;
  await page.route(/CommandPaletteBody-[^/]*\.js$/, async (route) => {
    if (refused === 0) {
      refused += 1;
      await route.abort("failed");
      return;
    }
    await route.continue();
  });

  await page.keyboard.press("ControlOrMeta+k");

  const card = page.getByRole("dialog", { name: "Not loaded" });
  await expect(card).toBeVisible();
  await expect(card.getByRole("button", { name: "Try again" })).toBeFocused();

  await card.getByRole("button", { name: "Try again" }).click();

  await expect(
    page.getByPlaceholder("Jump to a domain, or find an engram by title"),
  ).toBeVisible();
  expect(refused).toBe(1);
});

test("an engram is created, edited, saved and retired", async ({ page }) => {
  await page
    .locator("main")
    .getByRole("link", { name: DOMAIN, exact: true })
    .click();
  await page.getByRole("button", { name: "New engram" }).click();
  await page.getByLabel("Title").fill("Smoke Journey");
  await page.getByRole("button", { name: "Create" }).click();

  // Straight into the editor; the buffer opens on the minimal document.
  const source = page.getByLabel("Engram source");
  await expect(source).toBeVisible();
  await source.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.type("A smoke-written line.");

  // A tag is a hard requirement (E004), and a freshly created engram carries
  // none: the frontmatter form's own field is what clears it, the same way
  // an author would.
  const addTag = page.getByLabel("Add tag");
  await addTag.fill("smoke");
  await addTag.press("Enter");

  // Save waits for the validation gate to clear, then lands. The Save
  // button stands only on a solo buffer with unsaved text; in a room the
  // server saves on its own and Mod-S flushes it, so the keyboard is the one
  // way that reaches both surfaces.
  const saveButton = page.getByRole("button", { name: "Save" });
  if ((await saveButton.count()) > 0) {
    await expect(saveButton).toBeEnabled();
    await saveButton.click();
  } else {
    await source.press("ControlOrMeta+s");
  }
  await expect(page.getByText("Saved", { exact: true })).toBeVisible();

  // The read view shows what was written. Done wears whichever shape the
  // surface earns: a link in a room, where the server owns the write and
  // leaving is all this control can promise, and a button on the solo
  // surface, where it asks about unsaved text before it goes. The save above
  // left this buffer clean either way, so it has nothing to ask about and
  // leaves at once - and this journey reaches whichever shape the daemon
  // gives it a room for.
  await page
    .getByRole("link", { name: "Done", exact: true })
    .or(page.getByRole("button", { name: "Done", exact: true }))
    .click();
  await expect(engramTitle(page)).toHaveText("Smoke Journey");
  await expect(page.locator("article")).toContainText("A smoke-written line.");

  // And the guided retirement fades it, from the header's overflow menu:
  // editing is the one control the header carries, everything else is a row
  // in there.
  await page.getByRole("button", { name: "More actions" }).click();
  await page.getByRole("menuitem", { name: "Retire" }).click();
  await page.getByRole("radio", { name: "archived" }).click();
  await page.getByRole("button", { name: "Retire engram" }).click();
  await expect(page.getByRole("note")).toContainText(/archived/i);
});

test("two browsers co-edit one engram and the save lands once", async ({
  browser,
}) => {
  // Two isolated sessions: different accounts, different cookie jars.
  const contextA = await browser.newContext();
  const contextB = await browser.newContext();
  const pageA = await contextA.newPage();
  const pageB = await contextB.newPage();
  await signIn(pageA);
  await signIn(pageB, PEER, PEER_PASSWORD);

  // "Tide Tables" is a fixture engram (permalink tide-tables) that only this
  // test and the next one change, one after the other. The copy under edit is
  // the scratch one `run-smoke.sh` made; the checked-in fixture is untouched.
  await openEngram(pageA, "Tide Tables");
  await pageA.getByRole("link", { name: "Edit" }).click();
  await openEngram(pageB, "Tide Tables");
  await pageB.getByRole("link", { name: "Edit" }).click();

  const editorA = pageA.getByRole("textbox", { name: "Engram source" });
  const editorB = pageB.getByRole("textbox", { name: "Engram source" });
  await expect(editorA).toBeVisible();
  await expect(editorB).toBeVisible();

  // Presence: each side lists the other by display name, and BOTH remote
  // cursors are visible - the spec's own wording. A cursor renders on the
  // OTHER browser once its owner focuses the buffer.
  // The avatars show initials; the list's own name carries every name, one
  // entry each, the local author marked "(you)".
  const listed = (name: string) => new RegExp(`(?:: |, )${name}(?:,|$)`);
  await expect(presence(pageA)).toHaveAccessibleName(listed(PEER));
  await expect(presence(pageB)).toHaveAccessibleName(listed(USER));
  await editorA.click();
  await expect(pageB.locator(".cm-ySelectionCaret")).toBeVisible();
  await editorB.click();
  await expect(pageA.locator(".cm-ySelectionCaret")).toBeVisible();

  // The version on disk before anyone types, read now rather than after the
  // edit: the server saves a room on its own debounce, so a "before" taken
  // once the text had already moved would be racing that timer for which
  // checksum it caught.
  const detail = () =>
    pageA.request
      .get(`${BASE_PATH}/api/v1/domains/${DOMAIN}/engrams/tide-tables`)
      .then(
        (response) =>
          response.json() as Promise<{ checksum: string; content: string }>,
      );
  const before = await detail();

  // An edit from A appears at B without B doing anything. Typed at the
  // document END - text ahead of the frontmatter would trip the save gate -
  // placed deterministically on every platform: select-all, then ArrowRight
  // collapses the selection to the end (macOS has no reliable Ctrl+End).
  await editorA.click();
  await pageA.keyboard.press("ControlOrMeta+A");
  await pageA.keyboard.press("ArrowRight");
  await editorA.pressSequentially("smoke-collab line");
  await expect(editorB).toContainText("smoke-collab line");

  // The save lands once. Do NOT assert on the "Saved" text: saveState starts
  // "ok", so "Saved" renders before any save ever runs. The served detail is
  // the truth: the checksum moves off the pre-edit value, the file carries the
  // typed line exactly once - two copies would be the shared document applied
  // twice - and then everything holds steady while the room idles past its
  // debounce.
  // No Save button in a room: the server saves on its own, and Mod-S asks
  // it to now.
  await expect(pageA.getByRole("button", { name: "Save" })).toHaveCount(0);
  await editorA.press("ControlOrMeta+s");
  await expect
    .poll(async () => (await detail()).content)
    .toContain("smoke-collab line");
  const first = await detail();
  expect(first.checksum).not.toBe(before.checksum);
  expect(first.content.split("smoke-collab line").length - 1).toBe(1);
  await pageA.waitForTimeout(3000); // longer than the server debounce
  const second = await detail();
  expect(second.checksum).toBe(first.checksum);
  expect(second.content).toBe(first.content);

  await contextA.close();
  await contextB.close();
});

test("a lost network is said while somebody edits, and the text is saved after it", async ({
  page,
  context,
}) => {
  await openEngram(page, "Tide Tables");
  await page.getByRole("link", { name: "Edit" }).click();
  const editor = page.getByRole("textbox", { name: "Engram source" });
  await expect(editor).toBeVisible();
  await expect(presence(page)).toBeVisible();
  // To the document's end, as in the journey above, and before the network
  // goes: the first selection loads the floating bar's chunk.
  await editor.click();
  await page.keyboard.press("ControlOrMeta+A");
  await page.keyboard.press("ArrowRight");

  // Chromium then holds the frames of the open WebSocket and sends no close
  // event, as when a laptop loses its Wi-Fi.
  await context.setOffline(true);
  const line = `typed without a network ${String(Date.now())}`;
  await editor.pressSequentially(line);
  await expect(
    page.getByText("Offline, kept on this device", { exact: true }),
  ).toBeVisible({ timeout: 10_000 });

  await context.setOffline(false);
  await expect(page.getByText("Saved", { exact: true })).toBeVisible({
    timeout: 20_000,
  });
  await page.reload();
  await expect(editor).toContainText(line);
  const text = (await editor.textContent()) ?? "";
  expect(text.split(line).length - 1).toBe(1);
});

/**
 * Last in the file on purpose: this is the one journey that changes what the
 * instance holds. It registers a domain of its own, fills it from a copy of
 * the fixture domain and unregisters it again, and it never writes to the
 * fixture domain the journeys above read - the archive it takes from there is
 * a download, which is a read. Anything appended after this one would run
 * against a world it has moved.
 */
test("a domain is registered, filled from an archive and unregistered", async ({
  page,
}) => {
  // The home screen's own launcher. The sidebar's one yields here - Layout
  // leaves it out on "/" so the two never sit on one page - which is what
  // makes the button on this screen the only "New domain" to press.
  await page.getByRole("button", { name: "New domain" }).click();
  await page.getByLabel("Name", { exact: true }).fill(RESTORE_DOMAIN);
  await page.getByRole("button", { name: "Create domain" }).click();
  // Registering lands on the new domain's own screen, empty and addressable.
  await expect(
    page.getByRole("heading", { name: RESTORE_DOMAIN, level: 1 }),
  ).toBeVisible();

  // The fixture domain's archive, saved by the browser itself: the control is
  // an anchor carrying `download`, so this is a real save of a real zip rather
  // than a fetch the app holds in memory.
  //
  // Reached the way every other journey reaches a domain: from the home screen
  // and its card. Inside a domain the sidebar is that domain's own tree rather
  // than the listing, and `All domains` in the top bar's switcher is the way
  // back out of it.
  await page
    .getByRole("button", { name: `${RESTORE_DOMAIN}, switch domain` })
    .click();
  await page.getByRole("menuitem", { name: /^All domains/ }).click();
  await page
    .locator("main")
    .getByRole("link", { name: DOMAIN, exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: DOMAIN, level: 1 }),
  ).toBeVisible();
  // A row of the front page's More actions menu.
  await page.getByRole("button", { name: "More actions" }).click();
  const [download] = await Promise.all([
    page.waitForEvent("download"),
    page.getByRole("menuitem", { name: "Download archive" }).click(),
  ]);
  expect(download.suggestedFilename()).toBe(`${DOMAIN}-archive.zip`);
  const archivePath = await download.path();

  // And straight back up into the new domain: a dry run first, which is the
  // whole point of the two-step dialog, then the write it described.
  await page.getByRole("button", { name: `${DOMAIN}, switch domain` }).click();
  await page.getByRole("menuitem", { name: /^All domains/ }).click();
  await page
    .locator("main")
    .getByRole("link", { name: RESTORE_DOMAIN, exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: RESTORE_DOMAIN, level: 1 }),
  ).toBeVisible();
  await page.getByRole("button", { name: "More actions" }).click();
  await page.getByRole("menuitem", { name: "Import archive" }).click();
  await page.getByLabel("Archive file").setInputFiles(archivePath);
  await page.getByRole("button", { name: "Preview" }).click();

  // The MANIFEST is the entry that proves the report is the server's own
  // reading of the archive rather than a list of file names: a domain keeps
  // the manifest it has, so an archive's is ignored at any depth.
  await expect(
    page
      .getByRole("table", { name: "What an import would do" })
      .getByRole("row", { name: /MANIFEST\.md/ }),
  ).toContainText("ignored");

  // `Import` exactly, which is the only control here that writes.
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect(
    page.getByRole("table", { name: "What the import did" }),
  ).toBeVisible();
  await expect(page.getByText(/\d+ written, \d+ skipped/)).toBeVisible();
  await page.getByRole("button", { name: "Close" }).click();

  // The engrams really landed, asked of the API rather than of the screen that
  // just claimed it (journey 8's pattern). Polled, because a written file is
  // indexed a moment after it is written and the listing is the index talking.
  await expect
    .poll(
      async () =>
        (
          await page.request.get(
            // Past the listing's default page of 10: the archive holds more.
            `${BASE_PATH}/api/v1/domains/${RESTORE_DOMAIN}/engrams?limit=100`,
          )
        ).text(),
      { timeout: 30_000 },
    )
    .toContain("lantern-protocol");

  // Unregistering, behind the second press that says what is lost - and what
  // is not: the files stay, which is the sentence the spec pins. The control
  // lives in the danger zone, behind the domain's own name typed into the
  // field it opens, on the domain's settings screen, reached from the menu.
  await page.getByRole("button", { name: "More actions" }).click();
  await page.getByRole("menuitem", { name: "Domain settings" }).click();
  const dangerZone = page.getByRole("region", { name: "Danger zone" });
  await dangerZone.getByRole("button", { name: "Unregister domain" }).click();
  await expect(dangerZone.getByText(/files stay on disk/i)).toBeVisible();
  await dangerZone
    .getByLabel(new RegExp(`Type ${RESTORE_DOMAIN} to confirm`))
    .fill(RESTORE_DOMAIN);
  await dangerZone.getByRole("button", { name: "Confirm unregister" }).click();

  // Nowhere to stay: the address is a wrong address now, so the app leaves.
  // The home page is the base itself: `/` at the root, the bare base path
  // under one, since the router renders its basename without a slash.
  await expect(page).toHaveURL(
    (url) => url.pathname === (BASE_PATH === "" ? "/" : BASE_PATH),
  );
  const domains = await page.request.get(`${BASE_PATH}/api/v1/domains`);
  expect(domains.ok()).toBeTruthy();
  expect(await domains.text()).not.toContain(RESTORE_DOMAIN);
});

/** What the station journey leaves on the page: the screens it saw, in order. */
interface StationScreens {
  stationScreens: string[];
}

test("the station launches from the C64 screen and returns to the same page", async ({
  page,
}) => {
  // The station is the one journey that loads a whole game: its lazy chunk,
  // a WebGL context and a generated room. Each of those waits below has been
  // seen to outrun the 15 s default on a machine under heavy load, so the
  // three launch waits get a bounded 45 s of their own and the journey 150 s.
  // A launch that never completes still fails, just later.
  test.setTimeout(150_000);
  const LAUNCH = { timeout: 45_000 };
  // Signed in by `beforeEach`.
  const route = `/d/${DOMAIN}/e/${DEEP_PERMALINK}`;
  // Relative, so the goto stays under the base; `route` keeps its slash for
  // the address assertions below.
  await page.goto(route.slice(1));
  // The gem: the first element inside the header's home link, which the
  // router renders as the base path itself under a path.
  await page
    .locator(`header a[href="${BASE_PATH === "" ? "/" : BASE_PATH}"] > span`)
    .first()
    .click({ clickCount: 3 });
  await expect(
    page.getByRole("dialog", { name: "About Crystalline" }),
  ).toBeVisible();
  await page.evaluate(() => {
    const seen: string[] = [];
    (window as unknown as StationScreens).stationScreens = seen;
    new MutationObserver(() => {
      for (const label of ["Opening", "Connecting"]) {
        if (
          !seen.includes(label) &&
          document.querySelector(`[role="dialog"][aria-label="${label}"]`)
        ) {
          seen.push(label);
        }
      }
    }).observe(document.body, { childList: true, subtree: true });
  });
  await page.getByRole("link", { name: 'LOAD"GAME",8,1' }).click();
  await expect(page).toHaveURL(new RegExp(`/%CF%80${route}$`), LAUNCH);
  await expect(page.locator("canvas")).toBeVisible(LAUNCH);
  await expect(page.getByText("?DEVICE NOT PRESENT ERROR")).toHaveCount(0);
  // Log the renderer once, so the CI job shows what drew the canvas.
  const renderer = await page.evaluate(() => {
    const gl = document.createElement("canvas").getContext("webgl2");
    const info = gl?.getExtension("WEBGL_debug_renderer_info");
    return gl && info
      ? String(gl.getParameter(info.UNMASKED_RENDERER_WEBGL))
      : "no webgl2";
  });
  console.log(`renderer: ${renderer}`);
  // The opening question shows first, since the launch's click primed the
  // sound; the connecting screen follows. Both end on their own within
  // seconds, and on a loaded machine the room can land before a polled look
  // at either one, so the page records them and the keys skip what is up.
  // That a key skips each screen is pinned in ExploreRoute.test.tsx.
  await expect
    .poll(async () => {
      await page.keyboard.press("Shift");
      return page.evaluate(
        () => (window as unknown as StationScreens).stationScreens,
      );
    }, LAUNCH)
    .toEqual(["Opening", "Connecting"]);
  await page.keyboard.press("Shift");
  await expect(page.getByRole("dialog", { name: "Connecting" })).toHaveCount(
    0,
    LAUNCH,
  );
  // Wait for the room to land before pausing: the HUD's status line leads
  // with the room's title once the room is entered (before that it holds
  // only the mouse hint).
  await expect(page.locator('[data-hud="status"]')).toContainText(
    "DEEP GAMMA NOTE",
    LAUNCH,
  );
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog", { name: "Paused" })).toBeVisible();
  await page.getByRole("button", { name: "RUN/STOP (ESC)" }).click();
  await expect(page).toHaveURL(new RegExp(`${route}$`));
  await expect(page).not.toHaveURL(/%CF%80/);
});
