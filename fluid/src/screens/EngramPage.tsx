/**
 * One engram: the screen this app exists to draw.
 *
 * Two requests make it. The detail payload is the engram itself - its markdown,
 * its frontmatter, and every reference the server parsed out of the body with a
 * flag saying whether the index resolved it. The neighborhood graph is where
 * those references landed, because the detail payload names a target as it was
 * written (a title, usually) and never as an address.
 *
 * So the two are read together rather than shown side by side: the resolver
 * that linkifies the body needs a fact from each, and until the graph lands a
 * wikilink the index resolved is prose rather than a link that guesses.
 *
 * What points back is no longer among them. The graph is capped at a hundred
 * and fifty nodes, which is a cap on the backlinks drawn from it; the panel
 * Linked from block reads and pages the whole index instead, and asks for nothing when the
 * detail payload's `inboundCount` is already zero. The graph's inbound edges
 * are still read here for the two things they are exact about: the supersedes
 * chain, whose other half only the linker wrote down, and the retire dialog's
 * warning about what would be left dangling.
 *
 * The detail response is cached under `(domain, permalink)` with the checksum
 * it carries, the one a later conditional write presents back as
 * `expected_checksum` (the response's `ETag` carries this same checksum too,
 * versioned for the server that answered it, which is why nothing here reads
 * the header). Keeping it is what makes editing from this screen possible
 * without a re-read.
 *
 * The observation and relation bullets render once, in the body, in chip
 * form: the written line and its indexed reading are the same line drawn
 * one way, and the details panel deliberately repeats none of it.
 *
 * One thing here is about the file rather than about the engram: what this
 * copy holds that the team's copy does not. It is a chip beside the title
 * carrying the server's own word for it - Added or Changed against the shared
 * base, Draft for work standing in the reader's own overlay - and a menu on
 * that chip for looking at both sides, sharing this one file, or putting it
 * back the way the team has it. Absent on every page the team already has,
 * which is nearly every page.
 */

import { isMissing } from "../api/client";
import { usePageTitle } from "../usePageTitle";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Archive, Download, FolderInput, Link2 } from "lucide-react";
import { DropdownMenu } from "radix-ui";
import {
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Link, useLocation, useNavigate, useParams } from "react-router";

import { discardChanges, refusalSentence } from "../api/admin";
import { conflictOf, saveEngram } from "../api/writes";
import { domainTreeKey } from "../api/domain";
import { DOMAINS_QUERY_KEY, fetchDomains } from "../api/domains";
import type { EngramDetail } from "../api/engram";
import { engramDetailKey, fetchEngramDetail } from "../api/engram";
import { domainEngramsRoot } from "../api/engrams";
import type { Backlink } from "../api/graph";
import {
  NEIGHBORHOOD_DEPTH,
  backlinksTo,
  fetchGraph,
  graphKey,
} from "../api/graph";
import { useAuth } from "../auth/AuthContext";
import { DomainLockChip } from "../components/DomainLockChip";
import { CHECKING_LOCK, useDomainWritable } from "../domainWritable";
import { absoluteUrl } from "../base";
import { NO_COMMANDS, useRegisterCommands } from "../commands";
import type { PaletteCommand } from "../commands";
import { AGENTS_EYE_KEY, AgentsEye } from "../components/AgentsEye";
import { AttachmentsSection } from "../components/AttachmentsSection";
import { Breadcrumbs, crumbsOf } from "../components/Breadcrumbs";
import { ChangeDialog } from "../components/ChangeDialog";
import { CopyAddress, DetailsPanel } from "../components/DetailsPanel";
import { DiscardConfirm } from "../components/DiscardConfirm";
import { EngramActions, documentSlug } from "../components/EngramActions";
import { EngramNotFound } from "../components/EngramNotFound";
import type { EngramActionHandlers } from "../components/EngramActions";
import { LifecycleBanner } from "../components/LifecycleBanner";
import type { LifecycleLink } from "../components/LifecycleBanner";
import { Markdown } from "../components/Markdown";
import { ITEM_CLASSES, MENU_CLASSES, MENU_SEPARATOR } from "../components/menu";
import { MoveDialog } from "../components/MoveDialog";
import type { MovedState } from "../components/MoveDialog";
import { ExploreBlock, GRAPH_PANEL_ID } from "../components/ExploreBlock";
import { HistorySection } from "../components/HistorySection";
import { LinkedFrom } from "../components/LinkedFrom";
import { NeighborhoodGraph } from "../components/NeighborhoodGraph";
import {
  CHIP_VARIANTS,
  Chip,
  FOCUS_RING,
  RAIL_LABEL,
  statusVariant,
} from "../components/primitives";
import {
  ActionItem,
  ActionSeparator,
  EditLink,
  MoreActions,
  PrintPageStyle,
  PrintTitleBlock,
  PrintViewItem,
} from "../components/PageActions";
import { RetireDialog } from "../components/RetireDialog";
import { ShareDialog } from "../components/ShareDialog";
import { PrintRelated } from "../components/PrintRelated";
import { Loading } from "../components/Loading";
import { PageOutline } from "../components/PageOutline";
import { OutlineSlotContext, useOutlineSlot } from "../components/outlineSlot";
import { useBodyHeadings, worthAnOutline } from "../useBodyHeadings";
import { useLarge } from "../useLarge";
import { useRememberedDisclosure } from "../disclosure";
import { domainSpellings } from "../domainNames";
import type { RecentChange } from "../events/recent";
import { useRecentChange } from "../events/recent";
import { useHoldPlace, useScrollKeeper } from "../events/useScrollKeeper";
import { actorLogin, formatActor, plural } from "../format";
import { useFullWidth } from "../layoutWidth";
import { followsMove, isOpening, useFollowsMove } from "../opened";
import { endingError } from "../keptRead";
import { useWide } from "../useWide";
import {
  editRoute,
  engramRoute,
  engramsRoute,
  graphRoute,
  isDomainManifestPath,
} from "../paths";
import { PREFETCH, prefetchEngramEditor } from "../prefetch";
import { engramFacts } from "../printSheet";
import { tickAt } from "../taskTick";
import type { WikilinkResolver } from "../wikilinks";
import { buildWikilinkResolver, innerOf, referenceState } from "../wikilinks";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { personLabel } from "../people";
import { PageUnread } from "../components/PageUnread";
import { ProblemNotice } from "../components/ProblemNotice";
import { useMutationOnce } from "../query/useMutationOnce";

