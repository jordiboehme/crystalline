/**
 * The avatar in the top bar (spec 4.3): a 32px circle with the initial that
 * opens the one menu holding who you are, what only an administrator reaches,
 * Maintenance, the display choices, the shortcut map, the Handbook and Log out.
 *
 * Only the trigger and the menu's frame are in the entry; the body is a lazy
 * part (`AvatarMenuBody.tsx`), fetched when a pointer or the keyboard reaches
 * the trigger and in any case a moment after the page has settled. A part that
 * failed to arrive says so as a menu item a keyboard can reach, and that
 * item's reload is the way back. The same load-once pattern as the domain
 * switcher, which is why the two read alike.
 *
 * The anonymous viewer is a neutral circle with a crossed-out person. Its name
 * is "Viewing anonymously", shown as the tooltip, because browsing without an
 * account changes what the app will let you do.
 *
 * Below the medium breakpoint the open menu is a bottom sheet: the stylesheet
 * (`.avatar-menu` in index.css) moves the same popper to the foot of the window
 * with a scrim, so there is one menu and one set of keys on every width.
 *
 * When the probe names a newer version (an admin only, spec S28), the body
 * shows a quiet chip, and the chip opens a small popover anchored to this
 * avatar (`UpdateNote.tsx`, lazy too). It lives here rather than in the body,
 * because the body goes when the menu closes.
 */

import { UserRoundX } from "lucide-react";
import { DropdownMenu } from "radix-ui";
import { useEffect, useRef, useState } from "react";
import type { ComponentProps, ReactElement, RefObject } from "react";

import { useAuth } from "../auth/AuthContext";
import type * as MenuModule from "./AvatarMenuBody";
import { lazyChunk } from "../lazyChunk";
import { LazyBoundary } from "./LazyBoundary";
import { UpdateNoteFailed } from "./UpdateNoteShell";
import { ITEM_CLASSES } from "./menu";
import { Loading } from "./Loading";
import { FOCUS_RING, Tooltip } from "./primitives";
import { personLabelWithLogin } from "../people";

const UpdateNote = lazyChunk(() => import("./UpdateNote"));

let loaded: typeof MenuModule | undefined;
let pending: Promise<void> | undefined;

/** Fetch the menu's body once; a failure is not kept, though a browser may. */
function load(): Promise<void> {
  pending ??= import("./AvatarMenuBody").then(
    (module) => {
      loaded = module;
    },
    (cause: unknown) => {
      pending = undefined;
      throw cause;
    },
  );
  return pending;
}

/** Fetch ahead of a click, quietly: the open says so if it failed. */
function preload(): void {
  load().catch(() => undefined);
}

/**
 * Whether the focus is on something of the person's own, a text for example:
 * not on the page itself, the avatar or its menu.
 */
function isElsewhere(avatar: HTMLElement | null): boolean {
  const at = document.activeElement;
  return (
    at !== null &&
    at !== document.body &&
    at !== avatar &&
    at.closest(".avatar-menu") === null
  );
}

