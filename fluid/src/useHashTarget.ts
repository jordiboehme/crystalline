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

/** The id a location hash names, "" for none. A broken encoding stays as it is. */
export function hashId(hash: string): string {
  const id = hash.slice(1);
  try {
    return decodeURIComponent(id);
  } catch {
    return id;
  }
}

/** Calls `then` at the person's first own move. Returns a stop. */
function onOwnMove(then: () => void): () => void {
  const options = { capture: true, passive: true };
  for (const kind of OWN_MOVES) {
    window.addEventListener(kind, then, options);
  }
  return () => {
    for (const kind of OWN_MOVES) {
      window.removeEventListener(kind, then, options);
    }
  };
}

/** Lets go of the place held now. The window has one scroll, so there is one. */
let letGo: () => void = () => undefined;

/**
 * Scrolls to `target` and holds it there while the page around it changes
 * height, until the person's first own move. Returns a stop.
 */
export function landOn(target: Element, article: Element | null): () => void {
  letGo();
  let at = 0;
  let height = 0;
  const place = () => {
    if (!target.isConnected) {
      stop();
      return;
    }
    target.scrollIntoView({ block: "start" });
    at = window.scrollY;
    height = document.documentElement.scrollHeight;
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
  const forget = onOwnMove(() => {
    stop();
  });
  const stop = () => {
    observer.disconnect();
    forget();
    window.removeEventListener("scroll", onScroll);
  };
  letGo = stop;
  window.addEventListener("scroll", onScroll, { passive: true });
  // The body for what changes above the article, the article for when a
  // longer column beside it keeps the body's height.
  observer.observe(document.body);
  if (article !== null) {
    observer.observe(article);
  }
  place();
  return stop;
}

/** One press of a link, or one arrival with a hash. */
interface Landing {
  id: string;
  /** Landed, or the person moved before there was anything to land on. */
  over: boolean;
  stop: () => void;
}

/**
 * Lands on the element `hash` names, once per `page`, `hash` and press of a
 * link. `ready` says that the page is drawn. An element that comes with a
 * later read of the page is still landed on, unless the person moved first.
 */
export function useHashTarget({
  hash,
  page,
  ready,
  article,
}: {
  hash: string;
  page: string;
  ready: boolean;
  article: RefObject<HTMLElement | null>;
}): void {
  // New with every navigation, so also when the same link is pressed again.
  const { key } = useLocation();
  const landing = useRef<Landing | null>(null);
  useEffect(() => {
    const id = hashId(hash);
    if (id === "") {
      return;
    }
    const now: Landing = { id, over: false, stop: () => undefined };
    landing.current = now;
    return () => {
      landing.current = null;
      now.stop();
    };
  }, [hash, page, key]);
  // After every draw, because any of them can bring the element.
  useEffect(() => {
    const now = landing.current;
    if (!ready || now === null || now.over) {
      return;
    }
    now.stop();
    const target = document.getElementById(now.id);
    if (target !== null) {
      now.over = true;
      now.stop = landOn(target, article.current);
      return;
    }
    now.stop = onOwnMove(() => {
      now.over = true;
      now.stop();
    });
  });
}
