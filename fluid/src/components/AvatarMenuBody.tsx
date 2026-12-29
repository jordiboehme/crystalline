/**
 * What the avatar menu holds (spec 4.3): who you are, the door to
 * Administration for an admin, Maintenance, the Display group, the shortcut
 * map, the Handbook and Log out. The anonymous viewer gets the same menu without the
 * account rows and with Log in in their place.
 *
 * An admin whose server found a newer release also gets a quiet chip under
 * the name, which opens the update note (`UpdateNote.tsx`, held by the
 * trigger in `AvatarMenu.tsx`).
 *
 * Lazy: only the trigger is in the entry (`AvatarMenu.tsx`).
 *
 * The three Display choices are segmented radio groups inside one row each.
 * Every segment is a menu radio item whose select does not close the menu, so
 * a reader can try Dark and then Large in one visit. Up and Down walk every
 * row as in any menu; Left and Right move within a group.
 */

import {
  ArrowUpCircle,
  BookOpen,
  Check,
  ExternalLink,
  Keyboard,
  LogIn,
  LogOut,
  Moon,
  MoveHorizontal,
  Settings,
  Stethoscope,
  Sun,
  ALargeSmall,
  User,
  UserRoundX,
} from "lucide-react";
import { DropdownMenu } from "radix-ui";
import { useId, useRef } from "react";
import type {
  CSSProperties,
  KeyboardEvent,
  ReactElement,
  ReactNode,
  RefObject,
  SyntheticEvent,
} from "react";
import { createPortal } from "react-dom";
import { Link, useMatch } from "react-router";

import { leaveThrough } from "../backGates";
import { useAuth } from "../auth/AuthContext";
import { HANDBOOK_URL } from "../handbook";
import { useLargeText } from "../layoutText";
import { useFullWidth } from "../layoutWidth";
import { useMarkSetting } from "../markSetting/context";
import { adminRoute, maintenanceRoute, profileRoute } from "../paths";
import { PREFETCH } from "../prefetch";
import { useTheme } from "../theme/context";
import { useWide } from "../useWide";
import type { ThemePreference } from "../theme/context";
import { ITEM_CLASSES, MENU_SEPARATOR } from "./menu";
import { BUTTON, Chip, RAIL_LABEL } from "./primitives";

const NOT_OUT = "The log out did not work. You may still be logged in.";

const ICON = "shrink-0 text-muted";
const SEGMENT =
  "inline-grid h-8 min-w-[30px] cursor-pointer place-items-center rounded-[5px] px-2 text-[13px] text-slate-600 outline-none dark:text-muted select-none data-[highlighted]:text-ink data-[highlighted]:ring-2 data-[highlighted]:ring-accent-600 data-[state=checked]:bg-seg-on data-[state=checked]:text-ink data-[state=checked]:shadow-[0_1px_2px_rgb(15_23_42/0.1)] md:h-6 md:text-xs dark:data-[highlighted]:ring-accent-400";

/** Left and Right move between the segments of the group the key came from. */
function walkGroup(event: KeyboardEvent<HTMLDivElement>): void {
  if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") {
    return;
  }
  const items = Array.from(
    event.currentTarget.querySelectorAll<HTMLElement>('[role="menuitemradio"]'),
  );
  const at = items.indexOf(document.activeElement as HTMLElement);
  if (at < 0) {
    return;
  }
  const step = event.key === "ArrowRight" ? 1 : -1;
  items[(at + step + items.length) % items.length]?.focus();
  event.preventDefault();
}

