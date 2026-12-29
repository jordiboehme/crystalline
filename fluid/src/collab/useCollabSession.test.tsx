/**
 * The session hook on its own: what it does with a socket that never opens,
 * with a room that syncs, with the control channel's verdicts about saving,
 * and with the presence of other people.
 *
 * The "server" is a second Y.Doc driven through real y-protocols calls, so
 * what is exercised is the actual wire behavior rather than a mirror of our
 * own encoder.
 */

import { act, renderHook } from "@testing-library/react";
import * as encoding from "lib0/encoding";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Awareness, encodeAwarenessUpdate } from "y-protocols/awareness";
import * as Y from "yjs";

import { ApiProblem } from "../api/client";
import type { EngramDetail } from "../api/engram";
import { fetchEngramDetail } from "../api/engram";
import { readDraft } from "../editor/drafts";
import type { CollabHello } from "./provider";
import {
  ANSWER_MS,
  ASK_ROUNDS,
  BACKOFF_BASE_MS,
  CONNECT_TIMEOUT_MS,
  MESSAGE_AWARENESS,
  MESSAGE_CONTROL,
  OFFLINE_ANSWER_MS,
  TEXT_NAME,
  reflectionCollabUrl,
  reflectionRoomKey,
} from "./provider";
import {
  FakeSocket,
  answerStep1,
  applyClientFrames,
  concat,
  controlFrame,
  fakeSocketFactory,
  helloFrame,
  sentControls,
  serverStep1,
} from "./testSupport";
import type { CollabSession } from "./useCollabSession";
import {
  MERGE_NOTICE_MS,
  fileSpace,
  useCollabSession,
} from "./useCollabSession";

// The detail read is the one request this hook makes: what a tab that joined
// DURING a conflict re-derives the missing conflict body from.
vi.mock("../api/engram", () => ({ fetchEngramDetail: vi.fn() }));
const detailMock = vi.mocked(fetchEngramDetail);

/** The engram read the derivation goes through, holding `content`. */
function detailOf(content: string): EngramDetail {
  return {
    domain: "eng",
    permalink: "alpha",
    title: "A",
    url: "crystalline://eng/alpha",
    webUrl: null,
    path: "alpha.md",
    content,
    checksum: "c1",
    frontmatter: {
      type: null,
      status: null,
      description: null,
      tags: [],
      salience: null,
      recordedAt: null,
      validFrom: null,
      validTo: null,
      staleAfter: null,
      verified: [],
      generatedBy: null,
      generatedModel: null,
    },
    observations: [],
    relations: [],
    links: [],
    inboundCount: 0,
    inboundRefs: [],
    similar: [],
    guidance: null,
    draft: false,
    draftOwner: null,
    localChange: null,
  };
}

const SESSION_TEXT = "---\ntitle: A\n---\n\nbody\n";

/** The mounted hook, so the assertions can read what it last returned. */
let mounted: { result: { current: CollabSession } } | null = null;

function mount(enabled = true, overlay?: string) {
  mounted = renderHook(() =>
    useCollabSession({
      domain: "eng",
      permalink: "alpha",
      account: "ada",
      displayName: "Ada Lovelace",
      enabled,
      overlay,
      socketFactory: fakeSocketFactory,
    }),
  );
}

function session(): CollabSession {
  if (!mounted) {
    throw new Error("the hook has not rendered");
  }
  return mounted.result.current;
}

function socketAt(index: number): FakeSocket {
  const socket = FakeSocket.instances[index];
  if (!socket) {
    throw new Error(`the hook opened no socket at index ${index}`);
  }
  return socket;
}

/** Mount the hook and take the room all the way to synced. */
function joinRoom(hello: Partial<CollabHello> = {}) {
  mount();
  const socket = socketAt(0);
  const server = new Y.Doc();
  server.getText(TEXT_NAME).insert(0, SESSION_TEXT);
  act(() => {
    socket.open();
    // The greeting as a room sends it: hello, then the room's SyncStep1,
    // whose answer makes the connection live.
    socket.receive(concat(helloFrame("e1", hello), serverStep1(server)));
  });
  act(() => {
    answerStep1(socket, server);
  });
  return { socket, server };
}

/** An awareness frame from somebody else in the room. */
function presenceFrame(name: string): Uint8Array {
  return awarenessFrame({
    name,
    color: "#f59e0b",
    colorLight: "#f59e0b33",
  });
}

/**
 * The awareness frame the SERVER publishes for an agent working in this
 * document: a name, the agent flag, and deliberately no color of its own.
 */
function agentFrame(label: string): Uint8Array {
  return awarenessFrame({ name: label, agent: true });
}

/** One awareness state, framed the way the wire carries it. */
function awarenessFrame(user: Record<string, unknown>): Uint8Array {
  const otherDoc = new Y.Doc();
  const other = new Awareness(otherDoc);
  other.setLocalStateField("user", user);
  const encoder = encoding.createEncoder();
  encoding.writeVarUint(encoder, MESSAGE_AWARENESS);
  encoding.writeVarUint8Array(
    encoder,
    encodeAwarenessUpdate(other, [otherDoc.clientID]),
  );
  return encoding.toUint8Array(encoder);
}

