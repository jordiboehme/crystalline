/**
 * The MANIFEST editor: `EngramEditor`'s shape with the engram-specific panels
 * left out.
 *
 * A MANIFEST has no permalink of its own to rename through, no wikilinks to
 * resolve and no frontmatter form beside it - it is plain markdown with
 * frontmatter like any engram, but nothing here parses it into fields. What
 * survives the trim is exactly what both editors need to agree on, and that
 * part is not copied any more: `useEditorSession` holds it once for both. The
 * buffer is the file's own bytes, saved back with the If-Match token of the
 * version it was read from, gated by the same dry-run findings and landing in
 * the same 412 conflict view on a stale save.
 *
 * The extension set stays static rather than built from a shared options
 * object: there is no preview layer to toggle and no resolver to reconfigure,
 * so `[...lineSeparatorFor, ...baseExtensions, saveKeymap, RAW_MONO]` is the
 * whole of it, spelled once at mount and again wherever a swap rebuilds the
 * buffer.
 */

import { formatInstant } from "../format";
import { endingError } from "../keptRead";
import { usePageTitle } from "../usePageTitle";
import type { Extension } from "@codemirror/state";
import type { EditorView } from "@codemirror/view";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { RefObject } from "react";
import { useEffect, useRef, useState } from "react";
import { useLocation, useNavigate, useParams } from "react-router";

import { renameDomain } from "../api/admin";
import { conflictOf } from "../api/writes";
import type { ManifestDetail, ManifestSections } from "../api/domain";
import {
  domainTreeKey,
  fetchManifestDetail,
  manifestDetailKey,
  manifestKey,
  saveManifest,
} from "../api/domain";
import { domainEngramsRoot } from "../api/engrams";
import { useAuth } from "../auth/AuthContext";
import { mayEditManifestIn, useDomainRights } from "../domainRights";
import { useDomainWritable } from "../domainWritable";
import { Breadcrumbs, crumbsOf } from "../components/Breadcrumbs";
import { followRename, landOnRenamed } from "../components/followRename";
import { ManifestRenameDialog } from "../components/ManifestRenameDialog";
import { BUTTON, Tooltip, waiting } from "../components/primitives";
import { Loading } from "../components/Loading";
import CmEditor from "../editor/CmEditor";
import { ConfirmLeaveDialog } from "../editor/ConfirmLeaveDialog";
import { ConflictDialog } from "../editor/ConflictDialog";
import { EditorToolbar } from "../editor/EditorToolbar";
import { FindingsPanel, jumpToLine } from "../editor/FindingsPanel";
import {
  RAW_MONO,
  baseExtensions,
  docText,
  lineSeparatorFor,
  replaceBuffer,
} from "../editor/setup";
import type { TableUiContext } from "../editor/tableVerbs";
import { tableContextListener } from "../editor/tableVerbs";
import { formattingKeymap } from "../editor/toolbar";
import { useCloseFlow, useExitRequest } from "../editor/useCloseFlow";
import { saveKeymap, useEditorSession } from "../editor/useEditorSession";
import { useFullWidth } from "../layoutWidth";
import { domainNameOf, withDomainName } from "../manifest/domainName";
import { WHOLE_MANIFEST, engramsRoute } from "../paths";
import { useTheme } from "../theme/context";
import NotFound from "./NotFound";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { ProblemNotice } from "../components/ProblemNotice";
import { problemDetail } from "../api/client";

/**
 * The MANIFEST's stand-in permalink in the draft store. A domain's MANIFEST
 * has no permalink of its own - `readDraft`/`writeDraft` key on one anyway,
 * so this is the fixed second half of that key rather than a value read off
 * anything: the engine's own name for the file is exactly this word.
 */
const MANIFEST_DRAFT_SLOT = "MANIFEST";

/** The file this buffer validates as, in the engine's own vocabulary. */
const MANIFEST_PATH = "MANIFEST.md";

/** What a save says when, in a domain that reviews changes, it became the caller's draft. */
const DRAFT_SAVED =
  "Saved to your draft. The domain's MANIFEST changes when the draft is shared and lands.";

/** The buffer's accessible name - shared with the state a conflict rebuilds. */
const ARIA_LABEL = "MANIFEST source";

