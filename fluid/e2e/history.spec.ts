/**
 * The history of a page, in a browser: the section beside an engram and a
 * Reflection page, one version in its dialog, and a restore.
 *
 * The smoke has no GitHub, so the spec answers the three history routes
 * itself (`page.route`), and says in the listing and in the Reflection status
 * that there is a history (`connected`). Everything else is the real daemon:
 * the pages, the accounts, and the save behind a restore, which the faked
 * route passes on to the page's ordinary save with the checksum it was given.
 * A page that changed is therefore a real 412.
 *
 * Every page here is its own, made through the API and removed at the end.
 *
 * With `FLUID_E2E_SHOTS=<folder>` the last test fills that folder with a
 * picture of every state.
 */

import { mkdirSync } from "node:fs";
import { join } from "node:path";

import type { Locator, Page, Route } from "@playwright/test";
import { expect, test } from "@playwright/test";

const ADMIN = process.env.FLUID_E2E_USER ?? "smoke";
const ADMIN_PASSWORD = process.env.FLUID_E2E_PASSWORD ?? "smoke-password";
// An editor who may not share.
const PEER = process.env.FLUID_E2E_PEER ?? "peer";
const PEER_PASSWORD = process.env.FLUID_E2E_PEER_PASSWORD ?? "peer-password";
const DOMAIN = process.env.FLUID_E2E_DOMAIN ?? "fluid-smoke";
const PAGES = process.env.FLUID_E2E_REFLECTION_DOMAIN ?? "smoke-pages";
const BASE_PATH = process.env.FLUID_E2E_BASE_PATH ?? "";
const API = `${BASE_PATH}/api/v1`;
const SHOTS = process.env.FLUID_E2E_SHOTS ?? "";

async function signIn(
  page: Page,
  user = PEER,
  password = PEER_PASSWORD,
): Promise<void> {
  await page.goto("./");
  await expect(page).toHaveURL((url) => url.pathname === `${BASE_PATH}/login`);
  await page.getByLabel("Name", { exact: true }).fill(user);
  await page.getByLabel("Password", { exact: true }).fill(password);
  await page.getByRole("button", { name: "Log in" }).click();
  await expect(
    page.getByRole("heading", { name: "Home", level: 1 }),
  ).toBeVisible();
}

async function csrf(page: Page): Promise<string> {
  const me = await page.request.get(`${API}/auth/me`);
  return ((await me.json()) as { csrf: string }).csrf;
}

const made: string[] = [];
let unique = 0;

async function createEngram(page: Page, body: string): Promise<string> {
  unique += 1;
  const response = await page.request.post(`${API}/domains/${DOMAIN}/engrams`, {
    headers: { "X-CSRF-Token": await csrf(page) },
    data: {
      title: `Harbor bell ${String(Date.now())}${String(unique)}`,
      content: body,
      tags: ["history"],
    },
  });
  expect(response.ok(), await response.text()).toBeTruthy();
  const { permalink } = (await response.json()) as { permalink: string };
  made.push(permalink);
  return permalink;
}

interface Stored {
  content: string;
  checksum: string;
}

async function engram(page: Page, permalink: string): Promise<Stored> {
  const got = await page.request.get(
    `${API}/domains/${DOMAIN}/engrams/${permalink}`,
  );
  return (await got.json()) as Stored;
}

async function saveEngram(
  page: Page,
  permalink: string,
  content: string,
  checksum: string,
) {
  return page.request.put(`${API}/domains/${DOMAIN}/engrams/${permalink}`, {
    headers: {
      "X-CSRF-Token": await csrf(page),
      "If-Match": `"${checksum}"`,
    },
    data: { content },
  });
}

test.afterEach(async ({ page }) => {
  // A faked answer may still be on its way.
  await page.unrouteAll({ behavior: "ignoreErrors" });
  for (const permalink of made.splice(0)) {
    const { checksum } = await engram(page, permalink);
    const removed = await page.request.delete(
      `${API}/domains/${DOMAIN}/engrams/${permalink}`,
      {
        headers: {
          "X-CSRF-Token": await csrf(page),
          "If-Match": `"${checksum}"`,
        },
      },
    );
    expect(removed.ok(), await removed.text()).toBeTruthy();
  }
});

