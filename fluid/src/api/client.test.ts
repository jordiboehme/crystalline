import { afterEach, describe, expect, it, vi } from "vitest";

import {
  AccountChanged,
  ApiProblem,
  api,
  dropLateAnswers,
  encodePermalink,
  encodeSegment,
  engramPath,
  setCsrfToken,
} from "./client";

/** A response the wrapper should treat as a successful JSON body. */
function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

/** A failure in the shape every route on this API answers with. */
function problemResponse(
  status: number,
  title: string,
  detail: string,
): Response {
  return new Response(
    JSON.stringify({ type: "about:blank", status, title, detail }),
    { status, headers: { "content-type": "application/problem+json" } },
  );
}

/**
 * A response whose body cannot be read: the headers arrived, the stream broke
 * before the bytes did. `fetch` resolves such a response and only `text()`
 * rejects, which is what makes it worth pinning.
 */
function unreadableResponse(status = 200): Response {
  const response = new Response("{}", {
    status,
    headers: { "content-type": "application/json" },
  });
  Object.defineProperty(response, "text", {
    value: () => Promise.reject(new TypeError("network error")),
  });
  return response;
}

/** Install a fetch stub and hand back the spy the assertions read. */
function stubFetch(...responses: Response[]) {
  const queue = [...responses];
  const spy = vi.fn((_input: string | URL | Request, _init?: RequestInit) => {
    const next = queue.shift();
    if (!next) {
      throw new Error("fetch called more times than the test stubbed");
    }
    return Promise.resolve(next);
  });
  vi.stubGlobal("fetch", spy);
  return spy;
}

/** The headers of the nth recorded call, as a `Headers`. */
function headersOf(spy: ReturnType<typeof stubFetch>, call = 0): Headers {
  const init = spy.mock.calls[call]?.[1];
  return new Headers(init?.headers);
}

afterEach(() => {
  vi.unstubAllGlobals();
  setCsrfToken(null);
});

