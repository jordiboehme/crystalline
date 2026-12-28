/**
 * The Administration area against a real daemon: `/admin` opens General, the
 * side navigation moves between its pages, and the addresses the admin pages
 * had before it (`/users`, `/settings/github`) lead on with their query and
 * under the base path. The server's own landing after a GitHub App install
 * sends the browser there too.
 *
 * Taking over the Reflections of several domains and moving an evolve home
 * alone are at the end. The daemon of the smoke reaches no GitHub, so only the
 * empty page is real; both journeys run in the real browser against answers
 * this file gives.
 *
 * Shares the admin account and daemon `run-smoke.sh` sets up; run it the same
 * way (`bash fluid/e2e/run-smoke.sh e2e/admin.spec.ts`), and once more with
 * `FLUID_E2E_BASE_PATH=/crystalline` for the base path.
 */

import type { Page } from "@playwright/test";
import { expect, test } from "@playwright/test";

const USER = process.env.FLUID_E2E_USER ?? "smoke";
const BASE_PATH = process.env.FLUID_E2E_BASE_PATH ?? "";
const PASSWORD = process.env.FLUID_E2E_PASSWORD ?? "smoke-password";

/** Sign in and land on the home screen, the same way the smoke suite does. */
async function signIn(page: Page): Promise<void> {
  await page.goto("./");
  await expect(page).toHaveURL((url) => url.pathname === `${BASE_PATH}/login`);

  await page.getByLabel("Name", { exact: true }).fill(USER);
  await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
  await page.getByRole("button", { name: "Log in" }).click();

  await expect(
    page.getByRole("heading", { name: "Home", level: 1 }),
  ).toBeVisible();
}

test.describe("the Administration area", () => {
  test.use({ viewport: { width: 1280, height: 800 } });

  test("opens on General and moves between its pages", async ({ page }) => {
    await signIn(page);
    await page.goto("admin");

    await expect(page).toHaveURL(
      (url) => url.pathname === `${BASE_PATH}/admin/general`,
    );
    await expect(
      page.getByRole("heading", { name: "General", level: 1 }),
    ).toBeVisible();
    const nav = page.getByRole("navigation", { name: "Administration" });
    await expect(nav.getByRole("link", { name: "General" })).toHaveAttribute(
      "aria-current",
      "page",
    );

    await nav.getByRole("link", { name: "Users" }).click();
    await expect(
      page.getByRole("heading", { name: "Users", level: 1 }),
    ).toBeVisible();
    await expect(page).toHaveURL(
      (url) => url.pathname === `${BASE_PATH}/admin/users`,
    );
    await expect(nav.getByRole("link", { name: "Users" })).toHaveAttribute(
      "aria-current",
      "page",
    );

    const listed = page.waitForResponse((response) =>
      response.url().endsWith("/api/v1/reflection/takeovers"),
    );
    await nav.getByRole("link", { name: "Move homes here" }).click();
    await expect(
      page.getByRole("heading", { name: "Move homes here", level: 1 }),
    ).toBeVisible();
    expect((await listed).status()).toBe(200);
    expect(await (await listed).json()).toEqual({ domains: [] });
    await expect(page.getByText("There is nothing to take over")).toBeVisible();

    await nav.getByRole("link", { name: "Maintenance" }).click();
    await expect(page).toHaveURL(
      (url) => url.pathname === `${BASE_PATH}/maintenance`,
    );
  });

  test("the old addresses lead on with their query", async ({ page }) => {
    await signIn(page);

    await page.goto("users?keep=1#here");
    await expect(
      page.getByRole("heading", { name: "Users", level: 1 }),
    ).toBeVisible();
    await expect(page).toHaveURL(
      (url) =>
        url.pathname === `${BASE_PATH}/admin/users` &&
        url.search === "?keep=1" &&
        url.hash === "#here",
    );

    await page.goto("settings/github?keep=2");
    await expect(
      page.getByRole("heading", { name: "GitHub connection", level: 1 }),
    ).toBeVisible();
    await expect(page).toHaveURL(
      (url) =>
        url.pathname === `${BASE_PATH}/admin/github` &&
        url.search === "?keep=2",
    );
  });

  test("the server's GitHub App landing goes to the area", async ({ page }) => {
    await signIn(page);
    const response = await page.request.get(
      `${BASE_PATH}/api/v1/github/app/setup`,
      {
        maxRedirects: 0,
      },
    );
    expect(response.status()).toBe(303);
    expect(response.headers()["location"]).toBe(
      `${BASE_PATH}/admin/github?app=installed`,
    );
  });
});

