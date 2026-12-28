/**
 * The users table against a real daemon: the search and the sort live in the
 * address, a row opens the account at its own address and the back button
 * closes it, a selection is deactivated and reactivated in bulk, and the
 * table fits the Administration column at a laptop's width. On a phone the
 * tables of accounts, invites and agent tokens keep what matters in view.
 *
 * Shares the admin account and daemon `run-smoke.sh` sets up; run it the same
 * way (`bash fluid/e2e/run-smoke.sh e2e/users-table.spec.ts`).
 */

import type { Locator, Page } from "@playwright/test";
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

/** Add an account through the form, then come back to the list. */
async function addAccount(
  page: Page,
  name: string,
  role = "viewer",
): Promise<void> {
  const add = page.getByRole("region", { name: "Add an account" });
  await add.getByLabel("Login name").fill(name);
  await add.getByLabel("Role", { exact: true }).selectOption(role);
  await add.getByLabel("Password", { exact: true }).fill("a-long-enough-pass");
  await add.getByRole("button", { name: "Add user" }).click();
  await expect(page).toHaveURL(
    (url) => url.pathname === `${BASE_PATH}/admin/users/${name}`,
  );
  await page.getByRole("link", { name: "Back to users" }).click();
}

/** Delete an account from its panel. */
async function deleteAccount(page: Page, name: string): Promise<void> {
  await page.goto(`admin/users/${name}`);
  await page.getByRole("button", { name: `Delete ${name}` }).click();
  await page.getByRole("button", { name: `Confirm delete of ${name}` }).click();
  await expect(page.getByText(`Deleted ${name}.`)).toBeVisible();
}

test("search, sort and the open account live in the address", async ({
  page,
}) => {
  await signIn(page);
  await page.goto("admin/users");
  const table = page.getByRole("table");
  await expect(table.getByRole("link", { name: USER })).toBeVisible();

  await page
    .getByRole("search", { name: "Find accounts" })
    .getByRole("searchbox")
    .fill(USER);
  await expect(page).toHaveURL((url) => url.searchParams.get("q") === USER);
  await table.getByRole("button", { name: "Last seen" }).click();
  await expect(page).toHaveURL(
    (url) =>
      url.searchParams.get("sort") === "last_seen" &&
      url.searchParams.get("dir") === "desc",
  );
  await expect(page.getByText(/signs in while you page/)).toBeVisible();

  // A reload keeps all of it.
  await page.reload();
  await expect(
    page.getByRole("search", { name: "Find accounts" }).getByRole("searchbox"),
  ).toHaveValue(USER);

  await table.getByRole("link", { name: USER }).click();
  await expect(page).toHaveURL(
    (url) =>
      url.pathname === `${BASE_PATH}/admin/users/${USER}` &&
      url.searchParams.get("q") === USER,
  );
  await expect(
    page.getByRole("combobox", { name: `Role for ${USER}` }),
  ).toHaveValue("admin");
  // Opened from the list, the panel has the focus on its heading.
  await expect(page.locator("#user-detail-heading")).toBeFocused();

  // The back button closes the account and keeps the list as it was.
  await page.goBack();
  await expect(page).toHaveURL(
    (url) =>
      url.pathname === `${BASE_PATH}/admin/users` &&
      url.searchParams.get("q") === USER,
  );
  await expect(page.getByRole("link", { name: "Back to users" })).toHaveCount(
    0,
  );
  // And the focus is back on the row the account was opened from.
  await expect(table.getByRole("link", { name: USER })).toBeFocused();
});

