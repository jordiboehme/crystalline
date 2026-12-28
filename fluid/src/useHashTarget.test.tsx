/**
 * A link to a section lands on that section once: later reads of the page
 * leave the reader where they are, late content does not push the section
 * away, and the person's first own move ends that.
 */

import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useRef } from "react";
import { Link, MemoryRouter, useLocation, useNavigate } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { focusSection, hashId, landOn, useHashTarget } from "./useHashTarget";

/** The ids scrolled to, in order. */
let scrolled: string[] = [];
let observers: FakeResizeObserver[] = [];

class FakeResizeObserver {
  watched: Element[] = [];
  private readonly callback: () => void;
  constructor(callback: () => void) {
    this.callback = callback;
    observers.push(this);
  }
  observe(element: Element) {
    this.watched.push(element);
  }
  unobserve() {}
  disconnect() {
    this.watched = [];
  }
  fire() {
    if (this.watched.length > 0) {
      this.callback();
    }
  }
}

/** Something on the page got its height: a picture, a diagram. */
function lateContent(): void {
  act(() => {
    for (const observer of [...observers]) {
      observer.fire();
    }
  });
}

function setScroll(values: { scrollY?: number; height?: number }): void {
  if (values.scrollY !== undefined) {
    Object.defineProperty(window, "scrollY", {
      configurable: true,
      value: values.scrollY,
    });
  }
  if (values.height !== undefined) {
    Object.defineProperty(document.documentElement, "scrollHeight", {
      configurable: true,
      value: values.height,
    });
  }
}

const sharedResizeObserver = globalThis.ResizeObserver;
const scrollYBefore = Object.getOwnPropertyDescriptor(window, "scrollY");

beforeEach(() => {
  scrolled = [];
  observers = [];
  globalThis.ResizeObserver =
    FakeResizeObserver as unknown as typeof ResizeObserver;
  vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (
    this: Element,
  ) {
    scrolled.push(this.id);
  });
});

afterEach(() => {
  globalThis.ResizeObserver = sharedResizeObserver;
  vi.restoreAllMocks();
  Reflect.deleteProperty(document.documentElement, "scrollHeight");
  if (scrollYBefore) {
    Object.defineProperty(window, "scrollY", scrollYBefore);
  }
});

const PAGE_IDS = ["s-one", "s-two", "über-uns"];

function Page({ ready, ids }: { ready: boolean; ids: string[] }) {
  const { hash, pathname } = useLocation();
  const navigate = useNavigate();
  const article = useRef<HTMLElement | null>(null);
  useHashTarget({ hash, page: pathname, ready, article });
  return (
    <>
      <Link to="#s-one">one</Link>
      <Link to="#s-two">two</Link>
      <Link to="/other#s-one">other page</Link>
      <button type="button" onClick={() => void navigate(-1)}>
        back
      </button>
      <button type="button" onClick={() => void navigate(1)}>
        forward
      </button>
      {ready && (
        <article ref={article}>
          {ids.map((id) => (
            <section key={id} id={id} />
          ))}
        </article>
      )}
    </>
  );
}

function open(at: string, ready = true, ids: string[] = PAGE_IDS) {
  const draw = (nowReady: boolean, nowIds: string[]) => (
    <MemoryRouter initialEntries={[at]}>
      <Page ready={nowReady} ids={nowIds} />
    </MemoryRouter>
  );
  const view = render(draw(ready, ids));
  return {
    unmount: view.unmount,
    show: (nowReady: boolean, nowIds: string[] = PAGE_IDS) => {
      view.rerender(draw(nowReady, nowIds));
    },
  };
}

function press(name: string): Promise<void> {
  return userEvent.click(screen.getByText(name));
}