export function AvatarMenu({
  onShortcuts,
}: {
  /** Open the keyboard shortcut map, handing over the place focus returns to. */
  onShortcuts: (opener: HTMLElement | null) => void;
}): ReactElement {
  const { user, capabilities, logout } = useAuth();
  const [open, setOpen] = useState(false);
  // A log out that failed says so for as long as somebody is logged in: in
  // the menu, which opens again, or in a note under the avatar when the
  // person is already doing something else.
  const [failed, setFailed] = useState<"menu" | "note" | null>(null);
  const notOut = user === null ? null : failed;
  const onLogout = () => {
    setFailed(null);
    logout().catch(() => {
      setFailed(isElsewhere(triggerRef.current) ? "note" : "menu");
    });
  };
  const triggerRef = useRef<HTMLButtonElement>(null);
  // The version the open note names, taken when it opened: a later probe
  // that drops or changes the field leaves an open note alone until the
  // reader closes it.
  const [noteFor, setNoteFor] = useState<string | null>(null);
  useEffect(() => {
    const timer = setTimeout(preload, 1500);
    return () => {
      clearTimeout(timer);
    };
  }, []);
  const label = user ? user.display : "Viewing anonymously";
  const initial = user ? (Array.from(user.display.trim())[0] ?? "?") : "";

  const available = capabilities.updateAvailable;
  return (
    <>
      <DropdownMenu.Root
        open={open || notOut === "menu"}
        onOpenChange={(next) => {
          setOpen(next);
          setFailed(null);
        }}
      >
        <Tooltip
          label={user ? personLabelWithLogin(user.name, user.display) : label}
        >
          <DropdownMenu.Trigger
            ref={triggerRef}
            aria-label={label}
            onPointerEnter={preload}
            onFocus={preload}
            className={`avatar ${user ? "" : "avatar-anon"} ${FOCUS_RING}`}
          >
            {user ? (
              <span aria-hidden="true">{initial.toUpperCase()}</span>
            ) : (
              <UserRoundX aria-hidden="true" size={16} strokeWidth={1.75} />
            )}
          </DropdownMenu.Trigger>
        </Tooltip>
        <DropdownMenu.Portal>
          <DropdownMenu.Content
            align="end"
            sideOffset={6}
            collisionPadding={8}
            className="avatar-menu"
            // Radix hands the focus back to the avatar a tick after the menu
            // closes. When a link in the menu has taken the reader to another
            // screen, that screen has already put the focus on its main
            // region, and the avatar must not take it away again.
            onCloseAutoFocus={(event) => {
              const active = document.activeElement;
              if (active instanceof HTMLElement && active !== document.body) {
                event.preventDefault();
              }
            }}
          >
            <Body
              triggerRef={triggerRef}
              onShortcuts={onShortcuts}
              notOut={notOut === "menu"}
              onLogout={onLogout}
              onUpdateNote={() => {
                // A tick later, so the menu has let go of the page (a modal
                // menu holds the body's pointer events) before the note opens.
                setTimeout(() => {
                  setNoteFor(available);
                });
              }}
            />
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
      {/* The menu was open, so its part is here. */}
      {notOut === "note" && loaded !== undefined && (
        <loaded.NotOutNote
          avatar={triggerRef}
          low={noteFor !== null}
          onLogout={onLogout}
          onClose={() => {
            setFailed(null);
          }}
        />
      )}
      {noteFor !== null && (
        <LazyBoundary
          fallback={null}
          failed={
            <UpdateNoteFailed
              anchor={triggerRef}
              available={noteFor}
              onClose={() => {
                setNoteFor(null);
              }}
            />
          }
        >
          <UpdateNote
            anchor={triggerRef}
            current={capabilities.serverVersion}
            available={noteFor}
            onClose={() => {
              setNoteFor(null);
            }}
          />
        </LazyBoundary>
      )}
    </>
  );
}

/**
 * What the open menu holds. Mounted on every open, so it reads the module as
 * it is then: the body at once when it has arrived, else a loading line until
 * it does, or the reload item when it failed.
 */
function Body({
  triggerRef,
  onShortcuts,
  ...menu
}: {
  triggerRef: RefObject<HTMLButtonElement | null>;
  onShortcuts: (opener: HTMLElement | null) => void;
} & Omit<
  ComponentProps<typeof MenuModule.default>,
  "onShortcuts"
>): ReactElement {
  const [failed, setFailed] = useState(false);
  const [ready, setReady] = useState(loaded !== undefined);
  // A body that arrives after the menu has opened lands while the focus is on
  // the menu's own container (Radix looked for a first item and found none),
  // so a keyboard that opened the menu would start on nothing. Once it has
  // arrived, the first row takes the focus, unless it has already moved.
  const late = useRef(loaded === undefined);
  useEffect(() => {
    if (!ready || !late.current) {
      return;
    }
    late.current = false;
    const timer = setTimeout(() => {
      const active = document.activeElement;
      if (active?.getAttribute("role") === "menu") {
        active.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
      }
    });
    return () => {
      clearTimeout(timer);
    };
  }, [ready]);
  useEffect(() => {
    if (loaded === undefined) {
      load().then(
        () => {
          setReady(true);
        },
        () => {
          setFailed(true);
        },
      );
    }
  }, []);
  if (loaded !== undefined) {
    return (
      <loaded.default
        onShortcuts={() => {
          onShortcuts(triggerRef.current);
        }}
        {...menu}
      />
    );
  }
  return failed ? (
    <DropdownMenu.Item
      className={ITEM_CLASSES}
      onSelect={() => {
        location.reload();
      }}
    >
      Could not load the menu. Reload
    </DropdownMenu.Item>
  ) : (
    <Loading compact label="Loading menu" className="px-2.5 py-2" />
  );
}