type Json = Record<string, unknown>;

/** What the faked routes answer; a test changes it while it runs. */
interface Fake {
  list: (page: number) => Json | Problem;
  version: (commit: string) => Json | Problem;
  /** Save `commit`, as the server's restore does. */
  restore: (route: Route, body: Json) => Promise<void>;
  /** Hold every answer back until this resolves. */
  hold?: Promise<void> | undefined;
  asked: string[];
}

interface Problem {
  problem: number;
  detail: string;
  retryAfter?: number;
}

function answer(route: Route, json: Json | Problem): Promise<void> {
  if (typeof json.problem !== "number") {
    return route.fulfill({ json });
  }
  const { problem, detail, retryAfter } = json as unknown as Problem;
  return route.fulfill({
    status: problem,
    contentType: "application/problem+json",
    headers:
      retryAfter === undefined ? {} : { "retry-after": String(retryAfter) },
    body: JSON.stringify({ status: problem, title: "problem", detail }),
  });
}

/** Say in the server's own answers that these domains have a history. */
async function connected(page: Page): Promise<void> {
  const patch = (path: string, change: (answer: Json) => Json) =>
    page.route(
      (url) => url.pathname === `${API}${path}`,
      async (route) => {
        const response = await route.fetch();
        const json = change((await response.json()) as Json);
        await route.fulfill({ response, json });
      },
    );
  await patch("/domains", (listing) => ({
    ...listing,
    domains: (listing.domains as Json[]).map((row) => ({
      ...row,
      history: true,
    })),
  }));
  await patch(`/domains/${PAGES}/reflection`, (status) => ({
    ...status,
    history: true,
  }));
}

async function fakeHistory(page: Page, over: Partial<Fake>): Promise<Fake> {
  await connected(page);
  const fake: Fake = {
    list: () => list(),
    version: () => version(),
    restore: (route) => answer(route, { problem: 500, detail: "not faked" }),
    asked: [],
    ...over,
  };
  await page.route(
    (url) => /\/domains\/[^/]+\/history(\/|$)/.test(url.pathname),
    async (route) => {
      const url = new URL(route.request().url());
      const verb = url.pathname.split("/history")[1] ?? "";
      fake.asked.push(`${verb}${url.search}`);
      await fake.hold;
      if (verb === "/restore") {
        await fake.restore(route, route.request().postDataJSON() as Json);
      } else if (verb === "/version") {
        await answer(route, fake.version(url.searchParams.get("commit") ?? ""));
      } else {
        await answer(route, fake.list(Number(url.searchParams.get("page"))));
      }
    },
  );
  return fake;
}

function row(commit: string, over: Json = {}): Json {
  return {
    commit,
    at: "2026-12-18T08:40:00Z",
    authors: ["Anna Lindqvist"],
    server_backup: false,
    message: null,
    url: `https://github.com/acme/kb/commit/${commit}`,
    ...over,
  };
}

function list(over: Json = {}): Json {
  return {
    connected: true,
    versions: [
      row("c4", {
        at: "2026-12-21T13:02:00Z",
        authors: ["Anna Lindqvist", "Jordi"],
        message: "Say who rings the bell at night, and what to do in fog",
      }),
      row("c3", { authors: ["Jordi"], message: "Add the fog signal" }),
      row("c2", { at: "2026-12-02T17:15:00Z" }),
    ],
    more: true,
    newer_here: false,
    ...over,
  };
}

const OLDEST = {
  ...list({ versions: [row("c1", { authors: ["Jordi"] })], more: false }),
};

const BEFORE =
  "# Harbor bell\n\nThe bell rings every hour.\n\nIn fog it rings every ten minutes.\n";
const OLD =
  "# Harbor bell\n\nThe bell rings twice every hour.\n\n- The night watch rings it.\n- In fog the horn sounds too.\n";

