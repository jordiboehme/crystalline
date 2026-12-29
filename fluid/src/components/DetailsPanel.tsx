/**
 * The quiet metadata column beside an engram: small muted labels over chip
 * values, hairline dividers, no box around any of it. The prose is what the
 * page is for, so this column states the engram's own fields and gets out of
 * the way.
 *
 * Every row here is a field the engram carries. A field it does not carry has
 * no row, which matters most for the temporal ones: in this knowledge base an
 * absent `valid_from` means the knowledge has always been valid and an absent
 * `valid_to` means it is valid forever, so the honest rendering of both is
 * nothing at all. A row reading "valid until: forever", or worse a sentinel
 * date, would be a fact this panel made up, and an agent reading the screen
 * would carry it away as one.
 *
 * Tags are links into search rather than into this domain, because a tag is a
 * thread through the whole knowledge base. The address is here rather than in
 * the page header: `crystalline://domain/permalink` is what this engram is
 * called everywhere else, which makes it a fact about the engram like the
 * others rather than a control.
 */

import { Copy } from "lucide-react";
import { Link } from "react-router";

import type { EngramFrontmatter, VerifiedEntry } from "../api/engram";
import { actorTitle, formatActor, formatDay, formatDayLong } from "../format";
import { tagRoute } from "../paths";
import { AttachmentsSection } from "./AttachmentsSection";
import { Chip, FOCUS_RING, IconButton, RAIL_LABEL } from "./primitives";
import { useSaid } from "./useSaid";

export interface DetailsPanelProps {
  frontmatter: EngramFrontmatter;
  /** The engram's `crystalline://` address, which is what it is called. */
  address: string;
  /**
   * The domain and the body, for the attachments the engram carries with it.
   * Both or neither: an attachment path is domain-relative and the body is
   * what says which ones this engram references, so a caller without both has
   * no list to draw. A screen with nothing to say about files - a preview, a
   * test - simply leaves them out.
   */
  domain?: string;
  body?: string;
  /** Whether this session may remove a file. A reader is offered no control. */
  canDelete?: boolean;
}

export function DetailsPanel({
  frontmatter,
  address,
  domain,
  body,
  canDelete = false,
}: DetailsPanelProps) {
  const {
    tags,
    recordedAt,
    salience,
    verified,
    generatedBy,
    generatedModel,
    actorDisplay,
  } = frontmatter;
  const validity = validityOf(frontmatter);
  // The server sends a display name here only for a `human:` actor and for an
  // agent, so `formatActor` may read every other one as an agent.
  const stamp = latestVerification(verified, actorDisplay);
  const verifier = verified[verified.length - 1]?.by;
  const verifierDisplay = verifier ? actorDisplay?.[verifier] : undefined;

  return (
    <>
      <section aria-label="Details" className="text-sm">
        <h2 className={`mb-2 ${RAIL_LABEL}`}>Details</h2>
        <dl className="flex flex-col">
          {tags.length > 0 && (
            <Row label="Tags">
              <span className="flex flex-wrap gap-1">
                {tags.map((tag) => (
                  <Link
                    key={tag}
                    to={tagRoute(tag)}
                    className={`rounded ${FOCUS_RING}`}
                  >
                    <Chip variant="accent">#{tag}</Chip>
                  </Link>
                ))}
              </span>
            </Row>
          )}
          {recordedAt !== null && (
            <Row label="Recorded">
              <span className="tabular-nums" title={recordedAt}>
                {formatDayLong(recordedAt)}
              </span>
            </Row>
          )}
          {salience !== null && (
            <Row label="Salience">
              <span className="tabular-nums">{salience}</span>
            </Row>
          )}
          {validity !== null && (
            <Row label="Valid">
              <span className="tabular-nums">{validity}</span>
            </Row>
          )}
          {generatedBy !== null && (
            <Row label="Captured by">
              <span
                title={actorTitle(generatedBy, actorDisplay?.[generatedBy])}
              >
                {withModel(
                  formatActor(generatedBy, actorDisplay?.[generatedBy], true),
                  generatedModel,
                )}
              </span>
            </Row>
          )}
          {stamp !== null && (
            <Row label="Verified">
              <span title={actorTitle(verifier, verifierDisplay)}>{stamp}</span>
            </Row>
          )}
          <Row label="Address">
            <span className="flex min-w-0 items-center gap-1">
              <code className="truncate font-mono text-caption" title={address}>
                {address}
              </code>
              <CopyAddress address={address} />
            </span>
          </Row>
        </dl>
      </section>
      {/*
        Its own region under the fields rather than a row among them: what an
        engram carries with it is a list of things a reader opens, not another
        value the frontmatter states.
      */}
      {domain !== undefined && body !== undefined && (
        <AttachmentsSection domain={domain} body={body} canDelete={canDelete} />
      )}
    </>
  );
}

