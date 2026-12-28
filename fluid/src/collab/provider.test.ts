import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as Y from "yjs";
import {
  Awareness,
  applyAwarenessUpdate,
  encodeAwarenessUpdate,
  removeAwarenessStates,
} from "y-protocols/awareness";
import * as syncProtocol from "y-protocols/sync";
import * as encoding from "lib0/encoding";
import * as decoding from "lib0/decoding";

import {
  ANSWER_MS,
  ASK_ROUNDS,
  BACKOFF_BASE_MS,
  CONNECT_TIMEOUT_MS,
  CollabProvider,
  MESSAGE_AWARENESS,
  MESSAGE_CONTROL,
  MESSAGE_SYNC,
  OFFLINE_ANSWER_MS,
  PROBE_AFTER_DEADLINE_MS,
  collabSocketUrl,
  collabUrl,
  reflectionOfferKey,
  reflectionRoomKey,
} from "./provider";
import {
  FakeSocket,
  accept,
  applyClientFrames,
  concat,
  controlFrame,
  fakeSocketFactory as factory,
  helloFrame,
  serverStep1,
} from "./testSupport";

function makeProvider(
  handlers: Partial<import("./provider").ProviderHandlers> = {},
) {
  const doc = new Y.Doc();
  const awareness = new Awareness(doc);
  const all = {
    onControl: handlers.onControl ?? (() => undefined),
    onStatus: handlers.onStatus ?? (() => undefined),
    onSynced: handlers.onSynced ?? (() => undefined),
    onEpochGap: handlers.onEpochGap ?? (() => undefined),
    onLive: handlers.onLive ?? (() => undefined),
    onClose: handlers.onClose ?? (() => undefined),
  };
  FakeSocket.instances = [];
  const provider = new CollabProvider(
    "/ws-under-test",
    doc,
    awareness,
    all,
    factory,
  );
  const socket = FakeSocket.instances[0];
  if (!socket) {
    throw new Error("the provider opened no socket");
  }
  return { doc, awareness, provider, socket };
}

/** The controls among `frames`, decoded, in order. */
function decodeControls(frames: Uint8Array[]): object[] {
  const out: object[] = [];
  for (const frame of frames) {
    const decoder = decoding.createDecoder(frame);
    if (decoding.readVarUint(decoder) !== MESSAGE_CONTROL) continue;
    out.push(
      JSON.parse(
        new TextDecoder().decode(decoding.readVarUint8Array(decoder)),
      ) as object,
    );
  }
  return out;
}

describe("collabUrl", () => {
  it("keeps permalink slashes and encodes segments", () => {
    expect(collabUrl("eng", "notes/deep/gamma")).toBe(
      "/api/v1/collab/eng/notes/deep/gamma",
    );
    expect(collabUrl("a b", "x%y")).toBe("/api/v1/collab/a%20b/x%25y");
  });

  // Whose document the room is over travels in the URL, because that is what
  // the server decides the room on before it upgrades anything.
  it("names the owner of a granted draft in the query", () => {
    expect(collabUrl("eng", "notes/deep/gamma", "alice")).toBe(
      "/api/v1/collab/eng/notes/deep/gamma?overlay=alice",
    );
    expect(collabUrl("eng", "alpha", "a b")).toBe(
      "/api/v1/collab/eng/alpha?overlay=a%20b",
    );
  });
});

describe("the reflection draft keys", () => {
  it("never meet an engram's draft key or each other", () => {
    // A permalink never holds ":", so neither key can be an engram's.
    for (const path of ["guides/a.md", "PACT.md", "offer:x.md"]) {
      expect(reflectionRoomKey(path)).toContain(":");
      expect(reflectionOfferKey(path)).toContain(":");
    }
    // The prefixes differ before the path starts, so no two paths give the
    // same key across the two kinds.
    expect(reflectionRoomKey("offer:x.md")).not.toBe(
      reflectionOfferKey("x.md"),
    );
    expect(reflectionOfferKey("guides/a.md")).toBe(
      "reflection-offer:guides/a.md",
    );
  });
});

describe("collabSocketUrl", () => {
  it("swaps the page scheme for the socket one and keeps the host", () => {
    expect(
      collabSocketUrl("/api/v1/collab/eng/alpha", {
        protocol: "http:",
        host: "127.0.0.1:7411",
      }),
    ).toBe("ws://127.0.0.1:7411/api/v1/collab/eng/alpha");
    expect(
      collabSocketUrl("/api/v1/collab/eng/alpha", {
        protocol: "https:",
        host: "knowledge.example",
      }),
    ).toBe("wss://knowledge.example/api/v1/collab/eng/alpha");
  });

  it("leaves an already absolute socket URL alone", () => {
    expect(
      collabSocketUrl("ws://elsewhere/api", {
        protocol: "https:",
        host: "knowledge.example",
      }),
    ).toBe("ws://elsewhere/api");
  });
});