function version(over: Json = {}): Json {
  return {
    commit: "c3",
    text: OLD,
    before: BEFORE,
    added: 3,
    removed: 2,
    writer: "Anna Lindqvist",
    restorable: true,
    ...over,
  };
}

const LONG_NAMES = [
  "Anna Katharina Lindqvist-Bergstrom",
  "Maximilian von Hohenfels",
  "Marie-Therese Oberhauser",
  "Jordi",
];
const LONG_MESSAGE =
  "Say who rings the bell at night, what to do in fog, when the horn sounds too, how the watch writes it down, and where the spare rope is kept, because the last storm showed that nobody knew any of this.";
/** A long page of paragraphs with one change far from its start. */
const LONG = (() => {
  const page = (word: string) =>
    [
      "# Harbor bell",
      ...Array.from({ length: 40 }, (_, n) =>
        n === 25
          ? `The bell rings ${word} every hour, and the watch writes it down.`
          : `Paragraph ${String(n)}. The keeper looks at the rope, the clapper and the frame each morning, and tells the harbor office when a part is worn or when it is time to grease the bearing.`,
      ),
    ].join("\n\n");
  return { text: page("twice"), before: page("once"), added: 1, removed: 1 };
})();

function section(page: Page): Locator {
  return page.getByRole("region", { name: "History" });
}
function toggle(page: Page): Locator {
  return page.getByRole("button", { name: "History", exact: true });
}

/** "Yes, restore it", once it takes an answer: not in its first half second. */
async function answerable(dialog: Locator): Promise<Locator> {
  const yes = dialog.getByRole("button", { name: "Yes, restore it" });
  await expect(yes).toBeVisible();
  await dialog.page().waitForTimeout(600);
  return yes;
}

test("an editor reads a version, restores it, and works by keyboard alone", async ({
  page,
}) => {
  await signIn(page);
  const permalink = await createEngram(page, "The bell is silent today.\n");
  const now = await engram(page, permalink);
  const old = now.content.replace("is silent today", "rings every hour");
  const fake = await fakeHistory(page, {
    list: (n) => (n === 1 ? list() : OLDEST),
    version: (commit) =>
      commit === "c1"
        ? version({ before: null, text: old, removed: 0 })
        : version({ text: old, before: now.content, added: 1, removed: 1 }),
    restore: async (route, body) => {
      const saved = await saveEngram(
        page,
        permalink,
        old,
        String(body.expected_checksum),
      );
      await route.fulfill({
        status: saved.status(),
        contentType: saved.headers()["content-type"] ?? "",
        body: await saved.text(),
      });
    },
  });
  await page.goto(`d/${DOMAIN}/e/${permalink}`);
  const article = page.getByRole("article");
  await expect(article).toContainText("The bell is silent today.");

  // Nothing is asked before the section is opened.
  await expect(toggle(page)).toHaveAttribute("aria-expanded", "false");
  expect(fake.asked).toEqual([]);
  await toggle(page).focus();
  await page.keyboard.press("Enter");
  const rows = section(page).getByRole("listitem").getByRole("button");
  await expect(rows).toHaveCount(3);
  expect(fake.asked).toHaveLength(1);

  // One more page, and the keyboard goes on at its first row.
  await section(page).getByRole("button", { name: "Show older" }).focus();
  await page.keyboard.press("Enter");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(3)).toBeFocused();
  await page.keyboard.press("Enter");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText(
    "This is the oldest version in this history.",
  );
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(rows.nth(3)).toBeFocused();

  // The changes against the version before, inline.
  await rows.nth(1).focus();
  await page.keyboard.press("Enter");
  await expect(dialog.locator(".cm-deletedChunk")).toContainText("is silent");
  await expect(dialog).toContainText("1 line added, 1 line removed");
  await dialog.getByRole("button", { name: "Full text" }).click();
  await expect(
    dialog.getByRole("region", { name: "Text of this version" }),
  ).toContainText("The bell rings every hour.");

  // One question, then an ordinary save.
  await dialog.getByRole("button", { name: "Restore this version" }).click();
  await expect(await answerable(dialog)).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  await expect(article).toContainText("The bell rings every hour.");
  await expect(section(page)).toContainText("The page has the old text again.");
  await expect(rows.nth(1)).toBeFocused();
  expect((await engram(page, permalink)).content).toContain("rings every hour");
});

