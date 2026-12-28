/**
 * A link to a section lands on that section, once.
 *
 * Once, because a page is read again after every change, and a reader who has
 * moved on must stay where they are. But the first landing alone is not
 * enough: a picture or a diagram above the section gets its height later and
 * pushes the section out of the window. So the section is held in place until
 * the person moves on their own.
 */

import type { RefObject } from "react";
import { useEffect, useRef } from "react";
import { useLocation } from "react-router";

/**
 * What a person does first when they take over. A link is pressed before it
 * navigates, so the press never ends the landing it asks for.
 */
const OWN_MOVES = ["wheel", "touchstart", "keydown", "pointerdown"] as const;
const OPTIONS = { capture: true, passive: true };

/** The id a location hash names, "" for none. A broken encoding stays as it is. */
export function hashId(hash: string): string {
  const id = hash.slice(1);
  try {
    return decodeURIComponent(id);
  } catch {
    return id;
  }
}

interface Held {
  /** Goes to the element again if another one has the name now. */
  check: () => void;
  stop: () => void;
}

/** Lets go of the place held now. The window has one scroll, so there is one. */
let letGo: () => void = () => undefined;

/**
 * Scrolls to the element `find` answers and holds it there while the page
 * around it changes height, until the person's first own move. The element is
 * asked for every time: after a change of the text React may draw another
 * heading into the same element.
 */
function hold(
  find: () => HTMLElement | null,
  article: () => Element | null,
  {
    wait,
    landed,
  }: {
    /** While there is no such element, wait for it instead of ending. */
    wait: boolean;
    /** Called at the first landing. */
    landed?: ((target: HTMLElement) => void) | undefined;
  },
): Held {
  letGo();
  let held: HTMLElement | null = null;
  let seen = false;
  let over = false;
  let watched: Element | null = null;
  let at = 0;
  let height = 0;
  const place = () => {
    const before = held;
    held = find();
    if (held === null && !wait) {
      stop();
      return;
    }
    // The focus on the old element would now be on another section.
    if (held !== before && before?.contains(document.activeElement)) {
      focusSection(held);
    }
    // The article for when a longer column beside it keeps the body's height.
    const around = article();
    if (around !== null && around !== watched) {
      watched = around;
      observer.observe(around);
    }
    held?.scrollIntoView({ block: "start" });
    at = window.scrollY;
    height = document.documentElement.scrollHeight;
    if (held !== null && !seen) {
      seen = true;
      landed?.(held);
    }
  };
  // Not every scroll has a press before it: a dragged scroll bar or a screen
  // reader may send none. A scroll that no change of height explains is the
  // person's.
  const onScroll = () => {
    if (window.scrollY === at) {
      return;
    }
    if (document.documentElement.scrollHeight === height) {
      stop();
    } else {
      place();
    }
  };
  const observer = new ResizeObserver(place);
  const stop = () => {
    over = true;
    observer.disconnect();
    for (const kind of OWN_MOVES) {
      window.removeEventListener(kind, stop, OPTIONS);
    }
    window.removeEventListener("scroll", onScroll);
  };
  letGo = stop;
  for (const kind of OWN_MOVES) {
    window.addEventListener(kind, stop, OPTIONS);
  }
  window.addEventListener("scroll", onScroll, { passive: true });
  // The body for what changes above the article.
  observer.observe(document.body);
  place();
  return {
    check: () => {
      if (!over && find() !== held) {
        place();
      }
    },
    stop,
  };
}

/**
 * Goes to the element named `id` and holds it there (see {@link hold}), but
 * only on this page: the next one can have a section of the same name.
 */
export function landOn(id: string, article: Element | null): void {
  const page = window.location.pathname;
  hold(
    () =>
      window.location.pathname === page ? document.getElementById(id) : null,
    () => article,
    { wait: false },
  );
}

/** Follows the section that got the focus last, if its name moves on. */
let renamed: MutationObserver | null = null;

/**
 * Hands the focus to the heading of a section, so the next Tab goes on from
 * there. `section` is the heading itself or what stands around it.
 *
 * After a change of the text React may draw another section into the same
 * element. As long as the focus is still there, it goes along to the element
 * that has the name now, also when the place is not held any more.
 */
export function focusSection(section: Element | null): void {
  const headings = "h1, h2, h3, h4, h5, h6";
  const heading = section?.matches(headings)
    ? section
    : section?.querySelector(headings);
  if (section && heading instanceof HTMLElement) {
    heading.tabIndex = -1;
    heading.focus({ preventScroll: true });
    renamed?.disconnect();
    const id = section.id;
    renamed = new MutationObserver(() => {
      if (section.id !== id && heading === document.activeElement) {
        focusSection(document.getElementById(id));
      }
    });
    renamed.observe(section, { attributeFilter: ["id"] });
  }
}

/** One press of a link, or one arrival with a hash. */
interface Landing {
  id: string;
  held: Held | null;
  undo: () => void;
}

/**
 * Lands on the element `hash` names, once per `page`, `hash` and press of a
 * link. `ready` says that the page is drawn. An element that comes with a
 * later read of the page, or goes and comes back, is landed on as well, until
 * the person moves on their own.
 */
export function useHashTarget({
  hash,
  page,
  ready,
  article,
  inside = false,
  landed,
}: {
  hash: string;
  page: string;
  ready: boolean;
  article: RefObject<HTMLElement | null>;
  /** Whether only an element inside `article` counts. */
  inside?: boolean;
  /** Called once per landing; what it returns runs when the landing is left. */
  landed?: (target: HTMLElement) => () => void;
}): void {
  // New with every navigation, so also when the same link is pressed again.
  const { key } = useLocation();
  const landing = useRef<Landing | null>(null);
  useEffect(() => {
    const now: Landing = {
      id: hashId(hash),
      held: null,
      undo: () => undefined,
    };
    landing.current = now;
    return () => {
      landing.current = null;
      now.held?.stop();
      now.undo();
    };
  }, [hash, page, key]);
  // After every draw, because any of them can bring the element or put
  // another one in its place.
  useEffect(() => {
    const now = landing.current;
    if (!ready || now === null || now.id === "") {
      return;
    }
    if (now.held !== null) {
      now.held.check();
      return;
    }
    now.held = hold(
      () => {
        const target = document.getElementById(now.id);
        return !inside || article.current?.contains(target) ? target : null;
      },
      () => article.current,
      {
        wait: true,
        landed: (target) => {
          now.undo = landed?.(target) ?? now.undo;
        },
      },
    );
  });
}