/** Where the neighborhood section writes down whether it was left open. */
const GRAPH_SECTION_KEY = "fluid.section.graph";
/**
 * What a tick says when the engram moved under it: the editor's own words
 * for a conflict, which its dialog titles.
 */
const TICK_CONFLICT = "Someone else saved this engram first. Try again.";

export default function EngramPage() {
  const params = useParams();
  const domain = params.domain ?? "";
  // A permalink is a path of its own, so it arrives through the splat.
  const permalink = params["*"] ?? "";
  const { capabilities } = useAuth();
  const { canWrite, canShare, domainLocked, lockKnown } =
    useDomainWritable(domain);
  const { fullWidth } = useFullWidth();
  // The two panels under the prose, switched from the Explore rows.
  const [graphOpen, toggleGraph] = useRememberedDisclosure(GRAPH_SECTION_KEY);
  const [eyeOpen, toggleEye] = useRememberedDisclosure(AGENTS_EYE_KEY);
  const navigate = useNavigate();
  /**
   * What the move that brought the reader here rewrote on the way: the move
   * dialog hands the counts over in the navigation state, since the dialog
   * that could have said so is gone by the time this page renders.
   */
  const location = useLocation();
  const arrival = location.state as
    (Partial<MovedState> & { followedFrom?: string }) | null;
  const moved = arrival?.moved ?? null;
  /**
   * The permalink this page was at when the stream said it moved here, set
   * by the follow below: the text is the same engram's, so the old address's
   * payload stands in while the new one loads, and the page (and the live
   * region that is about to announce the move) stays mounted through it.
   */
  const followedFrom = arrival?.followedFrom ?? null;
  const [retiring, setRetiring] = useState(false);
  const [moving, setMoving] = useState(false);
  const moreRef = useRef<HTMLButtonElement | null>(null);
  // What the chip beside the title opened: the diff, the share dialog about
  // this one file, and the strip asking before anything is put back.
  const [viewingChange, setViewingChange] = useState(false);
  const [sharingThis, setSharingThis] = useState(false);
  const [discarding, setDiscarding] = useState(false);
  /** Why the last discard was refused, said inside the strip that asked. */
  const [discardProblem, setDiscardProblem] = useState<Error | string | null>(
    null,
  );
  /**
   * Where the keyboard goes when the question is dropped.
   *
   * A ref on the chip rather than the element the menu item handed over:
   * Radix fires `onSelect` while that item still holds the keyboard and
   * unmounts it a tick later, so focusing it back would be a no-op. The chip
   * is what opened the menu and it is what is still on the screen.
   */
  const chip = useRef<HTMLButtonElement>(null);
  const queryClient = useQueryClient();
  // The utility three, as `EngramActions` runs them: the palette rows below
  // reach through this rather than repeating the clipboard and blob calls.
  const utilities = useRef<EngramActionHandlers | null>(null);

  // The listing the sidebar already read, under the same key: opening the
  // move dialog's domain picker costs nothing on the wire.
  const domains = useQuery({
    queryKey: DOMAINS_QUERY_KEY,
    queryFn: fetchDomains,
  });

  const detailKey = engramDetailKey(domain, permalink);
  // A page that moved is the page the reader had open, not a new one.
  const following = useFollowsMove(
    followedFrom !== null || followsMove(arrival),
  );
  const detail = useQuery({
    queryKey: detailKey,
    queryFn: () =>
      fetchEngramDetail(
        domain,
        permalink,
        !following && isOpening(queryClient, detailKey),
      ),
    placeholderData: (previous, previousQuery) =>
      followedFrom !== null &&
      previousQuery?.queryKey[1] === domain &&
      previousQuery.queryKey[2] === followedFrom
        ? previous
        : undefined,
  });
  const graph = useQuery({
    queryKey: graphKey(domain, permalink, NEIGHBORHOOD_DEPTH),
    queryFn: () => fetchGraph(domain, permalink),
    // Only once there is an engram to have a neighborhood. A wrong address
    // would otherwise be answered by two 404s where one says everything.
    enabled: detail.isSuccess,
  });

  // What the stream last said about this engram, for the status line and
  // for following a move. The stream itself only invalidates; the refetch
  // that moves the text is the detail query's own.
  const recent = useRecentChange(domain, permalink);
  useEffect(() => {
    if (recent?.kind === "moved_away" && recent.to) {
      void navigate(engramRoute(domain, recent.to), {
        replace: true,
        state: { followedFrom: permalink },
      });
    }
  }, [recent, domain, permalink, navigate]);
  /*
   * The stream's frame for the reader's own move through the dialog, which
   * the "Moved" line above already says with its counts: that one frame is
   * swallowed, and only while this history entry is the one the dialog
   * landed on. Every later change, whoever made it, has its line.
   */
  const [ownMove, setOwnMove] = useState<{ at: string; key: string } | null>(
    null,
  );
  const ownMoveNow =
    moved !== null &&
    recent?.kind === "moved_here" &&
    ownMove?.at !== location.key
      ? { at: location.key, key: changeKey(recent) }
      : ownMove;
  if (ownMoveNow !== ownMove) {
    setOwnMove(ownMoveNow);
  }
  const swallowed =
    recent !== null &&
    ownMoveNow !== null &&
    ownMoveNow.at === location.key &&
    ownMoveNow.key === changeKey(recent);
  useScrollKeeper({
    address: `${domain}/${permalink}`,
    fetching: detail.isFetching,
    checksum: detail.data?.checksum,
  });

  // Every spelling of every domain, and only once the listing has landed: the
  // resolver reads a missing table as "this caller cannot tell whether a
  // prefix is a domain" and an empty one as "none of them is", so handing it
  // an empty table while the request is in flight would answer a question
  // nobody can answer yet.
  const domainNames = useMemo(
    () =>
      domains.data === undefined
        ? undefined
        : domainSpellings(domains.data.domains),
    [domains.data],
  );

  const wikilinks = useMemo(
    () =>
      detail.data
        ? buildWikilinkResolver(detail.data, graph.data, domainNames)
        : undefined,
    [detail.data, graph.data, domainNames],
  );

  /*
   * What this screen offers the palette: the same things its own buttons do,
   * gated the same way. Built here rather than below the guards because a
   * hook may not sit behind a return, and nothing is registered until there
   * is an engram for the actions to act on.
   */
  const loaded = detail.data;
  /*
   * A task box ticked on this page: the whole file with three characters
   * changed, saved like any engram save (If-Match on the checksum this page
   * read), and it lands where that save lands, a review-mode draft
   * included. The ticked text shows while the save is out; a refusal puts
   * the stored text back, and a conflict reads the engram again.
   */
  const [tickProblem, setTickProblem] = useState<Error | string | null>(null);
  const tick = useMutation({
    mutationFn: ({ content, at }: { content: string; at: EngramDetail }) =>
      saveEngram(at.domain, at.permalink, content, at.checksum ?? ""),
    onMutate: () => {
      setTickProblem(null);
    },
    onSuccess: (saved) => {
      queryClient.setQueryData(
        engramDetailKey(saved.domain, saved.permalink),
        saved,
      );
    },
    onError: (error: Error, { at }) => {
      if (conflictOf(error) !== null) {
        setTickProblem(TICK_CONFLICT);
        void queryClient.invalidateQueries({
          queryKey: engramDetailKey(at.domain, at.permalink),
        });
        return;
      }
      setTickProblem(error);
    },
  });
  const { mutate: saveTick } = tick;
  const onTick = useCallback(
    (offset: number, next: "[ ]" | "[x]") => {
      if (loaded === undefined) {
        return;
      }
      const content = tickAt(loaded.content, offset, next);
      if (content === null) {
        // The box is not where the page drew it: the text moved, which
        // reads to the person as the same conflict a refused save is.
        setTickProblem(TICK_CONFLICT);
        void queryClient.invalidateQueries({
          queryKey: engramDetailKey(loaded.domain, loaded.permalink),
        });
        return;
      }
      saveTick({ content, at: loaded });
    },
    [loaded, queryClient, saveTick],
  );
  const canTick: boolean | string = capabilities.anonymous
    ? "Sign in to change this page"
    : !canWrite
      ? "You can read this page but not change it"
      : !lockKnown
        ? CHECKING_LOCK
        : tick.isPending
          ? "Saving the last change"
          : true;
  /*
   * What this copy holds that the team's copy does not, in the server's own
   * word. The detail payload carries it for a team domain, computed there
   * against the shared base; a review-mode draft is not a file the origin
   * compares at all - it stands in the reader's own overlay - so `draft` is
   * the third word. Nothing about it is worked out here.
   *
   * The reader's OWN draft, though, and never one somebody shared with them.
   * A granted draft arrives with the same flag and an owner beside it, and
   * every act the chip offers is about an overlay the reader does not hold:
   * a diff of nothing, a discard the engine refuses as an unknown path, and
   * a share of work that is not theirs to share. The banner below already
   * says whose page this is, which is the whole of what a grantee needs.
   */
  const change = loaded
    ? (loaded.localChange ??
      (loaded.draft && loaded.draftOwner === null ? "draft" : null))
    : null;
  const chipWord =
    change === "added"
      ? "Added"
      : change === "modified"
        ? "Changed"
        : change === "draft"
          ? "Draft"
          : null;
  /**
   * The file the change routes address, which is the path the payload carries
   * and, for a payload that names none, the permalink's own file.
   */
  const changePath = loaded?.path ?? `${permalink}.md`;
  const domainRow = domains.data?.domains.find(
    (entry) => entry.name === (loaded?.domain ?? domain),
  );
  const keepsManifest =
    isDomainManifestPath(changePath) && domainRow?.kind !== "virtual";
  const commands = useMemo<readonly PaletteCommand[]>(() => {
    if (!loaded) {
      return NO_COMMANDS;
    }
    // The writes lead, because they are what somebody opens a palette to do
    // that a link would not already have done for them.
    const writes: PaletteCommand[] = canWrite
      ? [
          {
            id: "edit",
            title: "Edit engram",
            run: () => {
              void navigate(editRoute(loaded.domain, loaded.permalink));
            },
          },
          ...(keepsManifest
            ? []
            : [
                {
                  id: "retire",
                  title: "Retire engram",
                  run: () => {
                    setRetiring(true);
                  },
                },
                {
                  id: "move",
                  title: "Move engram",
                  run: () => {
                    setMoving(true);
                  },
                },
              ]),
        ]
      : [];
    // Looking at what changed is a palette row; discarding it is not. A loss
    // belongs behind a menu and a question, not behind a typed prefix.
    const looking: PaletteCommand[] =
      chipWord === null
        ? []
        : [
            {
              id: "what-changed",
              title: "What changed on this page",
              run: () => {
                setViewingChange(true);
              },
            },
          ];
    return [
      ...writes,
      ...looking,
      {
        id: "download",
        title: "Download this engram as Markdown",
        run: () => {
          utilities.current?.download();
        },
      },
      {
        id: "share",
        title: "Share link to this engram",
        run: () => {
          utilities.current?.share();
        },
      },
      {
        id: "print",
        title: "Print this engram",
        run: () => {
          utilities.current?.print();
        },
      },
    ];
  }, [canWrite, chipWord, keepsManifest, loaded, navigate]);
  useRegisterCommands(commands);

  /*
   * Putting this one file back the way the team has it.
   *
   * The digest posted with it is the one this page is holding, so a copy that
   * moved on since it was read is refused rather than thrown away; a refusal
   * stays in the strip and the page is read again, so what it says next is
   * what is actually there. Where the file itself goes - a discarded addition,
   * a discarded draft - there is no page left to return to, so the reader
   * lands on the domain and the landing says what happened.
   */
  const discard = useMutationOnce({
    mutationFn: () =>
      discardChanges(domain, [
        { path: changePath, sha: loaded?.checksum ?? null },
      ]),
    onSuccess: (receipt) => {
      const refusal = receipt.refused.find(
        (entry) => entry.path === changePath,
      );
      if (refusal) {
        setDiscardProblem(
          refusalSentence(refusal.reason, refusal.detail, refusal.proposal),
        );
        void queryClient.invalidateQueries({
          queryKey: engramDetailKey(domain, permalink),
        });
        return;
      }
      setDiscarding(false);
      const gone =
        receipt.deleted.includes(changePath) ||
        receipt.cleared.some(
          (entry) => entry.path === changePath && entry.kind === "added",
        );
      void refreshAfterWrite(queryClient, { queryKey: domainTreeKey(domain) });
      if (gone) {
        queryClient.removeQueries({
          queryKey: engramDetailKey(domain, permalink),
        });
        void refreshAfterWrite(queryClient, {
          queryKey: domainEngramsRoot(domain),
        });
        // The engram view, not the domain's address: that may open on the
        // Reflection, and the note about the discarded change is the engram
        // view's to show.
        void navigate(engramsRoute(domain), {
          state: { discarded: changePath },
        });
        return;
      }
      void refreshAfterWrite(queryClient, {
        queryKey: engramDetailKey(domain, permalink),
      });
    },
    onError: (error: Error) => {
      setDiscardProblem(error);
    },
  });

  // The outline of a long page. The rail is a column only from `lg` and not
  // at full width: there it leads the aside. Below `md` it leads the phone
  // drawer. Between, and at full width, a collapsed disclosure over the body.
  const wide = useWide();
  const large = useLarge();
  const closeDrawer = useContext(OutlineSlotContext)?.close;
  const bodyRef = useRef<HTMLElement>(null);
  const outline = useBodyHeadings(bodyRef, detail.data?.content ?? "");
  const outlineNode = useMemo(
    () =>
      worthAnOutline(outline) ? (
        <PageOutline headings={outline} onNavigate={closeDrawer} />
      ) : null,
    [outline, closeDrawer],
  );
  useOutlineSlot(wide ? null : outlineNode);
  const inRail = wide && large && !fullWidth;
  const inDisclosure = wide && !inRail && outlineNode !== null;

  // Any other failure of a later read leaves the page, and what is being
  // written in a dialog on it, where they are, with the failure above the text.
  const ending = endingError(detail);
  usePageTitle(ending ? null : detail.data?.title);
  // A notice that comes or goes above the text does not move the text.
  useHoldPlace(() => bodyRef.current, detail.error !== null);
  if (isMissing(ending)) {
    return <EngramNotFound domain={domain} permalink={permalink} />;
  }
  if (ending) {
    return (
      <PageUnread
        domain={domain}
        path={permalink}
        error={ending}
        asks="engram"
      />
    );
  }
  if (!detail.data || !wikilinks) {
    return <Loading label="Loading the engram" subject={permalink} />;
  }

  const engram = detail.data;
  const backlinks = backlinksTo(graph.data, engram.domain, engram.permalink);
  const description = engram.frontmatter.description;
  /**
   * The Explore rows. Opening a panel brings it into view: it stands under
   * the prose, which may be a long way from the rail the reader clicked in.
   */
  const reveal = (id: string) => {
    requestAnimationFrame(() => {
      document.getElementById(id)?.scrollIntoView({ block: "nearest" });
    });
  };
  const explore = (
    <ExploreBlock
      graphOpen={graphOpen}
      onGraph={() => {
        toggleGraph();
        if (!graphOpen) reveal("engram-graph");
      }}
      eyeOpen={eyeOpen}
      onEye={() => {
        toggleEye();
        if (!eyeOpen) reveal("engram-agents-eye");
      }}
    />
  );
  const history = (
    <HistorySection
      key={`history:${engram.domain}/${engram.permalink}`}
      domain={engram.domain}
      page={{ kind: "engram", address: engram.permalink }}
      checksum={engram.checksum ?? ""}
      // Somebody else's draft is theirs to change, and a save needs the
      // checksum to compare with.
      mayEdit={
        canWrite && engram.draftOwner === null && engram.checksum !== null
      }
      saves={
        domainRow?.review !== "overlay"
          ? "edit"
          : engram.draft
            ? "own-draft"
            : "draft"
      }
      onChanged={() => {
        void refreshAfterWrite(queryClient, {
          queryKey: domainTreeKey(engram.domain),
        });
        void refreshAfterWrite(queryClient, {
          queryKey: engramDetailKey(engram.domain, engram.permalink),
        });
      }}
    />
  );
  return (
    <div className="flex flex-col gap-6">
      {/*
        On paper the header gives way to a title block of its own, with the
        facts the rail holds on screen, and the page margins carry the
        domain, the title and the address.
      */}
      <PrintPageStyle
        source={engram.domain}
        title={engram.title}
        address={engram.url}
      />
      <PrintTitleBlock
        trail={[engram.domain, ...engram.permalink.split("/").slice(0, -1)]}
        title={engram.title}
        lead={description}
        facts={engramFacts({
          status: engram.frontmatter.status,
          type: engram.frontmatter.type,
          tags: engram.frontmatter.tags,
          recordedAt: engram.frontmatter.recordedAt,
          content: engram.content,
        })}
        address={engram.url}
        webAddress={
          engram.webUrl ??
          absoluteUrl(engramRoute(engram.domain, engram.permalink))
        }
      />
      <header className="flex flex-col gap-2 print:hidden">
        {/*
          Where this engram lives, and what can be done with it: the address on
          the left, the controls on the right, the title alone on the line
          below with nothing competing for it.

          None of it prints: the title block above says on paper which
          domain and which folders this document came out of.
        */}
        <div className="flex items-center justify-between gap-2">
          <Breadcrumbs
            crumbs={crumbsOf(engram.domain, engram.permalink, engram.title)}
          />
          {/*
            A quiet strip, then the one labelled thing. The three utilities are
            what a reader reaches for often and thinks about rarely, so they are
            icons: no words to read past on the way to Edit, which is what
            somebody came to this header for and which keeps its name and its
            tier. Move and Retire stay behind the fold - one is rare, the other
            is destructive and destructive belongs where it cannot be brushed.

            Each icon carries EXACTLY the name its menu row carried. A control
            with no text in it has nothing else to be known by, and the palette
            still runs the same three through the same ref, so a name that
            drifted here would be a name that disagreed with itself.

            `EngramActions` builds the three and hands them over through that
            ref; it draws nothing here but the region that announces a copy.
          */}
          <div className="flex shrink-0 items-center gap-2 print:hidden">
            {/*
              At full width there is no details column to hold it, and this
              is the only control on the screen that copies the engram's
              `crystalline://` name - "Share link" in the menu copies the
              browser's URL, which is a different string for a different
              purpose. So it stands here instead of going with the column.
            */}
            {fullWidth && <CopyAddress address={engram.url} />}
            {canWrite && (
              <EditLink
                to={editRoute(engram.domain, engram.permalink)}
                onPointerEnter={prefetchEngramEditor}
                onFocus={prefetchEngramEditor}
              />
            )}
            {/*
              One menu for everybody: the three utilities a reader reaches for
              rarely, then - for somebody who may write - Move and Retire under
              a rule. Each row carries EXACTLY the name its icon button carried,
              and the palette runs the same three through the same ref. A file
              domain's MANIFEST can be neither moved nor retired, so it gets
              the utilities only.
            */}
            <MoreActions triggerRef={moreRef}>
              <ActionItem
                label="Share link"
                icon={Link2}
                onSelect={() => {
                  utilities.current?.share();
                }}
              />
              <ActionItem
                label="Download as Markdown"
                icon={Download}
                onSelect={() => {
                  utilities.current?.download();
                }}
              />
              <PrintViewItem
                onSelect={() => {
                  utilities.current?.print();
                }}
              />
              {canWrite && !keepsManifest && (
                <>
                  <ActionSeparator />
                  <ActionItem
                    label="Move"
                    icon={FolderInput}
                    onSelect={() => {
                      setMoving(true);
                    }}
                  />
                  <ActionItem
                    label="Retire"
                    icon={Archive}
                    destructive
                    onSelect={() => {
                      setRetiring(true);
                    }}
                  />
                </>
              )}
            </MoreActions>
            <EngramActions engram={engram} handlers={utilities} />
          </div>
        </div>
        {/*
          The title, and beside it the one word for what this copy holds that
          the team's copy does not. Beside rather than inside: the heading's
          accessible name is the engram's name and nothing else, and the chip
          is a control of its own with its own name. It is a menu button
          because every act about a change - looking, sharing it alone, taking
          it back - hangs off the same fact, and that fact is the chip.
        */}
        <div className="flex flex-wrap items-center gap-3">
          <h1 id="engram-title" className="text-display wrap-anywhere">
            {engram.title}
          </h1>
          {domainLocked && <DomainLockChip />}
          {chipWord !== null && (
            <DropdownMenu.Root>
              <DropdownMenu.Trigger asChild>
                <button
                  ref={chip}
                  type="button"
                  aria-haspopup="menu"
                  className={`inline-flex items-center rounded px-2 py-0.5 text-caption font-medium ${
                    change === "added"
                      ? CHIP_VARIANTS.positive
                      : CHIP_VARIANTS.caution
                  } ${FOCUS_RING}`}
                >
                  {chipWord}
                </button>
              </DropdownMenu.Trigger>
              <DropdownMenu.Portal>
                <DropdownMenu.Content
                  align="start"
                  sideOffset={6}
                  className={MENU_CLASSES}
                >
                  <DropdownMenu.Item
                    className={ITEM_CLASSES}
                    onSelect={() => {
                      setViewingChange(true);
                    }}
                  >
                    What changed
                  </DropdownMenu.Item>
                  {canShare && (
                    <DropdownMenu.Item
                      className={ITEM_CLASSES}
                      onSelect={() => {
                        setSharingThis(true);
                      }}
                    >
                      Share this change
                    </DropdownMenu.Item>
                  )}
                  {canWrite && !capabilities.readOnly && (
                    <>
                      <DropdownMenu.Separator className={MENU_SEPARATOR} />
                      <DropdownMenu.Item
                        className={`${ITEM_CLASSES} text-red-700 dark:text-red-300`}
                        onSelect={() => {
                          setDiscarding(true);
                        }}
                      >
                        Discard
                      </DropdownMenu.Item>
                    </>
                  )}
                </DropdownMenu.Content>
              </DropdownMenu.Portal>
            </DropdownMenu.Root>
          )}
        </div>
        {(engram.frontmatter.status !== null ||
          engram.frontmatter.type !== null ||
          description !== null) && (
          <p
            aria-label="About this engram"
            className="flex flex-wrap items-center gap-x-2 gap-y-1 text-sm wrap-anywhere text-ink-3"
          >
            {engram.frontmatter.status !== null && (
              <Chip variant={statusVariant(engram.frontmatter.status)}>
                {engram.frontmatter.status}
              </Chip>
            )}
            {engram.frontmatter.type !== null && (
              <Chip>{engram.frontmatter.type}</Chip>
            )}
            {description !== null && (
              <span title={description} className="line-clamp-2 min-w-0">
                {description}
              </span>
            )}
          </p>
        )}
        {discarding && (
          <DiscardConfirm
            question={`Discard the changes to ${changePath}?`}
            pending={discard.isPending}
            problem={discardProblem}
            onConfirm={() => {
              setDiscardProblem(null);
              discard.mutate();
            }}
            onCancel={() => {
              setDiscarding(false);
              setDiscardProblem(null);
              chip.current?.focus();
            }}
          />
        )}
      </header>

      {/*
        What this text is, when it is not the page the team holds.

        A draft stands at the same address the shared page stands at, and this
        screen is where most readers land - a grantee with no write right can
        reach nothing else. So the marker the editor renders is rendered here
        too, and it says both halves: whose work this is, and that the shared
        tree does not hold it. Absent on everything else, which is nearly
        every page.
      */}
      {moved !== null && (
        <p
          role="status"
          aria-label="Moved"
          className="text-sm text-slate-600 print:hidden dark:text-slate-300"
        >
          {`Moved. Rewrote ${plural(moved.references, "reference", "references")} in ${plural(moved.engrams, "engram", "engrams")} to point here.`}
        </p>
      )}
      {engram.draft && (
        <p
          role="status"
          aria-label="Draft"
          className="rounded bg-amber-100 px-3 py-2 text-sm text-amber-900 dark:bg-amber-950 dark:text-amber-100"
          title={engram.draftOwner ?? undefined}
        >
          {engram.draftOwner
            ? `${personLabel(engram.draftOwner, engram.draftOwnerDisplay)}'s draft, shared with you. The shared tree does not hold this text and it has not been reviewed.`
            : "Your private draft. The shared tree has not moved; share it for review when it is ready."}
        </p>
      )}
      {/*
        What the stream last said about this page, for a minute. The region
        is always there and never keyed, so a screen reader hears the text
        arrive in a region it already knows, a followed move included.

        Nothing for the frame of the reader's own move through the dialog
        (swallowed above), and nothing at the old address, which is about to
        follow the move.
      */}
      <RecentChangeLine
        change={
          recent && recent.kind !== "moved_away" && !swallowed ? recent : null
        }
      />

      <LifecycleBanner
        status={engram.frontmatter.status}
        staleAfter={engram.frontmatter.staleAfter}
        supersededBy={chain(
          engram,
          wikilinks,
          backlinks,
          "superseded_by",
          "supersedes",
        )}
        supersedes={chain(
          engram,
          wikilinks,
          backlinks,
          "supersedes",
          "superseded_by",
        )}
        successorUnread={graph.data === undefined && graph.error !== null}
      />

      {/*
        The body leads and the panels follow it: one column on a narrow screen,
        with the panels under what they describe, and a column beside it once
        there is room for one.

        Unless the reader asked for the whole window, which is what full width
        is: the column is metadata about the engram, and somebody who asked for
        the prose asked for it instead of that. What the column held that is
        not metadata comes with it - the address control into the header above,
        the files into this column under the body.
      */}
      <div
        data-print-column=""
        className={`grid grid-cols-[minmax(0,1fr)] gap-8 ${
          fullWidth ? "" : "lg:grid-cols-[minmax(0,1fr)_18.75rem] lg:gap-14"
        }`}
      >
        <div className="flex min-w-0 flex-col gap-8">
          {inDisclosure && (
            <details className="group print:hidden">
              <summary
                className={`cursor-pointer rounded ${RAIL_LABEL} ${FOCUS_RING}`}
              >
                On this page
              </summary>
              <div className="pt-2">
                <PageOutline headings={outline} label={false} />
              </div>
            </details>
          )}
          {detail.error !== null && (
            <ProblemNotice
              error={detail.error}
              className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 print:hidden dark:bg-red-950 dark:text-red-200"
            />
          )}
          <article ref={bodyRef} aria-labelledby="engram-title">
            {/*
              The heading above is the page's rendering of the title, so the
              body's own opening `# Title` folds away rather than repeating
              it.
            */}
            {tickProblem !== null && (
              <ProblemNotice
                error={tickProblem}
                className="mb-3 rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
              />
            )}
            <Markdown
              source={tick.isPending ? tick.variables.content : engram.content}
              onTick={onTick}
              canTick={canTick}
              wikilinks={wikilinks}
              foldTitle={engram.title}
              // What a relative `assets/` target is relative to: without it an
              // attachment reference is a path with nowhere to point.
              domain={engram.domain}
              // And what a diagram or an image saved out of the full window
              // is named after, so a folder of downloads says which document
              // each picture came from.
              documentName={documentSlug(engram.permalink)}
              // The page these headings are read at, which is what a link
              // symbol beside one copies. The server's own spelling of this
              // address where it could work one out - so the URL a reader
              // hands over is the URL an agent hands over, byte for byte -
              // and this browser's origin where it could not.
              anchors={{
                pageUrl:
                  engram.webUrl ??
                  absoluteUrl(engramRoute(engram.domain, engram.permalink)),
              }}
            />
          </article>
          {/*
            What links here and the files it carries, at the end of the
            printed page: the rail that lists them on screen does not print.
          */}
          <PrintRelated
            key={`related:${engram.domain}/${engram.permalink}`}
            domain={engram.domain}
            permalink={engram.permalink}
            inboundCount={engram.inboundCount}
            body={engram.content}
          />
          {/*
            The files this engram carries, which the details panel lists at
            the reading measure. They are not metadata - they are things a
            reader opens, and the only place a writer removes one - so at full
            width they stand under the body with the graph and the eye.
          */}
          {fullWidth && (
            <div className="print:hidden">
              <AttachmentsSection
                key={`${engram.domain}/${engram.permalink}`}
                domain={engram.domain}
                body={engram.content}
                canDelete={canWrite}
              />
            </div>
          )}
          {/*
            At full width there is no rail, so the Explore rows stand here,
            above the panels they open.
          */}
          {fullWidth && (
            <div className="print:hidden empty:hidden">{history}</div>
          )}
          {fullWidth && <div className="print:hidden">{explore}</div>}
          {/*
            The panels' wrappers are always here, empty while closed, so the
            Explore rows' aria-controls always resolves. An empty one takes no
            room and no gap.
          */}
          <div id={GRAPH_PANEL_ID} className="print:hidden empty:hidden">
            {graphOpen && (
              <GraphSection
                domain={engram.domain}
                permalink={engram.permalink}
              />
            )}
          </div>
          <AgentsEye
            domain={engram.domain}
            salience={engram.frontmatter.salience}
            content={engram.content}
            open={eyeOpen}
          />
        </div>
        {!fullWidth && (
          <aside className="flex flex-col divide-y divide-hair print:hidden [&>*]:py-4 [&>*:first-child]:pt-0">
            {inRail && <PageOutline headings={outline} />}
            {/*
              Keyed by the engram so a new page starts each panel fresh, and
              each key named for its panel: two siblings under one key make
              React keep the stale one beside the new one on every change.
            */}
            <DetailsPanel
              key={`details:${engram.domain}/${engram.permalink}`}
              frontmatter={engram.frontmatter}
              address={engram.url}
              domain={engram.domain}
              // The body decides which of the domain's files this engram
              // carries: the panel lists what the prose actually references.
              body={engram.content}
              canDelete={canWrite}
            />
            {history}
            <LinkedFrom
              key={`linked:${engram.domain}/${engram.permalink}`}
              domain={engram.domain}
              permalink={engram.permalink}
              inboundCount={engram.inboundCount}
            />
            {explore}
          </aside>
        )}
      </div>
      {retiring && (
        <RetireDialog
          opener={moreRef}
          engram={engram}
          backlinks={graph.data ? backlinks : graph.error}
          canDelete={!keepsManifest}
          onClose={() => {
            setRetiring(false);
          }}
        />
      )}
      {moving && (
        <MoveDialog
          opener={moreRef}
          engram={engram}
          domainsError={domains.data ? null : domains.error}
          domains={(domains.data?.domains ?? [])
            .filter(
              (entry) => !entry.writeBlocked || entry.name === engram.domain,
            )
            .map((entry) => entry.name)}
          reviewing={
            (domains.data?.domains ?? []).find(
              (entry) => entry.name === engram.domain,
            )?.review != null
          }
          onClose={() => {
            setMoving(false);
          }}
        />
      )}
      {viewingChange && (
        <ChangeDialog
          opener={chip}
          domain={engram.domain}
          path={changePath}
          onClose={() => {
            setViewingChange(false);
          }}
        />
      )}
      {sharingThis && (
        <ShareDialog
          opener={chip}
          domain={engram.domain}
          only={[changePath]}
          onClose={() => {
            setSharingThis(false);
          }}
        />
      )}
    </div>
  );
}