test("a page that changed is not written, and is loaded again", async ({
  page,
}) => {
  await signIn(page);
  const permalink = await createEngram(page, "The bell is silent today.\n");
  const now = await engram(page, permalink);
  await fakeHistory(page, {
    restore: async (route, body) => {
      const saved = await saveEngram(
        page,
        permalink,
        now.content.replace("silent", "never saved"),
        String(body.expected_checksum),
      );
      expect(saved.status()).toBe(412);
      await route.fulfill({
        status: 412,
        contentType: "application/problem+json",
        body: await saved.text(),
      });
    },
  });
  await page.goto(`d/${DOMAIN}/e/${permalink}`);
  await toggle(page).click();
  await section(page).getByRole("listitem").getByRole("button").first().click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Restore this version" }).click();
  const moved = now.content.replace("silent today", "being painted");
  const saved = await saveEngram(page, permalink, moved, now.checksum);
  expect(saved.ok(), await saved.text()).toBeTruthy();
  await (await answerable(dialog)).click();
  await expect(dialog.getByRole("alert")).toHaveText(
    "The page changed since you opened this version. Nothing was restored.",
  );
  await dialog.getByRole("button", { name: "Load the page again" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("article")).toContainText(
    "The bell is being painted.",
  );
  expect((await engram(page, permalink)).content).toBe(moved);
});

test("a long version fits a small phone, and nothing in it jumps", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 640 });
  await signIn(page);
  const permalink = await createEngram(page, "The bell is silent today.\n");
  await fakeHistory(page, {
    list: () =>
      list({
        versions: [row("c4", { authors: LONG_NAMES, message: LONG_MESSAGE })],
      }),
    version: () => version(LONG),
  });
  await page.goto(`d/${DOMAIN}/e/${permalink}`);
  await toggle(page).click();
  const entry = section(page).getByRole("listitem").getByRole("button");
  expect((await entry.boundingBox())?.height).toBeGreaterThanOrEqual(40);
  await entry.click();
  const dialog = page.getByRole("dialog");
  const changes = dialog.getByRole("region", {
    name: "Changes in this version",
  });
  await expect(changes).toContainText("unchanged lines");
  // The change is there without scrolling, both sides of it.
  for (const line of [".cm-deletedLine", ".cm-changedLine"]) {
    await expect(dialog.locator(line).first()).toBeInViewport({ ratio: 1 });
  }
  const box = await dialog.boundingBox();
  const pane = await changes.boundingBox();
  const inside = async (name: string) => {
    await expect(dialog.getByRole("button", { name })).toBeInViewport({
      ratio: 1,
    });
  };
  await inside("Close");

  await dialog.getByRole("button", { name: "Full text" }).click();
  await expect(changes).toBeHidden();
  expect(await dialog.boundingBox()).toEqual(box);
  expect(
    await dialog
      .getByRole("region", { name: "Text of this version" })
      .boundingBox(),
  ).toEqual(pane);
  await dialog.getByRole("button", { name: "Changes" }).click();

  await dialog.getByRole("button", { name: "Restore this version" }).click();
  await inside("Cancel");
  await inside("Yes, restore it");
  expect(await dialog.boundingBox()).toEqual(box);
  expect((await changes.boundingBox())?.y).toBe(pane?.y);
});

