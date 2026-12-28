/**
 * The session transport: one WebSocket speaking the y-sync + awareness
 * protocol plus Crystalline's control channel (message type 4, JSON). The
 * editor binding never sees this class - y-codemirror.next takes the Y.Doc's
 * text and the Awareness directly - so everything here is headless.
 *
 * Reconnect policy: ordinary closes retry with exponential backoff and the
 * same doc (a resync reconciles); close codes 4400-4499 are permanent, the
 * y-websocket convention the server uses for "this session is gone for good".
 *
 * Joining gets CONNECT_TIMEOUT_MS in total, counted from this provider's
 * first breath to the first hello it accepts, and NOT from each dial: a
 * daemon that accepts the upgrade and drops before greeting would otherwise
 * clear a per-attempt deadline every time and climb the ladder forever, with
 * the author holding a connecting skeleton and no way out but a reload.
 * Missing that deadline sets status "failed" and the editor opens solo.
 * Once a session has been accepted the deadline is gone for good: a room that
 * drops mid-edit reconnects instead, because a solo buffer forked out of a
 * live room would be a second history of the same engram.
 *
 * A connection can also die without a close event: a lost Wi-Fi, a laptop
 * that slept. So ANSWER_MS after an own edit or a `flush` (the owner sends one
 * when a connection becomes live and text still waits for its receipt), or at
 * once on the browser's `offline` event, the provider asks the room for its
 * state, which it answers at any time. No frame at all within the wait after
 * that counts as a close with code 1006. An answer says nothing about what was
 * sent after the question, nor whether the text is saved, so the provider asks
 * on until the room says what became of it (`saved`, `save-failed` or
 * `conflict`), at most ASK_ROUNDS times: an older server answers no `flush`
 * that has nothing to save. A frame from before the question proves nothing
 * about the text, silence alone proves nothing (a quiet room sends nothing),
 * nor does `offline` (the server may run on this machine).
 *
 * The epoch discipline, and why no y-sync leaves before the server's hello is
 * accepted: a daemon restart replaces the session with a fresh doc seeded
 * from the file. Answering the fresh session's SyncStep1 with this doc's
 * state would MERGE two unrelated histories - duplicated text for the whole
 * room. So every connection is mute until its hello matches the adopted
 * epoch; a mismatch stops the frame unanswered, closes for good and hands
 * the owner onEpochGap to snapshot and rebuild around.
 */

import * as decoding from "lib0/decoding";
import * as encoding from "lib0/encoding";
import {
  Awareness,
  applyAwarenessUpdate,
  encodeAwarenessUpdate,
  removeAwarenessStates,
} from "y-protocols/awareness";
import * as syncProtocol from "y-protocols/sync";
import * as Y from "yjs";

import { API_BASE, encodePermalink, encodeSegment } from "../api/client";

/**
 * The name of the shared text inside the session document, matching the
 * server's own `TEXT_NAME`. The one client-side spelling: a second literal
 * somewhere else would bind an editor to an empty text and look like a sync
 * failure rather than a typo.
 */
export const TEXT_NAME = "content";

export const MESSAGE_SYNC = 0;
export const MESSAGE_AWARENESS = 1;
export const MESSAGE_QUERY_AWARENESS = 3;
export const MESSAGE_CONTROL = 4;
export const CONNECT_TIMEOUT_MS = 8000;
export const BACKOFF_BASE_MS = 500;
export const BACKOFF_CAP_MS = 10_000;
/** How long after an own edit or a flush the provider asks the room for an
 *  answer, and how long that question may then go without any frame. */
export const ANSWER_MS = 4_000;
/** How often it asks for one edit or flush. 20 seconds together: longer than
 *  the server puts off a save (15). */
export const ASK_ROUNDS = 5;
/** The wait for an answer after the browser said it is offline. */
export const OFFLINE_ANSWER_MS = 2_000;
/** A timer this much too late ran in a tab that slept or was slowed down: the
 *  answer had no fair chance to be read, so its silence proves nothing. */
const LATE_MS = 1_000;
/**
 * How long after a missed join deadline the provider asks once more, when no
 * upgrade was ever accepted. A move answers every join with 409 while it
 * runs and with the `moved` close once it is done; a move that outlasts the
 * deadline would otherwise leave the person on the fallback without the
 * notice. The ask listens for that close and nothing else.
 */
export const PROBE_AFTER_DEADLINE_MS = 4000;

