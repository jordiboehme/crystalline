/**
 * Where a share-link lands: `/draft/<token>`.
 *
 * One screen for the two states a grant has, because they are two states of
 * one thing rather than two pages. Arriving presents the link, which binds it
 * to this account for good and hands back the draft; from there the page shows
 * what its author wrote, and - if this account may write on the domain at all -
 * offers the second step. Joining is that step, and it is explicit: being handed
 * somebody's unfolded work to read is not agreeing to type into it.
 *
 * Read-only is not an error state and is not drawn as one. A viewer account
 * gets the draft and the server's own sentence about why the buffer will not
 * take their typing, which names what would change it. That is the whole of
 * what a refusal owes somebody who was invited to look.
 *
 * The buffer is a plain textarea rather than the CodeMirror surface the engram
 * editor rides. A granted draft is one page handed over by its author, not a
 * corner of the knowledge base opened up: there is no vocabulary to complete
 * against, no backlinks to draw and no neighbours to advise on, and pulling
 * the editor's whole chunk in to provide none of them would tax the one screen
 * most likely to be opened cold, from a link, by somebody who has never loaded
 * this app before.
 *
 * Saving is told by comparing the buffer with the last text the server took,
 * so text typed while a save was on its way counts as not saved. While there
 * is such text, leaving asks first. A way out taken while the save of all of
 * it is running is not asked about: it waits and is taken when the save lands.
 * The page says that it waits, and a save that stays unanswered is asked about
 * after all.
 */

import { usePageTitle } from "../usePageTitle";
import { useMutation } from "@tanstack/react-query";
import type { ReactElement } from "react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { useParams } from "react-router";

import type { HeldJoin } from "../api/draftLinks";
import {
  JOIN_CHANGED_EVENT,
  acceptDraftLink,
  heldJoin,
  joinDraft,
  rememberJoin,
  saveJoinedDraft,
} from "../api/draftLinks";
import type { AcceptedDraft } from "../api/model";
import { personLabel } from "../people";
import { ProblemNotice } from "../components/ProblemNotice";
import { ApiProblem } from "../api/client";
import { useAuth } from "../auth/AuthContext";
import { BUTTON, waiting } from "../components/primitives";
import { ConfirmLeaveDialog } from "../editor/ConfirmLeaveDialog";
import { SaveState } from "../editor/SaveState";
import { focusStayedText } from "../useReturnFocus";
import { useLeaveGuard } from "./useLeaveGuard";
import { useMutationOnce } from "../query/useMutationOnce";

/**
 * Whether a held join is a join to THIS draft.
 *
 * All three parts, not the path alone: two domains can hold a page at the same
 * path, and a window joined to `team/plan.md` opening a link to
 * `other/plan.md` would otherwise draw the second as editable and save the
 * first - which the checksum usually turns into a conflict about a page
 * nobody is looking at, and which lands silently when the two texts happen to
 * match.
 */
function sameDraft(held: HeldJoin, draft: AcceptedDraft): boolean {
  return (
    held.domain === draft.domain &&
    held.path === draft.path &&
    held.permalink === draft.permalink
  );
}

/** How long a way out waits for a save before the question is asked, in ms. */
const UNANSWERED_MS = 10_000;

