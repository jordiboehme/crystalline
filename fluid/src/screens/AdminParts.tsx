/**
 * Pieces the Administration pages share: the page heading with its one line,
 * and the field that shows a secret once.
 */

import type { ReactNode } from "react";
import { useEffect, useId, useRef } from "react";

import { BUTTON, CONTROL_HEIGHT, FIELD } from "../components/primitives";
import { copyText, useSaid } from "../components/useSaid";
import { ProblemNotice } from "../components/ProblemNotice";
import { formatInstant } from "../format";
import type { Notice } from "./accounts";

/** A page heading with the one line under it that says what the page is for. */
export function PageHeader({
  title,
  children,
}: {
  title: string;
  children: ReactNode;
}) {
  return (
    <header>
      <h1 className="text-display">{title}</h1>
      <p className="mt-1 text-sm text-muted">{children}</p>
    </header>
  );
}

/**
 * A secret the server hands over once: a token or an invite link, in a read
 * only field with a copy button and the sentence that it is not shown again.
 *
 * The value lives only in the caller's component state. Done, or leaving the
 * page, unmounts this and the value is gone. The field takes the focus when
 * it appears, so a keyboard user lands on what to copy, and the whole box
 * comes into view with it: its buttons stand under the field.
 */
export function ShownOnce({
  label,
  copyLabel,
  value,
  note,
  onDone,
}: {
  /** The field's label, which names what this is for. */
  label: string;
  /** The copy button's accessible name, such as "Copy the token". */
  copyLabel: string;
  value: string;
  /** An extra line under the sentence, for how to use the value. */
  note?: ReactNode;
  onDone: () => void;
}) {
  const [said, say] = useSaid();
  const field = useRef<HTMLInputElement>(null);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    field.current?.focus();
    field.current?.select();
    box.current?.scrollIntoView({ block: "nearest" });
  }, []);
  return (
    <div
      ref={box}
      role="group"
      aria-label={label}
      className="flex scroll-my-20 flex-col gap-2 rounded border border-accent-600/40 bg-accent-50 p-3 dark:border-accent-400/40 dark:bg-accent-950/40"
    >
      <label className="flex flex-col gap-1 text-sm font-medium">
        {label}
        <input
          ref={field}
          readOnly
          value={value}
          onFocus={(event) => {
            event.currentTarget.select();
          }}
          className={`w-full font-mono ${FIELD}`}
        />
      </label>
      <p className="text-sm">Copy it now. It is not shown again.</p>
      {note}
      <div className="flex flex-wrap items-center gap-2">
        <button
          type="button"
          aria-label={copyLabel}
          onClick={() => {
            copyText(value, say);
          }}
          className={`${CONTROL_HEIGHT} ${BUTTON.primary}`}
        >
          Copy
        </button>
        <button
          type="button"
          onClick={onDone}
          className={`${CONTROL_HEIGHT} ${BUTTON.secondary}`}
        >
          Done
        </button>
        <span role="status" className="text-caption text-ink-3">
          {said}
        </span>
      </div>
    </div>
  );
}

/**
 * An instant in a table, on one line. In a narrow table, as on a phone, the
 * time stands under the day: beside it there is no room left for the name in
 * the same row. The box around the table is the `@container` it is measured
 * by, because the sidebar takes its part of the window.
 */
export function TableInstant({ value }: { value: string }) {
  const [day, time] = formatInstant(value).split(" ");
  return (
    <span className="whitespace-nowrap">
      <span>{day}</span>
      {time !== undefined && (
        <>
          {" "}
          <span className="@max-lg:block">{time}</span>
        </>
      )}
    </span>
  );
}

/** A notice in its box: the server's sentence, or what just happened. */
export function NoticeLine({
  kind,
  text,
  error,
}: {
  kind: "problem" | "done";
  text: string;
  /** The failure behind a problem, so it can be reported. */
  error?: Error | undefined;
}) {
  if (kind === "problem") {
    return (
      <ProblemNotice
        error={error ?? text}
        message={text}
        className="rounded border border-red-300 bg-red-50 px-3 py-2 text-sm text-red-800 dark:border-red-900 dark:bg-red-950 dark:text-red-200"
      />
    );
  }
  return (
    <p
      role="status"
      className="rounded border border-slate-200 bg-slate-50 px-3 py-2 text-sm text-slate-700 dark:border-slate-800 dark:bg-slate-900 dark:text-slate-300"
    >
      {text}
    </p>
  );
}

/**
 * The answer to an action, drawn in the part that asked for it.
 *
 * It takes the focus only when the action left none: the pressed control is
 * gone, is shut now, or goes with the answer (`takesFocus`). So the keyboard stays in the part, and an answer
 * never takes the focus from somebody who went on. While the person is still
 * in the part, an answer below the edge of the window is brought into it.
 */
export function Answer({ notice }: { notice: Notice | null | undefined }) {
  const box = useRef<HTMLDivElement>(null);
  // The words and not the object: once per answer, not once per render.
  const said = notice?.text;
  const takesFocus = notice?.takesFocus === true;
  useEffect(() => {
    const answer = box.current;
    if (!answer) return;
    const active = document.activeElement;
    const part = answer.closest("table") ?? answer.parentElement;
    const inPart = part?.contains(active) === true;
    // A page that lost the focus has it on the body, and Safari puts it on
    // the page's main region at a click: both hold the answer.
    if (
      active === null ||
      active.contains(answer) ||
      active.matches(":disabled") ||
      (takesFocus && inPart)
    ) {
      answer.focus();
    } else if (inPart) {
      answer.scrollIntoView({ block: "nearest" });
    }
  }, [said, takesFocus]);
  if (!notice) return null;
  return (
    <div
      ref={box}
      tabIndex={-1}
      className="w-full min-w-0 scroll-my-20 wrap-anywhere focus:outline-none"
    >
      <NoticeLine kind={notice.kind} text={notice.text} error={notice.error} />
    </div>
  );
}

/**
 * A row of its own right under the row of a table it is about, for a question
 * or an answer. What it holds stays at the visible edge of a table that
 * scrolls sideways.
 */
export function RowBelow({
  columns,
  children,
}: {
  columns: number;
  children: ReactNode;
}) {
  return (
    <tr>
      <td colSpan={columns} className="pb-2">
        <div className="sticky left-0 max-w-[min(100%,calc(100vw-5rem))]">
          {children}
        </div>
      </td>
    </tr>
  );
}

/** The answer about one row of a table, right under it. */
export function AnswerRow({
  notice,
  columns,
}: {
  notice: Notice;
  columns: number;
}) {
  return (
    <RowBelow columns={columns}>
      <Answer notice={notice} />
    </RowBelow>
  );
}

/**
 * A form control with its label tied by id, so the control's name is the
 * label alone and never the text of the options inside it.
 */
export function Labelled({
  label,
  children,
}: {
  label: string;
  children: (id: string) => ReactNode;
}) {
  const id = useId();
  return (
    <div className="flex flex-col gap-1 text-sm">
      <label htmlFor={id}>{label}</label>
      {children(id)}
    </div>
  );
}