describe("api", () => {
  it("prefixes /api/v1 and sends the session cookie", async () => {
    const spy = stubFetch(jsonResponse({ domains: [] }));

    await api("/domains");

    expect(spy.mock.calls[0]?.[0]).toBe("/api/v1/domains");
    expect(spy.mock.calls[0]?.[1]?.credentials).toBe("same-origin");
  });

  it("parses a problem+json failure into ApiProblem", async () => {
    stubFetch(problemResponse(404, "not found", "no engram 'ghost' in 'eng'"));

    const failure = await api("/domains/eng/engrams/ghost").catch(
      (error: unknown) => error,
    );

    expect(failure).toBeInstanceOf(ApiProblem);
    const problem = failure as ApiProblem;
    expect(problem.status).toBe(404);
    expect(problem.title).toBe("not found");
    expect(problem.detail).toBe("no engram 'ghost' in 'eng'");
    expect(problem.message).toContain("no engram 'ghost' in 'eng'");
  });

  it("surfaces a 403 as an ApiProblem without retrying", async () => {
    const spy = stubFetch(
      problemResponse(403, "forbidden", "this account is disabled"),
    );

    const failure = await api("/auth/me").catch((error: unknown) => error);

    expect(failure).toBeInstanceOf(ApiProblem);
    expect((failure as ApiProblem).status).toBe(403);
    expect((failure as ApiProblem).detail).toBe("this account is disabled");
    expect((failure as ApiProblem).described).toBe(true);
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it("treats 400 and 422 alike: both carry the detail to show", async () => {
    for (const status of [400, 422]) {
      stubFetch(problemResponse(status, "rejected", "name must not be empty"));

      const failure = await api("/users", {
        method: "POST",
        body: JSON.stringify({ name: "" }),
      }).catch((error: unknown) => error);

      expect(failure).toBeInstanceOf(ApiProblem);
      expect((failure as ApiProblem).status).toBe(status);
      expect((failure as ApiProblem).detail).toBe("name must not be empty");
      vi.unstubAllGlobals();
    }
  });

  it("falls back to the transport status when a failure carries no problem body", async () => {
    stubFetch(new Response("<html>gateway</html>", { status: 502 }));

    const failure = await api("/domains").catch((error: unknown) => error);

    expect(failure).toBeInstanceOf(ApiProblem);
    expect((failure as ApiProblem).status).toBe(502);
    expect((failure as ApiProblem).detail).not.toBe("");
    // Only the status is known: nothing described the problem.
    expect((failure as ApiProblem).described).toBe(false);
  });

  it.each([
    [
      502,
      "A proxy in front of Crystalline could not reach it. Crystalline may be restarting. Try again in a minute.",
    ],
    [
      503,
      "A proxy in front of Crystalline could not reach it. Crystalline may be restarting. Try again in a minute.",
    ],
    [
      504,
      "A proxy in front of Crystalline stopped waiting for the answer. The work may still be running on the server. Check its state before you try again.",
    ],
    [
      413,
      "The request is larger than a proxy in front of Crystalline accepts.",
    ],
    [429, "Too many requests. Wait a minute and try again."],
    [
      500,
      "The answer did not come from Crystalline. If this repeats, report it with the time and this status.",
    ],
  ])(
    "says what a %i without a problem body means, never 'request failed'",
    async (status, sentence) => {
      stubFetch(new Response("<html>gateway</html>", { status }));

      const failure = (await api("/domains").catch(
        (error: unknown) => error,
      )) as ApiProblem;

      expect(failure.title).toBe(`The server answered ${String(status)}`);
      expect(failure.detail).toBe(
        `The server answered ${String(status)}. ${sentence}`,
      );
      expect(failure.message).not.toMatch(/request failed/i);
      expect(failure.described).toBe(false);
    },
  );

  it("wraps a transport failure as an ApiProblem too", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject(new TypeError("Failed to fetch"))),
    );

    const failure = await api("/domains").catch((error: unknown) => error);

    expect(failure).toBeInstanceOf(ApiProblem);
    expect((failure as ApiProblem).status).toBe(0);
  });

  it("returns undefined for an empty 204 body", async () => {
    stubFetch(new Response(null, { status: 204 }));

    await expect(
      api("/users/ada", { method: "DELETE" }),
    ).resolves.toBeUndefined();
  });

  it("parses a 200 that really is JSON", async () => {
    stubFetch(jsonResponse({ domains: ["eng"] }));

    await expect(api("/domains")).resolves.toEqual({ domains: ["eng"] });
  });

  it("refuses a 200 whose body is not JSON", async () => {
    // A captive portal or a misconfigured proxy answering with its own sign-in
    // page. It is a failed request wearing a success status, and resolving it
    // as undefined would move the failure to whatever reads the missing field.
    stubFetch(
      new Response("<html>sign in</html>", {
        status: 200,
        headers: { "content-type": "text/html; charset=utf-8" },
      }),
    );

    const failure = await api("/domains").catch((error: unknown) => error);

    expect(failure).toBeInstanceOf(ApiProblem);
    const problem = failure as ApiProblem;
    expect(problem.status).toBe(200);
    expect(problem.title).toBe("unexpected response");
    expect(problem.detail).toContain("text/html");
  });

  it("refuses a 200 that announces JSON but is not", async () => {
    stubFetch(
      new Response("<html>sign in</html>", {
        status: 200,
        headers: { "content-type": "application/json" },
      }),
    );

    const failure = await api("/domains").catch((error: unknown) => error);

    expect(failure).toBeInstanceOf(ApiProblem);
    expect((failure as ApiProblem).title).toBe("unexpected response");
    expect((failure as ApiProblem).detail).toContain("not valid JSON");
  });

  it("refuses a 200 whose body could not be read", async () => {
    // A stream that broke mid-read is not an empty body, and an empty body on
    // a listing route is a claim about the knowledge base: "no domains are
    // registered on this instance yet". The app must not state that fact
    // because a read failed, so this leaves here as the failure it is.
    stubFetch(unreadableResponse());

    const failure = await api("/domains").catch((error: unknown) => error);

    expect(failure).toBeInstanceOf(ApiProblem);
    const problem = failure as ApiProblem;
    expect(problem.status).toBe(200);
    expect(problem.title).toBe("unexpected response");
    expect(problem.detail).toContain("could not be read");
  });

  it("keeps the transport status when a failure's body could not be read", async () => {
    stubFetch(unreadableResponse(503));

    const failure = await api("/domains").catch((error: unknown) => error);

    expect(failure).toBeInstanceOf(ApiProblem);
    expect((failure as ApiProblem).status).toBe(503);
    expect((failure as ApiProblem).detail).not.toBe("");
  });

  it("keeps a bodyless 200 as undefined rather than a failure", async () => {
    stubFetch(
      new Response("", {
        status: 200,
        headers: { "content-type": "text/html" },
      }),
    );

    await expect(api("/domains")).resolves.toBeUndefined();
  });
});

