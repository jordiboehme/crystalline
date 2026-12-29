/**
 * The page a sign-in goes back to, kept over single sign-on.
 *
 * Single sign-on leaves this app and may bring back another person. So the
 * page of the earlier account is not in the address the provider returns to:
 * it waits here, in this tab, and the login screen opens it for that account
 * only.
 */

import type { FromLocation } from "./RequireAuth";

const KEY = "fluid.signin.from";

type From = NonNullable<FromLocation["from"]>;

export function rememberReturn(from: From): void {
  try {
    sessionStorage.setItem(KEY, JSON.stringify(from));
  } catch {
    // Without storage the sign-in ends on the home screen.
  }
}

export function forgetReturn(): void {
  try {
    sessionStorage.removeItem(KEY);
  } catch {
    // Nothing was kept.
  }
}

export function rememberedReturn(): From | undefined {
  try {
    const kept: unknown = JSON.parse(sessionStorage.getItem(KEY) ?? "null");
    const from = kept as From | null;
    return typeof from?.pathname === "string" &&
      typeof from.search === "string" &&
      typeof from.hash === "string" &&
      typeof from.account === "string"
      ? from
      : undefined;
  } catch {
    return undefined;
  }
}
