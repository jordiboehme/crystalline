/**
 * A long word, address or name breaks inside the page: at 390 px no page
 * scrolls sideways. A table keeps its words whole and scrolls in its own box.
 *
 * The consent page, the feed on Home, the finding on Maintenance and the
 * MANIFEST get canned answers, because the fixtures hold no client, no domain
 * and no heading with a word that long.
 *
 * Shares the admin account and daemon `run-smoke.sh` sets up; run it the same
 * way (`bash fluid/e2e/run-smoke.sh e2e/long-words.spec.ts`).
 */

import type { Locator, Page } from "@playwright/test";
import { expect, test } from "@playwright/test";

const USER = process.env.FLUID_E2E_USER ?? "smoke";
const PASSWORD = process.env.FLUID_E2E_PASSWORD ?? "smoke-password";
const DOMAIN = process.env.FLUID_E2E_DOMAIN ?? "fluid-smoke";
const PAGES = process.env.FLUID_E2E_REFLECTION_DOMAIN ?? "smoke-pages";
const API = `${process.env.FLUID_E2E_BASE_PATH ?? ""}/api/v1`;

/** 120 characters without a place to break. */
const WORD = "harbormasterlogbook".repeat(7).slice(0, 120);
const ADDRESS = `https://harbor.example/reports/${"nightshift".repeat(9)}?with=a-query`;
const FILE = `/srv/harbor/${"northernbasin/".repeat(6)}inspection.md`;

const BODY = `A line with ${WORD}, the address ${ADDRESS} and the file \`${FILE}\`.

## A heading with ${WORD}

- A point with ${WORD}

> A quote with ${WORD}

| Step | Who does it on the night shift | When it has to be done | Remark |
| --- | --- | --- | --- |
| Check the lights | Harbor master | Before the tide | Red lamp first |
| Read the plan | Night shift | Before the pilot | \`${FILE}\` |
`;

async function signIn(page: Page): Promise<void> {
  await page.goto("./");
  await page.getByLabel("Name", { exact: true }).fill(USER);
  await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(
    page.getByRole("heading", { name: "Home", level: 1 }),
  ).toBeVisible();
}

async function csrf(page: Page): Promise<string> {
  const me = await page.request.get(`${API}/auth/me`);
  return ((await me.json()) as { csrf: string }).csrf;
}

/** The page is no wider than the window. */
async function expectNoSidewaysScroll(page: Page, what: string): Promise<void> {
  await expect
    .poll(
      () =>
        page.evaluate(
          () => document.documentElement.scrollWidth - window.innerWidth,
        ),
      { message: `${what} is wider than the window` },
    )
    .toBeLessThanOrEqual(0);
}

/** The table's words are whole, and what does not fit scrolls in its box. */
async function expectTableScrollsAlone(page: Page): Promise<void> {
  const table = page.locator("main article table").first();
  await expect(table).toBeVisible();
  const size = await table.evaluate((element) => {
    const box = element.parentElement;
    const cell = element.querySelector("td");
    if (box === null || cell === null) {
      throw new Error("the table has no box or no cell");
    }
    // The widest word of the first cell, measured in the cell's own font.
    const probe = document.createElement("span");
    probe.style.whiteSpace = "nowrap";
    probe.textContent = "Check";
    cell.append(probe);
    const word = probe.getBoundingClientRect().width;
    probe.remove();
    return {
      hidden: box.scrollWidth - box.clientWidth,
      right: box.getBoundingClientRect().right,
      cell: cell.clientWidth,
      word,
    };
  });
  expect(size.hidden).toBeGreaterThan(0);
  expect(size.right).toBeLessThanOrEqual(390);
  expect(size.cell).toBeGreaterThanOrEqual(size.word);
}

/** The text stands on one line, and beside nothing it lies under. */
async function expectOneLine(text: Locator): Promise<void> {
  await expect(text).toBeVisible();
  const lines = await text.evaluate((element) => {
    const range = document.createRange();
    range.selectNodeContents(element);
    return new Set(
      [...range.getClientRects()].map((rect) => Math.round(rect.top)),
    ).size;
  });
  expect(lines).toBe(1);
}

/** What a test made, taken away after it. */
const undo: ((page: Page, token: string) => Promise<void>)[] = [];

test.beforeEach(async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await signIn(page);
});

test.afterEach(async ({ page }) => {
  await page.unrouteAll({ behavior: "ignoreErrors" });
  const token = await csrf(page);
  for (const step of undo.splice(0)) {
    await step(page, token);
  }
});