describe("problem extensions", () => {
  it("carries a problem body's extension members on the error", async () => {
    stubFetch(
      new Response(
        JSON.stringify({
          type: "about:blank",
          status: 412,
          title: "precondition failed",
          detail: "stale edit: engram changed since it was read",
          current_etag: '"abc123"',
          current_content: "---\ntitle: Alpha\n---\n\nTheirs.\n",
        }),
        {
          status: 412,
          headers: { "Content-Type": "application/problem+json" },
        },
      ),
    );
    const failure = await api("/domains/eng/engrams/alpha", {
      method: "PUT",
      body: "{}",
    }).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(ApiProblem);
    const problem = failure as ApiProblem;
    expect(problem.status).toBe(412);
    expect(problem.extensions.current_etag).toBe('"abc123"');
    expect(problem.extensions.current_content).toContain("Theirs.");
    // The four standard members are fields, not extensions.
    expect(problem.extensions.title).toBeUndefined();
  });
});

describe("csrf", () => {
  it("attaches the token on an unsafe method but not on a safe one", async () => {
    setCsrfToken("9f2c1d7e4b6a8035");
    const spy = stubFetch(jsonResponse({ ok: true }), jsonResponse({}));

    await api("/auth/logout", { method: "POST" });
    await api("/domains");

    expect(headersOf(spy, 0).get("x-csrf-token")).toBe("9f2c1d7e4b6a8035");
    expect(headersOf(spy, 1).has("x-csrf-token")).toBe(false);
  });

  it("sends the JSON content type on unsafe methods and never a form one", async () => {
    const spy = stubFetch(jsonResponse({ ok: true }));

    await api("/users", { method: "POST", body: JSON.stringify({}) });

    expect(headersOf(spy).get("content-type")).toBe("application/json");
  });

  it("sends no token when there is none, which is the trusted-header case", async () => {
    const spy = stubFetch(jsonResponse({ ok: true }));

    await api("/auth/logout", { method: "POST" });

    expect(headersOf(spy).has("x-csrf-token")).toBe(false);
  });

  it("keeps the token the login response handed back", async () => {
    setCsrfToken("from-login");
    const spy = stubFetch(jsonResponse({ ok: true }));

    await api("/auth/logout", { method: "POST" });

    expect(headersOf(spy).get("x-csrf-token")).toBe("from-login");
  });
});

