/**
 * Administration > Move homes here: make this server the home of domains that
 * have it on another server.
 *
 * Two things can move: the Reflections (`MoveReflections`), which take their
 * evolve home along, or only the evolve homes (`MoveEvolveHomes`). One of the
 * two is mounted, so the page asks for one list only, and a changed choice
 * drops the selection. While starts are being sent the choice is locked,
 * because the rows send them and go with their section.
 */

import { useState } from "react";

import type { HomeKind } from "../api/homeMoves";
import { MoveEvolveHomes } from "../components/MoveEvolveHomes";
import { MoveReflections } from "../components/MoveReflections";
import { FOCUS_RING } from "../components/primitives";
import { usePageTitle } from "../usePageTitle";
import { PageHeader } from "./AdminParts";

const TITLE = "Move homes here";

const CHOICES: { kind: HomeKind; label: string }[] = [
  {
    kind: "reflection",
    label:
      "Reflections. The evolve home goes along when it is on the same server.",
  },
  {
    kind: "evolve",
    label: "Only the evolve home. The Reflection stays where it is.",
  },
];

export default function AdminHomes() {
  usePageTitle(TITLE);
  const [kind, setKind] = useState<HomeKind>("reflection");
  const [sending, setSending] = useState(false);
  const Section = kind === "evolve" ? MoveEvolveHomes : MoveReflections;
  return (
    <div className="@container flex max-w-4xl flex-col gap-6">
      <PageHeader title={TITLE}>
        Make this server the home of domains that have it on another server.
      </PageHeader>
      <fieldset
        role="radiogroup"
        aria-labelledby="homes-what"
        className="flex flex-col gap-2 text-sm"
      >
        <legend id="homes-what" className="mb-1 font-medium">
          What to move
        </legend>
        {CHOICES.map((choice) => (
          <label key={choice.kind} className="flex items-start gap-2">
            <input
              type="radio"
              name="homes-what"
              value={choice.kind}
              checked={kind === choice.kind}
              // Still reachable while it is locked, so its reason is heard.
              aria-disabled={sending ? true : undefined}
              aria-describedby={sending ? "homes-locked" : undefined}
              onChange={() => {
                if (!sending) {
                  setKind(choice.kind);
                }
              }}
              className={`mt-1 shrink-0 aria-disabled:opacity-50 ${FOCUS_RING}`}
            />
            <span>{choice.label}</span>
          </label>
        ))}
        {sending && (
          <p id="homes-locked" className="text-muted">
            Wait until every start is sent.
          </p>
        )}
      </fieldset>
      <Section onSending={setSending} />
    </div>
  );
}