/**
 * One direction of the supersedes chain.
 *
 * Both halves of it, because either end may be the one that wrote the relation
 * down: this engram saying `- superseded_by [[beta]]`, or Beta saying
 * `- supersedes [[alpha]]` from its own side. Only the first is in this
 * engram's payload, so the second is read off the inbound edges of the graph,
 * where the direction is inverted: an inbound `supersedes` means the other
 * engram replaced this one, which is this engram's `superseded_by`.
 *
 * Both halves are labelled with the successor's title. The engine writes these
 * bullets by permalink - the stable identity, and the one spelling that cannot
 * be misread as a cross-domain prefix - so the outbound half takes its label
 * from the resolution rather than from the bracket text, which is where the
 * inbound half has always taken it from.
 *
 * An engram whose successor states it from both sides appears once, because
 * both halves key by the same address.
 */
function chain(
  engram: EngramDetail,
  resolve: WikilinkResolver,
  backlinks: Backlink[],
  relType: string,
  inboundRelType: string,
): LifecycleLink[] {
  const outbound: LifecycleLink[] = engram.relations
    .filter((relation) => relation.relType === relType)
    .map((relation) => {
      const resolution = resolve(innerOf(relation.target));
      return {
        // The bracket text only until the graph places it: a permalink is a
        // worse name than a title and a better one than nothing.
        label:
          resolution?.kind === "resolved"
            ? resolution.label
            : relation.target.target,
        href: resolution?.kind === "resolved" ? resolution.href : null,
        state: referenceState(resolution, relation.resolved),
      };
    });

  // An inbound edge exists because the index resolved it, and the node it came
  // from carries its own address, so there is nothing pending about it.
  const inbound: LifecycleLink[] = backlinks
    .filter((backlink) => backlink.relTypes.includes(inboundRelType))
    .map((backlink) => ({
      label: backlink.node.title,
      href: engramRoute(backlink.node.domain, backlink.node.permalink),
      state: "resolved" as const,
    }));

  // Keyed by address, which is what makes the two halves of one pair the same
  // entry. A pending end has no address yet, but neither does the inbound half
  // exist yet: both wait on the same graph request, so there is no window in
  // which one pair could key two ways.
  const merged = new Map<string, LifecycleLink>();
  for (const link of [...outbound, ...inbound]) {
    const key = link.href ?? link.label;
    if (!merged.has(key)) {
      merged.set(key, link);
    }
  }
  return [...merged.values()];
}