beforeEach(() => {
  FakeSocket.instances = [];
  mounted = null;
  localStorage.clear();
  detailMock.mockReset();
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("fileSpace", () => {
  it("re-separates LF session text into the file's own endings", () => {
    expect(fileSpace("a\nb\n", "\r\n")).toBe("a\r\nb\r\n");
    expect(fileSpace("a\nb\n", "\n")).toBe("a\nb\n");
  });
});

describe("useCollabSession", () => {
  // The room a grantee opens is the room over the OWNER's draft, and the only
  // place that is said is the socket's own URL: a session opened without it
  // would be a room over this account's own document under a header naming
  // somebody else's.
  it("opens the owner's document when a granted draft is named", () => {
    mount(true, "alice");
    expect(socketAt(0).url).toBe("/api/v1/collab/eng/alpha?overlay=alice");
  });

  it("opens this account's own document when no owner is named", () => {
    mount();
    expect(socketAt(0).url).toBe("/api/v1/collab/eng/alpha");
  });

  it("falls back to solo when the first connect never lands", () => {
    mount();
    expect(session().mode).toBe("connecting");
    act(() => {
      vi.advanceTimersByTime(CONNECT_TIMEOUT_MS + 100);
    });
    expect(session().mode).toBe("solo");
    expect(session().ytext).toBeNull();
  });

  it("keeps the close code of a permanent close, so the editor can say why it edits alone", () => {
    mount();
    expect(session().closeCode).toBeNull();
    act(() => {
      socketAt(0).dropWith(4403);
    });
    expect(session().status).toBe("failed");
    expect(session().mode).toBe("solo");
    expect(session().closeCode).toBe(4403);
  });

  it("opens no socket at all when it is not enabled", () => {
    mount(false);
    expect(session().mode).toBe("solo");
    expect(FakeSocket.instances).toHaveLength(0);
  });

  it("goes collab once the room syncs, carrying the hello's terms", () => {
    joinRoom({ separator: "\r\n" });
    expect(session().mode).toBe("collab");
    expect(session().ytext?.toJSON()).toBe(SESSION_TEXT);
    expect(session().separator).toBe("\r\n");
    expect(session().epoch).toBe("e1");
    expect(session().permalink).toBe("alpha");
  });

  it("tracks the save lifecycle and asks the server to flush", () => {
    const { socket } = joinRoom();
    expect(session().saveState).toBe("ok");

    act(() => {
      session().ytext?.insert(0, "x");
    });
    expect(session().saveState).toBe("pending");

    act(() => {
      socket.receive(
        controlFrame({ kind: "saved", checksum: "c2", permalink: "alpha" }),
      );
    });
    expect(session().saveState).toBe("ok");
    expect(session().saveDetail).toBeNull();

    act(() => {
      socket.receive(controlFrame({ kind: "save-failed", detail: "why" }));
    });
    expect(session().saveState).toBe("failed");
    expect(session().saveDetail).toBe("why");

    act(() => {
      session().flush();
    });
    expect(sentControls(socket)).toContainEqual({ kind: "flush" });
  });

  it("is live once the room's sync is answered", () => {
    joinRoom();
    expect(session().live).toBe(true);
  });

  it("refuses to flush or resolve before the connection is live, and sends nothing", () => {
    mount();
    const socket = socketAt(0);
    act(() => {
      socket.open();
      socket.receive(helloFrame("e1"));
    });
    // Accepted, but the room's sync is not answered yet.
    expect(session().live).toBe(false);
    let flushed = true;
    act(() => {
      flushed = session().flush();
      session().resolve("theirs");
    });
    expect(flushed).toBe(false);
    expect(sentControls(socket)).toEqual([]);
  });

  it("follows a rename receipt to the engram's new permalink", () => {
    const { socket } = joinRoom();
    act(() => {
      socket.receive(
        controlFrame({
          kind: "saved",
          checksum: "c2",
          permalink: "sharper-alpha",
        }),
      );
    });
    expect(session().permalink).toBe("sharper-alpha");
  });

  it("lists who is in the room, the local user included", () => {
    const { socket } = joinRoom();
    act(() => {
      socket.receive(presenceFrame("Grace"));
    });
    const participants = session().participants;
    const grace = participants.find((one) => one.name === "Grace");
    const me = participants.find((one) => one.name === "Ada Lovelace");
    expect(grace).toBeDefined();
    expect(grace?.color).toMatch(/^#[0-9a-f]{6}$/);
    expect(grace?.self).toBe(false);
    expect(me?.self).toBe(true);
  });

  it("tells an agent peer apart from a person, and colors it anyway", () => {
    const { socket } = joinRoom();
    act(() => {
      socket.receive(presenceFrame("Grace"));
      socket.receive(agentFrame("ada (agent: claude-code/2.0)"));
    });
    const participants = session().participants;
    const agent = participants.find((one) => one.agent);
    expect(agent?.name).toBe("ada (agent: claude-code/2.0)");
    // No color on the wire: the room's own palette, keyed by the label, is
    // what gives an agent a chip like everybody else's.
    expect(agent?.color).toMatch(/^#[0-9a-f]{6}$/);
    expect(agent?.self).toBe(false);
    expect(participants.find((one) => one.name === "Grace")?.agent).toBe(false);
  });

  it("carries a conflict and an accepted deletion", () => {
    const { socket } = joinRoom();
    act(() => {
      socket.receive(
        controlFrame({
          kind: "conflict",
          conflict_kind: "edit",
          theirs: "their text",
          detail: "an agent rewrote this engram",
        }),
      );
    });
    expect(session().conflict).toEqual({
      kind: "edit",
      theirs: "their text",
      detail: "an agent rewrote this engram",
    });
    expect(session().saveState).toBe("conflict");
    expect(session().closed).toBe(false);

    act(() => {
      socket.receive(controlFrame({ kind: "closed", reason: "deleted" }));
    });
    expect(session().closed).toBe(true);
  });

  it("raises a merge notice that clears itself", () => {
    const { socket } = joinRoom();
    expect(session().mergeNotice).toBe(false);
    act(() => {
      socket.receive(controlFrame({ kind: "merged" }));
    });
    expect(session().mergeNotice).toBe(true);
    act(() => {
      vi.advanceTimersByTime(MERGE_NOTICE_MS + 100);
    });
    expect(session().mergeNotice).toBe(false);
  });

  it("re-derives the conflict for a tab that joined while one stood", async () => {
    // The Conflict broadcast predates this subscription: all the greeting
    // carries is that saving is suspended, so the body has to be found again
    // or the room's banner would open onto nothing.
    detailMock.mockResolvedValue(detailOf("THEIR text"));
    joinRoom({ save_state: "conflict" });
    expect(session().saveState).toBe("conflict");
    await act(async () => {
      await Promise.resolve();
    });
    expect(detailMock).toHaveBeenCalledWith("eng", "alpha", false);
    expect(session().conflict?.kind).toBe("edit");
    expect(session().conflict?.theirs).toBe("THEIR text");
    expect(session().conflict?.detail).toMatch(/changed outside the session/);
  });

  it("reads a joiner's conflict as a deletion when the engram is gone", async () => {
    detailMock.mockRejectedValue(new ApiProblem(404, "not found", "gone"));
    joinRoom({ save_state: "conflict" });
    await act(async () => {
      await Promise.resolve();
    });
    expect(session().conflict?.kind).toBe("deleted");
    expect(session().conflict?.theirs).toBeNull();
  });

  it.each([
    new ApiProblem(500, "boom", "the disk went"),
    new ApiProblem(404, "not found", "from a proxy", {}, false),
  ])("says their text is unknown when the read fails: $detail", async (why) => {
    detailMock.mockRejectedValue(why);
    joinRoom({ save_state: "conflict" });
    await act(async () => {
      await Promise.resolve();
    });
    // Not a deletion: nothing was learned, so nothing is claimed. Both
    // resolutions stay available and the session text is still the session's.
    expect(session().conflict?.kind).toBe("edit");
    expect(session().conflict?.theirs).toBeNull();
  });

  it("greets a joiner into a save-blocked room with the server's own words", async () => {
    // The SaveFailed broadcast went out before this socket was subscribed and
    // the session never repeats a refusal it has announced, so the greeting is
    // the only place this tab can learn the room cannot save. Read as "Saved",
    // it would sit over an engram nothing has written since.
    joinRoom({ save_state: "failed", detail: "the file is read only" });
    expect(session().saveState).toBe("failed");
    expect(session().saveDetail).toBe("the file is read only");
    // And it is a refusal, not a conflict: nothing is fetched to resolve.
    await act(async () => {
      await Promise.resolve();
    });
    expect(detailMock).not.toHaveBeenCalled();
    expect(session().conflict).toBeNull();
  });

  it("re-derives nothing for a room that greeted it in good order", async () => {
    joinRoom();
    await act(async () => {
      await Promise.resolve();
    });
    expect(detailMock).not.toHaveBeenCalled();
    expect(session().conflict).toBeNull();
  });

  it("clears the conflict when the save the resolution re-armed lands", () => {
    // "Mine" is announced by its receipt: the server re-arms the flush and
    // the Saved control is the only word the room gets that it is over.
    const { socket } = joinRoom();
    act(() => {
      socket.receive(
        controlFrame({
          kind: "conflict",
          conflict_kind: "edit",
          theirs: "their text",
          detail: "an agent rewrote this engram",
        }),
      );
    });
    expect(session().conflict).not.toBeNull();
    act(() => {
      session().resolve("mine");
      socket.receive(
        controlFrame({ kind: "saved", checksum: "c2", permalink: "alpha" }),
      );
    });
    expect(session().conflict).toBeNull();
    expect(session().saveState).toBe("ok");
    expect(session().saveDetail).toBeNull();
  });

  it("clears the conflict when the room converges on their version", () => {
    // "Theirs" sends no Saved at all: the document converges and the room is
    // told it merged. Without this the banner would stand forever.
    const { socket } = joinRoom();
    act(() => {
      socket.receive(
        controlFrame({
          kind: "conflict",
          conflict_kind: "edit",
          theirs: "their text",
          detail: "an agent rewrote this engram",
        }),
      );
      session().resolve("theirs");
    });
    act(() => {
      socket.receive(controlFrame({ kind: "merged" }));
    });
    expect(session().conflict).toBeNull();
    expect(session().saveState).toBe("ok");
  });

  /** One key in the shared text, as the editor's binding writes it. */
  function typeKey(): void {
    act(() => {
      session().ytext?.insert(0, "x");
    });
  }

  const REFUSED = controlFrame({
    kind: "save-failed",
    detail: "the file is read only",
  });
  const CONFLICT = controlFrame({
    kind: "conflict",
    conflict_kind: "edit",
    theirs: "their text",
    detail: "an agent rewrote this engram",
  });
  const SAVED = controlFrame({
    kind: "saved",
    checksum: "c2",
    permalink: "alpha",
  });

  it("goes on saying that a save was refused while somebody types, until one lands", () => {
    // The server says a refusal once and does not repeat the same one.
    const { socket } = joinRoom();
    typeKey();
    act(() => {
      socket.receive(REFUSED);
    });
    typeKey();
    typeKey();
    expect(session().saveState).toBe("failed");
    expect(session().saveDetail).toBe("the file is read only");
    act(() => {
      socket.receive(SAVED);
    });
    expect(session().saveState).toBe("ok");
    expect(session().saveDetail).toBeNull();
    typeKey();
    expect(session().saveState).toBe("pending");
  });

  it("goes on saying that a conflict holds the saves while somebody types", () => {
    const { socket } = joinRoom();
    act(() => {
      socket.receive(CONFLICT);
    });
    typeKey();
    expect(session().saveState).toBe("conflict");
    expect(session().saveDetail).toBe("an agent rewrote this engram");
    act(() => {
      socket.receive(SAVED);
    });
    expect(session().saveState).toBe("ok");
    expect(session().conflict).toBeNull();
  });

  it("asks for the receipt when their version ends a conflict somebody typed into", () => {
    const { socket } = joinRoom();
    act(() => {
      socket.receive(CONFLICT);
    });
    typeKey();
    act(() => {
      socket.receive(controlFrame({ kind: "merged" }));
    });
    // Whether the last keys went with the conflict only the server knows.
    expect(session().conflict).toBeNull();
    expect(session().saveState).toBe("pending");
    expect(sentControls(socket)).toEqual([{ kind: "flush" }]);
    act(() => {
      socket.receive(SAVED);
    });
    expect(session().saveState).toBe("ok");
  });

  it("names the newest reason when a later save is refused for another one", () => {
    const { socket } = joinRoom();
    typeKey();
    act(() => {
      socket.receive(REFUSED);
    });
    typeKey();
    act(() => {
      socket.receive(
        controlFrame({ kind: "save-failed", detail: "the disk is full" }),
      );
    });
    expect(session().saveState).toBe("failed");
    expect(session().saveDetail).toBe("the disk is full");
  });

  it("takes the conflict away when the save after 'mine' is refused", () => {
    // The server saves nothing while an edit conflict stands, so a refused
    // save says that somebody resolved it.
    const { socket } = joinRoom();
    act(() => {
      socket.receive(CONFLICT);
      session().resolve("mine");
      socket.receive(REFUSED);
    });
    expect(session().conflict).toBeNull();
    expect(session().saveState).toBe("failed");
    expect(session().saveDetail).toBe("the file is read only");
  });

  it("keeps the question about a deleted engram when it could not be restored", () => {
    const { socket } = joinRoom();
    act(() => {
      socket.receive(
        controlFrame({
          kind: "conflict",
          conflict_kind: "deleted",
          theirs: null,
          detail: "gone",
        }),
      );
      session().resolve("mine");
      socket.receive(REFUSED);
    });
    expect(session().conflict?.kind).toBe("deleted");
    expect(session().saveState).toBe("failed");
  });

  it("learns the deletion, and the reason, when a restore is refused", async () => {
    // This tab joined during the deletion and read a text, so it took the
    // conflict for an edit. The server repeats the question, then refuses.
    detailMock.mockResolvedValue(detailOf("THEIR text"));
    const { socket } = joinRoom({ save_state: "conflict" });
    await act(async () => {
      await Promise.resolve();
    });
    expect(session().conflict?.kind).toBe("edit");
    act(() => {
      socket.receive(
        controlFrame({
          kind: "conflict",
          conflict_kind: "deleted",
          theirs: null,
          detail: "gone",
        }),
      );
      socket.receive(REFUSED);
    });
    expect(session().conflict?.kind).toBe("deleted");
    expect(session().saveState).toBe("failed");
    expect(session().saveDetail).toBe("the file is read only");
  });

  it("keeps a conflict it could only guess at when a save is refused", async () => {
    // The read failed, so this may be a deletion whose restore was refused:
    // the server still waits for a choice then.
    detailMock.mockRejectedValue(new Error("no answer"));
    const { socket } = joinRoom({ save_state: "conflict" });
    await act(async () => {
      await Promise.resolve();
    });
    expect(session().conflict?.theirs).toBeNull();
    act(() => {
      socket.receive(REFUSED);
    });
    expect(session().conflict).not.toBeNull();
  });

  it("raises a joiner's conflict although somebody types before the text is read", async () => {
    let land: (detail: EngramDetail) => void = () => undefined;
    detailMock.mockReturnValue(
      new Promise<EngramDetail>((resolve) => {
        land = resolve;
      }),
    );
    joinRoom({ save_state: "conflict" });
    typeKey();
    expect(session().saveState).toBe("conflict");
    await act(async () => {
      land(detailOf("THEIR text"));
      await Promise.resolve();
    });
    expect(session().conflict?.theirs).toBe("THEIR text");
    expect(session().saveState).toBe("conflict");
  });

  it("a merged control in a healthy room leaves the save state alone", () => {
    const { socket } = joinRoom();
    act(() => {
      session().ytext?.insert(0, "x");
    });
    expect(session().saveState).toBe("pending");
    act(() => {
      socket.receive(controlFrame({ kind: "merged" }));
    });
    // Only a conflict-suspended room heals on a merge; a room that is merely
    // mid-save must not be told it is saved.
    expect(session().saveState).toBe("pending");
  });

  it("a derivation that settles after the room healed writes nothing", async () => {
    // The race the guard exists for: another participant resolves between the
    // greeting and this tab's read landing, and a late answer would otherwise
    // plant a conflict on a room that has none.
    let land: (detail: EngramDetail) => void = () => undefined;
    detailMock.mockReturnValue(
      new Promise<EngramDetail>((resolve) => {
        land = resolve;
      }),
    );
    const { socket } = joinRoom({ save_state: "conflict" });
    expect(session().saveState).toBe("conflict");
    act(() => {
      socket.receive(
        controlFrame({ kind: "saved", checksum: "c2", permalink: "alpha" }),
      );
    });
    expect(session().saveState).toBe("ok");
    await act(async () => {
      land(detailOf("THEIR text"));
      await Promise.resolve();
    });
    expect(session().conflict).toBeNull();
    expect(session().saveState).toBe("ok");
  });

  it("prefers the broadcast conflict over a re-derived one", async () => {
    detailMock.mockResolvedValue(detailOf("THEIR text"));
    const { socket } = joinRoom({ save_state: "conflict" });
    act(() => {
      socket.receive(
        controlFrame({
          kind: "conflict",
          conflict_kind: "edit",
          theirs: "the broadcast text",
          detail: "an agent rewrote this engram",
        }),
      );
    });
    await act(async () => {
      await Promise.resolve();
    });
    // The server's own account of the conflict wins; the re-derivation is
    // only there for the tab that never saw it.
    expect(session().conflict).toEqual({
      kind: "edit",
      theirs: "the broadcast text",
      detail: "an agent rewrote this engram",
    });
  });

  it("asks the server to resolve a conflict the way the room chose", () => {
    const { socket } = joinRoom();
    act(() => {
      session().resolve("theirs");
    });
    expect(sentControls(socket)).toContainEqual({
      kind: "resolve",
      choice: "theirs",
    });
  });
});

describe("useCollabSession reconnecting", () => {
  it("says reconnecting when an edit gets no answer and no close comes", () => {
    joinRoom();
    act(() => {
      session().ytext?.insert(0, "x");
    });
    act(() => {
      vi.advanceTimersByTime(2 * ANSWER_MS);
    });
    expect(session().status).toBe("reconnecting");
    expect(session().live).toBe(false);
    // The text is still owed, and the editor keeps its room.
    expect(session().saveState).toBe("pending");
    expect(session().mode).toBe("collab");
  });

  it("goes from offline back to saved, with the text delivered once", () => {
    const { server } = joinRoom();
    act(() => {
      window.dispatchEvent(new Event("offline"));
      vi.advanceTimersByTime(OFFLINE_ANSWER_MS);
    });
    expect(session().status).toBe("reconnecting");
    act(() => {
      session().ytext?.insert(0, "offline ");
      window.dispatchEvent(new Event("online"));
    });
    const retry = socketAt(1);
    act(() => {
      retry.open();
      retry.receive(concat(helloFrame("e1"), serverStep1(server)));
      applyClientFrames(retry, server);
    });
    expect(server.getText(TEXT_NAME).toJSON()).toBe(`offline ${SESSION_TEXT}`);
    expect(session().live).toBe(true);
    expect(session().saveState).toBe("pending");
    act(() => {
      retry.receive(
        controlFrame({ kind: "saved", checksum: "c2", permalink: "alpha" }),
      );
    });
    expect(session().status).toBe("connected");
    expect(session().saveState).toBe("ok");
  });

  /** A second connection to the same room, greeted and answered. */
  function reconnect(socket: FakeSocket, server: Y.Doc): FakeSocket {
    act(() => {
      socket.dropWith(1006);
      vi.advanceTimersByTime(BACKOFF_BASE_MS);
    });
    const retry = socketAt(FakeSocket.instances.length - 1);
    act(() => {
      retry.open();
      retry.receive(concat(helloFrame("e1"), serverStep1(server)));
      applyClientFrames(retry, server);
      answerStep1(retry, server);
    });
    return retry;
  }

  it("asks for the receipt that was lost with the connection, once", () => {
    const { socket, server } = joinRoom();
    act(() => {
      session().ytext?.insert(0, "x");
    });
    expect(sentControls(socket)).toEqual([]);
    const retry = reconnect(socket, server);
    expect(sentControls(retry)).toEqual([{ kind: "flush" }]);
    // The text went ahead of the question.
    const last = retry.sent.at(-1);
    expect(last?.[0]).toBe(MESSAGE_CONTROL);
    expect(session().saveState).toBe("pending");
    act(() => {
      retry.receive(
        controlFrame({ kind: "saved", checksum: "c2", permalink: "alpha" }),
      );
    });
    expect(session().saveState).toBe("ok");
  });

  it("does not ask again when a server from before the receipt says nothing", () => {
    const { socket, server } = joinRoom();
    act(() => {
      session().ytext?.insert(0, "x");
    });
    const retry = reconnect(socket, server);
    act(() => {
      for (let round = 0; round < ASK_ROUNDS; round += 1) {
        vi.advanceTimersByTime(ANSWER_MS);
        answerStep1(retry, server);
      }
      vi.advanceTimersByTime(60_000);
    });
    expect(sentControls(retry)).toEqual([{ kind: "flush" }]);
    expect(session().saveState).toBe("pending");
    expect(session().status).toBe("connected");
  });

  it("asks for no receipt when nothing waits for one", () => {
    const { socket, server } = joinRoom();
    expect(sentControls(socket)).toEqual([]);
    const retry = reconnect(socket, server);
    expect(sentControls(retry)).toEqual([]);
  });

  it("says so when the next connection dies with the text still owed", () => {
    const { socket, server } = joinRoom();
    act(() => {
      session().ytext?.insert(0, "x");
    });
    reconnect(socket, server);
    expect(session().status).toBe("connected");
    act(() => {
      vi.advanceTimersByTime(2 * ANSWER_MS);
    });
    expect(session().status).toBe("reconnecting");
  });

  it("resyncs on the same epoch, keeping the buffer and delivering what was typed offline", () => {
    const { socket, server } = joinRoom();
    const ytext = session().ytext;
    expect(session().status).toBe("connected");

    act(() => {
      socket.dropWith(1006);
    });
    expect(session().status).toBe("reconnecting");
    // The author goes on typing into a document nobody else can see yet.
    act(() => {
      session().ytext?.insert(0, "offline ");
    });
    expect(session().mode).toBe("collab");

    act(() => {
      vi.advanceTimersByTime(BACKOFF_BASE_MS);
    });
    const retry = socketAt(1);
    act(() => {
      retry.open();
    });
    // Mute until the greeting: a reconnect that spoke y-sync first would
    // pour this doc's history into whatever session answered.
    expect(retry.sent).toHaveLength(0);
    expect(session().status).toBe("connected");

    act(() => {
      retry.receive(concat(helloFrame("e1"), serverStep1(server)));
    });
    act(() => {
      applyClientFrames(retry, server);
    });
    // The same session, so the same document: no rebuild, and the offline
    // edit rode out on the answer to the server's own SyncStep1.
    expect(server.getText(TEXT_NAME).toJSON()).toContain("offline ");
    expect(session().mode).toBe("collab");
    expect(session().ytext).toBe(ytext);
    expect(session().epoch).toBe("e1");
  });

  it("keeps a joined room editable through a long outage instead of forking to solo", () => {
    // Ambiguity 8, pinned: a mid-session drop never opens a second history
    // beside the room's. The author keeps typing; the status line says why.
    const { socket } = joinRoom();
    const ytext = session().ytext;
    act(() => {
      socket.dropWith(1006);
    });
    act(() => {
      vi.advanceTimersByTime(120_000);
    });
    expect(session().mode).toBe("collab");
    expect(session().ytext).toBe(ytext);
    expect(session().status).toBe("reconnecting");
  });

  it("rebuilds around a new epoch, keeping the pre-gap text as a draft first", () => {
    const { socket } = joinRoom({ separator: "\r\n" });
    act(() => {
      session().ytext?.insert(0, "mine\n");
    });
    const before = session().ytext;
    act(() => {
      socket.dropWith(1006);
    });
    act(() => {
      vi.advanceTimersByTime(BACKOFF_BASE_MS);
    });

    // The daemon restarted: a fresh session, seeded from the file.
    const fresh = new Y.Doc();
    fresh.getText(TEXT_NAME).insert(0, "fresh from the file\n");
    const retry = socketAt(1);
    act(() => {
      retry.open();
      retry.receive(concat(helloFrame("e2"), serverStep1(fresh)));
    });

    // The rebuild is a first connect of its own: the old close code no
    // longer says anything about it.
    expect(session().closeCode).toBeNull();
    // The draft is written BEFORE anything is rebuilt: it is the only copy
    // of the pre-gap text, in the file's own line endings.
    const draft = readDraft("ada", "eng", "alpha");
    expect(draft?.content).toBe(fileSpace(`mine\n${SESSION_TEXT}`, "\r\n"));
    expect(draft?.baseChecksum).toBe("c1");
    expect(session().mode).not.toBe("collab");

    const rebuilt = socketAt(2);
    act(() => {
      rebuilt.open();
      rebuilt.receive(helloFrame("e2", { separator: "\r\n" }));
    });
    act(() => {
      answerStep1(rebuilt, fresh);
    });
    expect(session().epoch).toBe("e2");
    expect(session().mode).toBe("collab");
    expect(session().ytext).not.toBe(before);
    expect(session().ytext?.toJSON()).toBe("fresh from the file\n");
  });

  it("leaves the old session's conflict behind when a new epoch rebuilds the room", () => {
    // A room in conflict that hits a daemon restart: the rebuilt generation is
    // a different server session, and the banner the old one raised would
    // otherwise stand over it with buttons that resolve a room that is gone.
    const { socket } = joinRoom();
    act(() => {
      socket.receive(
        controlFrame({
          kind: "conflict",
          conflict_kind: "edit",
          theirs: "their text",
          detail: "an agent rewrote this engram",
        }),
      );
    });
    expect(session().saveState).toBe("conflict");
    expect(session().conflict).not.toBeNull();

    act(() => {
      socket.dropWith(1006);
    });
    act(() => {
      vi.advanceTimersByTime(BACKOFF_BASE_MS);
    });
    const fresh = new Y.Doc();
    fresh.getText(TEXT_NAME).insert(0, SESSION_TEXT);
    const retry = socketAt(1);
    act(() => {
      retry.open();
      retry.receive(concat(helloFrame("e2"), serverStep1(fresh)));
    });
    // Cleared by the rebuild itself, before any greeting could have healed it:
    // between the gap and the new hello there is no room whose verdict this
    // could be.
    expect(session().conflict).toBeNull();
    expect(session().saveState).toBe("ok");
    expect(session().saveDetail).toBeNull();

    // And the rebuilt room's own greeting is what stands from there on.
    const rebuilt = socketAt(2);
    act(() => {
      rebuilt.open();
      rebuilt.receive(
        helloFrame("e2", { save_state: "failed", detail: "the disk is full" }),
      );
    });
    act(() => {
      answerStep1(rebuilt, fresh);
    });
    expect(session().mode).toBe("collab");
    expect(session().conflict).toBeNull();
    expect(session().saveState).toBe("failed");
    expect(session().saveDetail).toBe("the disk is full");
  });

  it("never calls this tab's unsaved edits saved on a resync greeting", () => {
    // save_state "ok" means the SERVER has nothing standing against saving,
    // not that this tab's text is on disk: the edits made while the socket was
    // down are still owed, and the unload prompt keys on that.
    const { socket, server } = joinRoom();
    act(() => {
      session().ytext?.insert(0, "offline ");
    });
    expect(session().saveState).toBe("pending");
    act(() => {
      socket.dropWith(1006);
    });
    act(() => {
      vi.advanceTimersByTime(BACKOFF_BASE_MS);
    });
    const retry = socketAt(1);
    act(() => {
      retry.open();
      retry.receive(concat(helloFrame("e1"), serverStep1(server)));
    });
    expect(session().saveState).toBe("pending");
  });

  /** Drops the connection after `before`, types if asked, and is greeted
   *  again by the same room. */
  function comeBack(
    before: Uint8Array,
    hello: Partial<CollabHello>,
    typed = "",
  ): FakeSocket {
    const { socket, server } = joinRoom();
    act(() => {
      session().ytext?.insert(0, "x");
      socket.receive(before);
      socket.dropWith(1006);
    });
    act(() => {
      if (typed !== "") session().ytext?.insert(0, typed);
      vi.advanceTimersByTime(BACKOFF_BASE_MS);
    });
    const retry = socketAt(1);
    act(() => {
      retry.open();
      retry.receive(concat(helloFrame("e1", hello), serverStep1(server)));
      applyClientFrames(retry, server);
      answerStep1(retry, server);
    });
    return retry;
  }
  const refused = controlFrame({ kind: "save-failed", detail: "read only" });

  it("asks for the receipt after a refusal, for a key that was still on its way", () => {
    // The key was typed before the refusal, but the refused save may not
    // have had it, and the connection died with it.
    const retry = comeBack(refused, {});
    expect(session().saveState).toBe("pending");
    expect(sentControls(retry)).toEqual([{ kind: "flush" }]);
  });

  it("goes on saying that saves are refused when the room greets with it", () => {
    comeBack(
      refused,
      { save_state: "failed", detail: "read only" },
      "offline ",
    );
    expect(session().saveState).toBe("failed");
    expect(session().saveDetail).toBe("read only");
  });

  it("drops a conflict that ended while the connection was away", () => {
    // A room that greets with a refused save has no conflict any more.
    comeBack(
      controlFrame({
        kind: "conflict",
        conflict_kind: "edit",
        theirs: "their text",
        detail: "an agent rewrote this engram",
      }),
      { save_state: "failed", detail: "read only" },
    );
    expect(session().conflict).toBeNull();
    expect(session().saveState).toBe("failed");
  });

  it.each([
    controlFrame({ kind: "save-failed", detail: "the file is read only" }),
    controlFrame({
      kind: "conflict",
      conflict_kind: "edit",
      theirs: "their text",
      detail: "an agent rewrote this engram",
    }),
  ])(
    "does not call offline text saved when the room is healthy again (%#)",
    (verdict) => {
      const { socket, server } = joinRoom();
      act(() => {
        socket.receive(verdict);
        socket.dropWith(1006);
      });
      act(() => {
        session().ytext?.insert(0, "offline ");
        vi.advanceTimersByTime(BACKOFF_BASE_MS);
      });
      const retry = socketAt(1);
      act(() => {
        retry.open();
        retry.receive(concat(helloFrame("e1"), serverStep1(server)));
        applyClientFrames(retry, server);
        answerStep1(retry, server);
      });
      expect(session().conflict).toBeNull();
      expect(session().saveDetail).toBeNull();
      expect(session().saveState).toBe("pending");
      expect(sentControls(retry)).toEqual([{ kind: "flush" }]);
    },
  );

  it("falls back to solo when sockets keep opening and dropping without a greeting", () => {
    // The first skeleton wedge: an open socket sets `everConnected`, so a
    // per-attempt deadline never fires again and the author would hold a
    // connecting skeleton forever with no escape but a reload.
    mount();
    const first = socketAt(0);
    act(() => {
      first.open();
      first.dropWith(1006);
    });
    expect(session().mode).toBe("connecting");
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    const second = socketAt(1);
    act(() => {
      second.open();
      second.dropWith(1006);
    });
    act(() => {
      vi.advanceTimersByTime(CONNECT_TIMEOUT_MS);
    });
    expect(session().mode).toBe("solo");
    expect(session().ytext).toBeNull();
    // "failed" rather than a lingering "connecting" is what the surface's
    // quiet solo notice keys on: an attempt that is over, not one running.
    expect(session().status).toBe("failed");
  });

  it("falls back to solo when the session rebuilt around a new epoch never lands", () => {
    // The second skeleton wedge: after a gap the mode would have stayed
    // "collab" with no document to bind, which renders as a permanent
    // skeleton. The rebuild is bounded like any first connect.
    const { socket } = joinRoom();
    act(() => {
      socket.dropWith(1006);
    });
    act(() => {
      vi.advanceTimersByTime(BACKOFF_BASE_MS);
    });
    const retry = socketAt(1);
    act(() => {
      retry.open();
      retry.receive(helloFrame("e2"));
    });
    expect(session().mode).not.toBe("collab");
    // The rebuilt provider never gets a socket up.
    act(() => {
      vi.advanceTimersByTime(CONNECT_TIMEOUT_MS + 100);
    });
    expect(session().mode).toBe("solo");
    expect(session().ytext).toBeNull();
    expect(session().status).toBe("failed");
  });
});

describe("a room over a reflection", () => {
  function mountRoom(readCurrent: () => Promise<string>) {
    mounted = renderHook(() =>
      useCollabSession({
        domain: "eng",
        permalink: reflectionRoomKey("guides/a.md"),
        account: "ada",
        displayName: "Ada Lovelace",
        enabled: true,
        room: { url: reflectionCollabUrl("eng", "guides/a.md"), readCurrent },
        socketFactory: fakeSocketFactory,
      }),
    );
  }

  function joinReflection(
    readCurrent: () => Promise<string>,
    hello: Partial<CollabHello> = {},
  ) {
    mountRoom(readCurrent);
    const socket = socketAt(0);
    const server = new Y.Doc();
    server.getText(TEXT_NAME).insert(0, SESSION_TEXT);
    act(() => {
      socket.open();
      // The server greets with the inner path; the draft key is the hook's own option.
      socket.receive(helloFrame("e1", { permalink: "guides/a.md", ...hello }));
    });
    act(() => {
      answerStep1(socket, server);
    });
    return { socket, server };
  }

  it("opens the reflection's own socket", () => {
    mountRoom(() => Promise.resolve(""));
    expect(socketAt(0).url).toBe("/api/v1/collab-reflection/eng/guides/a.md");
  });

  it("re-derives a joiner's conflict from the room's own reader, never the engram read", async () => {
    const readCurrent = vi.fn(() => Promise.resolve("THEIR page"));
    joinReflection(readCurrent, { save_state: "conflict" });
    await act(async () => {
      await Promise.resolve();
    });
    expect(readCurrent).toHaveBeenCalledTimes(1);
    expect(detailMock).not.toHaveBeenCalled();
    expect(session().conflict?.theirs).toBe("THEIR page");
    expect(session().conflict?.detail).toBe(
      "This page changed outside the session before you joined it.",
    );
  });

  it("keeps the reason a room closed, and none while it is open", () => {
    const { socket } = joinReflection(() => Promise.resolve(""));
    expect(session().closedReason).toBeNull();
    act(() => {
      socket.receive(controlFrame({ kind: "closed", reason: "switched_off" }));
    });
    expect(session().closed).toBe(true);
    expect(session().closedReason).toBe("switched_off");
  });

  it("keeps where a moved room's document went, in its own domain when none is named", () => {
    const { socket } = joinReflection(() => Promise.resolve(""));
    expect(session().movedTo).toBeNull();
    act(() => {
      socket.receive(
        controlFrame({ kind: "closed", reason: "moved", path: "guides/b.md" }),
      );
    });
    expect(session().closedReason).toBe("moved");
    expect(session().movedTo).toEqual({
      domain: "eng",
      path: "guides/b.md",
      permalink: null,
    });
  });

  it("a join refused while the page moves tries again and is told where it went", () => {
    mountRoom(() => Promise.resolve(""));
    // The upgrade is refused (409 while the move holds the page): the
    // browser sees an abnormal close and the provider dials again soon.
    act(() => {
      socketAt(0).dropWith(1006);
    });
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    const second = socketAt(1);
    act(() => {
      second.open();
      second.receive(
        controlFrame({ kind: "closed", reason: "moved", path: "guides/b.md" }),
      );
      second.dropWith(4404);
    });
    expect(session().closed).toBe(true);
    expect(session().movedTo).toEqual({
      domain: "eng",
      path: "guides/b.md",
      permalink: null,
    });
    expect(session().mode).toBe("solo");
  });

  it("an epoch gap keeps the reflection text under its own draft key", () => {
    const { socket } = joinReflection(() => Promise.resolve(""));
    act(() => {
      session().ytext?.insert(0, "typed offline\n");
    });
    act(() => {
      socket.dropWith(1006);
    });
    act(() => {
      vi.advanceTimersByTime(BACKOFF_BASE_MS);
    });
    const fresh = new Y.Doc();
    fresh.getText(TEXT_NAME).insert(0, "saved with ids\n");
    const retry = socketAt(1);
    act(() => {
      retry.open();
      retry.receive(concat(helloFrame("e2"), serverStep1(fresh)));
    });
    expect(readDraft("ada", "eng", "reflection:guides/a.md")?.content).toBe(
      `typed offline\n${SESSION_TEXT}`,
    );
    expect(readDraft("ada", "eng", "alpha")).toBeNull();
  });
});