/** One Display row: an icon and a name, and the choices as a segmented group. */
function Choice<T extends string>({
  name,
  icon,
  value,
  options,
  onChoose,
}: {
  name: string;
  icon: ReactNode;
  value: T;
  options: { value: T; label: string }[];
  onChoose: (value: T) => void;
}): ReactElement {
  return (
    <div className="flex min-h-11 items-center gap-2.5 px-2.5 md:min-h-[34px]">
      {icon}
      <span aria-hidden="true" className="text-ink-2">
        {name}
      </span>
      <DropdownMenu.RadioGroup
        aria-label={name}
        value={value}
        onValueChange={(next) => {
          onChoose(next as T);
        }}
        onKeyDown={walkGroup}
        className="ml-auto inline-flex gap-0.5 rounded-[9px] bg-seg p-0.5 md:rounded-[7px]"
      >
        {options.map((option) => (
          <DropdownMenu.RadioItem
            key={option.value}
            value={option.value}
            className={SEGMENT}
            onSelect={(event) => {
              event.preventDefault();
            }}
          >
            {option.label}
          </DropdownMenu.RadioItem>
        ))}
      </DropdownMenu.RadioGroup>
    </div>
  );
}

const THEMES: { value: ThemePreference; label: string }[] = [
  { value: "system", label: "System" },
  { value: "light", label: "Light" },
  { value: "dark", label: "Dark" },
];

/** The account rows, or the anonymous viewer's one line. */
function Who(): ReactElement {
  const { user, capabilities } = useAuth();
  if (!user) {
    return (
      <div className="flex items-center gap-3 px-2.5 pt-2.5 pb-3">
        <span className="avatar avatar-anon">
          <UserRoundX aria-hidden="true" size={16} strokeWidth={1.75} />
        </span>
        <DropdownMenu.Label className="text-muted">
          No account on this session
        </DropdownMenu.Label>
      </div>
    );
  }
  const role = capabilities.role ?? "viewer";
  const roleWords =
    role === "none"
      ? "No role on this instance"
      : `${role.charAt(0).toUpperCase()}${role.slice(1)} on this instance`;
  return (
    <div className="flex items-center gap-3 px-2.5 pt-2.5 pb-3">
      <span aria-hidden="true" className="avatar avatar-lg">
        {(Array.from(user.display.trim())[0] ?? "?").toUpperCase()}
      </span>
      <DropdownMenu.Label className="min-w-0">
        <b
          className="block truncate text-sm font-semibold text-ink"
          title={user.name}
        >
          {user.display}
        </b>
        <span className="block truncate text-[12.5px] text-muted">
          {user.name === user.display ? "" : `${user.name} - `}
          {roleWords}
        </span>
      </DropdownMenu.Label>
    </div>
  );
}