describe("CollabProvider", () => {
  it("stays silent until the hello, then greets with SyncStep1 and syncs", () => {
    const synced = vi.fn();
    const { doc, provider, socket } = makeProvider({ onSynced: synced });
    socket.open();
    // NOTHING is sent on open: y-sync waits for the epoch handshake, or a
    // reconnect could pour an old doc into a fresh server session.
    expect(socket.sent).toHaveLength(0);
    accept(socket);
    // The first sent frame is our SyncStep1.
    const first = socket.sent[0];
    if (!first) throw new Error("nothing sent after the hello");
    expect(first[0]).toBe(MESSAGE_SYNC);

    // A "server": a doc holding the session text, answering our step1.
    const serverDoc = new Y.Doc();
    serverDoc.getText("content").insert(0, "hello from the server");
    const decoder = decoding.createDecoder(first);
    decoding.readVarUint(decoder); // message type
    const reply = encoding.createEncoder();
    encoding.writeVarUint(reply, MESSAGE_SYNC);
    syncProtocol.readSyncMessage(decoder, reply, serverDoc, "test");
    socket.receive(encoding.toUint8Array(reply)); // SyncStep2 back to us

    // `toJSON` rather than `toString`: yjs declares only the former on YText,
    // and both return the same unformatted string.
    expect(doc.getText("content").toJSON()).toBe("hello from the server");
    expect(synced).toHaveBeenCalledTimes(1);
    provider.destroy();
  });

  it("sends local updates and applies remote ones", () => {
    const { doc, provider, socket } = makeProvider();
    socket.open();
    accept(socket);
    socket.sent = [];
    doc.getText("content").insert(0, "typed here");
    const sent = socket.sent.find((frame) => frame[0] === MESSAGE_SYNC);
    expect(sent).toBeDefined();

    // A remote update: another doc's edit, framed as messageYjsUpdate.
    const remote = new Y.Doc();
    remote.getText("content").insert(0, "remote ");
    const update = Y.encodeStateAsUpdate(remote);
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, MESSAGE_SYNC);
    syncProtocol.writeUpdate(encoder, update);
    socket.receive(encoding.toUint8Array(encoder));
    expect(doc.getText("content").toJSON()).toContain("remote ");
    provider.destroy();
  });

  it("relays awareness both ways", () => {
    const { awareness, provider, socket } = makeProvider();
    socket.open();
    accept(socket);
    socket.sent = [];
    awareness.setLocalStateField("user", { name: "Ada" });
    expect(socket.sent.some((frame) => frame[0] === 1)).toBe(true);

    const otherDoc = new Y.Doc();
    const other = new Awareness(otherDoc);
    other.setLocalStateField("user", { name: "Grace" });
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, 1);
    encoding.writeVarUint8Array(
      encoder,
      encodeAwarenessUpdate(other, [otherDoc.clientID]),
    );
    socket.receive(encoding.toUint8Array(encoder));
    const states = [...awareness.getStates().values()] as {
      user?: { name?: string };
    }[];
    expect(states.some((state) => state.user?.name === "Grace")).toBe(true);
    provider.destroy();
  });

  it("hands control messages to the handler, and sends flush/resolve only once live", () => {
    const controls: object[] = [];
    const { provider, socket } = makeProvider({
      onControl: (control) => controls.push(control),
    });
    socket.open();
    socket.receive(
      controlFrame({ kind: "save-failed", detail: "no frontmatter" }),
    );
    expect(controls).toContainEqual({
      kind: "save-failed",
      detail: "no frontmatter",
    });

    // Not live yet: refused, nothing sent, nothing kept for later.
    socket.sent = [];
    expect(provider.flush()).toBe(false);
    expect(provider.resolve("mine")).toBe(false);
    expect(decodeControls(socket.sent)).toEqual([]);

    // Live once the room's SyncStep1 is answered.
    const server = new Y.Doc();
    socket.receive(concat(helloFrame("e1"), serverStep1(server)));
    expect(provider.isLive).toBe(true);
    expect(decodeControls(socket.sent)).toEqual([]);
    expect(provider.flush()).toBe(true);
    expect(provider.resolve("mine")).toBe(true);
    expect(decodeControls(socket.sent)).toEqual([
      { kind: "flush" },
      { kind: "resolve", choice: "mine" },
    ]);
    provider.destroy();
  });

  it("never sends a control ahead of the text typed while reconnecting", () => {
    vi.useFakeTimers();
    const random = vi.spyOn(Math, "random").mockReturnValue(0);
    let lives = 0;
    const { doc, provider, socket } = makeProvider({
      onLive: () => {
        lives += 1;
      },
    });
    const server = new Y.Doc();
    socket.open();
    socket.receive(concat(helloFrame("e1"), serverStep1(server)));
    expect(lives).toBe(1);

    // The connection drops; the next socket opens ("connected") but its
    // hello has not come yet.
    socket.dropWith(1006);
    vi.advanceTimersByTime(300);
    const second = FakeSocket.instances[1];
    if (!second) throw new Error("no second socket");
    second.open();
    // Typing in this window stays local, and no control goes out.
    doc.getText("content").insert(0, "typed while away\n");
    expect(provider.flush()).toBe(false);
    expect(second.sent).toEqual([]);

    // Hello and the room's SyncStep1: the answer carries the text, and only
    // after it may a control go.
    second.receive(concat(helloFrame("e1"), serverStep1(server)));
    expect(lives).toBe(2);
    expect(provider.flush()).toBe(true);
    const kinds = second.sent.map((frame) => {
      const decoder = decoding.createDecoder(frame);
      const type = decoding.readVarUint(decoder);
      if (type !== MESSAGE_SYNC) {
        return type === MESSAGE_CONTROL ? "control" : "other";
      }
      return decoding.readVarUint(decoder) === syncProtocol.messageYjsSyncStep2
        ? "step2"
        : "sync";
    });
    expect(kinds.indexOf("step2")).toBeGreaterThanOrEqual(0);
    expect(kinds.indexOf("step2")).toBeLessThan(kinds.indexOf("control"));
    // And the text is in that answer.
    const answered = new Y.Doc();
    for (const frame of second.sent) {
      const decoder = decoding.createDecoder(frame);
      if (decoding.readVarUint(decoder) !== MESSAGE_SYNC) continue;
      syncProtocol.readSyncMessage(
        decoder,
        encoding.createEncoder(),
        answered,
        "test",
      );
    }
    expect(answered.getText("content").toJSON()).toContain("typed while away");
    provider.destroy();
    random.mockRestore();
    vi.useRealTimers();
  });

  it("keeps the close code and tells the owner before it fails for good", () => {
    const seen: string[] = [];
    const { provider, socket } = makeProvider({
      onClose: (close) => seen.push(`close ${String(close.code)}`),
      onStatus: (status) => seen.push(status),
    });
    socket.open();
    socket.dropWith(4404);
    expect(seen).toEqual(["connected", "close 4404", "failed"]);
    expect(provider.lastClose?.code).toBe(4404);
    provider.destroy();
  });

  it("reconnects with backoff on ordinary closes but never on 44xx", () => {
    vi.useFakeTimers();
    const statuses: string[] = [];
    const { provider, socket } = makeProvider({
      onStatus: (status) => statuses.push(status),
    });
    socket.open();
    socket.dropWith(1006);
    expect(statuses).toContain("reconnecting");
    expect(FakeSocket.instances.length).toBe(1);
    vi.advanceTimersByTime(600);
    // A retry socket opened.
    expect(FakeSocket.instances.length).toBe(2);

    const retry = FakeSocket.instances[1];
    if (!retry) throw new Error("no retry socket");
    retry.open();
    retry.dropWith(4404); // permanent: the session was closed for good
    const count = FakeSocket.instances.length;
    vi.advanceTimersByTime(60_000);
    // No further retries after a permanent close.
    expect(FakeSocket.instances.length).toBe(count);
    expect(statuses.at(-1)).toBe("failed");
    provider.destroy();
    vi.useRealTimers();
  });

  it("climbs the backoff ladder when a socket opens but never says hello", () => {
    vi.useFakeTimers();
    // No jitter, so the ladder's rungs are exact: 250ms, 500ms, 1000ms, ...
    const random = vi.spyOn(Math, "random").mockReturnValue(0);
    const { provider, socket } = makeProvider();
    // A flapping daemon: the TCP connection comes up and dies before the
    // session is usable. "Connected" is not "accepted", so the ladder must
    // keep climbing instead of hammering the server twice a second forever.
    socket.open();
    socket.dropWith(1006);
    vi.advanceTimersByTime(260);
    expect(FakeSocket.instances).toHaveLength(2);

    const second = FakeSocket.instances[1];
    if (!second) throw new Error("no second socket");
    second.open();
    second.dropWith(1006);
    vi.advanceTimersByTime(260);
    // Rung two is 500ms: a reset-on-open would already have dialed again.
    expect(FakeSocket.instances).toHaveLength(2);
    vi.advanceTimersByTime(260);
    expect(FakeSocket.instances).toHaveLength(3);

    const third = FakeSocket.instances[2];
    if (!third) throw new Error("no third socket");
    third.open();
    third.dropWith(1006);
    // Rung three is 1000ms, and five seconds of flapping stays bounded.
    vi.advanceTimersByTime(5_000);
    expect(FakeSocket.instances.length).toBeLessThanOrEqual(6);
    provider.destroy();
    random.mockRestore();
    vi.useRealTimers();
  });

  it("resets the backoff ladder only once a hello is accepted", () => {
    vi.useFakeTimers();
    const random = vi.spyOn(Math, "random").mockReturnValue(0);
    const { provider, socket } = makeProvider();
    socket.open();
    socket.dropWith(1006);
    vi.advanceTimersByTime(260); // rung one, 250ms
    const second = FakeSocket.instances[1];
    if (!second) throw new Error("no second socket");
    second.open();
    second.dropWith(1006);
    vi.advanceTimersByTime(520); // rung two, 500ms
    const third = FakeSocket.instances[2];
    if (!third) throw new Error("no third socket");

    // This one is a real session: it greets us in our own epoch.
    third.open();
    accept(third, "e1");
    third.dropWith(1006);
    // Back to rung one, because a usable session is what "success" means.
    vi.advanceTimersByTime(260);
    expect(FakeSocket.instances).toHaveLength(4);
    provider.destroy();
    random.mockRestore();
    vi.useRealTimers();
  });

  it("never speaks y-sync into a different epoch: silence, then a rebuild signal", () => {
    vi.useFakeTimers();
    const epochGap = vi.fn();
    const { doc, provider, socket } = makeProvider({ onEpochGap: epochGap });
    socket.open();
    accept(socket, "e1");
    // Synced and edited: this doc now holds state a fresh server session
    // must never receive.
    doc.getText("content").insert(0, "local history");
    socket.dropWith(1006);
    vi.advanceTimersByTime(600);
    const retry = FakeSocket.instances[1];
    if (!retry) throw new Error("no retry socket");
    retry.open();
    // The restarted server greets in ONE frame: hello with a NEW epoch,
    // then its SyncStep1. The provider must stop at the hello - answering
    // that step1 with a SyncStep2 of the old doc is exactly the room-wide
    // text duplication this test exists to prevent.
    const freshServer = new Y.Doc();
    freshServer.getText("content").insert(0, "fresh from the file");
    retry.receive(concat(helloFrame("e2"), serverStep1(freshServer)));
    expect(retry.sent).toHaveLength(0);
    expect(epochGap).toHaveBeenCalledTimes(1);
    expect(retry.readyState).toBe(3);
    // And it stays down: the gap is terminal for THIS provider - the owner
    // builds a new doc + provider pair around the new epoch.
    vi.advanceTimersByTime(60_000);
    expect(FakeSocket.instances).toHaveLength(2);
    provider.destroy();
    vi.useRealTimers();
  });

  it("ignores frames that land after the epoch gap tore the session down", () => {
    vi.useFakeTimers();
    const epochGap = vi.fn();
    const controls: object[] = [];
    const { provider, socket } = makeProvider({
      onEpochGap: epochGap,
      onControl: (control) => controls.push(control),
    });
    socket.open();
    accept(socket, "e1");
    socket.dropWith(1006);
    vi.advanceTimersByTime(600);
    const retry = FakeSocket.instances[1];
    if (!retry) throw new Error("no retry socket");
    retry.open();
    retry.receive(helloFrame("e2"));
    const after = controls.length;
    // A frame the browser had already queued when we tore the socket down.
    // The owner is rebuilding around the new epoch by now; hearing from a
    // discarded provider would make it rebuild twice.
    retry.receive(helloFrame("e3"));
    expect(epochGap).toHaveBeenCalledTimes(1);
    expect(controls).toHaveLength(after);
    provider.destroy();
    vi.useRealTimers();
  });

  it("fails the FIRST connect after the timeout so the editor can go solo", () => {
    vi.useFakeTimers();
    const statuses: string[] = [];
    const { provider, socket } = makeProvider({
      onStatus: (status) => statuses.push(status),
    });
    // Never opens.
    vi.advanceTimersByTime(CONNECT_TIMEOUT_MS + 100);
    expect(statuses.at(-1)).toBe("failed");
    expect(socket.readyState).toBe(3);
    provider.destroy();
    vi.useRealTimers();
  });

  it("asks once more after a missed deadline and hands on a moved close", () => {
    vi.useFakeTimers();
    const controls: unknown[] = [];
    const statuses: string[] = [];
    const { provider, socket } = makeProvider({
      onControl: (control) => controls.push(control),
      onStatus: (status) => statuses.push(status),
    });
    // A long move: every upgrade is refused until the deadline passes.
    socket.dropWith(1006);
    vi.advanceTimersByTime(CONNECT_TIMEOUT_MS + 100);
    expect(statuses.at(-1)).toBe("failed");
    const dialled = FakeSocket.instances.length;
    vi.advanceTimersByTime(PROBE_AFTER_DEADLINE_MS);
    const probe = FakeSocket.instances[dialled];
    if (!probe) throw new Error("no probe socket");
    probe.open();
    const moved = { kind: "closed", reason: "moved", path: "guides/b.md" };
    probe.receive(controlFrame(moved));
    expect(controls).toEqual([moved]);
    expect(probe.readyState).toBe(3);
    expect(probe.sent).toHaveLength(0);
    // Once is enough.
    vi.advanceTimersByTime(60_000);
    expect(FakeSocket.instances).toHaveLength(dialled + 1);
    provider.destroy();
    vi.useRealTimers();
  });

  it("the ask after the deadline answers no hello and hands on nothing else", () => {
    vi.useFakeTimers();
    const controls: unknown[] = [];
    const { provider, socket } = makeProvider({
      onControl: (control) => controls.push(control),
    });
    socket.dropWith(1006);
    vi.advanceTimersByTime(CONNECT_TIMEOUT_MS + PROBE_AFTER_DEADLINE_MS + 100);
    const probe = FakeSocket.instances.at(-1);
    if (!probe || probe === socket) throw new Error("no probe socket");
    probe.open();
    probe.receive(helloFrame("e1"));
    expect(controls).toEqual([]);
    expect(probe.sent).toHaveLength(0);
    expect(probe.readyState).toBe(3);
    provider.destroy();
    vi.useRealTimers();
  });

  it("gives up on sockets that open and drop without ever greeting", () => {
    vi.useFakeTimers();
    const random = vi.spyOn(Math, "random").mockReturnValue(0);
    const statuses: string[] = [];
    const { provider, socket } = makeProvider({
      onStatus: (status) => statuses.push(status),
    });
    // The wedge the deadline is a deadline for: TCP keeps succeeding while
    // the session never does. Every attempt opens, so a per-attempt timeout
    // would be cleared every time and the ladder would climb forever with
    // the author holding a skeleton and no way out but a reload.
    socket.open();
    socket.dropWith(1006);
    vi.advanceTimersByTime(260);
    const second = FakeSocket.instances[1];
    if (!second) throw new Error("no second socket");
    second.open();
    second.dropWith(1006);
    vi.advanceTimersByTime(CONNECT_TIMEOUT_MS);
    // Bounded: the deadline runs from the provider's first breath to its
    // first usable session, not from each dial.
    expect(statuses.at(-1)).toBe("failed");
    const dialled = FakeSocket.instances.length;
    vi.advanceTimersByTime(60_000);
    expect(FakeSocket.instances).toHaveLength(dialled);
    provider.destroy();
    random.mockRestore();
    vi.useRealTimers();
  });

  it("never cuts off a session that did greet, however long it is offline", () => {
    vi.useFakeTimers();
    const statuses: string[] = [];
    const { provider, socket } = makeProvider({
      onStatus: (status) => statuses.push(status),
    });
    socket.open();
    accept(socket, "e1");
    // A joined session that drops mid-edit reconnects; it never fails into
    // the solo fallback, because a second history editing the same engram
    // is what the whole epoch discipline exists to prevent.
    socket.dropWith(1006);
    vi.advanceTimersByTime(120_000);
    expect(statuses).not.toContain("failed");
    expect(statuses.at(-1)).toBe("reconnecting");
    provider.destroy();
    vi.useRealTimers();
  });

  it("says nothing to an owner that destroyed it while still connecting", () => {
    vi.useFakeTimers();
    const statuses: string[] = [];
    const doc = new Y.Doc();
    // A browser closes a CONNECTING socket asynchronously, so `close()` here
    // reports the new state without delivering an event of its own: the
    // deadline is on its own to be cleared by destroy().
    const silent = {
      binaryType: "",
      readyState: 0,
      send: () => undefined,
      close() {
        this.readyState = 3;
      },
    };
    const provider = new CollabProvider(
      "/ws-under-test",
      doc,
      new Awareness(doc),
      {
        onControl: () => undefined,
        onStatus: (status) => statuses.push(status),
        onSynced: () => undefined,
        onEpochGap: () => undefined,
      },
      () => silent as unknown as WebSocket,
    );
    // Torn down before the socket ever opened: the connect deadline must go
    // with it, or it fires "failed" into an unmounted owner.
    provider.destroy();
    vi.advanceTimersByTime(10_000);
    expect(statuses).not.toContain("failed");
    vi.useRealTimers();
  });
});