test("an engram with long words fits a phone, and its table scrolls alone", async ({
  page,
}) => {
  const created = await page.request.post(`${API}/domains/${DOMAIN}/engrams`, {
    headers: { "X-CSRF-Token": await csrf(page) },
    data: {
      title: `Long words ${String(Date.now())} ${WORD}`,
      content: BODY,
      tags: ["harbor"],
    },
  });
  expect(created.ok(), await created.text()).toBeTruthy();
  const { permalink } = (await created.json()) as { permalink: string };
  undo.push(async (page, token) => {
    const at = `${API}/domains/${DOMAIN}/engrams/${permalink}`;
    const etag = (await page.request.get(at)).headers()["etag"] ?? "";
    const removed = await page.request.delete(at, {
      headers: { "X-CSRF-Token": token, "If-Match": etag },
    });
    expect(removed.ok(), await removed.text()).toBeTruthy();
  });

  await page.goto(`d/${DOMAIN}/e/${permalink}`);
  await expect(
    page.getByRole("heading", { name: `A heading with ${WORD}` }),
  ).toBeVisible();
  await expectTableScrollsAlone(page);
  await expectNoSidewaysScroll(page, "the engram");

  // Copied or refused: either answer keeps to one line beside the address.
  await page
    .getByRole("button", { name: "Copy crystalline:// address" })
    .click();
  const answer = page.getByRole("status", { name: "Copy address result" });
  await expect(answer).toHaveText(/^Cop/);
  await expectOneLine(answer);
  await expectNoSidewaysScroll(page, "the engram after a copy");
});

test("a domain name beside a long source title stays on one line", async ({
  page,
}) => {
  const title = "What the night shift writes down before the tide turns again";
  await page.route(
    `**/api/v1/domains/${PAGES}/reflections/guides/welcome.md`,
    async (route) => {
      const response = await route.fetch();
      const body = (await response.text()).replaceAll(
        '"title":"Tide Tables"',
        `"title":"${title}"`,
      );
      await route.fulfill({ response, body });
    },
  );
  await page.goto(`d/${PAGES}/reflection/guides/welcome.md`);
  await page
    .getByRole("button", { name: /^\d+ sources? for Night deploys$/ })
    .click();
  const link = page.getByRole("link", { name: title });
  const row = page.getByRole("listitem").filter({ has: link });
  await expectOneLine(row.locator("> span[aria-hidden]").first());
  await expectNoSidewaysScroll(page, "the sources");
});

test("a dialog scrolls in a low window, and its buttons can be reached", async ({
  page,
}) => {
  // A phone on its side.
  await page.setViewportSize({ width: 844, height: 390 });
  await page.goto(`d/${DOMAIN}`);
  const open = page.getByRole("button", { name: "New engram" }).first();
  await open.click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Title", { exact: true }).fill("Low window");
  const box = await dialog.boundingBox();
  expect(box?.y).toBeGreaterThanOrEqual(0);
  expect((box?.y ?? 0) + (box?.height ?? 0)).toBeLessThanOrEqual(390);
  // The suggestions lie inside the dialog, or the dialog scrolls to them.
  for (const name of ["Type", "Status"]) {
    const field = dialog.getByRole("combobox", { name });
    await field.click();
    const list = page.getByRole("listbox");
    await expect(list).toBeVisible();
    const last = list.getByRole("option").last();
    await last.scrollIntoViewIfNeeded();
    await expect(last).toBeInViewport({ ratio: 1 });
    const room = await dialog.boundingBox();
    const row = await last.boundingBox();
    expect(row?.y).toBeGreaterThanOrEqual(room?.y ?? 0);
    expect((row?.y ?? 0) + (row?.height ?? 0)).toBeLessThanOrEqual(
      (room?.y ?? 0) + (room?.height ?? 0),
    );
    await page.keyboard.press("Escape");
    await expect(list).toHaveCount(0);
    await expect(dialog).toBeVisible();
  }
  const create = dialog.getByRole("button", { name: "Create", exact: true });
  await create.focus();
  await expect(create).toBeInViewport({ ratio: 1 });
  await page.keyboard.press("Escape");
  await expect(open).toBeFocused();
});

test("a Reflection page with long words fits a phone, and so does Review", async ({
  page,
}) => {
  const path = `e2e-long-words-${String(Date.now())}.md`;
  const at = `${API}/domains/${PAGES}/reflections/${path}`;
  const token = await csrf(page);
  const put = await page.request.put(at, {
    headers: { "X-CSRF-Token": token },
    data: { markdown: `# Long words ${WORD}\n\n${BODY}`, create: true },
  });
  expect(put.ok(), await put.text()).toBeTruthy();
  undo.push(async (page, token) => {
    const removed = await page.request.delete(at, {
      headers: { "X-CSRF-Token": token },
    });
    expect(removed.ok(), await removed.text()).toBeTruthy();
  });
  const { markdown } = (await (await page.request.get(at)).json()) as {
    markdown: string;
  };
  const section = /<!-- r:([^ ]+) -->/.exec(markdown)?.[1];
  const thread = await page.request.post(
    `${API}/domains/${PAGES}/reflection/threads`,
    {
      headers: { "X-CSRF-Token": token },
      data: {
        path,
        section,
        quote: `A point with ${WORD}`,
        occurrence: 1,
        text: `Is ${WORD} still right?`,
      },
    },
  );
  expect(thread.ok(), await thread.text()).toBeTruthy();

  await page.goto(`d/${PAGES}/reflection/${path}`);
  await expect(
    page.getByRole("heading", { name: `A heading with ${WORD}` }),
  ).toBeVisible();
  await expectTableScrollsAlone(page);
  await expectNoSidewaysScroll(page, "the Reflection page");

  await page.goto(`d/${PAGES}/reflection/review`);
  // The quote of the thread, and the page and section of the queue's rows.
  await expect(
    page.locator("blockquote").filter({ hasText: `A point with ${WORD}` }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: `A heading with ${WORD}` }).first(),
  ).toBeVisible();
  await expectNoSidewaysScroll(page, "Review");

  await page.goto(`d/${PAGES}/reflection`);
  await expect(
    page.getByRole("link", { name: `Long words ${WORD}` }).first(),
  ).toBeVisible();
  await expectNoSidewaysScroll(page, "the Reflection home");
});