export interface CollabHello {
  kind: "hello";
  epoch: string;
  separator: "\r\n" | "\n";
  checksum: string;
  permalink: string;
  save_state: "ok" | "failed" | "conflict";
  /** Why saving is refused, when the room greets with "failed" and the server
   *  has words for it. Absent on a healthy room and on a conflict, whose body
   *  is re-derived rather than greeted. */
  detail?: string;
}

export type CollabControl =
  | CollabHello
  | { kind: "saved"; checksum: string; permalink: string }
  | { kind: "save-failed"; detail: string }
  | { kind: "merged" }
  | {
      kind: "conflict";
      conflict_kind: "edit" | "deleted";
      theirs: string | null;
      detail: string;
    }
  | {
      kind: "closed";
      /** `deleted`, `moved`, `switched_off`, `left` or `internal`. */
      reason: string;
      /** For `moved`: the new domain, sent only when it changed. */
      domain?: string;
      /** For `moved`: the new path (inside `reflections/` for a page). */
      path?: string;
      /** For `moved` of an engram: the permalink it answers to now. */
      permalink?: string;
    };

export type CollabStatus =
  "connecting" | "connected" | "reconnecting" | "failed";

export interface ProviderHandlers {
  onControl: (control: CollabControl) => void;
  onStatus: (status: CollabStatus) => void;
  onSynced: () => void;
  /** A reconnect landed on a DIFFERENT server session; this provider is
   *  already permanently silent. Snapshot and rebuild - see the class doc. */
  onEpochGap: () => void;
  /** This connection is live: its hello was accepted and the room's sync
   *  step answered, so everything typed before is on its way ahead of any
   *  control sent from here on. Called once per connection. */
  onLive?: () => void;
  /** A socket closed, with the code and reason the close carried. Called
   *  before the status it leads to, so the owner holds the why by the time
   *  it hears "failed". */
  onClose?: (close: CollabClose) => void;
}

/** How a socket closed: 4400-4499 are permanent (4401/4403 access, 4404
 *  gone), 1006 is a connection that dropped or was never upgraded. */
export interface CollabClose {
  code: number;
  reason: string;
}

export type SocketFactory = (url: string) => WebSocket;

/**
 * The socket path for one document.
 *
 * `overlay` names whose draft of this page the room is over, and is sent only
 * when a share-link and a live join put this window inside somebody else's
 * work; left out, the room is over this account's own document, which is what
 * every ordinary edit asks for. The query is the server's own parameter: it
 * decides the room before it upgrades anything.
 */
export function collabUrl(
  domain: string,
  permalink: string,
  overlay?: string,
): string {
  const path = `${API_BASE}/collab/${encodeSegment(domain)}/${encodePermalink(permalink)}`;
  return overlay ? `${path}?overlay=${encodeURIComponent(overlay)}` : path;
}

export { reflectionOfferKey, reflectionRoomKey } from "./reflectionDraftKeys";

/** The socket path of one reflection's room. */
export function reflectionCollabUrl(domain: string, path: string): string {
  return `${API_BASE}/collab-reflection/${encodeSegment(domain)}/${encodePermalink(path)}`;
}

/**
 * The absolute socket URL for a same-origin path: the page's own host with
 * its scheme swapped for the WebSocket one, so a page served over TLS keeps
 * its session encrypted. An already absolute URL is returned untouched.
 */
export function collabSocketUrl(
  path: string,
  location: { protocol: string; host: string } = window.location,
): string {
  if (path.startsWith("ws://") || path.startsWith("wss://")) {
    return path;
  }
  const scheme = location.protocol === "https:" ? "wss:" : "ws:";
  return `${scheme}//${location.host}${path}`;
}

/** The first control a frame carries, or null. */
function firstControl(frame: Uint8Array): CollabControl | null {
  const decoder = decoding.createDecoder(frame);
  if (
    !decoding.hasContent(decoder) ||
    decoding.readVarUint(decoder) !== MESSAGE_CONTROL
  ) {
    return null;
  }
  try {
    return JSON.parse(
      new TextDecoder().decode(decoding.readVarUint8Array(decoder)),
    ) as CollabControl;
  } catch {
    return null;
  }
}