test("a selection is deactivated and reactivated in bulk", async ({ page }) => {
  const stem = `bulk${String(Date.now())}`;
  const names = [`${stem}-a`, `${stem}-b`];

  await signIn(page);
  await page.goto("admin/users");
  for (const name of names) {
    await addAccount(page, name);
  }
  await page.goto(`admin/users?q=${stem}`);
  const table = page.getByRole("table");
  await expect(table.getByRole("link")).toHaveCount(2);

  await page
    .getByRole("checkbox", { name: "Select every account on this page" })
    .check();
  const bar = page.getByRole("region", { name: "Selected accounts" });
  await expect(bar.getByText("2 accounts selected")).toBeVisible();
  await bar.getByRole("button", { name: "Deactivate", exact: true }).click();
  await expect(bar.getByText("Deactivate for 2 accounts?")).toBeVisible();
  await bar.getByRole("button", { name: "Deactivate 2 accounts" }).click();

  const results = page.getByRole("status", { name: "Bulk results" });
  await expect(results).toContainText("Deactivate: 2 done.");
  await expect(table.getByText("Disabled")).toHaveCount(2);

  await page
    .getByRole("checkbox", { name: "Select every account on this page" })
    .check();
  await bar.getByRole("button", { name: "Reactivate", exact: true }).click();
  await bar.getByRole("button", { name: "Reactivate 2 accounts" }).click();
  await expect(results).toContainText("Reactivate: 2 done.");
  await expect(table.getByText("Active")).toHaveCount(2);

  // One account gets a write list, saved and read back.
  const [first] = names;
  if (first === undefined) throw new Error("no account");
  await page.goto(`admin/users/${first}`);
  await page
    .getByRole("textbox", { name: `Write list for ${first}` })
    .fill("eng, agents-*");
  await page
    .getByRole("button", { name: `Save write list for ${first}` })
    .click();
  await expect(
    page.getByText(`Saved the write list of ${first}.`),
  ).toBeVisible();
  await page.reload();
  await expect(
    page.getByRole("textbox", { name: `Write list for ${first}` }),
  ).toHaveValue("agents-*, eng");
  await expect(page.getByText("No drafts.")).toBeVisible();

  for (const name of names) {
    await deleteAccount(page, name);
  }
});

test("the table fits the Administration column at a laptop's width", async ({
  page,
}) => {
  // Every role and the longest state on one page, so the widest words of
  // each column are there whatever else the daemon holds.
  const stem = `wide${String(Date.now())}`;
  const roles = ["none", "viewer", "editor", "admin"];
  const names = roles.map((role) => `${stem}-${role}`);
  await signIn(page);
  await page.goto("admin/users");
  for (const [index, role] of roles.entries()) {
    await addAccount(page, names[index] ?? "", role);
  }
  const off = `${stem}-viewer`;
  await page.goto(`admin/users/${off}`);
  await page.getByRole("button", { name: `Deactivate ${off}` }).click();
  await page
    .getByRole("button", { name: `Confirm deactivate of ${off}` })
    .click();
  await expect(
    page.getByRole("button", { name: `Reactivate ${off}` }),
  ).toBeVisible();

  await page.setViewportSize({ width: 1024, height: 768 });
  await page.goto(`admin/users?q=${stem}`);
  const rows = page.getByRole("table").getByRole("row");
  await expect(rows).toHaveCount(roles.length + 1);
  for (const role of roles) {
    await expect(
      page.getByRole("table").getByRole("cell", { name: role, exact: true }),
    ).toBeVisible();
  }
  await expect(
    page.getByRole("table").getByRole("cell", { name: "Disabled" }),
  ).toBeVisible();

  // The page itself never scrolls sideways.
  expect(await pageOverflow(page)).toBeLessThanOrEqual(0);
  // And the table does not need its own sideways scroll either.
  const table = page.getByRole("table");
  const tableOverflow = await table.evaluate((element) => {
    const box = element.parentElement;
    return box ? box.scrollWidth - box.clientWidth : 0;
  });
  expect(tableOverflow).toBeLessThanOrEqual(0);

  for (const name of names) {
    await deleteAccount(page, name);
  }
});

/** How far the page itself scrolls sideways; zero or less is none. */
async function pageOverflow(page: Page): Promise<number> {
  return page.evaluate(
    () =>
      document.documentElement.scrollWidth -
      document.documentElement.clientWidth,
  );
}

test("an account opens beside the table when wide, and alone when narrow", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1600, height: 900 });
  await signIn(page);
  await page.goto(`admin/users/${USER}`);
  await expect(
    page.getByRole("combobox", { name: `Role for ${USER}` }),
  ).toBeVisible();
  await expect(page.getByRole("table")).toBeVisible();
  expect(await pageOverflow(page)).toBeLessThanOrEqual(0);

  await page.setViewportSize({ width: 390, height: 844 });
  await expect(
    page.getByRole("combobox", { name: `Role for ${USER}` }),
  ).toBeVisible();
  await expect(page.getByRole("table")).toBeHidden();
  expect(await pageOverflow(page)).toBeLessThanOrEqual(0);
});

