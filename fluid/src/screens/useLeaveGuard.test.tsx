/**
 * The leave guard's own cases, on a browser history: what waits, what goes
 * through, and where Back and Forward end up.
 */

import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { BrowserRouter, Link, Route, Routes, useLocation } from "react-router";
import { beforeEach, describe, expect, it } from "vitest";

import { leaveThrough } from "../backGates";
import { useLeaveGuard } from "./useLeaveGuard";

function Guarded() {
  const [holding, setHolding] = useState(true);
  const guard = useLeaveGuard(holding);
  return (
    <>
      <p>Guarded page</p>
      <Link to="/held">Here</Link>
      <Link to="/elsewhere">Elsewhere</Link>
      <button
        type="button"
        onClick={() => {
          setHolding(false);
        }}
      >
        Release
      </button>
      {guard.leaving && (
        <>
          <p>Asked</p>
          {/* What a save that lands does: take the way out, hold no more. */}
          <button
            type="button"
            onClick={() => {
              const go = guard.leaving;
              guard.stay();
              setHolding(false);
              go?.();
            }}
          >
            Leave
          </button>
          <button type="button" onClick={guard.stay}>
            Stay
          </button>
        </>
      )}
    </>
  );
}

function Other() {
  return <p>{`Page ${useLocation().pathname}`}</p>;
}

/** Go somewhere the way the router would have, with its place in history. */
function arrive(path: string, idx: number) {
  act(() => {
    window.history.pushState({ idx }, "", path);
    window.dispatchEvent(new PopStateEvent("popstate", { state: { idx } }));
  });
}

function draw(basename = "") {
  window.history.replaceState(null, "", `${basename}/start`);
  render(
    <BrowserRouter {...(basename ? { basename } : {})}>
      <Routes>
        <Route path="/held" element={<Guarded />} />
        <Route path="*" element={<Other />} />
      </Routes>
    </BrowserRouter>,
  );
  return userEvent.setup();
}

const step = (delta: number) => {
  act(() => {
    window.history.go(delta);
  });
};
const press = (user: ReturnType<typeof userEvent.setup>, name: string) =>
  user.click(screen.getByRole("button", { name }));
const at = async (path: string) => {
  await waitFor(() => {
    expect(window.location.pathname).toBe(path);
  });
};

describe("the leave guard", () => {
  beforeEach(() => {
    window.history.replaceState(null, "", "/");
  });

  it("goes on after Back once the page lets go", async () => {
    const user = draw();
    arrive("/one", 1);
    arrive("/held", 2);
    step(-1);
    await screen.findByText("Asked");
    await at("/held");
    await press(user, "Leave");
    expect(await screen.findByText("Page /one")).toBeInTheDocument();
  });

  it("takes a step of several entries in one", async () => {
    const user = draw();
    arrive("/one", 1);
    arrive("/two", 2);
    arrive("/held", 3);
    step(-3);
    await screen.findByText("Asked");
    await at("/held");
    await press(user, "Leave");
    expect(await screen.findByText("Page /start")).toBeInTheDocument();
  });

  it("asks before Forward leaves", async () => {
    const user = draw();
    arrive("/held", 1);
    await press(user, "Release");
    arrive("/after", 2);
    step(-1);
    await screen.findByText("Guarded page");
    step(1);
    await screen.findByText("Asked");
    await at("/held");
    await press(user, "Leave");
    expect(await screen.findByText("Page /after")).toBeInTheDocument();
  });

  it("answers a second Back with its own way out", async () => {
    const user = draw();
    arrive("/one", 1);
    arrive("/two", 2);
    arrive("/held", 3);
    step(-1);
    await screen.findByText("Asked");
    await at("/held");
    step(-2);
    await at("/held");
    await press(user, "Leave");
    expect(await screen.findByText("Page /one")).toBeInTheDocument();
  });

  it("knows its own page under a basename", async () => {
    const user = draw("/crystalline");
    arrive("/crystalline/held", 1);
    await user.click(screen.getByRole("link", { name: "Here" }));
    expect(screen.queryByText("Asked")).toBeNull();
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    expect(screen.getByText("Asked")).toBeInTheDocument();
    await at("/crystalline/held");
  });

  it("drops the question once nothing is held", async () => {
    const user = draw();
    arrive("/held", 1);
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    expect(screen.getByText("Asked")).toBeInTheDocument();
    await press(user, "Release");
    expect(screen.queryByText("Asked")).toBeNull();
  });

  it("asks before a way out that is no navigation", async () => {
    const user = draw();
    arrive("/held", 1);
    let went = 0;
    const out = () => {
      went += 1;
    };
    act(() => {
      leaveThrough(out);
    });
    expect(screen.getByText("Asked")).toBeInTheDocument();
    expect(went).toBe(0);
    await press(user, "Leave");
    expect(went).toBe(1);
    act(() => {
      leaveThrough(out);
    });
    expect(went).toBe(2);
  });
});