describe("useHashTarget", () => {
  it("lands once the page is there", () => {
    const page = open("/page#s-two", false);
    expect(scrolled).toEqual([]);
    page.show(true);
    expect(scrolled).toEqual(["s-two"]);
  });

  it("a refetch does not scroll again", () => {
    const page = open("/page#s-two");
    page.show(true);
    page.show(true, [...PAGE_IDS, "s-new"]);
    expect(scrolled).toEqual(["s-two"]);
  });

  it("a page that goes away and comes back is gone back to while the person has not moved", () => {
    const page = open("/page#s-two");
    page.show(false);
    page.show(true);
    expect(scrolled).toEqual(["s-two", "s-two"]);
    // And held again.
    lateContent();
    expect(scrolled).toHaveLength(3);
  });

  it.each(["before", "after"])(
    "a page that goes away and comes back does not scroll again when the person moved %s it went",
    (when) => {
      const page = open("/page#s-two");
      if (when === "before") {
        window.dispatchEvent(new Event("wheel"));
      }
      page.show(false);
      lateContent();
      if (when === "after") {
        window.dispatchEvent(new Event("wheel"));
      }
      page.show(true);
      lateContent();
      expect(scrolled).toEqual(["s-two"]);
    },
  );

  it("a new hash does, and so does the same section on another page", async () => {
    open("/page#s-two");
    await press("one");
    expect(scrolled).toEqual(["s-two", "s-one"]);
    await press("other page");
    expect(scrolled).toEqual(["s-two", "s-one", "s-one"]);
  });

  it("the same link pressed again does", async () => {
    open("/page");
    await press("one");
    await press("one");
    expect(scrolled).toEqual(["s-one", "s-one"]);
  });

  it("Back and Forward land on the section of their address", async () => {
    open("/page");
    await press("one");
    await press("two");
    await press("back");
    await press("forward");
    expect(scrolled).toEqual(["s-one", "s-two", "s-one", "s-two"]);
  });

  it("late content keeps the target in place", () => {
    open("/page#s-two");
    lateContent();
    lateContent();
    expect(scrolled).toEqual(["s-two", "s-two", "s-two"]);
  });

  it.each(["wheel", "touchstart", "keydown", "pointerdown"])(
    "after the person scrolls, late content moves nothing (%s)",
    (kind) => {
      open("/page#s-two");
      document.body.dispatchEvent(new Event(kind, { bubbles: true }));
      lateContent();
      expect(scrolled).toEqual(["s-two"]);
    },
  );

  it("a scroll with no press, wheel or key is the person's too", () => {
    setScroll({ scrollY: 300, height: 2000 });
    open("/page#s-two");
    // The scroll of the landing itself.
    window.dispatchEvent(new Event("scroll"));
    lateContent();
    expect(scrolled).toHaveLength(2);
    setScroll({ scrollY: 900 });
    window.dispatchEvent(new Event("scroll"));
    lateContent();
    expect(scrolled).toHaveLength(2);
  });

  it("a scroll the browser made because the height changed ends nothing", () => {
    setScroll({ scrollY: 300, height: 2000 });
    open("/page#s-two");
    setScroll({ scrollY: 700, height: 2400 });
    window.dispatchEvent(new Event("scroll"));
    lateContent();
    expect(scrolled.length).toBeGreaterThan(1);
  });

  it("a hash that names nothing scrolls nowhere", () => {
    open("/page#s-gone");
    lateContent();
    expect(scrolled).toEqual([]);
  });

  it("a section that comes with a later read is landed on", () => {
    const page = open("/page#s-new");
    page.show(true, [...PAGE_IDS, "s-new"]);
    expect(scrolled).toEqual(["s-new"]);
  });

  it("a person who scrolled before the section was there stays", () => {
    const page = open("/page#s-new");
    window.dispatchEvent(new Event("wheel"));
    page.show(true, [...PAGE_IDS, "s-new"]);
    expect(scrolled).toEqual([]);
  });

  it("a scroll without a press before the section was there counts too", () => {
    setScroll({ scrollY: 0, height: 2000 });
    const page = open("/page#s-new");
    setScroll({ scrollY: 500 });
    window.dispatchEvent(new Event("scroll"));
    page.show(true, [...PAGE_IDS, "s-new"]);
    expect(scrolled).toEqual([]);
  });

  it("a key pressed while the page still loads does not cancel the link", () => {
    const page = open("/page#s-two", false);
    window.dispatchEvent(new Event("keydown"));
    page.show(true);
    expect(scrolled).toEqual(["s-two"]);
  });

  it("reads a hash with encoded letters, and one that is broken", () => {
    const page = open("/page#%C3%BCber-uns");
    expect(scrolled).toEqual(["über-uns"]);
    page.unmount();
    open("/page#%E4");
    expect(scrolled).toEqual(["über-uns"]);
  });

  it("holds nothing once the page is left", () => {
    const page = open("/page#s-two");
    page.unmount();
    lateContent();
    expect(scrolled).toEqual(["s-two"]);
  });
});