export class CollabProvider {
  private readonly url: string;
  private readonly doc: Y.Doc;
  private readonly awareness: Awareness;
  private readonly handlers: ProviderHandlers;
  private readonly socketFactory: SocketFactory;
  private socket: WebSocket | null = null;
  private closed = false;
  private everConnected = false;
  private synced = false;
  private retries = 0;
  private timer: ReturnType<typeof setTimeout> | null = null;
  /** The one wait of this connection: for its hello, until the question goes
   *  out, or for the answer to it. */
  private answerTimer: ReturnType<typeof setTimeout> | null = null;
  /** Whether the question is out, so that any frame ends the check. */
  private asked = false;
  /** How many questions are left for what still waits for its receipt. */
  private rounds = 0;
  /** Whether something was sent that no question has followed yet. */
  private unasked = false;
  /** All bytes ever handed to a socket, to tell what a wait added. */
  private sentBytes = 0;
  /** The join deadline: one per provider, armed at construction and cleared
   *  by the first accepted hello. Held so a teardown mid-CONNECTING takes it
   *  down too - a browser closes a connecting socket asynchronously, so the
   *  close event cannot be relied on to clear it in time. */
  private deadline: ReturnType<typeof setTimeout> | null = null;
  /** The one ask after a missed deadline (see PROBE_AFTER_DEADLINE_MS). */
  private probeTimer: ReturnType<typeof setTimeout> | null = null;
  private probeSocket: WebSocket | null = null;
  /** Whether ANY connection of this provider ever had a hello accepted. */
  private everAccepted = false;
  private statusValue: CollabStatus = "connecting";
  /** How the last socket of this provider closed; null before any did. */
  private lastCloseValue: CollabClose | null = null;
  /** The server session's epoch, adopted from the first hello. */
  private epoch: string | null = null;
  /** Whether THIS connection's hello has been accepted: no y-sync or
   *  awareness traffic leaves or is answered before that, so a reconnect
   *  can never pour this doc's history into a different server session. */
  private accepted = false;
  /**
   * Whether THIS connection is live: hello accepted AND the room's SyncStep1
   * answered, so whatever this doc holds is already on the socket. Controls
   * go out only then, never ahead of the text.
   */
  private live = false;

  constructor(
    url: string,
    doc: Y.Doc,
    awareness: Awareness,
    handlers: ProviderHandlers,
    socketFactory: SocketFactory = (target) =>
      new WebSocket(collabSocketUrl(target)),
  ) {
    this.url = url;
    this.doc = doc;
    this.awareness = awareness;
    this.handlers = handlers;
    this.socketFactory = socketFactory;
    this.doc.on("update", this.onDocUpdate);
    this.awareness.on("update", this.onAwarenessUpdate);
    // Armed before the first dial and never re-armed: what it bounds is the
    // wait for a session, whatever the sockets underneath it are doing.
    this.deadline = setTimeout(() => {
      this.deadline = null;
      if (this.closed || this.everAccepted) {
        return;
      }
      const neverUpgraded = !this.everConnected;
      this.stop();
      this.setStatus("failed");
      if (neverUpgraded) {
        this.probeOnce();
      }
    }, CONNECT_TIMEOUT_MS);
    window.addEventListener("offline", this.onOffline);
    window.addEventListener("online", this.onOnline);
    this.connect();
  }

  get status(): CollabStatus {
    return this.statusValue;
  }

  /** How the last socket closed (see {@link CollabClose}). */
  get lastClose(): CollabClose | null {
    return this.lastCloseValue;
  }

  /** Whether this connection is live (see `live`). */
  get isLive(): boolean {
    return this.live;
  }

  /** Ask for a save now, or for the receipt of one that landed. Only on a
   *  live connection: false, and nothing sent, otherwise. Watched like an
   *  edit, because its sender waits for the room too. */
  flush(): boolean {
    const sent = this.sendControl({ kind: "flush" });
    if (sent) {
      this.watch();
    }
    return sent;
  }

  /** Resolve a conflict. Only on a live connection: false, and nothing
   *  sent, otherwise, so a choice never meets a room it was not made for. */
  resolve(choice: "mine" | "theirs"): boolean {
    return this.sendControl({ kind: "resolve", choice });
  }

  /**
   * End this provider for good: no more dials, no more frames, no timers
   * left to fire into an owner that has moved on. What status it ends on is
   * the caller's to say - a missed deadline is a failure, an epoch gap is a
   * rebuild - so nothing is announced from here.
   */
  private stop(): void {
    this.closed = true;
    this.live = false;
    window.removeEventListener("offline", this.onOffline);
    window.removeEventListener("online", this.onOnline);
    this.stopCheck();
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    if (this.deadline !== null) {
      clearTimeout(this.deadline);
      this.deadline = null;
    }
    this.socket?.close();
    this.socket = null;
  }