describe("a connection that no longer answers", () => {
  let statuses: string[] = [];

  beforeEach(() => {
    vi.useFakeTimers();
    // No jitter: the first wait of the backoff is exactly half its base.
    vi.spyOn(Math, "random").mockReturnValue(0);
    statuses = [];
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  const FIRST_WAIT_MS = BACKOFF_BASE_MS / 2;

  /** A provider on a live connection, and the room's own document. */
  function liveProvider() {
    const closes: number[] = [];
    const made = makeProvider({
      onStatus: (status) => statuses.push(status),
      onClose: (close) => closes.push(close.code),
    });
    const server = new Y.Doc();
    made.socket.open();
    made.socket.receive(concat(helloFrame("e1"), serverStep1(server)));
    made.socket.sent = [];
    statuses.length = 0;
    return { ...made, server, closes };
  }

  function secondSocket(): FakeSocket {
    const second = FakeSocket.instances[1];
    if (!second) throw new Error("no second socket");
    return second;
  }

  /** How often this socket was asked for what the room holds. */
  function questions(socket: FakeSocket): number {
    return socket.sent.filter(
      (frame) =>
        frame[0] === MESSAGE_SYNC &&
        frame[1] === syncProtocol.messageYjsSyncStep1,
    ).length;
  }

  function type(doc: Y.Doc, text: string): void {
    doc.getText("content").insert(0, text);
  }

  /** The room's answer to a question: a SyncStep2. */
  function answer(socket: FakeSocket, server: Y.Doc): void {
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, MESSAGE_SYNC);
    syncProtocol.writeSyncStep2(encoder, server);
    socket.receive(encoding.toUint8Array(encoder));
  }

  function receipt(socket: FakeSocket): void {
    socket.receive(
      controlFrame({ kind: "saved", checksum: "c2", permalink: "alpha" }),
    );
  }

  function peerFrame(): Uint8Array {
    const peer = new Awareness(new Y.Doc());
    peer.setLocalStateField("user", { name: "ada" });
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, MESSAGE_AWARENESS);
    encoding.writeVarUint8Array(
      encoder,
      encodeAwarenessUpdate(peer, [peer.clientID]),
    );
    peer.destroy();
    return encoding.toUint8Array(encoder);
  }

  function goOffline(): void {
    window.dispatchEvent(new Event("offline"));
  }

  function goOnline(): void {
    window.dispatchEvent(new Event("online"));
  }

  it("an edit without any answer asks, then says reconnecting", () => {
    const { doc, provider, socket, closes } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS - 1);
    expect(questions(socket)).toBe(0);
    vi.advanceTimersByTime(1);
    expect(questions(socket)).toBe(1);
    expect(statuses).toEqual([]);

    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    expect(closes).toEqual([1006]);
    expect(provider.isLive).toBe(false);
    expect(socket.readyState).toBe(3);

    expect(FakeSocket.instances).toHaveLength(1);
    vi.advanceTimersByTime(FIRST_WAIT_MS);
    expect(FakeSocket.instances).toHaveLength(2);
    provider.destroy();
  });

  it("typing on does not put the check off", () => {
    const { doc, provider } = liveProvider();
    for (let at = 0; at < 2 * ANSWER_MS; at += 500) {
      type(doc, "a");
      vi.advanceTimersByTime(500);
    }
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it("any frame counts as an answer once the question is out", () => {
    const { doc, provider, socket } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    expect(questions(socket)).toBe(1);
    socket.receive(peerFrame());
    vi.advanceTimersByTime(ANSWER_MS - 1);
    expect(statuses).toEqual([]);
    receipt(socket);
    vi.advanceTimersByTime(60_000);
    expect(questions(socket)).toBe(1);
    expect(statuses).toEqual([]);

    // The next edit is checked again.
    type(doc, "b");
    vi.advanceTimersByTime(2 * ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it("an edit sent while the question is open is watched after the answer", () => {
    const { doc, provider, socket, server } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    type(doc, "b");
    // The receipt of the first edit answers the question, not the second one.
    receipt(socket);
    vi.advanceTimersByTime(ANSWER_MS);
    expect(questions(socket)).toBe(2);
    answer(socket, server);
    vi.advanceTimersByTime(60_000);
    expect(questions(socket)).toBe(2);
    expect(statuses).toEqual([]);
    provider.destroy();
  });

  it("asks on until the receipt, so a line that dies after an answer is noticed", () => {
    const { doc, provider, socket, server } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    answer(socket, server);
    // No receipt yet, and now the line dies without a word.
    vi.advanceTimersByTime(2 * ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it.each([
    { kind: "saved", checksum: "c2", permalink: "alpha" },
    { kind: "save-failed", detail: "no frontmatter" },
    { kind: "conflict", conflict_kind: "edit", theirs: "", detail: "" },
  ])("stops asking once the room says $kind", (verdict) => {
    const { doc, provider, socket, server } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    answer(socket, server);
    socket.receive(controlFrame(verdict));
    vi.advanceTimersByTime(60_000);
    expect(questions(socket)).toBe(1);
    expect(statuses).toEqual([]);
    provider.destroy();
  });

  it("does not ask a server for ever that never sends a receipt", () => {
    const { doc, provider, socket, server } = liveProvider();
    const minute = () => {
      const before = questions(socket);
      for (let at = 0; at < 60_000; at += 500) {
        const asked = questions(socket);
        vi.advanceTimersByTime(500);
        if (questions(socket) > asked) answer(socket, server);
      }
      return questions(socket) - before;
    };
    expect(provider.flush()).toBe(true);
    expect(minute()).toBe(ASK_ROUNDS);
    expect(minute()).toBe(0);
    // The next edit is watched afresh.
    type(doc, "a");
    expect(minute()).toBe(ASK_ROUNDS);
    expect(statuses).toEqual([]);
    provider.destroy();
  });

  it("a frame before the question does not end the watch", () => {
    const { doc, provider, socket } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(1_000);
    // A peer's cursor, then the network dies without a word.
    socket.receive(peerFrame());
    vi.advanceTimersByTime(ANSWER_MS - 1_000);
    expect(questions(socket)).toBe(1);
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it("a flush is watched like an edit", () => {
    const { provider, socket } = liveProvider();
    expect(provider.flush()).toBe(true);
    vi.advanceTimersByTime(ANSWER_MS);
    expect(questions(socket)).toBe(1);
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    // Refused, so nothing is watched.
    expect(provider.flush()).toBe(false);
    provider.destroy();
  });

  it("gives up a dial that hangs, and one that opens and never greets", () => {
    const { provider, socket } = liveProvider();
    socket.dropWith(1006);
    vi.advanceTimersByTime(FIRST_WAIT_MS);
    const hanging = secondSocket();
    vi.advanceTimersByTime(CONNECT_TIMEOUT_MS);
    expect(hanging.readyState).toBe(3);
    vi.advanceTimersByTime(2 * FIRST_WAIT_MS);
    const mute = FakeSocket.instances[2];
    if (!mute) throw new Error("no third socket");
    mute.open();
    expect(statuses).toEqual(["reconnecting", "connected"]);
    vi.advanceTimersByTime(CONNECT_TIMEOUT_MS);
    expect(mute.readyState).toBe(3);
    expect(mute.sent).toHaveLength(0);
    expect(statuses).toEqual(["reconnecting", "connected", "reconnecting"]);
    provider.destroy();
  });

  it("an edit and offline before the hello start no question", () => {
    const { doc, provider, socket, server } = liveProvider();
    socket.dropWith(1006);
    vi.advanceTimersByTime(FIRST_WAIT_MS);
    const second = secondSocket();
    second.open();
    type(doc, "a");
    goOffline();
    vi.advanceTimersByTime(OFFLINE_ANSWER_MS);
    expect(second.sent).toHaveLength(0);
    expect(second.readyState).toBe(1);
    // The greeting comes late, but it comes.
    second.receive(concat(helloFrame("e1"), serverStep1(server)));
    vi.advanceTimersByTime(ANSWER_MS);
    answer(second, server);
    vi.advanceTimersByTime(60_000);
    expect(statuses).toEqual(["reconnecting", "connected"]);
    provider.destroy();
  });

  it("offline while a dial waits asks nobody", () => {
    const { provider, socket } = liveProvider();
    socket.dropWith(1006);
    goOffline();
    expect(FakeSocket.instances).toHaveLength(1);
    expect(questions(socket)).toBe(0);
    provider.destroy();
  });

  it("says who it is again when its old connection's end took it out", () => {
    const { awareness, provider, socket } = liveProvider();
    awareness.setLocalStateField("user", { name: "ada" });
    // What the others hold: this client's state, then the server's removal.
    const others = new Awareness(new Y.Doc());
    applyAwarenessUpdate(
      others,
      encodeAwarenessUpdate(awareness, [awareness.clientID]),
      "test",
    );
    removeAwarenessStates(others, [awareness.clientID], "test");
    // As the server does: a removal carries the next clock.
    const meta = others.meta.get(awareness.clientID);
    if (!meta) throw new Error("no clock");
    others.meta.set(awareness.clientID, { ...meta, clock: meta.clock + 1 });
    const removal = encoding.createEncoder();
    encoding.writeVarUint(removal, MESSAGE_AWARENESS);
    encoding.writeVarUint8Array(
      removal,
      encodeAwarenessUpdate(others, [awareness.clientID]),
    );
    socket.sent = [];
    socket.receive(encoding.toUint8Array(removal));

    const said = socket.sent.filter((frame) => frame[0] === MESSAGE_AWARENESS);
    expect(said).toHaveLength(1);
    const decoder = decoding.createDecoder(said[0] ?? new Uint8Array());
    decoding.readVarUint(decoder);
    applyAwarenessUpdate(others, decoding.readVarUint8Array(decoder), "test");
    expect(others.getStates().get(awareness.clientID)).toEqual({
      user: { name: "ada" },
    });
    others.destroy();
    provider.destroy();
  });

  it("a line that fills as fast as it drains is not cut", () => {
    const { doc, provider, socket } = liveProvider();
    const wire = socket as unknown as { bufferedAmount: number };
    wire.bufferedAmount = 3_000;
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    // As much typed as was sent on: the buffer looks the same.
    type(doc, "b".repeat(500));
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual([]);
    // Typed on, and nothing of it left.
    const before = socket.sent.length;
    type(doc, "c".repeat(500));
    wire.bufferedAmount += socket.sent
      .slice(before)
      .reduce((sum, frame) => sum + frame.length, 0);
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it("a slow answer inside the wait keeps the connection", () => {
    const { doc, provider, socket, server } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(2 * ANSWER_MS - 1);
    answer(socket, server);
    receipt(socket);
    vi.advanceTimersByTime(60_000);
    expect(statuses).toEqual([]);
    expect(FakeSocket.instances).toHaveLength(1);
    provider.destroy();
  });

  it("a big paste still on its way out is not cut", () => {
    const { doc, provider, socket } = liveProvider();
    const wire = socket as unknown as { bufferedAmount: number };
    wire.bufferedAmount = 3_000;
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    wire.bufferedAmount = 1_000; // slow, but it moves
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual([]);
    // Nothing moves any more.
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it("a question that left the browser buys no second wait", () => {
    const { doc, provider, socket } = liveProvider();
    const wire = socket as unknown as { bufferedAmount: number };
    type(doc, "a");
    // A browser counts a frame as waiting right after send, then hands it on.
    wire.bufferedAmount = 19;
    vi.advanceTimersByTime(ANSWER_MS);
    wire.bufferedAmount = 0;
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it("a quiet room is never cut", () => {
    const { awareness, provider, socket } = liveProvider();
    // Presence renews itself every 15 s; without one, nothing goes out.
    awareness.setLocalState(null);
    socket.sent = [];
    vi.advanceTimersByTime(600_000);
    expect(socket.sent).toHaveLength(0);
    expect(statuses).toEqual([]);
    expect(FakeSocket.instances).toHaveLength(1);
    provider.destroy();
  });

  it("another person's edit starts no check", () => {
    const { provider, socket } = liveProvider();
    const other = new Y.Doc();
    type(other, "theirs");
    answer(socket, other);
    vi.advanceTimersByTime(60_000);
    expect(questions(socket)).toBe(0);
    expect(statuses).toEqual([]);
    provider.destroy();
  });

  it("asks at once when the browser goes offline, and soon says so", () => {
    const { provider, socket } = liveProvider();
    goOffline();
    expect(questions(socket)).toBe(1);
    vi.advanceTimersByTime(OFFLINE_ANSWER_MS - 1);
    expect(statuses).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it("going offline shortens a check that already runs", () => {
    const { doc, provider } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    goOffline();
    vi.advanceTimersByTime(OFFLINE_ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it("keeps a connection that answers while the browser is offline", () => {
    // The server runs on the same machine.
    const { provider, socket, server } = liveProvider();
    goOffline();
    answer(socket, server);
    vi.advanceTimersByTime(60_000);
    expect(statuses).toEqual([]);
    expect(FakeSocket.instances).toHaveLength(1);
    provider.destroy();
  });

  it("back online dials at once while a dial is waiting", () => {
    const { provider, socket } = liveProvider();
    socket.dropWith(1006);
    expect(FakeSocket.instances).toHaveLength(1);
    goOnline();
    expect(FakeSocket.instances).toHaveLength(2);
    // The waiting dial is gone, and a second event finds none to hurry.
    goOnline();
    vi.advanceTimersByTime(BACKOFF_BASE_MS);
    expect(FakeSocket.instances).toHaveLength(2);
    provider.destroy();
  });

  it("back online leaves a live connection alone", () => {
    const { provider, socket } = liveProvider();
    goOnline();
    expect(FakeSocket.instances).toHaveLength(1);
    expect(socket.readyState).toBe(1);
    expect(statuses).toEqual([]);
    provider.destroy();
  });

  it("the old socket's late close changes nothing", () => {
    const { doc, provider, socket, server, closes } = liveProvider();
    goOffline();
    vi.advanceTimersByTime(OFFLINE_ANSWER_MS + FIRST_WAIT_MS);
    const second = secondSocket();
    second.open();
    second.receive(concat(helloFrame("e1"), serverStep1(server)));

    const late = new Y.Doc();
    type(late, "late");
    answer(socket, late);
    socket.dropWith(4404);
    expect(doc.getText("content").toJSON()).toBe("");
    expect(statuses).toEqual(["reconnecting", "connected"]);
    expect(closes).toEqual([1006]);
    expect(provider.isLive).toBe(true);
    vi.advanceTimersByTime(60_000);
    expect(FakeSocket.instances).toHaveLength(2);
    provider.destroy();
  });

  it("a close while a check runs ends the check", () => {
    const { doc, provider, socket, server } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    socket.dropWith(1006);
    vi.advanceTimersByTime(FIRST_WAIT_MS);
    const second = secondSocket();
    second.open();
    second.receive(concat(helloFrame("e1"), serverStep1(server)));
    vi.advanceTimersByTime(60_000);
    expect(statuses).toEqual(["reconnecting", "connected"]);
    expect(FakeSocket.instances).toHaveLength(2);
    provider.destroy();
  });

  it("starts the check over when its timer comes late", () => {
    const { doc, provider, socket, server } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    // The laptop slept: the clock moved on, the timer did not.
    vi.setSystemTime(Date.now() + 3_600_000);
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual([]);
    expect(questions(socket)).toBe(2);
    answer(socket, server);
    receipt(socket);
    vi.advanceTimersByTime(60_000);
    expect(statuses).toEqual([]);

    // The same with nobody there: the new check runs its course.
    type(doc, "b");
    vi.advanceTimersByTime(ANSWER_MS);
    vi.setSystemTime(Date.now() + 3_600_000);
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual([]);
    vi.advanceTimersByTime(ANSWER_MS);
    expect(statuses).toEqual(["reconnecting"]);
    provider.destroy();
  });

  it("destroy leaves no listener and no timer", () => {
    const added = vi.spyOn(window, "addEventListener");
    const removed = vi.spyOn(window, "removeEventListener");
    const { awareness, doc, provider, socket } = liveProvider();
    type(doc, "a");
    vi.advanceTimersByTime(ANSWER_MS);
    provider.destroy();
    awareness.destroy(); // its own renewal timer
    expect(vi.getTimerCount()).toBe(0);
    for (const name of ["offline", "online"]) {
      const listener = added.mock.calls.find((call) => call[0] === name)?.[1];
      expect(listener).toBeDefined();
      expect(removed).toHaveBeenCalledWith(name, listener);
    }
    socket.sent = [];
    goOffline();
    goOnline();
    expect(socket.sent).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
    expect(FakeSocket.instances).toHaveLength(1);
  });

  it("text typed while offline arrives once after the reconnect", () => {
    const { doc, provider, socket, server } = liveProvider();
    type(doc, "before ");
    // The first frame did arrive; only its answer was lost.
    applyClientFrames(socket, server);
    goOffline();
    vi.advanceTimersByTime(OFFLINE_ANSWER_MS);
    type(doc, "while away ");
    goOnline();
    const second = secondSocket();
    second.open();
    second.receive(concat(helloFrame("e1"), serverStep1(server)));
    applyClientFrames(second, server);
    expect(server.getText("content").toJSON()).toBe("while away before ");
    provider.destroy();
  });
});