test.describe("the Administration area at drawer width", () => {
  test.use({ viewport: { width: 390, height: 844 } });

  test("a select stands in for the side navigation", async ({ page }) => {
    await signIn(page);
    await page.goto("admin/general");

    await expect(
      page.getByRole("navigation", { name: "Administration" }),
    ).toBeHidden();
    await page
      .getByRole("combobox", { name: "Administration page" })
      .selectOption({ label: "Invites" });
    await expect(
      page.getByRole("heading", { name: "Invites", level: 1 }),
    ).toBeVisible();
    await expect(page).toHaveURL(
      (url) => url.pathname === `${BASE_PATH}/admin/invites`,
    );
  });
  test("a failed read's details line wraps inside the narrow screen", async ({
    page,
  }) => {
    // A proxy answers the list with a 502 and an id far longer than the
    // screen is wide: the line must wrap, not push the page sideways.
    const id = "edge-".padEnd(64, "0123456789abcdef");
    await page.route("**/api/v1/invites", (route) =>
      route.request().method() === "GET"
        ? route.fulfill({
            status: 502,
            contentType: "text/html",
            headers: { "x-request-id": id },
            body: "<html>Bad Gateway</html>",
          })
        : route.fallback(),
    );
    await signIn(page);
    await page.goto("admin/invites");

    const line = page.getByText(/^HTTP 502 - GET \/invites - /);
    await expect(line).toBeVisible();
    await expect(line).toContainText(`request ${id}`);
    await expect(
      page.getByRole("button", { name: "Copy details" }),
    ).toBeVisible();
    const fits = await line.evaluate(
      (node) => node.getBoundingClientRect().right <= window.innerWidth,
    );
    expect(fits).toBe(true);
    const sideways = await page.evaluate(
      () => document.documentElement.scrollWidth > window.innerWidth,
    );
    expect(sideways).toBe(false);
  });
});

const OLD = "https://old.example.com";
const OLDER = "https://older.example.com";

/**
 * Answers for the takeovers of five domains: two of one old server, one of
 * another, one that is refused and one that runs already. `sent` names every
 * request in order.
 */
async function serveTakeovers(page: Page): Promise<string[]> {
  const none = {
    step: "none",
    mode: "take_over",
    refusal: null as string | null,
    number: null as number | null,
    url: null as string | null,
    old_home: null,
    files: 0,
    set_aside: null,
    finished_at: null,
    last_error: null,
    next_try: null,
    can_cancel: false,
  };
  const waiting = {
    ...none,
    step: "waiting_merge",
    number: 7,
    url: "https://github.com/acme/kb/pull/7",
    can_cancel: true,
  };
  const now: Record<string, { home: string; status: typeof none }> = {
    familie: { home: OLD, status: none },
    jordi: { home: OLD, status: none },
    kirsten: {
      home: OLD,
      status: {
        ...none,
        refusal:
          "'kirsten' has open sync conflicts; resolve them first: MANIFEST.md",
      },
    },
    team: { home: OLD, status: waiting },
    work: { home: OLDER, status: none },
  };
  const sent: string[] = [];
  await page.route("**/api/v1/reflection/takeovers", (route) => {
    sent.push("LIST");
    return route.fulfill({
      json: {
        domains: Object.entries(now).map(([domain, { home, status }]) => ({
          domain,
          home,
          ...status,
        })),
      },
    });
  });
  await page.route(
    (url) => /\/domains\/[^/]+\/reflection\/takeover$/.test(url.pathname),
    async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      const domain = url.pathname.split("/").at(-3) ?? "";
      const one = now[domain];
      if (one === undefined) {
        await route.fallback();
        return;
      }
      if (url.searchParams.has("preview")) {
        sent.push(`PREVIEW ${domain}`);
        await route.fulfill({
          json: {
            ...none,
            files: 48,
            home: one.home,
            new_home: "https://new.example.com",
            evolve_moves: true,
            evolve_home: one.home,
            backup_at: "2026-12-21T14:02:00Z",
            only_here: ["a-folder/with-a-long-name/draft-plan.md"],
            differs: ["roadmap.md"],
            too_large: [{ path: "assets/demo.mp4", bytes: 12_582_912 }],
            direct: false,
          },
        });
        return;
      }
      sent.push(`${request.method()} ${domain}`);
      if (request.method() === "POST") {
        // What the preview said, as the server wants it.
        expect(request.postDataJSON()).toEqual({
          mode: "take_over",
          home: one.home,
        });
        one.status = waiting;
      }
      if (request.method() === "DELETE") {
        one.status = { ...none, step: "declined" };
      }
      await route.fulfill({ json: one.status });
    },
  );
  return sent;
}