describe("path building", () => {
  it("encodes a segment, slashes included", () => {
    expect(encodeSegment("eng ops")).toBe("eng%20ops");
    expect(encodeSegment("a/b")).toBe("a%2Fb");
    expect(encodeSegment("a?b#c")).toBe("a%3Fb%23c");
  });

  it("keeps a permalink's internal slashes literal and encodes each segment", () => {
    expect(encodePermalink("notes/deep/gamma")).toBe("notes/deep/gamma");
    expect(encodePermalink("notes/deep dive/gamma")).toBe(
      "notes/deep%20dive/gamma",
    );
    expect(encodePermalink("notes/a?b/c#d")).toBe("notes/a%3Fb/c%23d");
  });

  it("escapes a literal percent so it cannot read as an escape", () => {
    // encodeURIComponent escapes the "%" itself, so a second pass over an
    // already encoded permalink is the failure mode, not this one.
    expect(encodePermalink("notes/100%/gamma")).toBe("notes/100%25/gamma");
    expect(encodePermalink("notes/%2Fnot-a-slash")).toBe(
      "notes/%252Fnot-a-slash",
    );
    expect(engramPath("eng", "notes/100%/gamma")).toBe(
      "/domains/eng/engrams/notes/100%25/gamma",
    );
  });

  it("builds an engram path a nested permalink survives", () => {
    expect(engramPath("eng", "notes/deep/gamma")).toBe(
      "/domains/eng/engrams/notes/deep/gamma",
    );
    expect(engramPath("eng ops", "notes/deep dive/gamma")).toBe(
      "/domains/eng%20ops/engrams/notes/deep%20dive/gamma",
    );
  });

  it("requests the built path unchanged", async () => {
    const spy = stubFetch(jsonResponse({}));

    await api(engramPath("eng", "notes/deep/gamma"));

    expect(spy.mock.calls[0]?.[0]).toBe(
      "/api/v1/domains/eng/engrams/notes/deep/gamma",
    );
  });
});

describe("what a failure carries for a report", () => {
  it("keeps the method, the path without its query, the time and the request id header", async () => {
    stubFetch(
      new Response(
        JSON.stringify({
          type: "about:blank",
          status: 500,
          title: "internal error",
          detail: "Something went wrong on the server.",
          request_id: "from-the-body",
        }),
        {
          status: 500,
          headers: {
            "content-type": "application/problem+json",
            "x-request-id": "3f2a9c",
          },
        },
      ),
    );
    const before = Date.now();
    const failure = (await api("/domains/eng/sync/share?token=secret", {
      method: "post",
      body: "{}",
    }).catch((error: unknown) => error)) as ApiProblem;

    expect(failure).toBeInstanceOf(ApiProblem);
    expect(failure.method).toBe("POST");
    expect(failure.path).toBe("/domains/eng/sync/share");
    expect(failure.requestId).toBe("3f2a9c");
    expect(failure.at).toMatch(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z$/);
    expect(Date.parse(failure.at)).toBeGreaterThanOrEqual(before - 1000);
    expect(failure.cause).toBeNull();
    // The id is a field, not an extension the screens would print twice.
    expect(failure.extensions.request_id).toBeUndefined();
  });

  it("falls back to the body's request_id when the header is not readable", async () => {
    stubFetch(
      new Response(
        JSON.stringify({
          type: "about:blank",
          status: 500,
          title: "internal error",
          detail: "Something went wrong on the server.",
          request_id: "body-id-7",
        }),
        {
          status: 500,
          headers: { "content-type": "application/problem+json" },
        },
      ),
    );
    const failure = (await api("/domains").catch(
      (error: unknown) => error,
    )) as ApiProblem;
    expect(failure.requestId).toBe("body-id-7");
    expect(failure.method).toBe("GET");
  });

  it("keeps the request id on an answer that is not a problem detail", async () => {
    stubFetch(
      new Response("<html>bad gateway</html>", {
        status: 502,
        headers: { "content-type": "text/html", "x-request-id": "edge-1" },
      }),
    );
    const failure = (await api("/domains", { method: "DELETE" }).catch(
      (error: unknown) => error,
    )) as ApiProblem;
    expect(failure.status).toBe(502);
    expect(failure.requestId).toBe("edge-1");
    expect(failure.method).toBe("DELETE");
    expect(failure.path).toBe("/domains");
    expect(failure.detail).toMatch(/^The server answered 502\./);
  });

  it("keeps the context on a 200 whose body cannot be used", async () => {
    stubFetch(
      new Response("<html></html>", {
        status: 200,
        headers: { "content-type": "text/html", "x-request-id": "r-9" },
      }),
    );
    const failure = (await api("/domains/eng").catch(
      (error: unknown) => error,
    )) as ApiProblem;
    expect(failure.path).toBe("/domains/eng");
    expect(failure.requestId).toBe("r-9");
  });

  it("keeps the network cause, logs it once and does not call an online browser offline", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject(new TypeError("Failed to fetch"))),
    );
    try {
      const failure = (await api("/domains/eng", { method: "PUT" }).catch(
        (error: unknown) => error,
      )) as ApiProblem;
      expect(failure.status).toBe(0);
      expect(failure.cause).toBe("Failed to fetch");
      expect(failure.method).toBe("PUT");
      expect(failure.path).toBe("/domains/eng");
      expect(failure.requestId).toBeNull();
      expect(failure.detail).toMatch(/could not reach the server/i);
      expect(failure.detail).not.toMatch(/offline/i);
      expect(logged).toHaveBeenCalledTimes(1);
      expect(String(logged.mock.calls[0]?.[0])).toContain("PUT /domains/eng");
    } finally {
      logged.mockRestore();
    }
  });

  it("logs a failure once, not again for its retry or the next poll", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject(new TypeError("Failed to fetch"))),
    );
    try {
      await api("/domains/once").catch(() => undefined);
      await api("/domains/once").catch(() => undefined);
      await api("/domains/once").catch(() => undefined);
      expect(logged).toHaveBeenCalledTimes(1);
      // Another request is another failure.
      await api("/domains/other").catch(() => undefined);
      expect(logged).toHaveBeenCalledTimes(2);
    } finally {
      logged.mockRestore();
    }
  });

  it("says offline only when the browser says it is offline", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    const onLine = vi.spyOn(navigator, "onLine", "get").mockReturnValue(false);
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject(new TypeError("Failed to fetch"))),
    );
    try {
      const failure = (await api("/domains").catch(
        (error: unknown) => error,
      )) as ApiProblem;
      expect(failure.detail).toMatch(/offline/i);
      expect(failure.detail).toMatch(/could not reach the server/i);
    } finally {
      onLine.mockRestore();
      logged.mockRestore();
    }
  });

  it("still builds from the five plain arguments, stamped with the time", () => {
    const problem = new ApiProblem(0, "network error", "could not reach");
    expect(problem.method).toBeNull();
    expect(problem.path).toBeNull();
    expect(problem.requestId).toBeNull();
    expect(problem.cause).toBeNull();
    expect(Date.parse(problem.at)).not.toBeNaN();
  });
});