for (const [how, width] of [
  ["double click", 1280],
  ["double click", 390],
  ["double tap", 390],
] as const) {
  test.describe(`a ${how} at ${String(width)}`, () => {
    test.use({
      viewport: { width, height: width > 600 ? 800 : 844 },
      hasTouch: how === "double tap",
    });
    test("asks before a restore, and does not answer", async ({ page }) => {
      await signIn(page);
      const permalink = await createEngram(page, "The bell is silent today.\n");
      const fake = await fakeHistory(page, {
        restore: (route) => answer(route, { checksum: "x" }),
      });
      const restores = () =>
        fake.asked.filter((one) => one.startsWith("/restore")).length;
      await page.goto(`d/${DOMAIN}/e/${permalink}`);
      await toggle(page).click();
      await section(page)
        .getByRole("listitem")
        .getByRole("button")
        .first()
        .click();
      const dialog = page.getByRole("dialog");
      await expect(dialog.locator(".cm-deletedChunk")).toBeVisible();
      const offer = await dialog
        .getByRole("button", { name: "Restore this version" })
        .boundingBox();
      if (offer === null) throw new Error("no button to restore");
      const x = offer.x + offer.width - 6;
      const y = offer.y + offer.height / 2;
      if (how === "double tap") {
        await page.touchscreen.tap(x, y);
        await page.touchscreen.tap(x, y);
      } else {
        await page.mouse.dblclick(x, y);
      }

      const yes = dialog.getByRole("button", { name: "Yes, restore it" });
      await expect(yes).toBeVisible();
      // The second press did land on the answer.
      const under = await yes.boundingBox();
      expect(under?.x).toBeLessThan(x);
      expect(under?.y).toBeLessThan(y);
      // A restore would be sent, and the dialog gone, long before this.
      await page.waitForTimeout(1000);
      expect(restores()).toBe(0);
      await expect(yes).toHaveAttribute("aria-disabled", "false");

      // One press of its own, at the same place, is an answer.
      if (how === "double tap") await page.touchscreen.tap(x, y);
      else await page.mouse.click(x, y);
      await expect(dialog).toHaveCount(0);
      expect(restores()).toBe(1);
    });
  });
}

test.describe("by touch and by a held key", () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true });

  /** The dialog of a version, and how many restores were sent. */
  async function openVersion(page: Page) {
    await signIn(page);
    const permalink = await createEngram(page, "The bell is silent today.\n");
    const fake = await fakeHistory(page, {
      restore: (route) => answer(route, { checksum: "x" }),
    });
    await page.goto(`d/${DOMAIN}/e/${permalink}`);
    await toggle(page).click();
    await section(page)
      .getByRole("listitem")
      .getByRole("button")
      .first()
      .click();
    const dialog = page.getByRole("dialog");
    await expect(dialog.locator(".cm-deletedChunk")).toBeVisible();
    return {
      dialog,
      offer: dialog.getByRole("button", { name: "Restore this version" }),
      restores: () =>
        fake.asked.filter((one) => one.startsWith("/restore")).length,
    };
  }

  test("two taps as Safari sends them ask, and do not answer", async ({
    page,
  }) => {
    const { dialog, offer, restores } = await openVersion(page);
    const box = await offer.boundingBox();
    if (box === null) throw new Error("no button to restore");
    const at = { x: box.x + box.width - 6, y: box.y + box.height / 2 };
    // Safari on a phone gives every tap a click with `detail` 1, also the
    // second of a double tap, where Chromium counts to 2. So both clicks are
    // made here. The second says it came 300 ms after the first, whatever
    // time this machine takes.
    const hit = await page.evaluate(async ({ x, y }) => {
      const tap = (timeStamp?: number) => {
        const click = new MouseEvent("click", {
          bubbles: true,
          cancelable: true,
          detail: 1,
          clientX: x,
          clientY: y,
        });
        if (timeStamp !== undefined) {
          Object.defineProperty(click, "timeStamp", { value: timeStamp });
        }
        const under = document.elementFromPoint(x, y);
        under?.dispatchEvent(click);
        return { name: under?.textContent, timeStamp: click.timeStamp };
      };
      const first = tap();
      while (document.elementFromPoint(x, y)?.textContent === first.name) {
        await new Promise(requestAnimationFrame);
      }
      return [first.name, tap(first.timeStamp + 300).name];
    }, at);
    expect(hit).toEqual(["Restore this version", "Yes, restore it"]);
    // A restore would be sent, and the dialog gone, long before this.
    await page.waitForTimeout(1000);
    expect(restores()).toBe(0);
    await expect(
      dialog.getByRole("button", { name: "Yes, restore it" }),
    ).toHaveAttribute("aria-disabled", "false");

    await page.touchscreen.tap(at.x, at.y);
    await expect(dialog).toHaveCount(0);
    expect(restores()).toBe(1);
  });

  test("a held Enter asks, and does not answer", async ({ page }) => {
    const { dialog, offer, restores } = await openVersion(page);
    await offer.focus();
    await page.keyboard.down("Enter");
    const yes = await answerable(dialog);
    await expect(yes).toBeFocused();
    // Down again without an up is a repeat, here past the first half second.
    for (let n = 0; n < 5; n += 1) {
      await page.keyboard.down("Enter");
    }
    await page.waitForTimeout(1000);
    expect(restores()).toBe(0);
    await expect(yes).toHaveAttribute("aria-disabled", "false");

    await page.keyboard.up("Enter");
    await page.keyboard.press("Enter");
    await expect(dialog).toHaveCount(0);
    expect(restores()).toBe(1);
  });
});

