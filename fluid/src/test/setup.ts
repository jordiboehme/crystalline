/**
 * What every test file gets before it runs: the DOM matchers, a clean document
 * between tests, and the handful of browser APIs jsdom does not implement but
 * the Radix primitives call into.
 */

import "@testing-library/jest-dom/vitest";
import { cleanup, configure } from "@testing-library/react";
import { afterEach } from "vitest";

import { FakeBroadcastChannel, FakeLocks } from "../events/testSupport";

afterEach(() => {
  cleanup();
});

// The margin every `findBy`/`waitFor` in the suite waits within, raised from
// the 1000ms default.
//
// This is a test-harness value and nothing else: no production timer moved,
// and the debounces the app actually ships (the 500ms dry run, the 1s draft
// writer) are untouched. What it buys is headroom on a loaded machine, where
// a screen that would settle in 1.1s is not a defect but did fail the suite -
// the three flaky tests this program named all had the same shape, a real
// wait that occasionally outran the default rather than a wrong assertion.
// Raising the ceiling does not slow a passing run down by a millisecond,
// since these helpers return the moment their condition holds; it only
// lengthens how long a genuinely broken one takes to admit it.
configure({ asyncUtilTimeout: 3000 });

// Node ships its own global `localStorage`/`sessionStorage`. vitest's jsdom
// environment only overrides a global that already exists on `globalThis`
// when the name is on its fixed list of window properties, and storage is
// not on it, so Node's copy - unusable without `--localstorage-file` - wins
// over jsdom's real one. `globalThis.jsdom` is the live `JSDOM` instance the
// environment stashed there, and its `window` carries the storage jsdom
// actually implements; repointing the two globals at it is what makes
// `localStorage` behave like a browser's inside every test.
const jsdomWindow = (globalThis as { jsdom?: { window: Window } }).jsdom
  ?.window;
if (jsdomWindow) {
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    get: () => jsdomWindow.localStorage,
  });
  Object.defineProperty(globalThis, "sessionStorage", {
    configurable: true,
    get: () => jsdomWindow.sessionStorage,
  });
}

// A Radix menu calls the Pointer Events capture API and `scrollIntoView`
// while opening. jsdom 31.1 and newer implement the capture API itself (its
// `setPointerCapture` throws for a pointer id other than 1), and the guard
// below keeps jsdom's own; the shims only fill in what jsdom lacks, which
// today is `scrollIntoView`. They are no-ops: the tests assert on what is in
// the document, never on where it scrolled to.
for (const name of [
  "hasPointerCapture",
  "setPointerCapture",
  "releasePointerCapture",
] as const) {
  if (!(name in Element.prototype)) {
    Object.defineProperty(Element.prototype, name, {
      value: () => false,
      writable: true,
    });
  }
}
// jsdom 31.1 added `window.matchMedia`, and it matches no query at all, so
// every component would draw its narrow frame. The components read a missing
// `matchMedia` as the desktop frame, and the tests that need a query answered
// stub it themselves, so the suite keeps it missing.
Reflect.deleteProperty(window, "matchMedia");
if (!("scrollIntoView" in Element.prototype)) {
  Object.defineProperty(Element.prototype, "scrollIntoView", {
    value: () => undefined,
    writable: true,
  });
}

// jsdom performs no layout, so every element reports an `offsetHeight` and a
// `clientHeight` of 0. A virtualized list measures its scrolling box that way
// (its rows by `offsetHeight`, and the box itself by `clientHeight` in the
// virtual-core 3.19.6 that @tanstack/react-virtual 3.14.21 brings) and, told
// it is zero pixels tall, draws no rows at all. One nominal viewport for the
// whole suite is what makes those lists renderable here; the tests that care
// about the number set their own scroll offsets against it. `clientHeight` is
// a getter so a test can still spy on it.
//
// Every element answers 600 here, `document.documentElement` included. An
// overflow test (one that compares `scrollHeight` against `clientHeight`)
// must therefore set both on the element it measures: setting only
// `scrollHeight` compares it against this 600, not against jsdom's 0.
Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
  configurable: true,
  value: 600,
});
Object.defineProperty(HTMLElement.prototype, "clientHeight", {
  configurable: true,
  get: () => 600,
});

// CodeMirror measures text through Ranges, which jsdom leaves layout-less.
// Zero-size answers are enough: the tests assert on documents and DOM
// structure, never on pixel geometry.
const zeroRect = {
  x: 0,
  y: 0,
  top: 0,
  bottom: 0,
  left: 0,
  right: 0,
  width: 0,
  height: 0,
  toJSON: () => ({}),
} as DOMRect;
Range.prototype.getBoundingClientRect = () => zeroRect;
Range.prototype.getClientRects = () =>
  ({
    length: 0,
    item: () => null,
    *[Symbol.iterator]() {},
  }) as unknown as DOMRectList;

// Radix measures its content with a ResizeObserver, which jsdom does not have.
if (!("ResizeObserver" in globalThis)) {
  Object.defineProperty(globalThis, "ResizeObserver", {
    value: class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
    writable: true,
  });
}

// The change stream elects one tab per browser through Web Locks and passes
// frames on over a `BroadcastChannel`. jsdom has no Web Locks, and Node's
// own `BroadcastChannel` reaches across worker threads and keeps a process
// alive while one is open, so every test file gets in-memory stand-ins of
// both: one fake browser per file, whose only tab is the one under test.
Object.defineProperty(navigator, "locks", {
  configurable: true,
  value: new FakeLocks(),
});
Object.defineProperty(globalThis, "BroadcastChannel", {
  configurable: true,
  writable: true,
  value: FakeBroadcastChannel,
});