export default function GrantedDraft(): ReactElement {
  const { token = "" } = useParams();
  const { user } = useAuth();
  const [draft, setDraft] = useState<AcceptedDraft | null>(null);
  const [buffer, setBuffer] = useState("");
  const [checksum, setChecksum] = useState("");
  // The last text the server took, or handed over.
  const [stored, setStored] = useState("");
  const [problem, setProblem] = useState<Error | string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  // The draft this window is inside, if any - which need not be THIS one. A
  // window joined to one draft and then sent a link to another must not draw
  // the second as editable: a save would aim at the join actually held and
  // write the wrong page. So the join is compared against the draft on screen
  // rather than merely counted.
  const [held, setHeld] = useState<HeldJoin | null>(() => heldJoin());
  const joined = held !== null && draft !== null && sameDraft(held, draft);
  const dirty = draft !== null && buffer !== stored;
  // The buffer as it is now, for the answer of a save that started earlier.
  const latest = useRef("");
  // The way out that was answered with "Save and leave", which the question
  // is therefore not asked about again.
  const [chosen, setChosen] = useState<(() => void) | null>(null);
  // Whether a way out has waited too long for its save, and whether that save
  // was refused while the question about it was open.
  const [overdue, setOverdue] = useState<false | "waiting" | "refused">(false);
  const textRef = useRef<HTMLTextAreaElement | null>(null);
  const joinRef = useRef<HTMLButtonElement>(null);

  const write = useCallback((text: string) => {
    latest.current = text;
    setBuffer(text);
  }, []);

  // The same event the frame's bar fires on, because the bar is where Leave
  // lives: a screen that did not listen would keep an editable buffer and a
  // live Save button after the join behind them had ended.
  const refreshHeld = useCallback(() => {
    setHeld(heldJoin());
  }, []);
  useEffect(() => {
    window.addEventListener(JOIN_CHANGED_EVENT, refreshHeld);
    return () => {
      window.removeEventListener(JOIN_CHANGED_EVENT, refreshHeld);
    };
  }, [refreshHeld]);

  /** Take what a link or a join answered with, and settle the whole screen on it. */
  const settle = (opened: AcceptedDraft): void => {
    setDraft(opened);
    write(opened.content);
    setStored(opened.content);
    setChecksum(opened.checksum);
    setProblem(null);
  };

  const accept = useMutation({
    mutationFn: () => acceptDraftLink(token),
    onSuccess: settle,
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  // Presenting the link is a write - it binds the grant to this account - so
  // it is a mutation fired once on arrival rather than a query that could be
  // refetched behind somebody's back.
  const present = accept.mutate;
  useEffect(() => {
    if (token) present();
  }, [token, present]);

  const join = useMutationOnce({
    mutationFn: () => joinDraft(token),
    onSuccess: (opened) => {
      // A join never replaces text that is not saved. The old checksum stays
      // with it, so a save is refused if the draft moved on meanwhile.
      if (dirty) {
        setDraft(opened);
        setProblem(null);
      } else {
        settle(opened);
      }
      if (opened.join_key) {
        // `rememberJoin` fires the change event and the listener above turns
        // it into this screen's state: one path in, rather than a second copy
        // set here that could disagree with what storage holds.
        rememberJoin({
          key: opened.join_key,
          ...(user === null ? {} : { account: user.name }),
          domain: opened.domain,
          path: opened.path,
          owner: opened.owner,
          ownerDisplay: opened.owner_display ?? null,
          permalink: opened.permalink,
        });
      }
      // The button that was pressed goes away, and the text takes typing now.
      // Not for a person who went on to something else meanwhile.
      const at = document.activeElement;
      if (at === null || at === document.body || at === joinRef.current) {
        textRef.current?.focus({ preventScroll: true });
      }
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  const save = useMutation({
    mutationFn: async (sent: { text: string; checksum: string }) => {
      // Re-read rather than close over the state: Leave can have happened in
      // the bar between the button being drawn and being pressed, and a save
      // aimed at a join that has ended must fail here rather than at the
      // server with a sentence about somebody else's page.
      const now = heldJoin();
      if (!now || !draft || !sameDraft(now, draft)) {
        throw new Error("this window is not inside that draft any more");
      }
      return saveJoinedDraft(now, sent.text, sent.checksum);
    },
    onSuccess: (saved, sent) => {
      setStored(sent.text);
      setChecksum(saved.checksum);
      setProblem(null);
      setNotice(saved.joined ?? null);
      const go = guard.leaving;
      if (!go) return;
      if (latest.current === sent.text) {
        stay();
        go();
      } else if (go === chosen) {
        // Text typed before "Save and leave" still has to be written.
        save.mutate({ text: latest.current, checksum: saved.checksum });
      }
    },
    onError: (error: Error) => {
      // An open question stays, and says so. A refused "Save and leave"
      // stays on the page. A link that only waited is left standing, and the
      // question is asked about it.
      if (guard.leaving && overdue) setOverdue("refused");
      else if (guard.leaving && guard.leaving === chosen) {
        stay();
        focusStayedText(textRef.current);
      }
      setProblem(error);
    },
  });

  // Text on its way is not saved yet either.
  const guard = useLeaveGuard(dirty || save.isPending);
  // What leaving now would throw away: with a save running, only the text
  // that is not on its way.
  const unsent = save.isPending ? buffer !== save.variables.text : dirty;
  const asked = guard.leaving !== null && guard.leaving !== chosen && unsent;
  // A way out that the save will take once it lands.
  const leaves = guard.leaving !== null && !asked;
  if (guard.leaving === null ? overdue : !leaves && overdue === "waiting") {
    setOverdue(false);
  }
  useEffect(() => {
    if (!leaves) return undefined;
    const timer = window.setTimeout(() => {
      setOverdue("waiting");
    }, UNANSWERED_MS);
    return () => {
      window.clearTimeout(timer);
    };
  }, [leaves]);

  /** Forget the way out, and stay. */
  const stay = () => {
    guard.stay();
    setChosen(null);
  };
  // `isPending` is drawn a moment after the send, and a second one with the
  // same checksum would be refused.
  const sent = useRef(false);
  useLayoutEffect(() => {
    sent.current = save.isPending;
  });
  const saveNow = () => {
    if (save.isPending || sent.current) return;
    sent.current = true;
    save.mutate({ text: buffer, checksum });
  };
  const saveAndLeave = (go: () => void) => {
    if (!save.isPending && !dirty) {
      stay();
      go();
      return;
    }
    setChosen(() => go);
    // One save at a time: a running one's answer carries the next checksum.
    if (!save.isPending) saveNow();
  };

  // The name the page itself shows: the draft's path, or the placeholder.
  usePageTitle(draft ? draft.path : "A shared draft");
  if (!draft) {
    return (
      <section className="flex flex-col gap-2">
        <h1 className="text-display">A shared draft</h1>
        {problem ? (
          <ProblemNotice
            error={problem}
            className="text-sm text-red-700 dark:text-red-300"
          />
        ) : (
          <p className="text-sm text-slate-500 dark:text-slate-400">
            Opening the draft
          </p>
        )}
      </section>
    );
  }

  return (
    <section className="flex flex-col gap-3">
      <header className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0">
          <h1 className="text-display wrap-anywhere">{draft.path}</h1>
          <p className="text-sm text-slate-500 dark:text-slate-400">
            <span title={draft.owner}>
              {`${personLabel(draft.owner, draft.owner_display)}'s draft in ${draft.domain}, shared with you.`}
            </span>
          </p>
          {/* There before it has anything to say, so that it is heard. */}
          <p
            aria-live="polite"
            className="text-sm text-slate-600 dark:text-slate-300"
          >
            {leaves && !overdue ? "Leaving when the save is done." : null}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-3">
          {(joined || dirty || save.isPending) && (
            <SaveState
              state={save.isPending ? "saving" : dirty ? "unsaved" : "saved"}
            />
          )}
          {draft.editable && !joined && (
            <button
              ref={joinRef}
              type="button"
              {...waiting(join.isPending)}
              onClick={() => {
                if (join.isPending) return;
                join.mutate();
              }}
              className={BUTTON.secondary}
            >
              Join this draft
            </button>
          )}
          {joined && (
            <button
              type="button"
              {...waiting(save.isPending)}
              onClick={saveNow}
              className={BUTTON.primary}
            >
              Save
            </button>
          )}
        </div>
      </header>

      {draft.reason && (
        <p
          role="status"
          className="rounded bg-slate-100 px-2 py-1 text-sm text-slate-700 dark:bg-slate-800 dark:text-slate-200"
        >
          {draft.reason}
        </p>
      )}
      {problem && (
        <ProblemNotice
          error={problem}
          className="rounded bg-red-50 px-2 py-1 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}
      {problem instanceof ApiProblem && problem.status === 412 && (
        <p className="text-sm">
          The draft changed since you opened it. Copy your text, then open the
          link again.
        </p>
      )}
      <textarea
        ref={textRef}
        aria-label={`${personLabel(draft.owner, draft.owner_display)}'s draft of ${draft.path}`}
        readOnly={!joined}
        value={buffer}
        onChange={(event) => {
          write(event.target.value);
          // Typing again means staying.
          stay();
        }}
        rows={24}
        className="w-full rounded border border-slate-300 bg-transparent p-2 font-mono text-sm focus-visible:ring-2 focus-visible:ring-accent-600 focus-visible:outline-none dark:border-slate-700 dark:focus-visible:ring-accent-400"
      />
      {/* Under the text: it goes with the next key, and the text stays put. */}
      {notice && !problem && !dirty && !save.isPending && (
        <p className="text-sm text-slate-500 first-letter:uppercase dark:text-slate-400">
          {notice}
        </p>
      )}
      {guard.leaving && (asked || overdue) && (
        <ConfirmLeaveDialog
          text={textRef}
          hardErrors={0}
          saving={save.isPending}
          unanswered={
            overdue === "waiting"
              ? unsent
                ? "and-more"
                : "sent"
              : overdue || undefined
          }
          onSaveAndClose={
            joined && !overdue
              ? () => {
                  if (guard.leaving) saveAndLeave(guard.leaving);
                }
              : undefined
          }
          onDiscard={() => {
            const go = guard.leaving;
            // What is on its way may be written all the same.
            write(save.isPending ? save.variables.text : stored);
            stay();
            go?.();
          }}
          onKeepEditing={stay}
        />
      )}
    </section>
  );
}