describe("Retry-After on a failure", () => {
  it.each([
    ["120", 120],
    ["soon", null],
    [null, null],
  ])("reads %s as %s seconds", async (header, seconds) => {
    const response = problemResponse(503, "busy", "try later");
    if (header !== null) {
      response.headers.set("retry-after", header);
    }
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(response));
    const failure = await api("/x").catch((e: unknown) => e);
    expect((failure as ApiProblem).retryAfter).toBe(seconds);
    vi.unstubAllGlobals();
  });
});

describe("an answer that comes after the account changed", () => {
  /** A fetch that waits for the test. */
  function heldFetch() {
    let answer: (response: Response) => void = () => undefined;
    vi.stubGlobal(
      "fetch",
      vi.fn(
        () =>
          new Promise<Response>((resolve) => {
            answer = resolve;
          }),
      ),
    );
    return (response: Response) => {
      answer(response);
    };
  }

  it.each([
    ["an answer", () => jsonResponse({ text: "of the earlier account" })],
    ["a refusal", () => problemResponse(401, "unauthorized", "log in first")],
  ])("reaches nobody: %s", async (_what, response) => {
    const release = heldFetch();
    const late = api("/domains/eng/engrams/alpha?x=1");
    dropLateAnswers();
    release(response());
    const error: unknown = await late.catch((e: unknown) => e);
    expect(error).toBeInstanceOf(AccountChanged);
    expect(error).toMatchObject({
      status: 0,
      method: "GET",
      path: "/domains/eng/engrams/alpha",
    });
  });

  it("is still the sign-in's own", async () => {
    const release = heldFetch();
    const login = api("/auth/login", { method: "POST" });
    dropLateAnswers();
    release(jsonResponse({ csrf: "new" }));
    await expect(login).resolves.toEqual({ csrf: "new" });
  });
});