export default function AvatarMenuBody({
  onShortcuts,
  onUpdateNote,
  onLogout,
  notOut,
}: {
  onShortcuts: () => void;
  /** Open the update note; the menu closes first. */
  onUpdateNote: () => void;
  onLogout: () => void;
  /** The last log out failed, and nothing was pressed since. */
  notOut: boolean;
}): ReactElement {
  const notOutId = useId();
  const { user, capabilities } = useAuth();
  const { preference, resolved, choose } = useTheme();
  const { largeText, toggleLargeText } = useLargeText();
  const { fullWidth, toggleFullWidth } = useFullWidth();
  const { showOnEditLine, setShowOnEditLine } = useMarkSetting();
  const wide = useWide();
  const onMaintenance = useMatch(maintenanceRoute()) !== null;
  const glyph = { "aria-hidden": true, size: 16, strokeWidth: 1.75 } as const;

  return (
    <>
      <div aria-hidden="true" className="avatar-grab" />
      <Who />
      {user && capabilities.canAdminister && capabilities.updateAvailable && (
        <DropdownMenu.Item
          className={ITEM_CLASSES}
          aria-label={`Crystalline ${capabilities.updateAvailable} available`}
          textValue={`${capabilities.updateAvailable} available`}
          onSelect={onUpdateNote}
        >
          <Chip variant="accent">
            <ArrowUpCircle
              aria-hidden="true"
              size={12}
              strokeWidth={1.75}
              className="mr-1"
            />
            {capabilities.updateAvailable} available
          </Chip>
        </DropdownMenu.Item>
      )}
      {user && (
        <>
          {/*
            Ungated, unlike the row under it: this one is about the
            account named above rather than about the instance, so every
            signed-in session has one to open. A viewer's says why there is no
            identity to connect there, which is an answer rather than a door
            that will not open.
          */}
          <DropdownMenu.Item className={ITEM_CLASSES} asChild>
            <Link to={profileRoute()} {...PREFETCH.profile}>
              <User {...glyph} className={ICON} />
              Profile
            </Link>
          </DropdownMenu.Item>
          {/* One door: the area behind it lists its own pages. */}
          {capabilities.canAdminister && (
            <DropdownMenu.Item className={ITEM_CLASSES} asChild>
              <Link to={adminRoute()} {...PREFETCH.admin}>
                <Settings {...glyph} className={ICON} />
                Administration
              </Link>
            </DropdownMenu.Item>
          )}
        </>
      )}
      {!user && (
        <DropdownMenu.Item className={ITEM_CLASSES} asChild>
          <Link to="/login">
            <LogIn {...glyph} className={ICON} />
            Log in
          </Link>
        </DropdownMenu.Item>
      )}
      <DropdownMenu.Separator className={MENU_SEPARATOR} />
      {/*
        A plain link with the active state worked out here: the item's slot
        joins class names as text, which a NavLink's class function does not
        survive.
      */}
      <DropdownMenu.Item
        className={
          onMaintenance
            ? `${ITEM_CLASSES} bg-accent-tint font-medium text-ink`
            : ITEM_CLASSES
        }
        asChild
      >
        <Link
          to={maintenanceRoute()}
          {...PREFETCH.maintenance}
          aria-current={onMaintenance ? "page" : undefined}
        >
          <Stethoscope {...glyph} className={ICON} />
          Maintenance
        </Link>
      </DropdownMenu.Item>

      <DropdownMenu.Separator className={MENU_SEPARATOR} />
      <DropdownMenu.Group aria-label="Display">
        <div className={`hidden px-2.5 pt-1 pb-1 md:block ${RAIL_LABEL}`}>
          Display
        </div>
        <Choice
          name="Theme"
          icon={
            resolved === "dark" ? (
              <Moon {...glyph} className={ICON} />
            ) : (
              <Sun {...glyph} className={ICON} />
            )
          }
          value={preference}
          options={THEMES}
          onChoose={choose}
        />
        <Choice
          name="Text size"
          icon={<ALargeSmall {...glyph} className={ICON} />}
          value={largeText ? "large" : "regular"}
          options={[
            { value: "regular", label: "Regular" },
            { value: "large", label: "Large" },
          ]}
          onChoose={(next) => {
            if ((next === "large") !== largeText) {
              toggleLargeText();
            }
          }}
        />
        {/* Below the medium breakpoint the content is always full width, so the choice is not offered there. */}
        {wide && (
          <Choice
            name="Width"
            icon={<MoveHorizontal {...glyph} className={ICON} />}
            value={fullWidth ? "full" : "reading"}
            options={[
              { value: "reading", label: "Reading" },
              { value: "full", label: "Full" },
            ]}
            onChoose={(next) => {
              if ((next === "full") !== fullWidth) {
                toggleFullWidth();
              }
            }}
          />
        )}
        <DropdownMenu.CheckboxItem
          className={ITEM_CLASSES}
          checked={showOnEditLine}
          onCheckedChange={setShowOnEditLine}
          onSelect={(event) => {
            event.preventDefault();
          }}
        >
          <span className="grid size-4 shrink-0 place-items-center">
            <DropdownMenu.ItemIndicator>
              <Check {...glyph} className="text-ink" />
            </DropdownMenu.ItemIndicator>
          </span>
          Show Markdown marks on the line I edit
        </DropdownMenu.CheckboxItem>
      </DropdownMenu.Group>

      <DropdownMenu.Separator className={MENU_SEPARATOR} />
      {/* Kept on a phone too: a tablet in split view and a phone with a hardware keyboard have the keys. */}
      <DropdownMenu.Item className={ITEM_CLASSES} onSelect={onShortcuts}>
        <Keyboard {...glyph} className={ICON} />
        Keyboard shortcuts
        <kbd
          aria-hidden="true"
          className="text-caption ml-auto rounded border border-hair-strong px-1.5 text-slate-600 dark:text-muted"
        >
          ?
        </kbd>
      </DropdownMenu.Item>
      <DropdownMenu.Item className={ITEM_CLASSES} asChild>
        <a href={HANDBOOK_URL} target="_blank" rel="noreferrer">
          <BookOpen {...glyph} className={ICON} />
          Handbook <span className="sr-only">(opens in a new tab)</span>
          <ExternalLink
            aria-hidden="true"
            size={14}
            strokeWidth={1.75}
            className="ml-auto text-faint"
          />
        </a>
      </DropdownMenu.Item>
      {user && (
        <>
          <DropdownMenu.Separator className={MENU_SEPARATOR} />
          <DropdownMenu.Group>
            {notOut && (
              <DropdownMenu.Label
                id={notOutId}
                className="px-2.5 py-1.5 text-sm text-red-700 dark:text-red-300"
              >
                {NOT_OUT}
              </DropdownMenu.Label>
            )}
            <DropdownMenu.Item
              className={ITEM_CLASSES}
              aria-describedby={notOut ? notOutId : undefined}
              onSelect={() => {
                leaveThrough(onLogout);
              }}
            >
              <LogOut {...glyph} className={ICON} />
              Log out
            </DropdownMenu.Item>
          </DropdownMenu.Group>
          {/* A menu holds only rows, so what is read aloud stands outside.
              `aria-live` keeps it readable while the menu hides the page. */}
          {notOut &&
            createPortal(
              <p role="alert" aria-live="assertive" className="sr-only">
                {NOT_OUT}
              </p>,
              document.body,
            )}
        </>
      )}
    </>
  );
}