test("a failed restore leaves its answers in view on a small phone", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 640 });
  await signIn(page);
  const permalink = await createEngram(page, "The bell is silent today.\n");
  await fakeHistory(page, {
    list: () =>
      list({
        newer_here: true,
        versions: [row("c4", { authors: LONG_NAMES, message: LONG_MESSAGE })],
      }),
    version: () => version(LONG),
    restore: (route) =>
      answer(route, { problem: 503, detail: "GitHub does not answer." }),
  });
  await page.goto(`d/${DOMAIN}/e/${permalink}`);
  await toggle(page).click();
  await section(page).getByRole("listitem").getByRole("button").click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Restore this version" }).click();
  const box = await dialog.boundingBox();
  await (await answerable(dialog)).click();
  await expect(dialog.getByRole("alert")).toBeInViewport({ ratio: 1 });
  for (const name of ["Cancel", "Yes, restore it"]) {
    await expect(dialog.getByRole("button", { name })).toBeInViewport({
      ratio: 1,
    });
  }
  expect(await dialog.boundingBox()).toEqual(box);
  // The text can still be read above the question.
  const changed = dialog.locator(".cm-changedLine").first();
  await changed.scrollIntoViewIfNeeded();
  await expect(changed).toBeInViewport({ ratio: 1 });
});

for (const [who, user, password] of [
  ["an admin", ADMIN, ADMIN_PASSWORD],
  ["an editor who may not share", PEER, PEER_PASSWORD],
] as const) {
  test(`the section is absent without GitHub, for ${who}`, async ({ page }) => {
    await signIn(page, user, password);
    const permalink = await createEngram(page, "The bell is silent today.\n");
    const asked: string[] = [];
    page.on("request", (request) => {
      if (request.url().includes("/history")) asked.push(request.url());
    });
    await page.goto(`d/${DOMAIN}/e/${permalink}`);
    await expect(page.getByRole("article")).toContainText("silent");
    await expect(
      page.getByRole("heading", { name: "Linked from" }),
    ).toBeVisible();
    await page.waitForLoadState("networkidle");
    await expect(toggle(page)).toHaveCount(0);
    expect(asked).toEqual([]);
  });
}