test("a long client name breaks on the consent page", async ({ page }) => {
  // 100 characters is the server's limit for the name a client picks.
  const name = WORD.slice(0, 100);
  await page.route("**/api/v1/oauth/authorizations/*", (route) =>
    route.fulfill({
      json: {
        client_name: name,
        client_uri: null,
        redirect_host: `${"h".repeat(60)}.example`,
        loopback: false,
        account: USER,
        expires_in: 500,
      },
    }),
  );
  await page.goto("authorize?request=req-1");
  await expect(page.getByText(name)).toBeVisible();
  await expectNoSidewaysScroll(page, "the consent page");
});

/** 64 characters is the server's limit for a domain's name. */
const NAME = WORD.slice(0, 64);

test("a long domain name fits Home and Maintenance", async ({ page }) => {
  await page.route("**/api/v1/domains", async (route) => {
    const response = await route.fetch();
    const body = (await response.json()) as {
      domains: Record<string, unknown>[];
    };
    const row = body.domains.find((domain) => domain["name"] === DOMAIN);
    body.domains.push({ ...row, name: NAME });
    await route.fulfill({ response, json: body });
  });
  await page.route("**/api/v1/activity*", (route) =>
    route.fulfill({
      json: {
        timeframe: "7d",
        count: 1,
        engrams: [
          {
            domain: NAME,
            engram_type: "engram",
            permalink: "crane-check",
            title: "Crane check",
            status: "stable",
            tags: [],
            recorded_at: "2026-12-01",
          },
        ],
      },
    }),
  );
  await page.route("**/api/v1/evolve?*", (route) =>
    route.fulfill({
      json: {
        engrams_scanned: 1,
        total: 1,
        families: [{ family: "temporal", findings: 1 }],
        queue: [
          {
            n: 1,
            priority: 90,
            rule: "V005",
            class: "mechanical",
            domain: NAME,
            permalink: "crane-check",
            title: "Crane check",
            line: 4,
            finding: "supersedes target still current",
            evidence: `supersedes ${NAME}/crane-check`,
            fix: "retire the old engram",
          },
        ],
        actions: [],
        acknowledged: { total: 0, by_family: {} },
        guidance: null,
        truncations: [],
      },
    }),
  );
  await page.goto("./");
  const main = page.getByRole("main");
  await expect(
    main.getByRole("link", { name: NAME, exact: true }),
  ).toBeVisible();
  await expect(
    main.getByRole("link", { name: /^Crane check/ }).getByText(NAME),
  ).toBeVisible();
  await expectNoSidewaysScroll(page, "Home");

  await page.goto("maintenance");
  const select = page.getByRole("combobox", { name: "Domain", exact: true });
  await expect(select.getByRole("option", { name: NAME })).toBeAttached();
  await expect(select).toBeVisible();
  await expect(
    main.getByRole("listitem").getByText(`${NAME} line 4`),
  ).toBeVisible();
  await expectNoSidewaysScroll(page, "Maintenance");
});

test("a long word in a MANIFEST heading fits the domain page", async ({
  page,
}) => {
  await page.route(`**/api/v1/domains/${DOMAIN}/manifest`, async (route) => {
    const response = await route.fetch();
    const body = (await response.json()) as { markdown: string };
    await route.fulfill({
      response,
      json: {
        ...body,
        markdown: `${body.markdown.replace(/^# .*$/m, `# ${WORD}`)}\n\n## About ${WORD}\n\nText.\n`,
      },
    });
  });
  await page.goto(`d/${DOMAIN}`);
  const main = page.getByRole("main");
  await expect(
    main.getByRole("heading", { name: `About ${WORD}`, level: 2 }),
  ).toBeVisible();
  // The document's own title, over the domain's name.
  await expect(main.getByText(WORD, { exact: true })).toBeVisible();
  await expectNoSidewaysScroll(page, "the domain page");
});