describe("landOn", () => {
  function heading(id: string): HTMLElement {
    const element = document.createElement("h2");
    element.id = id;
    document.body.append(element);
    return element;
  }

  afterEach(() => {
    document.body.replaceChildren();
  });

  it("lets go of the place held before", () => {
    heading("first");
    heading("second");
    landOn("first", null);
    landOn("second", null);
    lateContent();
    expect(scrolled).toEqual(["first", "second", "second"]);
  });

  it("finds the section again when its element became another one", () => {
    const limits = heading("limits");
    landOn("limits", null);
    limits.id = "usage";
    heading("limits");
    lateContent();
    expect(scrolled).toEqual(["limits", "limits"]);
  });

  it("takes the focus along to the element that has the name now", () => {
    const limits = heading("limits");
    landOn("limits", null);
    limits.tabIndex = -1;
    limits.focus();
    limits.id = "usage";
    const next = heading("limits");
    lateContent();
    expect(next).toHaveFocus();
  });

  it("ends when the page changes, also when the next one has the section", () => {
    const before = window.location.pathname;
    heading("limits");
    landOn("limits", null);
    try {
      window.history.pushState(null, "", "/another/page");
      lateContent();
      expect(scrolled).toEqual(["limits"]);
      window.history.replaceState(null, "", before);
      lateContent();
      expect(scrolled).toEqual(["limits"]);
    } finally {
      window.history.replaceState(null, "", before);
    }
  });

  it("ends when the section is gone, also when it comes back", () => {
    const limits = heading("limits");
    landOn("limits", null);
    limits.id = "usage";
    lateContent();
    heading("limits");
    lateContent();
    expect(scrolled).toEqual(["limits"]);
  });
});

describe("focusSection", () => {
  function heading(id: string): HTMLElement {
    const element = document.createElement("h2");
    element.id = id;
    document.body.append(element);
    return element;
  }

  afterEach(() => {
    document.body.replaceChildren();
  });

  it("goes along with the name when its element becomes another section", async () => {
    const limits = heading("limits");
    landOn("limits", null);
    focusSection(limits);
    // The person moves, which ends the hold; the focus stays on the heading.
    window.dispatchEvent(new Event("wheel"));
    for (const other of ["usage", "setup"]) {
      const focused = document.activeElement as HTMLElement;
      focused.id = other;
      const next = heading("limits");
      await waitFor(() => {
        expect(next).toHaveFocus();
      });
    }
    expect(scrolled).toEqual(["limits"]);
  });

  it("does not take the focus from where the person went", async () => {
    const limits = heading("limits");
    focusSection(limits);
    const field = document.createElement("input");
    document.body.append(field);
    field.focus();
    limits.id = "usage";
    heading("limits");
    await new Promise((resolve) => {
      setTimeout(resolve);
    });
    expect(field).toHaveFocus();
  });
});

describe("hashId", () => {
  it("is the decoded text, or the text as it stands", () => {
    expect(hashId("")).toBe("");
    expect(hashId("#")).toBe("");
    expect(hashId("#s-one")).toBe("s-one");
    expect(hashId("#%C3%BCber")).toBe("über");
    expect(hashId("#100%")).toBe("100%");
  });
});