/** One field, drawn only by a caller that has one. */
function Row({
  label,
  children,
}: {
  label: string;
  children: React.ReactNode;
}) {
  return (
    <div className="grid grid-cols-[5.5rem_minmax(0,1fr)] items-baseline gap-x-3 py-1.5">
      <dt className="text-muted">{label}</dt>
      <dd className="min-w-0 wrap-anywhere">{children}</dd>
    </div>
  );
}

/**
 * Hand the engram's address to the clipboard.
 *
 * Exported because this panel is not the only place it is drawn: at full width
 * the page has no details column and the control moves into the article's own
 * header, where "Share link" beside it copies the browser's URL rather than
 * the `crystalline://` name. One component rather than two, so the name a
 * reader hears cannot drift between the two places it is heard.
 *
 * That name says the scheme. In this panel the address is written out in the
 * row above the button, so "Copy address" would have an antecedent; in the
 * header it stands beside "Share link" with neither string on screen, and two
 * generic verbs for two different strings is a guess a reader should not have
 * to make. One name for both places, and it is the unambiguous one.
 *
 * The outcome is announced in a live region beside the button rather than
 * written into the button's own label. A control that renames itself is a
 * control a reader navigating by name loses track of, and a label that changes
 * silently is no announcement at all: the region is in the document from the
 * start and empty, so the text arriving in it is what gets read out.
 */
export function CopyAddress({ address }: { address: string }) {
  const [said, say] = useSaid();

  return (
    // It keeps its width beside a long address, so the answer stays one line.
    <span className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap">
      <IconButton
        label="Copy crystalline:// address"
        icon={Copy}
        onClick={() => {
          void (async () => {
            try {
              await navigator.clipboard.writeText(address);
              say("Copied");
            } catch {
              // A browser that refuses the clipboard is not a failure of the
              // page: the address is written out right beside the button
              // either way, and saying so beats a control that silently does
              // nothing.
              say("Copy refused");
            }
          })();
        }}
      />
      <span
        role="status"
        aria-live="polite"
        aria-label="Copy address result"
        className="text-caption text-slate-500 dark:text-slate-400"
      >
        {said ?? ""}
      </span>
    </span>
  );
}

/**
 * The validity window as a line, or null when the engram bounds it at neither
 * end. Each end is stated only where the engram states it: an open end reads as
 * an open end rather than as a date.
 */
function validityOf(frontmatter: EngramFrontmatter): string | null {
  const { validFrom, validTo } = frontmatter;
  if (validFrom !== null && validTo !== null) {
    return `${validFrom} to ${validTo}`;
  }
  if (validFrom !== null) {
    return `from ${validFrom}`;
  }
  if (validTo !== null) {
    return `until ${validTo}`;
  }
  return null;
}

/**
 * The most recent verification, as a stamp.
 *
 * The trail is a list and the last entry is the one that still speaks for the
 * engram. A legacy `last_verified` records no actor, so that stamp is a date
 * alone rather than a date attributed to nobody.
 */
function latestVerification(
  entries: VerifiedEntry[],
  displays?: Record<string, string>,
): string | null {
  const latest = entries[entries.length - 1];
  if (!latest) {
    return null;
  }
  const day = latest.at === null ? null : formatDay(latest.at);
  if (latest.by === null) {
    return day;
  }
  const who = withModel(
    formatActor(latest.by, displays?.[latest.by], true),
    latest.model,
  );
  return day === null ? who : `${who} on ${day}`;
}

/**
 * A writer with the model it reported, or the writer alone.
 *
 * Who wrote a page and with which model is one fact a reader weighs together,
 * so it reads as one phrase rather than as a second row nobody connects to the
 * first. A block that names no model says nothing about one.
 */
function withModel(who: string, model: string | null): string {
  return model === null ? who : `${who} with ${model}`;
}