/**
 * The neighborhood, one hop out, drawn under the prose once the Explore row in
 * the details rail has opened it.
 *
 * Closed by default for two reasons that point the same way. The drawing is the
 * heaviest thing this page can load and it arrives only when the row opens it,
 * so a reader who came for the prose never pays for it; and the picture is a
 * detour from the engram, which is what this page is for. Opened, it costs
 * nothing on the wire either: it reads the same neighborhood under the same
 * cache key the page already read.
 *
 * A reader who does open it is a reader who reads this way, so the page
 * remembers: the default is closed, and the choice against it survives the
 * visit (the page holds that state, since the row and the panel are apart).
 */
function GraphSection({
  domain,
  permalink,
}: {
  domain: string;
  permalink: string;
}) {
  return (
    <section aria-labelledby="engram-graph">
      <div className="mb-2 flex flex-wrap items-baseline justify-between gap-3">
        <h2 id="engram-graph" className="text-section">
          Graph
        </h2>
        <Link
          to={graphRoute(domain, permalink)}
          {...PREFETCH.graph}
          className="text-sm text-accent-700 underline underline-offset-2 hover:no-underline dark:text-accent-300"
        >
          Open the full view
        </Link>
      </div>
      <NeighborhoodGraph
        anchor={{ domain, permalink }}
        depth={NEIGHBORHOOD_DEPTH}
        height="h-80"
      />
    </section>
  );
}

