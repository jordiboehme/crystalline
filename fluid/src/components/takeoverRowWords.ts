/**
 * The closed row of one domain on the page "Move homes here", in the list of
 * takeovers or of evolve moves, as words: one chip and one short fact. It
 * holds what a person needs to decide or to act without opening the row;
 * everything else is in the details.
 */

import { problemDetail } from "../api/client";
import type { HomeKind } from "../api/homeMoves";
import type {
  ReflectionTakeover,
  ReflectionTakeoverPreview,
} from "../api/reflectionTakeover";
import { setAsideCount } from "../api/reflectionTakeover";
import { plural } from "../format";
import type { ChipVariant } from "./primitives";
import { progressOf, sumOf } from "./takeoverBatch";
import type { Batch, CheckResult, Unsent } from "./takeoverBatch";
import { stepWords } from "./takeoverWords";

/** Everything that is known of the domain. */
export interface LineState {
  /** Where its start is. */
  place: "waiting" | "turn" | undefined;
  /** Whether the start is on its way. */
  sending: boolean;
  /** A start that failed, and whether the server said no. */
  failed: { says: string; refused: boolean } | null;
  unsent: Unsent | undefined;
  /** The status to draw. */
  takeover: ReflectionTakeover | undefined;
  /** Why the status could not be read the last time. */
  readError: string | null;
  /** Why the domain cannot be selected. Like `check`, only for one that is
   *  offered: no takeover of it runs. */
  refusal: string | undefined;
  check: CheckResult | "waiting" | "running" | undefined;
}

export interface Fact {
  text: string;
  /** Whether a long one may be cut. Counts never are. */
  cut: boolean;
  /** News of a press that failed. */
  alert?: boolean;
}

export interface Line {
  chip: { text: string; variant: ChipVariant } | null;
  fact: Fact | null;
  /** The one that waits for its merge. */
  pullRequest?: { number: number; url: string | null };
  /** Whether it is the step of a takeover, which is announced. */
  live?: boolean;
}

const HOME_HERE = "The home is this server by now.";

/** Why a start was not sent. */
const UNSENT: Record<HomeKind, Record<Unsent, string>> = {
  reflection: {
    home_here: HOME_HERE,
    unread: "The server could not say where the takeover stands.",
  },
  evolve: {
    home_here: "No other server is the evolve home of this domain now.",
    unread: "The server could not say where the move stands.",
  },
};

/** What a page says while it still has starts to send. */
export const STAY_HERE =
  "Keep this page open until every start is sent. If you leave it, the rest is not started.";

function chip(text: string, variant: ChipVariant): Line["chip"] {
  return { text, variant };
}

function sentence(text: string | null): Fact | null {
  return text === null ? null : { text, cut: true };
}

/** "48 files, 2 set aside, 1 too large". */
export function countsOf(preview: ReflectionTakeoverPreview): string {
  const setAside = setAsideCount(preview);
  const tooLarge = preview.tooLarge.length;
  return [
    plural(preview.files, "file", "files"),
    ...(setAside > 0 ? [`${String(setAside)} set aside`] : []),
    ...(tooLarge > 0 ? [`${String(tooLarge)} too large`] : []),
  ].join(", ");
}

export function lineOf(state: LineState, kind: HomeKind = "reflection"): Line {
  const { place, sending, failed, unsent, takeover, refusal, check } = state;
  if (place === "waiting") {
    return { chip: chip("Waiting for its start", "neutral"), fact: null };
  }
  if (place === "turn" || sending) {
    return { chip: chip("Starting", "accent"), fact: null };
  }
  if (failed !== null) {
    return {
      chip: failed.refused
        ? chip("Refused", "danger")
        : chip("No answer", "caution"),
      fact: { text: failed.says, cut: true, alert: true },
    };
  }
  if (unsent !== undefined) {
    return {
      chip: chip("Not started", "caution"),
      fact: sentence(UNSENT[kind][unsent]),
    };
  }
  // Both are there only while a new takeover can be asked for, so the last one
  // is over, also when it ended with a backup on hold.
  if (refusal !== undefined) {
    return { chip: null, fact: sentence(refusal) };
  }
  if (check !== undefined) {
    return checkLine(check);
  }
  if (takeover !== undefined && takeover.step !== "none") {
    return stepLine(takeover, state.readError, kind);
  }
  return { chip: null, fact: sentence(state.readError) };
}

function stepLine(
  takeover: ReflectionTakeover,
  readError: string | null,
  kind: HomeKind,
): Line {
  const { chip: text, variant } = stepWords(takeover.step, kind);
  const { step, number, url } = takeover;
  const reason = sentence(readError ?? takeover.lastError);
  return {
    chip: { text, variant },
    fact:
      reason ??
      (step === "done"
        ? kind === "evolve"
          ? sentence("Point your evolve runner here.")
          : {
              text: `${plural(takeover.files, "file", "files")} restored`,
              cut: false,
            }
        : step === "backup_held" && takeover.mode === "restore"
          ? sentence("Choose which one to keep.")
          : null),
    ...(step === "waiting_merge" && number !== null
      ? { pullRequest: { number, url } }
      : {}),
    live: true,
  };
}

function checkLine(check: NonNullable<LineState["check"]>): Line {
  if (check === "waiting") {
    return { chip: chip("Waiting for its check", "neutral"), fact: null };
  }
  if (check === "running") {
    return { chip: chip("Checking", "accent"), fact: null };
  }
  const out = (why: string): Line => ({
    chip: chip("Left out", "caution"),
    fact: sentence(why),
  });
  if (check.state === "failed") {
    return out(problemDetail(check.error));
  }
  if (check.state === "moved") {
    return out("The home changed after the check.");
  }
  const { preview } = check;
  if (preview.mode === "restore") {
    return out(HOME_HERE);
  }
  if (preview.home === null) {
    return out("The domain names no home any more.");
  }
  return {
    chip: chip("Ready", "positive"),
    fact: { text: countsOf(preview), cut: false },
  };
}

/** The line above the list: what runs now, or how the selection stands. */
export function progressText(batch: Batch): string {
  const now = progressOf(batch);
  if (now !== null) {
    const at = `${String(now.at)} of ${String(now.of)}: ${now.domain}.`;
    return now.doing === "check"
      ? `Checking the backup ${at} This can take a while.`
      : `Sending start ${at}`;
  }
  const { selected, ready, leftOut, unchecked } = sumOf(batch);
  const parts = [
    ...(ready > 0 ? [`${String(ready)} ready`] : []),
    ...(leftOut > 0 ? [`${String(leftOut)} left out`] : []),
    // Before the first check it goes without saying.
    ...(unchecked > 0 && unchecked < selected
      ? [`${String(unchecked)} not checked`]
      : []),
  ];
  const sum =
    selected === 0
      ? ""
      : `${String(selected)} selected${parts.length > 0 ? `: ${parts.join(", ")}` : ""}`;
  if (!batch.started) {
    return sum;
  }
  return sum === ""
    ? "Every start has its answer. Each row shows how its domain goes on."
    : `${sum}. Every start has its answer.`;
}