test("an admin takes over the Reflections of two old servers with the keyboard, at phone width", async ({
  page,
}) => {
  const sent = await serveTakeovers(page);
  await signIn(page);
  await page.setViewportSize({ width: 390, height: 844 });
  // The address the page had when it took over Reflections only.
  await page.goto("admin/reflections");
  await expect(page).toHaveURL(
    (url) => url.pathname === `${BASE_PATH}/admin/homes`,
  );
  const list = page.getByRole("list", {
    name: "Domains with their home on another server",
  });
  await expect(list.getByRole("listitem")).toHaveCount(5);
  expect(sent).toEqual(["LIST"]);
  const box = (name: string) => page.getByRole("checkbox", { name });
  await expect(box("team")).toHaveCount(0);
  await expect(box("kirsten")).toHaveAttribute("aria-disabled", "true");
  await expect(box("kirsten")).toHaveAccessibleDescription(
    /open sync conflicts/,
  );
  // A press on a shut box changes nothing, in this browser too.
  await box("kirsten").focus();
  await page.keyboard.press("Space");
  await expect(box("kirsten")).not.toBeChecked();

  const fits = () =>
    page.evaluate(
      () =>
        document.documentElement.scrollWidth <=
        document.documentElement.clientWidth,
    );
  await box("Select all").focus();
  await page.keyboard.press("Space");
  await expect(box("work")).toBeChecked();
  const check = page.getByRole("button", { name: "Check selected" });
  await check.focus();
  await page.keyboard.press("Enter");
  const old = page.getByRole("form", { name: `Old server ${OLD}` });
  const older = page.getByRole("form", { name: `Old server ${OLDER}` });
  await expect(old).toBeVisible();
  await expect(older).toBeVisible();
  await expect(check).toBeFocused();
  const row = (name: string) =>
    list.getByRole("listitem", { name, exact: true });
  await expect(row("jordi")).toContainText(
    "48 files, 2 set aside, 1 too large",
  );
  // What a finger hits is the name, over the height of a closed row's line.
  expect(
    (await row("jordi").locator("label").boundingBox())?.height,
  ).toBeGreaterThanOrEqual(40);
  const details = (name: string) =>
    page.getByRole("button", { name: `Details of ${name}` });
  await details("jordi").focus();
  await page.keyboard.press("Enter");
  await expect(row("jordi")).toContainText("roadmap.md");
  await page.keyboard.press("Enter");
  await expect(row("jordi")).not.toContainText("roadmap.md");
  expect(sent.filter((what) => what.startsWith("PREVIEW"))).toEqual([
    "PREVIEW familie",
    "PREVIEW jordi",
    "PREVIEW work",
  ]);
  expect(await fits()).toBe(true);

  // The bar above the list leads to the question.
  await page.getByRole("link", { name: "Confirm the takeover" }).focus();
  await page.keyboard.press("Enter");
  await expect(
    page.getByRole("heading", { name: "Confirm the takeover" }),
  ).toBeFocused();
  await old.getByRole("textbox").focus();
  await page.keyboard.type(`${OLD}/`);
  await page.keyboard.press("Enter");
  const progress = page.getByTestId("takeover-progress");
  await expect(progress).toBeFocused();
  await expect(row("jordi")).toContainText("Waiting for the merge");
  await expect(old).toHaveCount(0);
  expect(sent.filter((what) => what.startsWith("POST"))).toEqual([
    "POST familie",
    "POST jordi",
  ]);
  await expect(older).toBeVisible();
  expect(await fits()).toBe(true);

  // Cancel in one row leaves the others alone, and offers it again.
  await details("jordi").focus();
  await page.keyboard.press("Enter");
  const cancel = row("jordi").getByRole("button", { name: "Cancel" });
  await cancel.focus();
  await page.keyboard.press("Enter");
  await expect(row("jordi")).toContainText("Nothing was replaced");
  await expect(
    page.getByRole("group", { name: "Reflection takeover of jordi" }),
  ).toBeFocused();
  await expect(box("jordi")).toBeVisible();
  await expect(row("familie")).toContainText("Waiting for the merge");
  expect(sent.filter((what) => what.startsWith("DELETE"))).toEqual([
    "DELETE jordi",
  ]);
});