  /**
   * Ask the room once more after a missed deadline, for the `moved` close
   * only: no hello is answered and nothing is sent, so the fallback the
   * owner already shows stays as it is unless the document has moved.
   */
  private probeOnce(): void {
    this.probeTimer = setTimeout(() => {
      this.probeTimer = null;
      const socket = this.socketFactory(this.url);
      this.probeSocket = socket;
      socket.binaryType = "arraybuffer";
      socket.onmessage = (event) => {
        const control = firstControl(new Uint8Array(event.data as ArrayBuffer));
        if (control?.kind === "closed" && control.reason === "moved") {
          this.handlers.onControl(control);
        }
        socket.close();
      };
      socket.onclose = () => {
        if (this.probeSocket === socket) {
          this.probeSocket = null;
        }
      };
    }, PROBE_AFTER_DEADLINE_MS);
  }

  destroy(): void {
    // The goodbye FIRST, while the awareness listener is still attached to
    // relay it and the socket `stop` is about to close is still open; the
    // server also nulls this client on close, so this is a courtesy for the
    // room's latency, not correctness.
    removeAwarenessStates(this.awareness, [this.doc.clientID], "destroy");
    this.doc.off("update", this.onDocUpdate);
    this.awareness.off("update", this.onAwarenessUpdate);
    this.stop();
    if (this.probeTimer !== null) {
      clearTimeout(this.probeTimer);
      this.probeTimer = null;
    }
    this.probeSocket?.close();
    this.probeSocket = null;
  }

  private setStatus(status: CollabStatus): void {
    if (this.statusValue !== status) {
      this.statusValue = status;
      this.handlers.onStatus(status);
    }
  }

  private connect(): void {
    if (this.closed) {
      return;
    }
    const socket = this.socketFactory(this.url);
    this.socket = socket;
    this.synced = false;
    this.accepted = false; // every connection re-earns it from a hello
    this.live = false;
    socket.binaryType = "arraybuffer";
    socket.onopen = () => {
      this.everConnected = true;
      this.setStatus("connected");
      // The retry ladder is NOT reset here: an open socket is only a TCP
      // success. A daemon that accepts and drops (or a session closed right
      // after the upgrade with an ordinary code) would pin the wait at its
      // lowest rung and hammer the server several times a second forever.
      // The reset lives where a hello is accepted, so "success" means a
      // session this doc can actually use - and so does the join deadline's
      // release, or a socket that opens and dies before greeting would buy
      // itself another full deadline on every retry.
      // Deliberately NOTHING else: the y-sync handshake waits for the
      // server's hello (see greet), or a reconnect onto a restarted daemon
      // would answer the fresh session's SyncStep1 with this doc's whole
      // unrelated history and duplicate the text for the entire room.
    };
    socket.onmessage = (event) => {
      this.receive(new Uint8Array(event.data as ArrayBuffer));
    };
    socket.onclose = (event) => {
      this.lost({ code: event.code, reason: event.reason ?? "" });
    };
    socket.onerror = () => {
      // onclose follows; nothing to do here.
    };
    if (this.everAccepted) {
      // The join deadline is gone by now, and a dial can hang, or open and
      // never greet: each gets as long as a first join has.
      this.awaitHello();
    }
  }

  /** The connection is gone, by its own close or by a check without an
   *  answer: say so, and dial again unless the close was for good. */
  private lost(close: CollabClose): void {
    this.socket = null;
    this.live = false;
    this.rounds = 0;
    this.unasked = false;
    this.stopCheck();
    if (this.closed) {
      return;
    }
    this.lastCloseValue = close;
    this.handlers.onClose?.(close);
    if (close.code >= 4400 && close.code <= 4499) {
      // Permanent by convention: auth revoked, engram gone.
      this.stop();
      this.setStatus("failed");
      return;
    }
    this.setStatus(this.everConnected ? "reconnecting" : "connecting");
    const wait =
      Math.min(BACKOFF_CAP_MS, BACKOFF_BASE_MS * 2 ** this.retries) *
      (0.5 + Math.random() * 0.5);
    this.retries += 1;
    this.timer = setTimeout(this.dial, wait);
  }

  private dial = (): void => {
    this.timer = null;
    this.connect();
  };

