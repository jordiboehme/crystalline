/**
 * An aid over the editor that cannot load is missing and takes nothing with
 * it; the next thing it is wanted for asks for it again.
 */

import { act, render, screen } from "@testing-library/react";
import type { ComponentType } from "react";
import { useLayoutEffect } from "react";
import { afterEach, describe, expect, test, vi } from "vitest";

import { lazyAid } from "./lazyAid";

interface Props {
  wanted: object | null;
}
type Loaded = { default: ComponentType<Props> };

const Bar = ({ wanted }: Props) => (
  <p>{wanted === null ? "bar at rest" : "bar"}</p>
);

function slotOf(load: () => Promise<Loaded>, onMissing?: () => void) {
  const Aid = lazyAid<Props>(load, (props) => props.wanted, onMissing);
  return function Slot(props: Props) {
    return (
      <>
        <p>the text</p>
        <Aid {...props} />
      </>
    );
  };
}

/** Lets a load that has come back be drawn. */
const settled = () => act(() => Promise.resolve());

afterEach(() => {
  vi.restoreAllMocks();
});

describe("lazyAid", () => {
  test("loads with the first thing it is wanted for, then stays", async () => {
    const load = vi.fn(() => Promise.resolve({ default: Bar }));
    const Slot = slotOf(load);
    const { rerender } = render(<Slot wanted={null} />);
    await settled();
    expect(load).not.toHaveBeenCalled();
    rerender(<Slot wanted={{}} />);
    expect(await screen.findByText("bar")).toBeInTheDocument();
    rerender(<Slot wanted={null} />);
    expect(screen.getByText("bar at rest")).toBeInTheDocument();
    rerender(<Slot wanted={{}} />);
    expect(load).toHaveBeenCalledTimes(1);
  });

  test("is missing when it cannot load, and is asked for again", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    const cause = new TypeError("Failed to fetch module");
    const load = vi
      .fn<() => Promise<Loaded>>()
      .mockRejectedValueOnce(cause)
      .mockResolvedValue({ default: Bar });
    const onMissing = vi.fn();
    const Slot = slotOf(load, onMissing);
    const first = {};
    const { rerender } = render(<Slot wanted={first} />);
    await settled();
    expect(screen.getByText("the text")).toBeInTheDocument();
    expect(screen.queryByText("bar")).toBeNull();
    expect(onMissing).toHaveBeenCalledTimes(1);
    // The same selection does not ask in a loop, and none asks nothing.
    rerender(<Slot wanted={first} />);
    rerender(<Slot wanted={null} />);
    await settled();
    expect(load).toHaveBeenCalledTimes(1);
    rerender(<Slot wanted={{}} />);
    expect(await screen.findByText("bar")).toBeInTheDocument();
    expect(load).toHaveBeenCalledTimes(2);
    // Why it failed, once: a module that threw is not just "no network".
    expect(logged.mock.calls).toEqual([[cause]]);
  });

  test("logs one failed load once, however many places wait for it", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    const cause = new Error("the module threw");
    const Slot = slotOf(() => Promise.reject(cause));
    render(
      <>
        <Slot wanted={{}} />
        <Slot wanted={{}} />
      </>,
    );
    await settled();
    expect(logged.mock.calls).toEqual([[cause]]);
  });

  test("is drawn when it arrives between a new wish and its effect", () => {
    // A stand-in for the promise, so that the arrival has an exact moment.
    let arrive: (loaded: Loaded) => void = () => {};
    const load = () =>
      ({
        then: (loaded: (module: Loaded) => void) => {
          arrive = loaded;
          return new Promise(() => {});
        },
      }) as unknown as Promise<Loaded>;
    const Aid = lazyAid<Props>(load, (props) => props.wanted);
    const Arrival = ({ now }: { now: boolean }) => {
      useLayoutEffect(() => {
        if (now) arrive({ default: Bar });
      }, [now]);
      return null;
    };
    const Both = ({ wanted, now }: Props & { now: boolean }) => (
      <>
        <Aid wanted={wanted} />
        <Arrival now={now} />
      </>
    );
    const { rerender } = render(<Both wanted={{}} now={false} />);
    rerender(<Both wanted={null} now={false} />);
    rerender(<Both wanted={{}} now />);
    expect(screen.getByText("bar")).toBeInTheDocument();
  });

  test("asks once while a load runs, whatever it is wanted for", async () => {
    let arrive: (loaded: Loaded) => void = () => {};
    const load = vi.fn(
      () =>
        new Promise<Loaded>((resolve) => {
          arrive = resolve;
        }),
    );
    const Slot = slotOf(load);
    const { rerender } = render(<Slot wanted={{}} />);
    rerender(<Slot wanted={{}} />);
    arrive({ default: Bar });
    expect(await screen.findByText("bar")).toBeInTheDocument();
    expect(load).toHaveBeenCalledTimes(1);
  });
});
