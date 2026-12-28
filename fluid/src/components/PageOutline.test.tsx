/**
 * The outline of a long page: nothing below three `##` sections, a link per
 * heading otherwise, and the section being read marked while scrolling.
 */

import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { headingSlug } from "../anchors";
import { PageOutline } from "./PageOutline";
import type { OutlineHeading } from "./PageOutline";

type Callback = (entries: Partial<IntersectionObserverEntry>[]) => void;
let callback: Callback = () => undefined;

beforeEach(() => {
  class FakeObserver {
    constructor(cb: Callback) {
      callback = cb;
    }
    observe() {}
    disconnect() {}
    unobserve() {}
  }
  vi.stubGlobal("IntersectionObserver", FakeObserver);
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

function headings(texts: [string, 2 | 3][]): OutlineHeading[] {
  return texts.map(([text, level]) => ({ id: headingSlug(text), text, level }));
}

describe("PageOutline", () => {
  it("links three sections and their subsections by the anchor slugs", () => {
    render(
      <PageOutline
        headings={headings([
          ["Setup", 2],
          ["Install steps", 3],
          ["Usage", 2],
          ["Limits", 2],
        ])}
      />,
    );
    const nav = screen.getByRole("navigation", { name: "On this page" });
    const links = nav.querySelectorAll("a");
    expect(Array.from(links).map((a) => a.getAttribute("href"))).toEqual([
      "#setup",
      "#install-steps",
      "#usage",
      "#limits",
    ]);
  });

  it("draws nothing below three sections", () => {
    const { container } = render(
      <PageOutline
        headings={headings([
          ["Setup", 2],
          ["Usage", 2],
          ["Detail", 3],
        ])}
      />,
    );
    expect(container).toBeEmptyDOMElement();
  });

  it("marks the section that scrolled into view", () => {
    const list = headings([
      ["Setup", 2],
      ["Usage", 2],
      ["Limits", 2],
    ]);
    for (const h of list) {
      const el = document.createElement("h2");
      el.id = h.id;
      document.body.append(el);
    }
    render(<PageOutline headings={list} />);
    expect(document.querySelector("[aria-current]")).toBeNull();
    act(() => {
      callback([
        {
          isIntersecting: true,
          target: document.getElementById("usage") as Element,
        },
      ]);
    });
    const current = document.querySelectorAll("a[aria-current=location]");
    expect(current).toHaveLength(1);
    expect(current[0]?.textContent).toBe("Usage");
  });

  it("keeps the section it went to in place while the page grows", async () => {
    let grow: () => void = () => undefined;
    const watched: Element[] = [];
    const sharedResizeObserver = globalThis.ResizeObserver;
    globalThis.ResizeObserver = class {
      constructor(cb: () => void) {
        grow = cb;
      }
      observe(element: Element) {
        watched.push(element);
      }
      unobserve() {}
      disconnect() {
        grow = () => undefined;
      }
    } as unknown as typeof ResizeObserver;
    const spy = vi.spyOn(Element.prototype, "scrollIntoView");
    const list = headings([
      ["Setup", 2],
      ["Usage", 2],
      ["Limits", 2],
    ]);
    const article = document.createElement("article");
    for (const h of list) {
      const el = document.createElement("h2");
      el.id = h.id;
      article.append(el);
    }
    document.body.append(article);
    try {
      render(<PageOutline headings={list} />);
      await userEvent.click(screen.getByRole("link", { name: "Limits" }));
      expect(spy).toHaveBeenCalledTimes(1);
      expect(watched).toContain(article);
      grow();
      expect(spy).toHaveBeenCalledTimes(2);
      expect(spy.mock.contexts[1]).toBe(document.getElementById("limits"));
      window.dispatchEvent(new Event("wheel"));
      grow();
      expect(spy).toHaveBeenCalledTimes(2);
    } finally {
      spy.mockRestore();
      globalThis.ResizeObserver = sharedResizeObserver;
    }
  });
});