test("an admin moves an evolve home with the keyboard, at phone width", async ({
  page,
}) => {
  const none = {
    step: "none",
    home: OLD,
    refusal: null,
    number: null,
    url: null,
    old_home: null,
    last_error: null,
    next_try: null,
    can_cancel: false,
  };
  const now: Record<string, Record<string, unknown>> = {
    familie: none,
    jordi: none,
  };
  const sent: string[] = [];
  await page.route("**/api/v1/evolve-home/moves", (route) =>
    route.fulfill({
      json: {
        domains: Object.entries(now).map(([domain, status]) => ({
          domain,
          ...status,
        })),
      },
    }),
  );
  await page.route(
    (url) => /\/domains\/[^/]+\/evolve-home\/move$/.test(url.pathname),
    async (route) => {
      const request = route.request();
      const domain = new URL(request.url()).pathname.split("/").at(-3) ?? "";
      if (request.method() !== "GET") {
        sent.push(`${request.method()} ${domain}`);
      }
      if (request.method() === "POST") {
        expect(request.postDataJSON()).toEqual({ home: OLD });
        now[domain] = {
          ...none,
          step: "waiting_merge",
          number: 7,
          url: "https://github.com/acme/kb/pull/7",
          old_home: OLD,
          can_cancel: true,
        };
      }
      if (request.method() === "DELETE") {
        now[domain] = { ...none, step: "declined", old_home: OLD };
      }
      await route.fulfill({ json: now[domain] });
    },
  );
  await signIn(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("admin/homes");
  const fits = () =>
    page.evaluate(
      () =>
        document.documentElement.scrollWidth <=
        document.documentElement.clientWidth,
    );

  await page.getByRole("radio", { name: /^Reflections\./ }).focus();
  await page.keyboard.press("ArrowDown");
  await expect(
    page.getByRole("radio", { name: /^Only the evolve home\./ }),
  ).toBeChecked();
  const list = page.getByRole("list", {
    name: "Domains with their evolve home on another server",
  });
  await expect(list.getByRole("listitem")).toHaveCount(2);
  await page.getByRole("checkbox", { name: "jordi" }).focus();
  await page.keyboard.press("Space");
  await page.getByRole("button", { name: "Move selected" }).focus();
  await page.keyboard.press("Enter");
  const question = page.getByRole("region", {
    name: "Move the evolve home of 1 domain to this server?",
  });
  await expect(question).toContainText("jordi, now on old.example.com");
  await expect(question.getByRole("heading")).toBeFocused();
  expect(await fits()).toBe(true);
  expect(sent).toEqual([]);

  await page.keyboard.press("Tab");
  await expect(
    question.getByRole("button", { name: "Move", exact: true }),
  ).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(question).toHaveCount(0);
  await expect(page.getByTestId("takeover-progress")).toBeFocused();
  const row = list.getByRole("listitem", { name: "jordi", exact: true });
  await expect(row).toContainText("Waiting for the merge");
  await expect(
    row.getByRole("link", { name: "Pull request #7" }),
  ).toHaveAttribute("href", "https://github.com/acme/kb/pull/7");
  expect(await fits()).toBe(true);

  await page.getByRole("button", { name: "Details of jordi" }).focus();
  await page.keyboard.press("Enter");
  await row.getByRole("button", { name: "Cancel" }).focus();
  await page.keyboard.press("Enter");
  await expect(row).toContainText("Ended");
  await expect(
    page.getByRole("group", { name: "Move of the evolve home of jordi" }),
  ).toBeFocused();
  await expect(page.getByRole("checkbox", { name: "jordi" })).toBeVisible();
  expect(sent).toEqual(["POST jordi", "DELETE jordi"]);
  expect(await fits()).toBe(true);
});