/** How long the status line stays after a change. A newer one resets it. */
export const RECENT_CHANGE_MS = 60_000;

/**
 * "Updated a moment ago by ada": the same shape as the draft line above it,
 * in the neutral chip colors rather than amber. Not a control, and no
 * accessible name a journey could depend on beyond the region's own.
 *
 * It never counts up to "two minutes ago": it is gone at the minute. Between
 * changes the region stays mounted, empty and visually hidden, so what a
 * screen reader hears is text arriving in a live region it already knows.
 */
function RecentChangeLine({ change }: { change: RecentChange | null }) {
  const shownKey = change ? changeKey(change) : null;
  /** The change whose minute is over, by its key: a newer one shows again. */
  const [expired, setExpired] = useState(() =>
    change && isOver(change) ? shownKey : null,
  );
  /*
   * A change the line has not shown before, which after a followed link can
   * be one whose minute is already over (the page stays mounted across
   * addresses, and so does this region, so a screen reader keeps hearing
   * the one it already knows). Settled during render, not in an effect, so
   * an old change never paints for a frame.
   */
  const [seen, setSeen] = useState(shownKey);
  if (shownKey !== seen) {
    setSeen(shownKey);
    setExpired(change && isOver(change) ? shownKey : null);
  }
  useEffect(() => {
    if (!change) return undefined;
    const over = changeKey(change);
    const timer = setTimeout(
      () => {
        setExpired(over);
      },
      Math.max(0, change.at + RECENT_CHANGE_MS - Date.now()),
    );
    return () => {
      clearTimeout(timer);
    };
  }, [change]);
  const text = change && shownKey !== expired ? recentChangeText(change) : "";
  // The line changes the height above the body when it comes and when it
  // goes; the reader's place holds either way.
  const line = useRef<HTMLParagraphElement>(null);
  useHoldPlace(() => line.current?.nextElementSibling ?? null, text);
  return (
    <p
      ref={line}
      role="status"
      aria-label="Recent change"
      aria-live="polite"
      title={
        text === "" || !change?.actor
          ? undefined
          : (actorLogin(change.actor) ?? change.actor)
      }
      className="rounded bg-slate-100 px-3 py-2 text-sm text-slate-700 empty:sr-only print:hidden dark:bg-slate-800 dark:text-slate-200"
    >
      {text}
    </p>
  );
}

/** Whether a change's minute on the line is already over. */
function isOver(change: RecentChange): boolean {
  return Date.now() - change.at >= RECENT_CHANGE_MS;
}

function changeKey(change: RecentChange): string {
  return `${change.kind}:${String(change.at)}:${change.actor ?? ""}`;
}

/** The line's words, the actor named the way the details panel names one. */
function recentChangeText(change: RecentChange): string {
  const verb =
    change.kind === "moved_here"
      ? "Moved here a moment ago"
      : "Updated a moment ago";
  return change.actor
    ? `${verb} by ${formatActor(change.actor, change.actorDisplay, change.actorAgent)}`
    : verb;
}