  private onOnline = (): void => {
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.dial();
    }
  };

  private onOffline = (): void => {
    if (this.live) {
      this.ask(OFFLINE_ANSWER_MS);
    }
  };

  private stopCheck(): void {
    this.asked = false;
    if (this.answerTimer !== null) {
      clearTimeout(this.answerTimer);
      this.answerTimer = null;
    }
  }

  private awaitHello = (): void => {
    this.expect(CONNECT_TIMEOUT_MS, this.awaitHello);
  };

  /** Something was sent that waits for its receipt. */
  private watch(): void {
    this.rounds = ASK_ROUNDS;
    this.unasked = true;
    this.askSoon();
  }

  /** The room said what became of the text it had by then. What was sent
   *  since the last question may be younger, so that gets one more. */
  private settle(): void {
    this.rounds = this.unasked ? 1 : 0;
    if (this.rounds === 0) {
      this.stopCheck();
    }
  }

  /** Ask in a while, unless a check runs already: typing on does not put it
   *  off, and neither does a frame that comes before the question. */
  private askSoon(): void {
    this.answerTimer ??= setTimeout(() => {
      this.ask(ANSWER_MS);
    }, ANSWER_MS);
  }

  /** Ask the room for its state, and expect any frame within `wait`. */
  private ask(wait: number): void {
    this.rounds = Math.max(0, this.rounds - 1);
    this.unasked = false;
    this.sendStep1();
    this.expect(wait, () => {
      this.ask(ANSWER_MS);
    });
    this.asked = true;
  }

  /** Give the socket up after `wait`, unless `stopCheck` comes first. `again`
   *  runs instead when the timer came too late to judge. */
  private expect(wait: number, again: () => void): void {
    this.stopCheck();
    const due = Date.now() + wait;
    const unsent = this.socket?.bufferedAmount ?? 0;
    const sent = this.sentBytes;
    this.answerTimer = setTimeout(() => {
      const left = this.socket?.bufferedAmount ?? 0;
      if (Date.now() - due > LATE_MS) {
        again();
      } else if (left > 0 && left < unsent + this.sentBytes - sent) {
        // A big paste on a slow line: the question still waits behind it, and
        // the line moves. An empty buffer says nothing: a browser empties it
        // just after the send, network or not. So a line whose last bytes
        // left the browser right before this look is given up although it
        // moves; the next connection then carries the text.
        const { asked } = this;
        this.expect(wait, again);
        this.asked = asked;
      } else {
        this.giveUp();
      }
    }, wait);
  }

  /** Drop a socket that does not answer. The browser may report its close
   *  much later, so its handlers go first: this connection ends once. */
  private giveUp(): void {
    const socket = this.socket;
    if (socket !== null) {
      socket.onopen = null;
      socket.onmessage = null;
      socket.onclose = null;
      socket.onerror = null;
      socket.close();
    }
    this.lost({ code: 1006, reason: "" });
  }

  private sendStep1(): void {
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, MESSAGE_SYNC);
    syncProtocol.writeSyncStep1(encoder, this.doc);
    this.send(encoding.toUint8Array(encoder));
  }

  /** Our side of the handshake, sent only once a hello is accepted: the
   *  y-websocket choreography of our SyncStep1, then our own presence. */
  private greet(): void {
    this.sendStep1();
    if (this.awareness.getLocalState() !== null) {
      this.sendPresence([this.doc.clientID]);
    }
  }

  private sendPresence(clients: number[]): void {
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, MESSAGE_AWARENESS);
    encoding.writeVarUint8Array(
      encoder,
      encodeAwarenessUpdate(this.awareness, clients),
    );
    this.send(encoding.toUint8Array(encoder));
  }

  private receive(frame: Uint8Array): void {
    if (this.closed) {
      // A frame the browser had already queued when this provider was torn
      // down. Answering it would fire onEpochGap or onControl into an owner
      // that has moved on, and make it rebuild a second time.
      return;
    }
    if (this.asked) {
      this.stopCheck(); // any frame shows that the connection is alive
      if (this.rounds > 0) {
        this.askSoon();
      }
    }
    const decoder = decoding.createDecoder(frame);
    // Several protocol messages may share one WS frame.
    while (decoding.hasContent(decoder)) {
      const messageType = decoding.readVarUint(decoder);
      if (messageType === MESSAGE_CONTROL) {
        const payload = decoding.readVarUint8Array(decoder);
        let control: CollabControl;
        try {
          control = JSON.parse(
            new TextDecoder().decode(payload),
          ) as CollabControl;
        } catch {
          continue; // an unreadable control is dropped; the stream goes on
        }
        if (control.kind === "hello") {
          if (this.epoch !== null && control.epoch !== this.epoch) {
            // A different server session. Its SyncStep1 sits later in this
            // very frame; stop HERE, never answer it, and end this provider
            // for good - the owner rebuilds a fresh doc around the new
            // epoch, and the old text survives in the owner's draft.
            this.stop();
            this.handlers.onEpochGap();
            return;
          }
          this.epoch = control.epoch;
          this.accepted = true;
          // A usable session is what earns the ladder's reset (see onopen)
          // and the end of the join deadline.
          this.everAccepted = true;
          if (this.deadline !== null) {
            clearTimeout(this.deadline);
            this.deadline = null;
          }
          this.retries = 0;
          this.stopCheck();
          this.greet();
        } else if (
          control.kind === "saved" ||
          control.kind === "save-failed" ||
          control.kind === "conflict"
        ) {
          this.settle();
        }
        this.handlers.onControl(control);
        continue;
      }
      if (!this.accepted) {
        // No y-sync before the epoch handshake. The greeting always leads
        // with hello, so anything else this early is not for this doc;
        // stop the frame unanswered.
        return;
      }
      switch (messageType) {
        case MESSAGE_SYNC: {
          const reply = encoding.createEncoder();
          encoding.writeVarUint(reply, MESSAGE_SYNC);
          const syncType = syncProtocol.readSyncMessage(
            decoder,
            reply,
            this.doc,
            this,
          );
          if (encoding.length(reply) > 1) {
            this.send(encoding.toUint8Array(reply));
          }
          if (syncType === syncProtocol.messageYjsSyncStep1 && !this.live) {
            // Our answer to the room's SyncStep1 carries everything typed
            // while away; from here a control is ordered after the text.
            this.live = true;
            this.handlers.onLive?.();
          }
          if (syncType === syncProtocol.messageYjsSyncStep2 && !this.synced) {
            this.synced = true;
            this.handlers.onSynced();
          }
          break;
        }
        case MESSAGE_AWARENESS: {
          applyAwarenessUpdate(
            this.awareness,
            decoding.readVarUint8Array(decoder),
            this,
          );
          break;
        }
        case MESSAGE_QUERY_AWARENESS: {
          this.sendPresence([...this.awareness.getStates().keys()]);
          break;
        }
        default:
          // Auth (2) and anything newer: nothing to do, and the lib0 framing
          // means we cannot skip an unknown body reliably - stop this frame.
          return;
      }
    }
  }

  private onDocUpdate = (update: Uint8Array, origin: unknown): void => {
    if (origin === this) {
      return; // a remote update we just applied; never echo it back
    }
    if (!this.accepted) {
      // Local typing before (or during) the epoch handshake stays local;
      // the SyncStep1/SyncStep2 exchange after acceptance delivers it.
      return;
    }
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, MESSAGE_SYNC);
    syncProtocol.writeUpdate(encoder, update);
    this.send(encoding.toUint8Array(encoder));
    if (this.live) {
      this.watch();
    }
  };

  private onAwarenessUpdate = (
    changes: { added: number[]; updated: number[]; removed: number[] },
    origin: unknown,
  ): void => {
    if (!this.accepted) {
      return;
    }
    if (origin === this) {
      const own = this.doc.clientID;
      if (
        changes.removed.includes(own) &&
        this.awareness.getLocalState() !== null
      ) {
        // The server ended this person's old connection, and took out the id
        // that this one still uses.
        this.sendPresence([own]);
      }
      return;
    }
    this.sendPresence([
      ...changes.added,
      ...changes.updated,
      ...changes.removed,
    ]);
  };

  private send(bytes: Uint8Array): void {
    if (this.socket !== null && this.socket.readyState === 1) {
      // lib0 types its buffers over `ArrayBufferLike`, which includes the
      // SharedArrayBuffer `send` refuses; every encoder here allocates a
      // plain ArrayBuffer, so the narrowing is a fact, not a hope.
      this.socket.send(bytes as Uint8Array<ArrayBuffer>);
      this.sentBytes += bytes.length;
    }
  }

  private sendControl(control: { kind: string; choice?: string }): boolean {
    if (!this.live) {
      return false;
    }
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, MESSAGE_CONTROL);
    encoding.writeVarUint8Array(
      encoder,
      new TextEncoder().encode(JSON.stringify(control)),
    );
    this.send(encoding.toUint8Array(encoder));
    return true;
  }
}