test("on a phone the admin tables read without scrolling sideways", async ({
  page,
}) => {
  const day = 24 * 60 * 60 * 1000;
  const at = (days: number) => new Date(Date.now() + days * day).toISOString();
  const account = (name: string, role: string, disabled = false) => ({
    name,
    display: "Ada of the long display name",
    email: null,
    role,
    reflection: "default",
    disabled,
    last_seen: at(-1),
    sign_in: "password",
    github_linked: false,
  });
  const long = "a".repeat(64);
  const users = [
    account("contributor", "viewer"),
    account("crew-member-1", "editor", true),
    account(long, "admin"),
  ];
  await page.route(/\/api\/v1\/users\?/, (route) =>
    route.fulfill({ json: { users, total: users.length } }),
  );
  const token = (id: number, label: string, state: string) => ({
    id,
    label,
    created_at: at(-10),
    expires_at: at(30),
    last_used: at(-1),
    revoked_at: null,
    state,
  });
  await page.route(/\/api\/v1\/agents$/, (route) =>
    route.fulfill({
      json: {
        agents: [
          {
            name: "nightly",
            display: "Nightly",
            loops: "both",
            disabled: false,
            created_at: at(-10),
            created_by: "ada",
            tokens: [
              token(1, "scheduled", "live"),
              token(2, "first", "revoked"),
              token(3, "second", "expired"),
            ],
          },
        ],
        auth_mcp: true,
        listens_on_network: true,
        auth_mcp_source: "on (set)",
      },
    }),
  );
  await page.route(/\/api\/v1\/invites$/, (route) =>
    route.fulfill({
      json: {
        invites: [
          {
            id: 1,
            role: "viewer",
            domain: null,
            level: null,
            label: "contributor",
            local_account: false,
            created_by: "ada",
            created_at: at(-1),
            expires_at: at(6),
            used_at: null,
            used_by: null,
            revoked_at: null,
            state: "pending",
          },
        ],
        sign_in: "local",
      },
    }),
  );
  await signIn(page);
  await page.setViewportSize({ width: 390, height: 844 });

  /** How many lines the text of an element takes. */
  const lines = (part: Locator) =>
    part.evaluate((element) => {
      const range = document.createRange();
      range.selectNodeContents(element);
      const tops = [...range.getClientRects()].map((r) => Math.round(r.top));
      return new Set(tops).size;
    });
  const overflow = (table: Locator) =>
    table.evaluate((element) => {
      const box = element.parentElement;
      return box ? box.scrollWidth - box.clientWidth : 0;
    });

  await page.goto("admin/users");
  const accounts = page.getByRole("table");
  for (const name of ["contributor", "crew-member-1"]) {
    expect(await lines(accounts.getByRole("link", { name, exact: true }))).toBe(
      1,
    );
  }
  // Only the name that fits nowhere breaks inside a word.
  expect(
    await lines(accounts.getByRole("link", { name: long })),
  ).toBeGreaterThan(1);
  await expect(accounts.getByRole("cell", { name: "Disabled" })).toBeInViewport(
    { ratio: 1 },
  );
  await expect(
    accounts.getByRole("columnheader", { name: "Last seen" }),
  ).toBeHidden();
  expect(await overflow(accounts)).toBeLessThanOrEqual(0);
  expect(await pageOverflow(page)).toBeLessThanOrEqual(0);

  await page.goto("admin/agents");
  const tokens = page.getByRole("table", { name: "Tokens of nightly" });
  await expect(tokens.getByText("scheduled")).toBeVisible();
  expect(await lines(tokens.getByText("scheduled"))).toBe(1);
  expect(await lines(tokens.getByText(/^\d{4}-\d{2}-\d{2}/).first())).toBe(1);
  // The column is gone, and what it held stands under the expiry.
  await expect(
    tokens.getByRole("columnheader", { name: "Last used" }),
  ).toBeHidden();
  await expect(tokens.getByText(/^Last used \d{4}/).first()).toBeVisible();
  await expect(tokens.getByText(/^\d{2}:\d{2}$/).first()).toBeVisible();
  await expect(tokens.getByText("first", { exact: true })).toBeHidden();
  await page.getByRole("button", { name: "2 ended tokens" }).click();
  await expect(tokens.getByText("first", { exact: true })).toBeVisible();
  expect(await overflow(tokens)).toBeLessThanOrEqual(0);
  expect(await pageOverflow(page)).toBeLessThanOrEqual(0);

  await page.goto("admin/invites");
  const pending = page.getByRole("table", { name: "Pending invite links" });
  await expect(pending.getByText("contributor")).toBeVisible();
  await expect(pending.getByText("by ada")).toBeVisible();
  expect(await lines(pending.getByText(/^\d{4}-\d{2}-\d{2}/))).toBe(1);
  expect(await overflow(pending)).toBeLessThanOrEqual(0);
  expect(await pageOverflow(page)).toBeLessThanOrEqual(0);
});