/**
 * The whole extension set of this buffer, spelled once.
 *
 * `RAW_MONO` is a fixture here rather than a mode: the shared theme sets
 * editor prose proportional for the surfaces that draw a live preview over
 * it, and this one draws none. It is the source of a file and nothing else,
 * so mono is its permanent face - the same face the engram editor's Raw
 * toggle switches into, carried statically because there is no toggle and no
 * preview compartment to carry it. One function, so the mount and every
 * buffer swap agree.
 */
function extensionsFor(
  content: string,
  dark: boolean,
  onTableContext: (context: TableUiContext) => void,
): Extension[] {
  return [
    ...lineSeparatorFor(content),
    ...baseExtensions(dark),
    saveKeymap,
    // What the format bar's context segment is drawn from: a MANIFEST holds
    // tables like any other markdown file, so it gets the same verbs.
    tableContextListener(onTableContext),
    // The format bar's shortcuts. A MANIFEST is markdown like any engram and
    // its author forgets the syntax just as readily; the `Prec.high` wrapper
    // inside `formattingKeymap` is what keeps Mod-i off defaultKeymap.
    formattingKeymap,
    RAW_MONO,
  ];
}

/**
 * The markdown the domain page asked to be seeded, or null when it asked for
 * nothing this manifest can offer.
 *
 * Read off the manifest the editor already loaded rather than carried in the
 * navigation, so the text a person is shown is the server's registry and the
 * two screens never hold two copies of the grammar. A daemon that sends no
 * starters answers null here, and the buffer is left exactly as it was read.
 */
function starterText(
  sections: ManifestSections | null,
  section: string,
): string | null {
  if (sections === null) {
    return null;
  }
  if (section === WHOLE_MANIFEST) {
    return sections.starterDocument === "" ? null : sections.starterDocument;
  }
  return (
    sections.starters.find((row) => row.section === section)?.example ?? null
  );
}

/**
 * Put `text` in the buffer and leave the caret on its first bullet.
 *
 * Appended at the end rather than inserted in document order, because the
 * MANIFEST is somebody's prose and a tool that reorders it is a tool that
 * rewrites their writing; the end is predictable and the caret lands there.
 * A buffer with nothing in it is replaced instead of appended to: a scaffold
 * has to start at byte zero for its frontmatter to be frontmatter at all.
 *
 * Nothing is saved. The dirty flag comes from the buffer moving, the way it
 * does for a keystroke, so the way out asks the question it asks of any
 * unsaved edit.
 */
function seedInto(view: EditorView, text: string): void {
  const doc = view.state.doc;
  const blank = doc.toString().trim() === "";
  const from = blank ? 0 : doc.length;
  const insert = blank ? text : `\n\n${text}`;
  const bullet = insert.indexOf("\n- ");
  const lineEnd = bullet === -1 ? -1 : insert.indexOf("\n", bullet + 1);
  const caret =
    bullet === -1 || lineEnd === -1 ? from + insert.length : from + lineEnd;
  view.dispatch({
    changes: { from, to: doc.length, insert },
    selection: { anchor: caret },
    scrollIntoView: true,
  });
  view.focus();
}

export default function ManifestEditor() {
  const { domain = "" } = useParams();
  // The server saves a MANIFEST for the Manage right: the owner, a manager
  // (an instance viewer included) or an instance admin. The members read
  // that says which is the one the settings screen already makes.
  const { manage, members, listing } = useDomainRights(domain);
  const { capabilities } = useAuth();
  const { canWrite, domainLocked, lockKnown } = useDomainWritable(domain);
  // The same rule as the Edit MANIFEST link on the front page: a locked
  // domain or a read-only instance has no editor to open.
  const mayEdit = mayEditManifestIn(
    manage,
    canWrite,
    capabilities,
    domainLocked,
  );

  const detail = useQuery({
    queryKey: manifestDetailKey(domain),
    queryFn: () => fetchManifestDetail(domain),
    enabled: mayEdit,
  });

  // A later read that fails leaves the editor and the text in it.
  const ending = endingError(detail);
  usePageTitle(mayEdit && !ending ? `${domain} MANIFEST` : null);
  if (!mayEdit) {
    if (members.isPending || listing.isPending || !lockKnown) {
      return (
        <Loading label="Loading the editor" subject={`${domain} manifest`} />
      );
    }
    // A members read that failed says nothing about the caller's right.
    if (members.error) {
      return (
        <ProblemNotice
          error={members.error}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      );
    }
    return <NotFound />;
  }
  if (ending) {
    return (
      <ProblemNotice
        error={ending}
        className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
      />
    );
  }
  if (!detail.data) {
    return (
      <Loading label="Loading the editor" subject={`${domain} manifest`} />
    );
  }
  // Keyed by domain: a different domain's MANIFEST is a different session.
  return <EditorSurface key={domain} domain={domain} manifest={detail.data} />;
}