/**
 * A log out that failed while the person went on with something else. It
 * stands under the avatar, takes no focus and no key, and stays until it is
 * closed. The header it stands in is under every dialog, and is what `fixed`
 * measures from (its blur makes it so), hence no `bottom`.
 */
export function NotOutNote({
  avatar,
  low,
  onLogout,
  onClose,
}: {
  avatar: RefObject<HTMLButtonElement | null>;
  /** The update note hangs at the avatar: stand at the foot of the window. */
  low: boolean;
  onLogout: () => void;
  onClose: () => void;
}): ReactElement {
  const box = useRef<HTMLDivElement>(null);
  // Where the keyboard came from, to go back there.
  const from = useRef<HTMLElement | null>(null);
  // Above the notices at the foot of the window (`App.tsx`), if there are any.
  const notices = document.querySelector("[data-notices]")?.clientHeight ?? 0;
  // The update note closes on a press or a focus outside it. One in this note
  // must not count, or the note would move away from under the pointer.
  const keepLow = (event: SyntheticEvent) => {
    if (low) {
      event.stopPropagation();
    }
  };
  return (
    <div
      ref={box}
      onPointerDown={keepLow}
      className={`menu-face fixed right-3 w-72 ${low ? "top-(--low)" : "top-16"}`}
      style={
        {
          "--low": `calc(100dvh - 8.5rem - ${String(notices)}px)`,
        } as CSSProperties
      }
      onMouseDown={(event) => {
        // A press here leaves the caret where it is.
        event.preventDefault();
      }}
      onFocus={(event) => {
        keepLow(event);
        const last = event.relatedTarget;
        if (last instanceof HTMLElement && !box.current?.contains(last)) {
          from.current = last;
        }
      }}
    >
      <p
        role="alert"
        className="px-2.5 py-1.5 text-sm text-red-700 dark:text-red-300"
      >
        {NOT_OUT}
      </p>
      <div className="flex justify-end gap-2 p-1">
        <button
          type="button"
          className={BUTTON.ghost}
          onClick={() => {
            if (box.current?.contains(document.activeElement)) {
              const back = from.current;
              (back?.isConnected ? back : avatar.current)?.focus();
            }
            onClose();
          }}
        >
          Close
        </button>
        <button
          type="button"
          className={BUTTON.secondary}
          onClick={() => {
            avatar.current?.focus();
            onClose();
            leaveThrough(onLogout);
          }}
        >
          Try again
        </button>
      </div>
    </div>
  );
}