test("a Reflection page restores a version, and a held page says why", async ({
  page,
}) => {
  await signIn(page, ADMIN, ADMIN_PASSWORD);
  const path = `history/bell-${String(Date.now())}.md`;
  const at = `${API}/domains/${PAGES}/reflections/${path}`;
  const put = async (data: Json) =>
    page.request.put(at, {
      headers: { "X-CSRF-Token": await csrf(page) },
      data,
    });
  const written = await put({
    markdown: "# Bell\n\nThe bell is silent today.\n",
    create: true,
  });
  expect(written.ok(), await written.text()).toBeTruthy();
  try {
    await fakeHistory(page, {
      list: () =>
        list({
          more: false,
          newer_here: true,
          held: "This page is not in the backup, because a check found an address in it.",
          versions: [row("c3", { authors: [], server_backup: true })],
        }),
      version: () =>
        version({
          text: "# Bell\n\nThe bell rings every hour.\n",
          writer: null,
        }),
      restore: async (route, body) => {
        expect(body.reflection).toBe(path);
        const saved = await put({
          markdown: "# Bell\n\nThe bell rings every hour.\n",
          expected_checksum: body.expected_checksum,
        });
        await route.fulfill({
          status: saved.status(),
          contentType: saved.headers()["content-type"] ?? "",
          body: await saved.text(),
        });
      },
    });
    await page.goto(`d/${PAGES}/reflection/${path}`);
    const panel = page.getByRole("complementary", { name: "Page details" });
    await panel.getByRole("button", { name: "History" }).click();
    await expect(panel).toContainText("because a check found an address");
    await expect(panel).toContainText(
      "changes that are not in this history yet",
    );
    await panel.getByRole("button", { name: /Server backup/ }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("button", { name: "Restore this version" }).click();
    await (await answerable(dialog)).click();
    await expect(dialog).toHaveCount(0);
    await expect(page.getByRole("article")).toContainText(
      "The bell rings every hour.",
    );
  } finally {
    await page.unrouteAll({ behavior: "ignoreErrors" });
    const removed = await page.request.delete(at, {
      headers: { "X-CSRF-Token": await csrf(page) },
    });
    expect(removed.ok(), await removed.text()).toBeTruthy();
  }
});

test.describe("pictures of every state", () => {
  test.skip(SHOTS === "", "only with FLUID_E2E_SHOTS");
  for (const theme of ["light", "dark"] as const) {
    for (const width of [1280, 390]) {
      test(`${theme} at ${String(width)}`, async ({ page }) => {
        test.setTimeout(180_000);
        mkdirSync(SHOTS, { recursive: true });
        await page.setViewportSize({ width, height: width > 600 ? 800 : 844 });
        await page.addInitScript((value) => {
          window.localStorage.setItem("fluid-theme", value);
        }, theme);
        await signIn(page);
        const permalink = await createEngram(
          page,
          "The bell rings every hour.\n\nThe night watch looks after it.\n",
        );
        const fake = await fakeHistory(page, {});
        const shot = async (name: string) => {
          // The pointer rests nowhere, and the toolbar's tooltip is gone.
          await page.mouse.move(0, 0);
          await page.screenshot({
            path: join(SHOTS, `history-${name}-${theme}-${String(width)}.png`),
            animations: "disabled",
          });
        };
        const load = async (over: Partial<Fake> = {}) => {
          Object.assign(
            fake,
            { list: () => list(), version: () => version(), hold: undefined },
            over,
          );
          await page.goto(`d/${DOMAIN}/e/${permalink}`);
          await expect(toggle(page)).toBeVisible();
          await toggle(page).evaluate((button) => {
            button.scrollIntoView({ block: "center" });
          });
        };
        const settled = () =>
          expect(section(page).getByRole("status")).toHaveCount(0);
        const open = async (over: Partial<Fake> = {}) => {
          await load(over);
          await toggle(page).click();
          await settled();
          await section(page).scrollIntoViewIfNeeded();
        };

        await load();
        await shot("01-closed");

        let release: () => void = () => undefined;
        await load({
          hold: new Promise((resolve) => {
            release = resolve;
          }),
        });
        await toggle(page).click();
        await expect(section(page).getByRole("status")).toBeVisible();
        await shot("02-loading");
        release();
        await settled();

        await open();
        await shot("03-list");
        await open({ list: () => list({ versions: [], more: false }) });
        await shot("04-empty");
        await open({
          list: () => ({ connected: false, versions: [], more: false }),
        });
        await shot("05-not-connected");
        await open({
          list: () =>
            list({
              newer_here: true,
              held: "This page is not in the backup, because a check found an address in it. Remove the address and save the page.",
              versions: [
                row("c3", { authors: [], server_backup: true, url: null }),
                row("c2"),
              ],
              more: false,
            }),
        });
        await shot("06-held-and-newer");
        await open({
          list: () => ({ problem: 503, detail: "limited", retryAfter: 700 }),
        });
        await shot("07-error");
        await open({
          list: (n) =>
            n === 1
              ? list()
              : { problem: 503, detail: "GitHub does not answer right now." },
        });
        await section(page).getByRole("button", { name: "Show older" }).click();
        await expect(section(page).getByRole("alert")).toBeVisible();
        await section(page)
          .getByRole("button", { name: "Try again" })
          .scrollIntoViewIfNeeded();
        await shot("08-error-older");

        const dialog = page.getByRole("dialog");
        const openRow = async (over: Partial<Fake> = {}, index = 0) => {
          await open(over);
          await section(page)
            .getByRole("listitem")
            .getByRole("button")
            .nth(index)
            .click();
          await expect(dialog).toBeVisible();
          await expect(dialog.getByRole("status")).toHaveCount(0);
        };
        await openRow();
        await expect(dialog.locator(".cm-deletedChunk").first()).toBeVisible();
        await shot("09-dialog-changes");
        await dialog.getByRole("button", { name: "Full text" }).click();
        await shot("10-dialog-full-text");
        await dialog.getByRole("button", { name: "Changes" }).click();
        await dialog
          .getByRole("button", { name: "Restore this version" })
          .click();
        await shot("11-dialog-confirm");
        fake.restore = (route) =>
          answer(route, { problem: 412, detail: "stale edit" });
        await (await answerable(dialog)).click();
        await expect(dialog.getByRole("alert")).toBeVisible();
        await shot("12-dialog-stale");

        const long = {
          list: () =>
            list({
              newer_here: true,
              versions: [
                row("c4", { authors: LONG_NAMES, message: LONG_MESSAGE }),
              ],
            }),
          version: () => version({ ...LONG, writer: "Marit Solheim" }),
        };
        await openRow(long);
        await shot("13-dialog-long");
        await dialog.getByRole("button", { name: "Full text" }).click();
        await shot("13b-dialog-long-full-text");
        await dialog.getByRole("button", { name: "Changes" }).click();
        await dialog
          .getByRole("button", { name: "Restore this version" })
          .click();
        await shot("13c-dialog-long-confirm");
        await page.setViewportSize({ width, height: 640 });
        await openRow(long);
        await shot("18-dialog-long-640");
        await dialog
          .getByRole("button", { name: "Restore this version" })
          .click();
        await shot("18b-dialog-long-confirm-640");
        fake.restore = (route) =>
          answer(route, { problem: 503, detail: "GitHub does not answer." });
        await (await answerable(dialog)).click();
        await expect(dialog.getByRole("alert")).toBeVisible();
        await shot("18c-dialog-long-failed-640");
        await page.setViewportSize({ width, height: width > 600 ? 800 : 844 });
        await open({
          list: () =>
            list({
              versions: [
                row("c4", { authors: LONG_NAMES, message: LONG_MESSAGE }),
                row("c3"),
              ],
            }),
        });
        await section(page).getByRole("listitem").first().hover();
        await page.screenshot({
          path: join(
            SHOTS,
            `history-19-list-long-hover-${theme}-${String(width)}.png`,
          ),
          animations: "disabled",
        });
        await openRow(
          {
            list: () => list({ more: false }),
            version: () => version({ before: null, removed: 0 }),
          },
          2,
        );
        await shot("14-dialog-first-version");
        await openRow({
          version: () =>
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
        await shot("15-dialog-no-text");
        await openRow({
          version: () => ({ problem: 404, detail: "no such version" }),
        });
        await shot("16-dialog-error");

        await openRow({});
        fake.restore = (route) => answer(route, { checksum: "x" });
        await dialog
          .getByRole("button", { name: "Restore this version" })
          .click();
        await (await answerable(dialog)).click();
        await expect(dialog).toHaveCount(0);
        await shot("17-restored");
      });
    }
  }
});
