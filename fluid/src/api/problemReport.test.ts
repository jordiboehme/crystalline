import { describe, expect, it } from "vitest";

import { ApiProblem } from "./client";
import { ShareJobProblem, problemLine, problemReport } from "./problemReport";

const AT = "2026-12-15T13:03:22.000Z";

/** The local clock time of {@link AT}, as the line prints it. */
function clock(iso: string): string {
  const date = new Date(iso);
  return [date.getHours(), date.getMinutes(), date.getSeconds()]
    .map((part) => String(part).padStart(2, "0"))
    .join(":");
}

function shareFailure(detail = "The proxy did not answer."): ApiProblem {
  return new ApiProblem(502, "bad gateway", detail, {}, false, {
    method: "POST",
    path: "/domains/eng/sync/share",
    at: AT,
    requestId: "3f2a9c",
  });
}

describe("problemLine", () => {
  it("prints the status, the request, the time and the request id", () => {
    expect(problemLine(shareFailure())).toBe(
      `HTTP 502 - POST /domains/eng/sync/share - ${clock(AT)} - request 3f2a9c`,
    );
  });

  it("leaves the id out when the message already names it", () => {
    const line = problemLine(
      shareFailure("Report this request id to your administrator: 3f2a9c."),
    );
    expect(line).not.toContain("request 3f2a9c");
    expect(line).toContain("HTTP 502");
  });

  it("says no answer and keeps the cause for a request that never arrived", () => {
    const problem = new ApiProblem(
      0,
      "network error",
      "Could not reach",
      {},
      true,
      {
        method: "GET",
        path: "/domains",
        at: AT,
        cause: "Failed to fetch",
      },
    );
    expect(problemLine(problem)).toBe(
      `No answer - GET /domains - ${clock(AT)} - Failed to fetch`,
    );
  });

  it("prints the time for an error the app threw itself", () => {
    expect(problemLine(new Error("boom"))).toMatch(/^\d\d:\d\d:\d\d$/);
  });
});

describe("problemReport", () => {
  it("copies every field, the message and Fluid's version as plain text", () => {
    const text = problemReport(shareFailure());
    expect(text).toContain("Message: The proxy did not answer.");
    expect(text).toContain("Status: HTTP 502");
    expect(text).toContain("Request: POST /domains/eng/sync/share");
    expect(text).toContain(`Time: ${AT}`);
    expect(text).toContain("Request id: 3f2a9c");
    expect(text).toMatch(/^Fluid: \S+$/m);
  });

  it("keeps the cause and never a query", () => {
    const problem = new ApiProblem(
      0,
      "network error",
      "Could not reach",
      {},
      true,
      {
        method: "GET",
        path: "/auth/sso/callback?code=secret&state=x",
        at: AT,
        cause: "Failed to fetch",
      },
    );
    const text = problemReport(problem);
    expect(text).toContain("Cause: Failed to fetch");
    expect(text).toContain("Request: GET /auth/sso/callback");
    expect(text).not.toContain("secret");
    expect(text).not.toContain("?");
  });

  it("copies the message and the time of an error the app threw", () => {
    const text = problemReport(new TypeError("x is undefined"));
    expect(text).toContain("Message: x is undefined");
    expect(text).toContain("Error: TypeError");
    expect(text).toMatch(/^Time: \d{4}-/m);
  });
});

describe("a failed share job", () => {
  const failed = () =>
    new ShareJobProblem("GitHub is down", {
      domain: "eng",
      jobId: "1-1",
      step: "committing",
      filesSent: 1200,
      filesTotal: 3000,
      requestId: "req-9",
      at: AT,
    });

  it("names the job, the step, the files and the request in the line", () => {
    expect(problemLine(failed())).toBe(
      `job 1-1 - committing - 1200 of 3000 files sent - ${clock(AT)} - request req-9`,
    );
  });

  it("copies the job's facts and the request that started it", () => {
    const text = problemReport(failed());
    expect(text).toContain("Message: GitHub is down");
    expect(text).toContain("Request: POST /domains/eng/sync/share");
    expect(text).toContain("Job: 1-1");
    expect(text).toContain("Step: committing");
    expect(text).toContain("Files sent: 1200 of 3000");
    expect(text).toContain("Request id: req-9");
    expect(text).toContain(`Time: ${AT}`);
  });

  it("leaves out what the job does not know", () => {
    const bare = new ShareJobProblem("lost", {
      domain: "eng",
      jobId: "1-1",
      step: null,
      filesSent: null,
      filesTotal: null,
      requestId: null,
      at: AT,
    });
    expect(problemLine(bare)).toBe(`job 1-1 - ${clock(AT)}`);
  });
});