function EditorSurface({
  domain,
  manifest,
}: {
  domain: string;
  manifest: ManifestDetail;
}) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { resolved } = useTheme();
  const { fullWidth } = useFullWidth();
  const { user } = useAuth();
  // Anonymous can never reach this screen (`mayEdit` gates it above);
  // the fallback only satisfies the types.
  const account = user?.name ?? "anonymous";
  const dark = resolved === "dark";
  /**
   * The live view as state rather than through the session's ref: the format
   * bar is rendered beside the buffer, and a ref read during render would hand
   * it `null` forever - filling the ref schedules no re-render of its own.
   */
  const [view, setView] = useState<EditorView | null>(null);
  /**
   * Whether the caret is in a table - the format bar's context segment, fed by
   * the listener inside the buffer, which reports crossings only.
   */
  const [tableContext, setTableContext] = useState<TableUiContext>({
    inTable: false,
    drawn: false,
  });
  /**
   * The section the domain page asked for, if the reader arrived by pressing
   * one of its Add buttons rather than by opening the editor.
   */
  const requestedSeed = (useLocation().state as { seedSection?: string } | null)
    ?.seedSection;
  /**
   * A MANIFEST that is not there yet opens on the whole starter document even
   * when nothing asked for it - the domain page's Edit link leads here too -
   * because an empty buffer is a document that cannot be saved. The seed is
   * the server's, named for the domain as registered.
   */
  const seedSection =
    requestedSeed ?? (manifest.missing ? WHOLE_MANIFEST : undefined);
  /**
   * Applied once, and only once the buffer exists: the view arrives through
   * `onReady` after this component first renders, which is why the effect
   * waits on the state rather than on the ref - filling the ref schedules no
   * re-render of its own, so an effect watching it would never run again.
   */
  const seeded = useRef(false);
  useEffect(() => {
    if (seeded.current || seedSection === undefined || view === null) {
      return;
    }
    seeded.current = true;
    const text = starterText(manifest.sections, seedSection);
    if (text === null) {
      return;
    }
    seedInto(view, text);
  }, [seedSection, view, manifest.sections]);

  /**
   * The standing "leave when this save lands" flag, made before the session
   * because the save below is what answers it, and the leaving itself. The flow
   * that arms and clears the flag is built after the session, where the dirty
   * state it asks about is.
   */
  const exit = useExitRequest();
  const leave = () => {
    // The engram view, where the MANIFEST is read.
    void navigate(engramsRoute(domain));
  };

  /**
   * The name the saved text declares, which a changed one is compared with. A
   * MANIFEST with no `domain_name` line stands under the name it is
   * registered by. Moved forward by every save that lands.
   */
  const savedName = useRef(domainNameOf(manifest.markdown) ?? domain);
  /** The open question about a changed name: both names, nothing written yet. */
  const [asked, setAsked] = useState<{
    from: string;
    to: string;
    opener: RefObject<HTMLElement | null>;
    leaving: boolean;
  } | null>(null);
  // Save while its press is handled; a save by Mod-S has no button.
  const pressed = useRef<HTMLElement | null>(null);
  /**
   * The answer the save that follows it carries. It stays until that save
   * lands or fails for good, so a 412 whose overwrite retries the PUT carries
   * the same choice; every other way out of a save clears it.
   */
  const answer = useRef<"keep" | "rename" | null>(null);
  /** Set when `holdSave` is reached, i.e. when a save really starts. */
  const saveStarted = useRef(false);
  /** Why a rename that followed a landed save did not go through. */
  const [renameProblem, setRenameProblem] = useState<Error | null>(null);
  /** Whether the last save that landed became the caller's draft. */
  const [savedAsDraft, setSavedAsDraft] = useState(false);

  // The shared shell: buffer, checksum, dirty state, the dry-run gate,
  // drafts, the Mod-S save and the 412 flow. What this screen adds is the
  // transport below and the layout under it.
  const session = useEditorSession({
    initialContent: manifest.markdown,
    initialChecksum: manifest.checksum ?? "",
    draftUser: account,
    draftDomain: domain,
    draftSlot: MANIFEST_DRAFT_SLOT,
    validateDomain: domain,
    validatePath: MANIFEST_PATH,
    // A text that declares another name than the saved one is a question
    // before it is a save: nothing is written until it is answered.
    holdSave: (content) => {
      saveStarted.current = true;
      if (answer.current !== null) {
        return false;
      }
      // Only a name that is written and differs asks. Removing the line asks
      // nothing: the server's own rename question catches a name that falls
      // back to a derived one.
      const to = domainNameOf(content);
      if (to === null || to === savedName.current) {
        return false;
      }
      setRenameProblem(null);
      setAsked({
        from: savedName.current,
        to,
        opener: { current: pressed.current },
        leaving: exit.rides(),
      });
      return true;
    },
    save: async (content, token) => {
      const picked = answer.current;
      const newName = domainNameOf(content);
      const renaming = picked === "rename" && newName !== null;
      let saved;
      try {
        saved = await saveManifest(
          domain,
          // A rename goes through the rename route, which writes the new name
          // itself; what is saved first is every other edit under the old one.
          renaming ? withDomainName(content, savedName.current) : content,
          token,
          { keepName: picked === "keep" },
        );
      } catch (error) {
        // A refused save is not an exit: the author stays on the buffer that
        // caused it, and the standing request dies with the save rather than
        // being left armed for whatever lands next.
        exit.disarm();
        // A stale save keeps the answer for the overwrite that retries it.
        if (conflictOf(error) === null) {
          answer.current = null;
        }
        throw error;
      }
      answer.current = null;
      setRenameProblem(null);
      setSavedAsDraft(saved.draft);
      if (saved.draft) {
        // A draft of the MANIFEST is a file in the caller's own overlay, so
        // the lists that draw the domain's files have moved.
        void refreshAfterWrite(queryClient, {
          queryKey: domainTreeKey(domain),
        });
        void refreshAfterWrite(queryClient, {
          queryKey: domainEngramsRoot(domain),
        });
      }
      // The plain read and the detail read are two cache entries over one
      // file: both are stale the moment this lands.
      void refreshAfterWrite(queryClient, { queryKey: manifestKey(domain) });
      void refreshAfterWrite(queryClient, {
        queryKey: manifestDetailKey(domain),
      });
      savedName.current = domainNameOf(saved.markdown) ?? domain;
      const receipt = {
        content: saved.markdown,
        checksum: saved.checksum ?? "",
      };
      if (renaming) {
        try {
          const report = await renameDomain(domain, newName, false);
          followRename(queryClient, domain, report);
          exit.disarm();
          landOnRenamed(queryClient, navigate, report);
        } catch (error) {
          // The text is saved under the old name; the person stays here with
          // it and is told why the name did not follow.
          exit.disarm();
          setRenameProblem(
            error instanceof Error ? error : new Error(String(error)),
          );
        }
        return receipt;
      }
      // Whether this is the save Save and leave asked for, and whether it still
      // carries what is on screen - the same rule the engram editor applies,
      // spelled once in `useCloseFlow`.
      if (exit.consume(view === null || docText(view.state) === content)) {
        leave();
      }
      return receipt;
    },
    extensionsFor: (content) => extensionsFor(content, dark, setTableContext),
    ariaLabel: ARIA_LABEL,
  });

  /** Close the question: whatever was riding on the save dies with it. */
  const dismissAsk = () => {
    exit.disarm();
    setAsked(null);
  };
  /** Answer it, and ask for the save again with the answer riding on it. */
  const answerAsk = (choice: "keep" | "rename") => {
    answer.current = choice;
    saveStarted.current = false;
    setAsked(null);
    session.requestSave();
    // A save that did not start (hard errors, one already running) must not
    // leave the answer armed to skip the next question, nor a leave to ride on
    // the next save.
    if (!saveStarted.current) {
      answer.current = null;
      exit.disarm();
    }
  };
  /** Put the old name back into the buffer; nothing is saved. */
  const undoNameChange = () => {
    const view = session.viewRef.current;
    if (view !== null && asked !== null) {
      replaceBuffer(
        view,
        withDomainName(docText(view.state), asked.from),
        (content) => extensionsFor(content, dark, setTableContext),
        ARIA_LABEL,
        session.setBuffer,
      );
    }
    dismissAsk();
  };

  /**
   * The way out, and the question it asks of a buffer with unsaved text in it -
   * the engram editor's flow exactly, from the module both screens share, so
   * the two editors cannot drift apart on what closing means.
   */
  const closing = useCloseFlow(
    exit,
    {
      text: session.viewRef,
      dirty: session.dirty,
      hardErrors: session.hardErrors,
      requestSave: session.requestSave,
      abandon: session.abandon,
    },
    leave,
  );

  // One element, drawn beside the buffer or under it depending on the width
  // the frame is in, so the two placements cannot drift apart.
  const findings = (
    <FindingsPanel
      report={session.report}
      pending={session.checking}
      unavailable={session.validationUnavailable}
      onJump={(line) => {
        const view = session.viewRef.current;
        if (view) {
          jumpToLine(view, line);
        }
      }}
    />
  );

  return (
    <div className="flex flex-col gap-4">
      {/*
        The same trail the MANIFEST's reading page carries, in the same place:
        this screen used to draw none, so opening the editor took the address
        off the screen and moved the row of controls up into the line the trail
        had been on. The reading page's own row is heading-plus-controls with
        the trail above it, and this is that row.
      */}
      <Breadcrumbs crumbs={crumbsOf(domain, "MANIFEST", "MANIFEST")} />
      <header className="flex flex-wrap items-baseline justify-between gap-3">
        <div className="flex flex-wrap items-baseline gap-3">
          {/* The engram editor's own heading scale: the two editors are one
              screen with two subjects, and a heading that changed size
              between them would say they were different places. */}
          <h1 className="text-title">Editing {domain} MANIFEST</h1>
        </div>
        <div className="flex items-center gap-2">
          {session.notice &&
            (session.notice.kind === "problem" ? (
              <ProblemNotice
                error={session.notice.error ?? session.notice.text}
                message={session.notice.text}
                className="rounded bg-red-50 px-2 py-1 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
              />
            ) : (
              <p
                role="status"
                className="text-sm text-slate-500 dark:text-slate-400"
              >
                {session.notice.text}
              </p>
            ))}
          {session.dirty && !session.notice && (
            <p className="text-sm text-slate-500 dark:text-slate-400">
              Unsaved changes
            </p>
          )}
          {/*
            The same two tiers the engram editor's header wears, drawn from
            the shared primitives rather than hand-rolled here: Save keeps the
            work, Done is the way out. The classes were a copy of
            `BUTTON.secondary` for both, which made the two editors' headers
            drift apart.

            A button rather than the link this used to be, for the reason the
            engram editor's is one: leaving a MANIFEST with unsaved text in the
            buffer is a question, and a link would have gone regardless of the
            answer.
          */}
          <Tooltip label="Save and keep editing">
            <button
              type="button"
              onClick={(event) => {
                pressed.current = event.currentTarget;
                session.requestSave();
                pressed.current = null;
              }}
              disabled={session.hardErrors > 0}
              {...waiting(session.saving)}
              className={BUTTON.secondary}
            >
              Save
            </button>
          </Tooltip>
          {/*
            The hint rides the app's own tooltip surface, which is what the
            engram editor's row wears: the two editors are one screen with two
            subjects, and a browser-drawn title here would make them disagree
            about what a hint looks like.
          */}
          <Tooltip label="Leave the editor">
            <button
              type="button"
              onClick={closing.close}
              data-leaves-editor=""
              className={BUTTON.primary}
            >
              Done
            </button>
          </Tooltip>
        </div>
      </header>
      {session.hardErrors > 0 && (
        <p role="alert" className="text-sm text-red-800 dark:text-red-200">
          {String(session.hardErrors)} hard{" "}
          {session.hardErrors === 1 ? "error" : "errors"} block saving; see
          Findings.
        </p>
      )}
      {savedAsDraft && (
        <p
          role="status"
          className="rounded border border-sky-300 bg-sky-50 px-3 py-2 text-sm text-sky-900 dark:border-sky-700 dark:bg-sky-950 dark:text-sky-100"
        >
          {DRAFT_SAVED}
        </p>
      )}
      {renameProblem && (
        <ProblemNotice
          error={renameProblem}
          message={`The MANIFEST is saved with the old name, but the domain was not renamed. ${problemDetail(renameProblem)}`}
        />
      )}
      {session.offeredDraft && (
        <aside
          role="note"
          className="flex flex-wrap items-baseline gap-3 rounded border border-amber-300 bg-amber-50 px-3 py-2 text-sm text-amber-900 dark:border-amber-700 dark:bg-amber-950 dark:text-amber-100"
        >
          <span>
            An unsaved draft of this MANIFEST from{" "}
            {session.offeredDraft.savedAt
              ? formatInstant(session.offeredDraft.savedAt)
              : "an earlier session"}{" "}
            is on this browser.
          </span>
          <button
            type="button"
            className="underline underline-offset-2 hover:no-underline"
            onClick={session.restoreDraft}
          >
            Restore draft
          </button>
          <button
            type="button"
            className="underline underline-offset-2 hover:no-underline"
            onClick={session.discardDraft}
          >
            Discard draft
          </button>
        </aside>
      )}
      {/*
        The engram editor's shape, for the same reason it has it - and it
        answers the frame's full width the same way too: one column, with the
        findings under the buffer rather than beside it. They are what the
        notice above points at and the only way to jump to the line a finding
        is about, so they are never the thing that goes.
      */}
      <div
        className={`grid gap-8 ${
          fullWidth ? "" : "lg:grid-cols-[minmax(0,1fr)_18rem]"
        }`}
      >
        <div className="rounded border border-slate-200 dark:border-slate-800">
          {/* The same bar the engram editor carries, over the same kind of
              text: this buffer is markdown too. */}
          <EditorToolbar
            view={view}
            tableActive={tableContext.inTable}
            tableDrawn={tableContext.drawn}
          />
          <CmEditor
            initialDoc={manifest.markdown}
            extensions={extensionsFor(manifest.markdown, dark, setTableContext)}
            ariaLabel={ARIA_LABEL}
            onReady={(ready) => {
              session.onReady(ready);
              setView(ready);
            }}
            onDocChanged={session.setBuffer}
          />
        </div>
        {fullWidth ? (
          findings
        ) : (
          <aside className="flex flex-col gap-4">{findings}</aside>
        )}
      </div>
      {closing.confirming && (
        <ConfirmLeaveDialog
          text={session.viewRef}
          hardErrors={session.hardErrors}
          saving={session.saving}
          onSaveAndClose={closing.saveAndClose}
          onDiscard={closing.discard}
          onKeepEditing={closing.keepEditing}
        />
      )}
      {asked && (
        <ManifestRenameDialog
          from={asked.from}
          to={asked.to}
          opener={asked.opener}
          text={session.viewRef}
          // Hard errors found meanwhile refuse the save, and nobody leaves.
          leaving={asked.leaving && session.hardErrors === 0}
          onUndo={undoNameChange}
          onKeep={() => {
            answerAsk("keep");
          }}
          onRename={() => {
            answerAsk("rename");
          }}
          onDismiss={dismissAsk}
        />
      )}
      {session.conflict && (
        <ConflictDialog
          text={session.viewRef}
          conflict={session.conflict}
          mine={session.buffer}
          onClose={() => {
            answer.current = null;
            session.onConflictClose();
          }}
          onOverwrite={session.onConflictOverwrite}
          onTakeServer={() => {
            answer.current = null;
            session.onConflictTakeServer();
          }}
        />
      )}
    </div>
  );
}
