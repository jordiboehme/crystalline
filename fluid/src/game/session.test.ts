/**
 * The session: loading places, travelling between them, and the keys that
 * belong to the session rather than to a single room.
 *
 * jsdom has no WebGL, so every session here gets a stub renderer through the
 * `createRenderer` seam and never asks the canvas for a context. The loop
 * runs on a hand-cranked clock (`frames`), so a tick happens only when a
 * test asks for one. The client is a real `QueryClient` with only `api`
 * stubbed, and `navigate` writes the URL the way the router would, so "the
 * URL already shows this place" is tested against a real location.
 */

import { QueryClient } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import type { ChangeEvent, EngramChange } from "../api/events";
import { COALESCE_MS } from "../events/ChangeStreamProvider";
import {
  placeCue,
  type Cue,
  type PropSound,
  type SoundSink,
} from "./audio/cues";
import { propPatch } from "./audio/effects";
import { patchLength } from "./audio/patch";
import { ANSWER_WAIT_MS, answers } from "./audio/signature";
import type { Answer } from "../test/harness";
import { answersFor, domainsResponse } from "../test/harness";
import { CHEAT_GAP_TICKS } from "./core/cheat";
import { RELOCK_DELAY_MS } from "./core/input";
import { TICK_MS, type Clock } from "./core/loop";
import { prefetchPlace } from "./data/source";
import type { LoadedStation } from "./data/station";
import {
  addressOfGameLocation,
  domainOf,
  fluidRouteOfStation,
  gameRouteOf,
  sameStation,
  stationOfPlace,
} from "./paths";
import {
  BLINK_CHANNELS,
  BLINK_GROUPS,
  GRAVITY_GROUP,
  bankSlot,
  createBlink,
} from "./render/blink";
import type { Camera, Renderer } from "./render/renderer";
import {
  INVERT_KEY,
  LIFT_RIDE_MS,
  LOOK_NOTICE_MS,
  LISTING_WAIT_MS,
  NOTICE_MS,
  RECONFIGURING,
  RESHAPE_MIN_MS,
  SNOW_LINE_MAX_S,
  SNOW_LINE_S,
  SNOW_REST_S,
  UP_LATCH_CLEAR,
  createSession,
  type HudSink,
  type PlaceLoader,
  type RendererFactory,
  type Session,
  type SessionOptions,
  spaceTarget,
  type SpaceView,
} from "./session";
import { RING_S, lastThud } from "./ripple";
import { boxFocus, boxFront, type DomainRow } from "./world/box";
import { airlockRoom } from "./world/airlock";
import { atConsoleExit, consoleRoom } from "./world/consoleRoom";
import {
  CANNED_BRIDGE,
  CANNED_BRIDGE_DATA,
  CANNED_DECK,
  CANNED_DOMAINS,
  CANNED_HANGAR,
  CANNED_HUB,
  CANNED_WORKSHOP,
  cannedDeckRoom,
  galleryRoom,
  heroHallRoom,
  liftsHallRoom,
  variantsHallRoom,
} from "./world/canned";
import { generateDeck, type DeckRow } from "./world/deck";
import { ACCESS_DENIED, NOT_FOUND, generateRoom } from "./world/generate";
import { LIFT_WORDS } from "./world/lifts";
import {
  ARRIVAL_DISTANCE,
  REACH,
  focusOf,
  isReadingKind,
  wallFacingSpawn,
  wallPoint,
} from "./world/interact";
import {
  computerFocus,
  computersOf,
  gravityConsolesOf,
  heroPoint,
  roomReading,
  type ComputerPoint,
} from "./world/reading";
import { FLIGHT_S } from "./world/flight";
import { CAN_S } from "./timing";
import { propUsesOf } from "./world/propUse";
import { poseKey } from "./render/models/common";
import { insideKey } from "./render/models/curios/vault";
import { REST_POSE } from "./render/parts";
import { FLASH_PAUSE_S, FLASH_PEAK, FLASH_PEAK_DARK } from "./render/flash";
import { curioMid, hostSurfaces, SWORD_HILT_MID } from "./world/curios";
import { dressingSites, wallAnchor } from "./world/sites";
import {
  ESCAPE_KEY,
  OUTSIDE_IDS,
  escapeFits,
  type OutsideId,
} from "./world/escape";
import { handleOf } from "./render/handles";
import { spotView } from "./dev/spots";
import { faultSeed, planRun, type FaultFrame } from "./world/malfunction";
import {
  EYE_HEIGHT,
  HOVER_LIFT,
  MAX_PITCH,
  PLAYER_RADIUS,
  blockersFor,
  freeSpot,
  headBob,
  spawnPlayer,
  stepPlayer,
  type Intent,
  type Player,
} from "./world/move";
import { isFloor } from "./world/layout";
import {
  DIP_SWAP_MS,
  FLICKER_MS,
  darkened,
  diffRooms,
  settleSpot,
} from "./world/diff";
import { withHallHeroes } from "./world/hangar";
import { roomFor } from "./world/station";
import type {
  Curio,
  Prop,
  Fixture,
  Hero,
  PlaceInput,
  RoomSpec,
  StationAddress,
} from "./world/types";
import { CELL } from "./world/units";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

/**
 * The kind of fixture a room `roomFor` builds puts the player in front of,
 * or null for the room's own spawn: a seam for the live-change tests,
 * which need a terminal or a door in reach without walking there. `edit`,
 * when set, changes the room `roomFor` built after that (the computer
 * tests put a curio in it), and `dark` the room `darkened` made of it.
 */
const facing = vi.hoisted(() => ({
  kind: null as "terminal" | "door" | "machine" | "poster" | null,
  edit: null as ((room: RoomSpec) => RoomSpec) | null,
  dark: null as ((room: RoomSpec) => RoomSpec) | null,
}));

vi.mock("./world/diff", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./world/diff")>();
  return {
    ...actual,
    darkened: (...args: Parameters<typeof actual.darkened>) => {
      const dark = actual.darkened(...args);
      return facing.dark === null ? dark : facing.dark(dark);
    },
  };
});

vi.mock("./world/station", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./world/station")>();
  const { wallFacingSpawn } = await import("./world/interact");
  return {
    ...actual,
    roomFor: (...args: Parameters<typeof actual.roomFor>) => {
      const built = actual.roomFor(...args);
      const fixture = built.room.fixtures.find((f) => f.kind === facing.kind);
      const faced =
        fixture === undefined
          ? built
          : {
              ...built,
              room: { ...built.room, spawn: wallFacingSpawn(fixture.slot) },
            };
      if (facing.edit === null) return faced;
      return { ...faced, room: facing.edit(faced.room) };
    },
  };
});

/** The player and the weight of the heavy bob the last frame was drawn with. */
const eyeCall = vi.hoisted(() => ({
  player: null as Player | null,
  weight: 0,
}));

vi.mock("./world/move", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./world/move")>();
  return {
    ...actual,
    hoverEye: (...args: Parameters<typeof actual.hoverEye>) => {
      eyeCall.player = args[0];
      eyeCall.weight = args[4] ?? 0;
      return actual.hoverEye(...args);
    },
  };
});

vi.mock("./data/source", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./data/source")>();
  return { ...actual, prefetchPlace: vi.fn(actual.prefetchPlace) };
});

const apiMock = vi.mocked(api);
const prefetchMock = vi.mocked(prefetchPlace);

/** A detail payload in the engine's own shape, with one section. */
function detailResponse(
  permalink: string,
  title: string,
  relations: unknown[] = [],
) {
  return {
    domain: "eng",
    permalink,
    title,
    path: `${permalink}.md`,
    url: `crystalline://eng/${permalink}`,
    content: `# ${title}\n\n## Notes\n\nSomething worth keeping.\n`,
    checksum: "c0ffee",
    frontmatter: {
      engram_type: "decision",
      title,
      status: "stable",
      tags: [],
      extra: {},
    },
    observations: [],
    relations,
    links: [],
    inbound: { count: 0, refs: [] },
  };
}

const EMPTY_INBOUND = {
  total: 0,
  page: 1,
  limit: 24,
  count: 0,
  types: [],
  hits: [],
};

/** A graph of the one node the room is about. */
function graphOf(permalink: string, title: string) {
  return {
    nodes: [{ id: 1, domain: "eng", permalink, title }],
    edges: [],
    truncated: false,
  };
}

/** Every route a load of alpha or beta asks for, overridable. */
function serve(routes: Record<string, Answer> = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/domains": domainsResponse,
      "/graph": (path) =>
        path.includes("beta")
          ? graphOf("beta", "Beta")
          : graphOf("alpha", "Alpha"),
      "/domains/eng/engrams/alpha": () => detailResponse("alpha", "Alpha"),
      "/domains/eng/engrams/beta": () => detailResponse("beta", "Beta"),
      "/domains/eng/inbound/alpha": () => EMPTY_INBOUND,
      "/domains/eng/inbound/beta": () => EMPTY_INBOUND,
      ...routes,
    }),
  );
}

/** A promise and the function that settles it. */
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

/** A renderer that records what it was asked to do. */
function stubRenderer() {
  return {
    setRoom: vi.fn<Renderer["setRoom"]>(),
    setGone: vi.fn<Renderer["setGone"]>(),
    setOutside: vi.fn<Renderer["setOutside"]>(),
    resize: vi.fn<Renderer["resize"]>(),
    draw: vi.fn<Renderer["draw"]>(),
    dispose: vi.fn<Renderer["dispose"]>(),
  };
}

/** A HUD sink whose every writer is a spy. */
function stubHud() {
  return {
    prompt: vi.fn<HudSink["prompt"]>(),
    status: vi.fn<HudSink["status"]>(),
    frame: vi.fn<HudSink["frame"]>(),
    notice: vi.fn<HudSink["notice"]>(),
    connector: vi.fn<HudSink["connector"]>(),
    reader: vi.fn<HudSink["reader"]>(),
  };
}

/**
 * A sound sink that records every cue, and answers `toggleMute` from
 * `mutes` in turn and `toggleAmbience` from `ambience` in turn (false once
 * they run out).
 */
function recordSound(
  mutes: readonly boolean[] = [],
  ambience: readonly boolean[] = [],
) {
  const cues: Cue[] = [];
  let next = 0;
  let nextAmbience = 0;
  const sink = {
    cue: vi.fn<SoundSink["cue"]>((c) => {
      cues.push(c);
    }),
    toggleMute: vi.fn<SoundSink["toggleMute"]>(() => mutes[next++] ?? false),
    toggleAmbience: vi.fn<SoundSink["toggleAmbience"]>(
      () => ambience[nextAmbience++] ?? false,
    ),
  };
  return { cues, sink };
}

let client: QueryClient;
let renderer: ReturnType<typeof stubRenderer>;
let hud: ReturnType<typeof stubHud>;
let navigate: ReturnType<typeof vi.fn<(path: string) => void>>;
let openFluid: ReturnType<typeof vi.fn<(path: string) => void>>;
let sessions: Session[];
let now: number;
let pending: ((t: number) => void) | null;
/** The canvas of the newest session `start` made. */
let lastCanvas: HTMLCanvasElement | null = null;

/** The hand-cranked clock the loop runs on. */
const clock: Clock = {
  now: () => now,
  request(cb) {
    pending = cb;
    return 1;
  },
  cancel() {
    pending = null;
  },
};

/** Runs `n` frames of one tick each. */
function frames(n: number) {
  for (let i = 0; i < n; i++) {
    now += TICK_MS;
    const cb = pending;
    pending = null;
    cb?.(now);
  }
}

/**
 * A new session with the stubs of this test, on a fresh canvas unless one
 * is given, and with a factory that hands out `renderer` unless one is.
 */
function start(
  options: {
    client?: QueryClient | null;
    canvas?: HTMLCanvasElement;
    factory?: RendererFactory;
    load?: PlaceLoader;
    onLevels?: (open: boolean) => void;
    consoleRoom?: SessionOptions["consoleRoom"];
    onLift?: SessionOptions["onLift"];
    onPause?: SessionOptions["onPause"];
    sound?: SessionOptions["sound"];
  } = {},
): Session {
  const factory: RendererFactory =
    options.factory ??
    (() => ({
      renderer,
      color: "rgba8",
    }));
  lastCanvas = options.canvas ?? document.createElement("canvas");
  const session = createSession({
    canvas: lastCanvas,
    client: options.client === undefined ? client : options.client,
    hud,
    navigate,
    openFluid,
    forceRgba8: false,
    createRenderer: factory,
    clock,
    ...(options.load === undefined ? {} : { load: options.load }),
    ...(options.onLevels === undefined ? {} : { onLevels: options.onLevels }),
    ...(options.consoleRoom === undefined
      ? {}
      : { consoleRoom: options.consoleRoom }),
    ...(options.onLift === undefined ? {} : { onLift: options.onLift }),
    ...(options.onPause === undefined ? {} : { onPause: options.onPause }),
    ...(options.sound === undefined ? {} : { sound: options.sound }),
  });
  sessions.push(session);
  return session;
}

/** The rooms `setRoom` was handed, by permalink. */
function roomsSet(): string[] {
  return renderer.setRoom.mock.calls.map(([room]: [RoomSpec]) => {
    return room.permalink;
  });
}

/** The camera of the last frame drawn. */
function lastCamera(): Camera {
  const call = renderer.draw.mock.calls.at(-1);
  if (call === undefined) throw new Error("nothing drawn");
  return call[0];
}

/**
 * Moves the mouse `dy` pixels (negative is forward, which looks up) with
 * the pointer locked to the newest session's canvas, then unlocks it.
 */
function mouseLook(dy: number) {
  Object.defineProperty(document, "pointerLockElement", {
    configurable: true,
    get: () => lastCanvas,
  });
  document.dispatchEvent(new MouseEvent("mousemove", { movementY: dy }));
  Reflect.deleteProperty(document, "pointerLockElement");
}

function key(type: "keydown" | "keyup", code: string, repeat = false) {
  window.dispatchEvent(new KeyboardEvent(type, { code, repeat }));
}

/** Types a word by `KeyboardEvent.code`, each letter pressed and released. */
function type(word: string) {
  for (const ch of word) {
    const code = `Key${ch.toUpperCase()}`;
    key("keydown", code);
    key("keyup", code);
  }
}

/** Lets every settled promise run its callbacks. */
async function flush() {
  for (let i = 0; i < 10; i++) await Promise.resolve();
  await new Promise((r) => setTimeout(r, 0));
}

beforeEach(() => {
  apiMock.mockReset();
  prefetchMock.mockClear();
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  renderer = stubRenderer();
  hud = stubHud();
  navigate = vi.fn((path: string) => {
    window.history.replaceState(null, "", path);
  });
  openFluid = vi.fn();
  sessions = [];
  facing.kind = null;
  facing.edit = null;
  facing.dark = null;
  now = 0;
  pending = null;
  window.history.replaceState(null, "", "/");
  window.localStorage.clear();
});

afterEach(() => {
  for (const s of sessions) s.dispose();
  vi.restoreAllMocks();
  client.clear();
  window.localStorage.clear();
});

/**
 * `room` (the hero hall unless given) shown at `at` (the hall's own
 * address unless given) with the player at its first police box's front,
 * and that box's hero index.
 *
 * `spotView`'s own front spot stands about 2.48 m out (`FRAME_BASE` plus
 * `FRAME_SCALE` times the box's 1.3 m footprint), farther than `REACH`
 * (2.2 m), so the box would never come into focus there. The spawn is
 * put `REACH - 0.4` m out along `boxFront`'s own frame instead.
 */
function standAtBox(
  session: Session,
  room: RoomSpec = heroHallRoom(),
  at: StationAddress = HALL_ADDRESS,
): number {
  const index = room.heroes.findIndex((h) => h.kind === "police-box");
  if (index < 0) throw new Error("no police box in the hero hall");
  const front = boxFront(room.heroes[index]!);
  const dist = REACH - 0.4;
  const wx = front.x + front.inward[0] * dist;
  const wz = front.z + front.inward[1] * dist;
  const spawn = {
    x: wx / CELL - 0.5,
    y: wz / CELL - 0.5,
    yaw: Math.atan2(front.inward[0], front.inward[1]),
  };
  session.showRoom({ ...room, spawn }, { pitch: 0 }, at);
  frames(1);
  return index;
}

/** The hero hall's own address: the room the box tests stand a box in. */
const HALL_ADDRESS: StationAddress = {
  kind: "engram",
  domain: heroHallRoom().domain,
  permalink: heroHallRoom().permalink,
};

/** An engram's station address. */
const engramAt = (domain: string, permalink: string): StationAddress => ({
  kind: "engram",
  domain,
  permalink,
});

/** The domain of the address the session stands at, null for none. */
const domainNow = (session: Session): string | null =>
  session.current === null ? null : domainOf(session.current);

/** `room` with a hoverboard `ahead` metres in front of its spawn. */
function withBoard(room: RoomSpec, ahead = 1.2): RoomSpec {
  const board: Hero = {
    kind: "hoverboard",
    variant: 0,
    x: room.spawn.x + 0.5 - (Math.sin(room.spawn.yaw) * ahead) / CELL,
    y: room.spawn.y + 0.5 - (Math.cos(room.spawn.yaw) * ahead) / CELL,
    turn: 0,
    seed: 1,
  };
  return { ...room, heroes: [...room.heroes, board] };
}

/** The index of the last hoverboard of `room`: the one `withBoard` added. */
const boardOf = (room: RoomSpec) =>
  room.heroes.findLastIndex((h) => h.kind === "hoverboard");

/** Every `hover` cue of `cues` in order: on is true. */
const hovers = (cues: readonly Cue[]) =>
  cues.flatMap((c) => (c.kind === "hover" ? [c.on] : []));

/** Space pressed and released over one tick. */
function tapSpace() {
  key("keydown", "Space");
  frames(1);
  key("keyup", "Space");
}

/**
 * Glides the rider about 0.8 m ahead (three ticks of W, then the long
 * glide) and waits until they as good as stand: from `ON_BOARD` metres in
 * front of it to right over the board's own place.
 */
function glideOver() {
  key("keydown", "KeyW");
  frames(3);
  key("keyup", "KeyW");
  frames(100);
}

/** How far ahead `withBoard` puts the board for `glideOver` to reach it. */
const ON_BOARD = 0.85;

/** The eye's height in the last frame drawn. */
const eyeHeight = () => lastCamera().eye[1];

/** The heroes that were gone the last time the renderer was told. */
const lastGone = () => [...(renderer.setGone.mock.calls.at(-1)?.[0] ?? [])];

/** Whether the last frame left hero `index` out (a null pose), or posed it. */
const poseOf = (index: number) =>
  renderer.draw.mock.calls.at(-1)?.[6].poses.get(`heroes:${String(index)}`);

/** The pose of curio `index` in the last frame: undefined at rest. */
const bladeOf = (index: number) =>
  renderer.draw.mock.calls.at(-1)?.[6].poses.get(`curios:${String(index)}`);

/** The gain of `group` of the gravity bank in the last frame. */
const gravityGain = (group: number) =>
  renderer.draw.mock.calls.at(-1)?.[5][
    bankSlot("gravity") * BLINK_GROUPS + group
  ];

/** What the gravity consoles' readouts said in the last frame. */
const readout = () => {
  const [both, rest, on] = [
    GRAVITY_GROUP.both,
    GRAVITY_GROUP.rest,
    GRAVITY_GROUP.on,
  ].map(gravityGain);
  if (both !== 1 || rest === on) return "neither";
  return on === 1 ? "300G" : "1G";
};

/** Every `prop` cue of `cues` in order, by its sound. */
const propSounds = (cues: readonly Cue[]) =>
  cues.flatMap((c) => (c.kind === "prop" ? [c.sound] : []));

/** `room` with a flying cloud `ahead` metres in front of its spawn, behind it when below 0. */
function withCloud(room: RoomSpec, ahead = 1.8): RoomSpec {
  const cloud: Hero = {
    kind: "flying-cloud",
    variant: 0,
    x: room.spawn.x + 0.5 - (Math.sin(room.spawn.yaw) * ahead) / CELL,
    y: room.spawn.y + 0.5 - (Math.cos(room.spawn.yaw) * ahead) / CELL,
    turn: 0,
    seed: 1,
  };
  return { ...room, heroes: [...room.heroes, cloud] };
}

/** The index of the cloud of `room`. */
const cloudOf = (room: RoomSpec) =>
  room.heroes.findIndex((h) => h.kind === "flying-cloud");

/** Turns the player round by the keys: 37 ticks at 3 radians a second. */
function turnRound() {
  key("keydown", "ArrowLeft");
  frames(37);
  key("keyup", "ArrowLeft");
}

/** A media query that asks for reduced motion while `state.on`. */
function stubReducedMotion(state: { on: boolean }) {
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() {
      return query.includes("reduced-motion") && state.on;
    },
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  }));
}

/** Whether the player's circle at (x, z) overlaps a blocker of `room`. */
const inBlocker = (room: RoomSpec, [x, z]: readonly [number, number]) =>
  blockersFor(room).some(
    (b) =>
      Math.hypot(
        x - Math.max(b.x0, Math.min(x, b.x1)),
        z - Math.max(b.z0, Math.min(z, b.z1)),
      ) <
      PLAYER_RADIUS - 1e-6,
  );

/** The door fractions the last frame was drawn with. */
const lastDoors = () =>
  renderer.draw.mock.calls.at(-1)?.[3] ?? new Map<string, number>();

describe("go", () => {
  it("loads the place and navigates to its game route once", async () => {
    serve();
    const session = start();
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    expect(hud.connector).toHaveBeenLastCalledWith(true, "alpha");
    await vi.waitFor(() => {
      expect(navigate).toHaveBeenCalledTimes(1);
    });
    expect(navigate).toHaveBeenCalledWith("/%CF%80/d/eng/e/alpha");
    expect(roomsSet()).toEqual(["alpha"]);
    expect(session.current).toEqual(engramAt("eng", "alpha"));
    expect(hud.connector).toHaveBeenLastCalledWith(false, "alpha");
  });

  it("lets a second go win over one still in flight", async () => {
    const alpha = deferred<unknown>();
    serve({ "/domains/eng/engrams/alpha": () => alpha.promise });
    const session = start();
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    session.go({ kind: "engram", domain: "eng", permalink: "beta" });
    await vi.waitFor(() => {
      expect(navigate).toHaveBeenCalledTimes(1);
    });
    alpha.resolve(detailResponse("alpha", "Alpha"));
    await flush();
    expect(navigate).toHaveBeenCalledTimes(1);
    expect(navigate).toHaveBeenCalledWith("/%CF%80/d/eng/e/beta");
    expect(roomsSet()).toEqual(["beta"]);
    expect(session.current).toEqual(engramAt("eng", "beta"));
  });

  it("drops a load that settles after dispose", async () => {
    const alpha = deferred<unknown>();
    serve({ "/domains/eng/engrams/alpha": () => alpha.promise });
    const session = start();
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    session.dispose();
    // Nothing reaches the HUD once the session is gone.
    for (const writer of Object.values(hud)) writer.mockClear();
    alpha.resolve(detailResponse("alpha", "Alpha"));
    await flush();
    frames(5);
    expect(navigate).not.toHaveBeenCalled();
    expect(renderer.setRoom).not.toHaveBeenCalled();
    for (const writer of Object.values(hud)) {
      expect(writer).not.toHaveBeenCalled();
    }
  });

  it("takes the connector down when disposed while loading", () => {
    serve({ "/domains/eng/engrams/alpha": () => new Promise(() => {}) });
    const session = start();
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    session.dispose();
    expect(hud.connector).toHaveBeenLastCalledWith(false, "alpha");
    expect(hud.reader).toHaveBeenLastCalledWith(null);
  });

  it("keeps the connector as it is while loading, whatever digit is pressed", () => {
    // Mutation caught: a look key read again while a place loads (the
    // connector would be redrawn).
    serve({ "/domains/eng/engrams/alpha": () => new Promise(() => {}) });
    const session = start();
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    expect(hud.connector).toHaveBeenLastCalledWith(true, "alpha");
    const calls = hud.connector.mock.calls.length;
    for (const code of ["Digit1", "Digit2", "Digit3", "Digit4"]) {
      key("keydown", code);
      frames(1);
      key("keyup", code);
    }
    expect(hud.connector.mock.calls.length).toBe(calls);
    expect(hud.connector).toHaveBeenLastCalledWith(true, "alpha");
  });

  it("warms the cache once for the place behind a door the player walks up to", async () => {
    serve({
      "/domains/eng/engrams/alpha": () =>
        detailResponse("alpha", "Alpha", [
          {
            line: 3,
            rel_type: "depends_on",
            resolved: true,
            target: { domain: null, target: "Beta" },
          },
        ]),
      "/graph": () => ({
        nodes: [
          { id: 1, domain: "eng", permalink: "alpha", title: "Alpha" },
          { id: 2, domain: "eng", permalink: "beta", title: "Beta" },
        ],
        edges: [{ from: 1, to: 2, rel_type: "depends_on" }],
        truncated: false,
      }),
    });
    const session = start();
    // Back from beta through a hatch: the player arrives 1.6 m in front of
    // the door to beta, well inside the approach distance.
    session.go(
      { kind: "engram", domain: "eng", permalink: "alpha" },
      {
        via: "hatch",
        from: { kind: "engram", domain: "eng", permalink: "beta" },
      },
    );
    await vi.waitFor(() => {
      expect(session.current).toEqual(engramAt("eng", "alpha"));
    });
    expect(prefetchMock).not.toHaveBeenCalled();
    frames(20);
    expect(prefetchMock).toHaveBeenCalledTimes(1);
    expect(prefetchMock).toHaveBeenCalledWith(client, "eng", "beta");
  });

  it("stays in the current room with ACCESS DENIED on a 403", async () => {
    serve({
      "/domains/eng/engrams/beta": () => {
        throw new ApiProblem(403, "no", "denied");
      },
    });
    const session = start();
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    await vi.waitFor(() => {
      expect(session.current).toEqual(engramAt("eng", "alpha"));
    });
    session.go({ kind: "engram", domain: "eng", permalink: "beta" });
    await vi.waitFor(() => {
      expect(hud.notice).toHaveBeenCalledWith("ACCESS DENIED");
    });
    expect(session.current).toEqual(engramAt("eng", "alpha"));
    expect(roomsSet()).toEqual(["alpha"]);
    expect(navigate).toHaveBeenCalledTimes(1);
  });

  it("shows SIGNAL LOST and ?FILE NOT FOUND for the other failed answers", async () => {
    serve({
      "/domains/eng/engrams/alpha": () => {
        throw new ApiProblem(404, "no", "missing");
      },
      "/domains/eng/engrams/beta": () => {
        throw new ApiProblem(0, "no", "offline");
      },
    });
    const session = start();
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    await vi.waitFor(() => {
      expect(hud.notice).toHaveBeenCalledWith("?FILE NOT FOUND");
    });
    session.go({ kind: "engram", domain: "eng", permalink: "beta" });
    await vi.waitFor(() => {
      expect(hud.notice).toHaveBeenCalledWith("SIGNAL LOST");
    });
    expect(session.current).toBe(null);
    expect(renderer.setRoom).not.toHaveBeenCalled();
  });

  it("does not navigate to the address the URL already shows", async () => {
    serve();
    // Set with the raw character rather than its encoding: jsdom's own URL
    // parser normalizes it to `%CF%80` in `window.location.pathname` exactly
    // as a real browser would, which is the fact `gameRouteOf` is built
    // to agree with (see `paths.ts`). If it built from the raw character
    // instead, this comparison in `session.ts` would never see the two
    // sides as equal, and `navigate` would fire below when it must not.
    window.history.replaceState(null, "", "/π/d/eng/e/alpha");
    expect(window.location.pathname).toBe("/%CF%80/d/eng/e/alpha");
    const session = start();
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    await vi.waitFor(() => {
      expect(session.current).toEqual(engramAt("eng", "alpha"));
    });
    expect(roomsSet()).toEqual(["alpha"]);
    expect(navigate).not.toHaveBeenCalled();
  });

  it("goes nowhere without a client and says the signal is lost", () => {
    const session = start({ client: null });
    session.showCanned(CANNED_BRIDGE);
    session.go({ kind: "engram", domain: "station", permalink: "old-bridge" });
    expect(hud.notice).toHaveBeenCalledWith("SIGNAL LOST");
    expect(session.current).toEqual(engramAt("station", "manifest"));
    expect(apiMock).not.toHaveBeenCalled();
  });
});

describe("a load in flight", () => {
  /** Beta's one reference into Alpha: a hatch back to Beta in Alpha's room. */
  const FROM_BETA = {
    total: 1,
    page: 1,
    limit: 24,
    count: 1,
    types: [{ rel: "relates_to", count: 1 }],
    hits: [
      {
        domain: "eng",
        permalink: "beta",
        title: "Beta",
        path: "beta.md",
        rel: "relates_to",
        status: "stable",
      },
    ],
  };

  it("forgets a use pressed while loading instead of using it in the new room", async () => {
    const alpha = deferred<unknown>();
    serve({
      "/domains/eng/engrams/alpha": () => alpha.promise,
      "/domains/eng/inbound/alpha": () => FROM_BETA,
    });
    const session = start();
    // Through a door from Beta: the player arrives in front of the hatch
    // back to Beta, facing into the room.
    session.go(
      { kind: "engram", domain: "eng", permalink: "alpha" },
      {
        via: "door",
        from: { kind: "engram", domain: "eng", permalink: "beta" },
      },
    );
    frames(2);
    key("keydown", "Space");
    key("keyup", "Space");
    frames(2);
    alpha.resolve(detailResponse("alpha", "Alpha"));
    await vi.waitFor(() => {
      expect(session.current).toEqual(engramAt("eng", "alpha"));
    });
    // Turn round to the hatch: a stale use would crawl back the moment it is
    // in front of the player.
    const offered = () =>
      hud.prompt.mock.calls.at(-1)?.[0] === "SPACE CRAWL Beta relates_to";
    key("keydown", "ArrowLeft");
    for (let i = 0; i < 60 && !offered(); i++) frames(1);
    key("keyup", "ArrowLeft");
    frames(5);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE CRAWL Beta relates_to");
    expect(hud.connector).toHaveBeenLastCalledWith(false, "alpha");
    expect(roomsSet()).toEqual(["alpha"]);

    // A fresh use in the new room still crawls back.
    key("keydown", "Space");
    frames(1);
    expect(hud.connector).toHaveBeenLastCalledWith(true, "Beta");
  });

  it("forgets a use pressed while loading when the load fails", async () => {
    const beta = deferred<unknown>();
    serve({ "/domains/eng/engrams/beta": () => beta.promise });
    const session = start();
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    walkToScope();
    session.go({ kind: "engram", domain: "eng", permalink: "beta" });
    frames(2);
    key("keydown", "Space");
    key("keyup", "Space");
    frames(2);
    beta.resolve(Promise.reject(new ApiProblem(403, "no", "denied")));
    await vi.waitFor(() => {
      expect(hud.notice).toHaveBeenCalledWith("ACCESS DENIED");
    });
    // Still in front of the Scope terminal: the use pressed for the load's
    // room must not open the reader here.
    frames(5);
    expect(session.current).toEqual(engramAt("station", "manifest"));
    expect(hud.reader).not.toHaveBeenCalledWith(
      expect.objectContaining({ title: "Station Crystalline" }),
    );
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE READ Scope");
  });
});

describe("a room the renderer refuses", () => {
  it("keeps the player in the old room and says ?LOAD ERROR", async () => {
    serve();
    const session = start();
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    await vi.waitFor(() => {
      expect(session.current).toEqual(engramAt("eng", "alpha"));
    });
    frames(3);
    const before = eyeAt();
    renderer.setRoom.mockImplementation(() => {
      throw new Error("room needs 999 texture layers, the GPU holds 256");
    });
    session.go({ kind: "engram", domain: "eng", permalink: "beta" });
    await vi.waitFor(() => {
      expect(hud.notice).toHaveBeenCalledWith("?LOAD ERROR");
    });
    expect(session.current).toEqual(engramAt("eng", "alpha"));
    expect(navigate).toHaveBeenCalledTimes(1);
    expect(navigate).toHaveBeenLastCalledWith("/%CF%80/d/eng/e/alpha");
    // The player stands where they stood, in Alpha, and still walks there.
    frames(3);
    expect(eyeAt()[0]).toBeCloseTo(before[0], 6);
    expect(eyeAt()[1]).toBeCloseTo(before[1], 6);
    expect(hud.status).toHaveBeenLastCalledWith(
      expect.stringMatching(/^ALPHA {2}\|/),
    );
    key("keydown", "KeyW");
    frames(5);
    key("keyup", "KeyW");
    expect(eyeAt()[1]).toBeLessThan(before[1] - 0.5);
  });

  it("never switches the look from a key: the room stays in the one look", () => {
    // Mutation caught: the digit keys mapped to looks again (the room would
    // be handed to the renderer a second time), or the session handing the
    // renderer a look again.
    const session = start({ client: null });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    const rooms = renderer.setRoom.mock.calls.length;
    expect(rooms).toBeGreaterThan(0);
    hud.notice.mockClear();
    for (const code of ["Digit1", "Digit2", "Digit3", "Digit4"]) {
      key("keydown", code);
      frames(1);
      key("keyup", code);
      frames(1);
    }
    expect(renderer.setRoom.mock.calls.length).toBe(rooms);
    // The renderer reads `LOOK` itself: no call hands it a look.
    for (const call of renderer.setRoom.mock.calls)
      expect(call).toHaveLength(1);
    expect(hud.notice).not.toHaveBeenCalled();
    expect(hud.status).toHaveBeenCalled();
    expect(session.current).toEqual(engramAt("station", "manifest"));
  });
});

/** `room` with the player where `?at=escape:0` puts them. */
const atHatch = (room: RoomSpec): RoomSpec => {
  const at = spotView(room, "escape:0");
  if (at === null) throw new Error("no hatch");
  return { ...room, spawn: at.spawn };
};

/**
 * A built room with nothing but a way (a terminal or a lift) and a hatch on
 * the next edge but one, the player between them, facing the wall.
 */
const besideHatch =
  (overlay: "reader" | "lift") =>
  (r: RoomSpec): RoomSpec => {
    const bare: RoomSpec = {
      ...r,
      fixtures: [],
      props: [],
      curios: [],
      heroes: [],
      decor: [],
      scaffold: [],
      decals: [],
    };
    const run = dressingSites(bare).runs.find(
      (edges) => edges.length > 3 && edges[0]?.side === "w",
    );
    const [first, second] = run?.slice(1) ?? [];
    if (first === undefined || second === undefined)
      throw new Error("no wall for the two");
    const terminal = r.fixtures.find((f) => f.kind === "terminal");
    const lift = liftsHallRoom().fixtures.find((f) => f.kind === "lift");
    const way = overlay === "reader" ? terminal : lift;
    if (way === undefined) throw new Error(`no way for the ${overlay}`);
    const from = wallPoint(first);
    const to = wallPoint(second);
    const at = (k: number) => ({
      x: from.x + from.inward[0] * 1.6 + (to.x - from.x) * k,
      z: from.z + from.inward[1] * 1.6 + (to.z - from.z) * k,
    });
    const { x, z } = at(0.5);
    return {
      ...bare,
      fixtures: [{ ...way, slot: first }],
      escape: { slot: second, variant: 0, outside: 0, seed: 1 },
      spawn: { x: x / CELL - 0.5, y: z / CELL - 0.5, yaw: Math.PI / 2 },
    };
  };

/** The lid's fraction in the last frame drawn, undefined while untouched. */
const lidOpen = () => lastDoors().get(ESCAPE_KEY);

describe("the escape hatch", () => {
  const hall = galleryRoom();
  /** A session in the gallery, in front of its hatch. */
  const stand = (options: Parameters<typeof start>[0] = {}) => {
    const session = start({ client: null, ...options });
    session.showRoom(atHatch(hall), undefined, HALL_ADDRESS);
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
    return session;
  };

  it("opens and closes on Space, and only on Space", () => {
    // Mutation caught: the press drained by nothing, the lid's key not in
    // the door map, or a lid that opens or falls shut by itself.
    stand();
    frames(60);
    expect(lidOpen()).toBeUndefined();
    tapSpace();
    expect(lidOpen()).toBeGreaterThan(0);
    frames(5);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE CLOSE");
    expect(lidOpen()).toBeLessThan(1);
    frames(60);
    expect(lidOpen()).toBe(1);
    key("keydown", "ArrowDown");
    frames(60);
    key("keyup", "ArrowDown");
    expect(lidOpen()).toBe(1);
    key("keydown", "ArrowUp");
    for (
      let i = 0;
      i < 200 && hud.prompt.mock.calls.at(-1)?.[0] !== "SPACE CLOSE";
      i++
    )
      frames(1);
    key("keyup", "ArrowUp");
    tapSpace();
    frames(60);
    expect(lidOpen()).toBe(0);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
  });

  it("turns back halfway when pressed again", () => {
    stand();
    tapSpace();
    frames(5);
    const half = lidOpen() ?? 0;
    expect(half).toBeLessThan(1);
    tapSpace();
    expect(lidOpen()).toBeLessThan(half);
    frames(60);
    expect(lidOpen()).toBe(0);
  });

  it("stays as it is while the game is paused", () => {
    // Mutation caught: a press under a modal overlay that opens it.
    const session = stand();
    session.pause();
    tapSpace();
    frames(20);
    expect(lidOpen()).toBeUndefined();
    session.resume();
    frames(20);
    expect(lidOpen()).toBeUndefined();
    tapSpace();
    expect(lidOpen()).toBeGreaterThan(0);
  });

  for (const overlay of ["reader", "lift"] as const)
    it(`does nothing while the ${overlay === "reader" ? "reader is" : "lift's stops are"} open`, async () => {
      // Space at a terminal or a lift while sidling past it: the overlay
      // opens and the player glides on, out of its reach and in front of
      // the hatch on the next edge. Mutation caught: a press taken there
      // under the overlay, or kept for the moment it closes.
      facing.edit = besideHatch(overlay);
      const onLift = vi.fn();
      const session = start({
        load: () =>
          Promise.resolve({
            kind: "engram",
            place: CANNED_WORKSHOP,
            folder: "",
          }),
        onLift,
      });
      session.go(engramAt("station", "workshop"));
      await flush();
      frames(1);
      const opened = () =>
        overlay === "reader"
          ? hud.reader.mock.calls.filter(([r]) => r !== null).length
          : onLift.mock.calls.filter(([l]) => l !== null).length;
      const past = lastRoom()!.escape!.slot.y > lastRoom()!.fixtures[0]!.slot.y;
      key("keydown", past ? "KeyA" : "KeyD");
      frames(2);
      key("keydown", "Space");
      frames(1);
      key("keyup", "Space");
      key("keyup", past ? "KeyA" : "KeyD");
      expect(opened()).toBe(1);
      frames(20);
      for (let i = 0; i < 3; i++) {
        tapSpace();
        frames(3);
      }
      expect(opened()).toBe(1);
      expect(lidOpen()).toBeUndefined();
      if (overlay === "reader") session.closeReader();
      else session.closeLift();
      frames(20);
      // The hatch was in front of the player all the while.
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
      expect(lidOpen()).toBeUndefined();
      tapSpace();
      expect(lidOpen()).toBeGreaterThan(0);
    });

  it("is shut again in the next room, also when that has a hatch", () => {
    // Mutation caught: the lid's state carried through a door.
    const session = stand();
    tapSpace();
    frames(60);
    expect(lidOpen()).toBe(1);
    session.showRoom(atHatch(hall), undefined, HALL_ADDRESS);
    frames(1);
    expect(lidOpen()).toBeUndefined();
    tapSpace();
    frames(60);
    expect(lidOpen()).toBe(1);
    session.showRoom(heroHallRoom(), undefined, HALL_ADDRESS);
    frames(1);
    expect(lidOpen()).toBeUndefined();
    session.showRoom(atHatch(hall), undefined, HALL_ADDRESS);
    frames(1);
    expect(lidOpen()).toBeUndefined();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
  });

  it("works from the hoverboard", () => {
    // Mutation caught: Space on the board that always gets off it.
    const session = start({ client: null });
    const at = atHatch(hall);
    session.showRoom(
      {
        ...withBoard({
          ...at,
          spawn: { ...at.spawn, yaw: at.spawn.yaw + Math.PI },
        }),
        props: [],
        curios: [],
      },
      undefined,
      HALL_ADDRESS,
    );
    frames(2);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RIDE");
    tapSpace();
    frames(20);
    key("keydown", "ArrowLeft");
    for (
      let i = 0;
      i < 200 && hud.prompt.mock.calls.at(-1)?.[0] !== "SPACE OPEN";
      i++
    )
      frames(1);
    key("keyup", "ArrowLeft");
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
    tapSpace();
    frames(60);
    expect(lidOpen()).toBe(1);
    expect(eyeHeight()).toBeGreaterThan(1.8);
  });
});

describe("the escape hatch's sounds", () => {
  const hall = galleryRoom();
  /** The gallery with view `id` behind its hatch, the player in front of it. */
  const withView = (id: OutsideId): RoomSpec => {
    const room = atHatch(hall);
    return {
      ...room,
      escape: { ...room.escape!, outside: OUTSIDE_IDS.indexOf(id) },
    };
  };
  const hatchCues = (cues: readonly Cue[]) =>
    cues.filter((c) => c.kind === "escape" || c.kind === "klaxon");
  /** `open` and `tones` of every press at the hatch. */
  const presses = (cues: readonly Cue[]) =>
    cues.flatMap((c) => (c.kind === "escape" ? [[c.open, c.tones]] : []));
  const offs = (cues: readonly Cue[]) =>
    cues.filter((c) => c.kind === "klaxon").length;
  const OFF = { kind: "klaxon", on: false };

  function stand(room = withView("garden"), options = {}) {
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink, ...options });
    session.showRoom(room, undefined, HALL_ADDRESS);
    frames(1);
    cues.length = 0;
    return { session, cues };
  }

  it("sends one cue for every press, placed at the hatch", () => {
    // Mutation caught: a cue on every tick the lid moves or Space is held,
    // or a latch that sounds from nowhere.
    const room = withView("garden");
    const { cues } = stand(room);
    key("keydown", "Space");
    frames(40);
    key("keyup", "Space");
    const camera = lastCamera();
    const w = wallPoint(room.escape!.slot);
    const at = placeCue(
      {
        x: camera.eye[0],
        z: camera.eye[2],
        yaw: camera.yaw,
        pitch: 0,
        vx: 0,
        vz: 0,
        bob: 0,
      },
      w.x,
      w.z,
    );
    expect(hatchCues(cues)).toEqual([
      { kind: "escape", open: true, tones: false, ...at },
    ]);
    cues.length = 0;
    tapSpace();
    frames(20);
    expect(hatchCues(cues)).toEqual([
      { kind: "escape", open: false, tones: false, ...at },
    ]);
  });

  it("asks for the tones only as the light dome's picture starts anew", () => {
    // Mutation caught: tones at every view, at a close, or on a lid opened
    // again while it was still closing, whose lamps go on where they were.
    const dome = stand(withView("light-dome"));
    tapSpace();
    frames(30);
    tapSpace();
    frames(4);
    expect(lidOpen()).toBeGreaterThan(0);
    tapSpace();
    frames(30);
    tapSpace();
    frames(30);
    expect(lidOpen()).toBe(0);
    tapSpace();
    expect(presses(dome.cues)).toEqual([
      [true, true],
      [false, false],
      [true, false],
      [false, false],
      [true, true],
    ]);
  });

  it("ends the klaxon once when the room is left, and only a used hatch's", () => {
    // Mutation caught: a klaxon that follows the player through a door, or an
    // off for every room left.
    const { session, cues } = stand();
    session.showRoom(withView("garden"), undefined, HALL_ADDRESS);
    frames(1);
    expect(offs(cues)).toBe(0);
    tapSpace();
    session.showRoom(heroHallRoom(), undefined, HALL_ADDRESS);
    frames(1);
    session.showRoom(withView("garden"), undefined, HALL_ADDRESS);
    frames(1);
    expect(hatchCues(cues).slice(-1)).toEqual([OFF]);
    expect(offs(cues)).toBe(1);
  });

  it("ends the sound of a lid that was just shut when the room is left", () => {
    // Mutation caught: the thud, which comes a moment after the press,
    // sounding in the next room.
    const { session, cues } = stand();
    tapSpace();
    frames(1);
    tapSpace();
    session.showRoom(heroHallRoom(), undefined, HALL_ADDRESS);
    expect(hatchCues(cues).slice(-1)).toEqual([OFF]);
    expect(offs(cues)).toBe(1);
  });

  it("ends it through a door and with the session", async () => {
    const { cues, sink } = recordSound();
    const session = start({
      sound: sink,
      load: () =>
        Promise.resolve({ kind: "engram", place: CANNED_WORKSHOP, folder: "" }),
    });
    session.showRoom(withView("garden"), undefined, HALL_ADDRESS);
    frames(1);
    tapSpace();
    session.go(engramAt("station", "workshop"));
    // The klaxon sounds on while the next room loads.
    expect(offs(cues)).toBe(0);
    await flush();
    expect(offs(cues)).toBe(1);
    session.showRoom(withView("garden"), undefined, HALL_ADDRESS);
    frames(1);
    tapSpace();
    session.dispose();
    expect(offs(cues)).toBe(2);
  });

  it("ends it when a lift takes the player away", async () => {
    facing.edit = besideHatch("lift");
    const { cues, sink } = recordSound();
    const onLift =
      vi.fn<(open: { stops: { here?: boolean }[] } | null) => void>();
    const session = start({
      sound: sink,
      onLift,
      load: () =>
        Promise.resolve({ kind: "engram", place: CANNED_WORKSHOP, folder: "" }),
    });
    session.go(engramAt("station", "workshop"));
    await flush();
    frames(1);
    const past = lastRoom()!.escape!.slot.y > lastRoom()!.fixtures[0]!.slot.y;
    key("keydown", past ? "KeyA" : "KeyD");
    frames(2);
    tapSpace();
    key("keyup", past ? "KeyA" : "KeyD");
    const stops = onLift.mock.calls.at(-1)![0]!.stops;
    session.closeLift();
    frames(20);
    tapSpace();
    frames(20);
    expect(lidOpen()).toBe(1);
    expect(offs(cues)).toBe(0);
    session.ride(stops.findIndex((s) => s.here !== true));
    await flush();
    frames(Math.ceil(LIFT_RIDE_MS / TICK_MS) + 5);
    expect(offs(cues)).toBe(1);
    expect(lidOpen()).toBeUndefined();
  });

  it("sends nothing at a pause", () => {
    const { session, cues } = stand(withView("garden"), { onPause: vi.fn() });
    tapSpace();
    frames(20);
    cues.length = 0;
    session.pause();
    frames(20);
    session.resume();
    frames(20);
    expect(hatchCues(cues)).toEqual([]);
  });
});

describe("the dial at a terminal", () => {
  const seeds = Array.from({ length: 400 }, (_, i) => i + 1);
  type Terminal = Extract<Fixture, { kind: "terminal" }>;
  const shows = (terminal: Terminal, seed: number) =>
    handleOf({ ...terminal, seed }) !== null;

  /** A session at a terminal whose screen shows a handle, or does not. */
  async function atTerminal(handle: boolean) {
    facing.edit = (r) => {
      const terminal = r.fixtures.find(
        (f): f is Terminal => f.kind === "terminal",
      )!;
      const seed = seeds.find((s) => shows(terminal, s) === handle)!;
      return {
        ...r,
        fixtures: [{ ...terminal, seed }],
        props: [],
        curios: [],
        heroes: [],
        decor: [],
        spawn: wallFacingSpawn(terminal.slot),
      };
    };
    const { cues, sink } = recordSound();
    const session = start({
      sound: sink,
      load: () =>
        Promise.resolve({ kind: "engram", place: CANNED_WORKSHOP, folder: "" }),
    });
    session.go(engramAt("station", "workshop"));
    await flush();
    frames(1);
    cues.length = 0;
    tapSpace();
    expect(hud.reader).toHaveBeenCalled();
    return cues.filter((c) => c.kind === "terminal");
  }

  it("is asked for where the screen shows a handle, and nowhere else", async () => {
    // Mutation caught: a dial at every screen, or at none.
    expect(await atTerminal(true)).toEqual([{ kind: "terminal", dial: true }]);
    expect(await atTerminal(false)).toEqual([{ kind: "terminal" }]);
  });
});

describe("the crawl behind the escape hatch", () => {
  const ENG: StationAddress = engramAt("eng", "alpha");
  /** The gallery with view `id` behind its hatch, the player in front of it. */
  const roomWith = (id: OutsideId): RoomSpec => {
    const room = atHatch(galleryRoom());
    return {
      ...room,
      escape: { ...room.escape!, outside: OUTSIDE_IDS.indexOf(id) },
    };
  };
  const NAMED = {
    "/domains": () => ({
      behavior: [],
      domains: [
        {
          name: "eng",
          kind: "file",
          aliases: ["engineering"],
          when_to_use: ["Route here for builds"],
        },
        { name: "pay", kind: "file", when_to_use: ["Salaries"] },
      ],
    }),
  };
  const WORDS = ["ENG", "ROUTE HERE FOR BUILDS"];
  /** Opens the hatch onto `id` in `at`, and hands back the session. */
  const open = (id: OutsideId, at = ENG, options = {}) => {
    const session = start(options);
    session.showRoom(roomWith(id), undefined, at);
    frames(1);
    tapSpace();
    return session;
  };
  const words = () => renderer.setOutside.mock.calls.at(-1)?.[0];

  it("reads the listing once when it opens, and shows the domain's own words", async () => {
    // Mutation caught: a fetch before the hatch is opened, on each frame or
    // on closing it.
    serve(NAMED);
    const session = start();
    session.showRoom(roomWith("crawl"), undefined, ENG);
    frames(5);
    await flush();
    expect(apiMock).not.toHaveBeenCalled();
    tapSpace();
    // Until the answer is there, the name alone.
    expect(words()).toEqual(["ENG"]);
    frames(30);
    await flush();
    expect(words()).toEqual(WORDS);
    tapSpace();
    frames(30);
    tapSpace();
    await flush();
    expect(apiMock.mock.calls.map(([path]) => path)).toEqual(["/domains"]);
    expect(words()).toEqual(WORDS);
  });

  it("finds the domain by an alias, and never shows another's words", async () => {
    serve(NAMED);
    open("crawl", engramAt("engineering", "alpha"));
    await flush();
    expect(words()).toEqual(WORDS);
    open("crawl", engramAt("secret", "alpha"));
    await flush();
    expect(words()).toEqual(["SECRET"]);
    for (const [lines] of renderer.setOutside.mock.calls)
      expect(lines.join(" ")).not.toContain("SALARIES");
  });

  it("asks for nothing behind any other view", async () => {
    // Mutation caught: the listing read for every hatch.
    serve(NAMED);
    for (const id of OUTSIDE_IDS) {
      if (id === "crawl") continue;
      open(id);
      frames(20);
      await flush();
      expect(lidOpen()).toBe(1);
    }
    expect(apiMock).not.toHaveBeenCalled();
    for (const [lines] of renderer.setOutside.mock.calls)
      expect(lines).toEqual([]);
  });

  it("shows the name alone when the listing fails, and without a client", async () => {
    serve({
      "/domains": () => {
        throw new ApiProblem(500, "Error", "down");
      },
    });
    open("crawl");
    await flush();
    expect(apiMock).toHaveBeenCalledTimes(1);
    expect(words()).toEqual(["ENG"]);
    open("crawl", ENG, { client: null });
    await flush();
    expect(apiMock).toHaveBeenCalledTimes(1);
    expect(words()).toEqual(["ENG"]);
  });

  it("keeps the words it shows when the listing fails the next time", async () => {
    // Mutation caught: the bullets gone once the hatch is opened again while
    // the server is down.
    serve(NAMED);
    open("crawl");
    frames(30);
    await flush();
    expect(words()).toEqual(WORDS);
    serve({
      "/domains": () => {
        throw new ApiProblem(500, "Error", "down");
      },
    });
    await client.invalidateQueries();
    tapSpace();
    frames(30);
    tapSpace();
    await flush();
    expect(apiMock).toHaveBeenCalledTimes(2);
    expect(words()).toEqual(WORDS);
  });

  it("drops an answer that comes after the room was left, and its words with it", async () => {
    // Mutation caught: one domain's words behind the hatch of another.
    const slow = deferred<unknown>();
    serve({ "/domains": () => slow.promise });
    const session = open("crawl");
    session.showRoom(roomWith("crawl"), undefined, engramAt("pay", "x"));
    frames(1);
    expect(words()).toEqual([]);
    slow.resolve(NAMED["/domains"]());
    await flush();
    expect(words()).toEqual([]);
    tapSpace();
    await flush();
    expect(words()).toEqual(["PAY", "SALARIES"]);
  });

  it("drops an answer that comes after the session is over", async () => {
    const slow = deferred<unknown>();
    serve({ "/domains": () => slow.promise });
    const session = open("crawl");
    session.dispose();
    const count = renderer.setOutside.mock.calls.length;
    slow.resolve(NAMED["/domains"]());
    await flush();
    expect(renderer.setOutside.mock.calls).toHaveLength(count);
  });

  it("hands the words over again after the GPU was lost, with the lid still open", async () => {
    // Mutation caught: a crawl without words on the fresh renderer.
    serve(NAMED);
    open("crawl");
    frames(20);
    await flush();
    const second = stubRenderer();
    const canvas = lastCanvas!;
    canvas.dispatchEvent(new Event("webglcontextlost", { cancelable: true }));
    renderer = second;
    canvas.dispatchEvent(new Event("webglcontextrestored"));
    expect(second.setOutside.mock.calls).toEqual([[WORDS]]);
    frames(2);
    expect(lidOpen()).toBe(1);
  });

  it("draws nothing while the page is paused or the GPU is away", () => {
    // Mutation caught: a loop that runs on without a renderer, or one that
    // draws under the pause.
    const session = open("garden", ENG, { client: null, onPause: vi.fn() });
    frames(20);
    session.pause();
    renderer.draw.mockClear();
    frames(20);
    expect(renderer.draw).not.toHaveBeenCalled();
    session.resume();
    frames(1);
    expect(renderer.draw).toHaveBeenCalled();
    expect(lidOpen()).toBe(1);
    const canvas = lastCanvas!;
    canvas.dispatchEvent(new Event("webglcontextlost", { cancelable: true }));
    renderer.draw.mockClear();
    frames(20);
    expect(renderer.draw).not.toHaveBeenCalled();
    expect(pending).toBeNull();
    canvas.dispatchEvent(new Event("webglcontextrestored"));
    frames(1);
    expect(renderer.draw).toHaveBeenCalled();
    expect(lidOpen()).toBe(1);
  });
});

describe("the frame's extras", () => {
  it("hands the renderer no pose and no flash while nothing is used", () => {
    // Mutation caught: the last argument left out (the renderer would read
    // a pose of undefined) or a prop posed in an untouched room.
    start({ client: null }).showCanned(CANNED_BRIDGE);
    frames(1);
    const call = renderer.draw.mock.calls.at(-1);
    expect(call?.[6]).toEqual({
      poses: new Map(),
      flash: 0,
      still: false,
      screen: { line: false },
    });
  });

  it("tells the renderer to hold still with reduced motion, used things or not", () => {
    // Mutation caught: the untouched room's extras handed on without it, or
    // the flag left out once something is used.
    const motion = { on: true };
    stubReducedMotion(motion);
    try {
      const room = heroHallRoom();
      start({ client: null }).showRoom(
        withBoard({ ...room, heroes: [], decor: [], curios: [], props: [] }),
        undefined,
        HALL_ADDRESS,
      );
      const still = () => renderer.draw.mock.calls.at(-1)?.[6].still;
      frames(2);
      expect(still()).toBe(true);
      tapSpace();
      frames(2);
      expect(renderer.draw.mock.calls.at(-1)?.[6].poses.size).toBe(1);
      expect(still()).toBe(true);
      motion.on = false;
      frames(2);
      expect(still()).toBe(false);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("the blink banks", () => {
  it("hands the renderer one session-wide blink state, ticked once per tick", () => {
    start({ client: null }).showCanned(CANNED_BRIDGE);
    frames(1);
    const blinkOf = (i: number): Float32Array => {
      const call = renderer.draw.mock.calls.at(i);
      if (call === undefined) throw new Error("nothing drawn");
      return call[5];
    };
    const first = blinkOf(-1);
    expect(first).toBeInstanceOf(Float32Array);
    expect(first).toHaveLength(BLINK_CHANNELS);
    // A fresh state ticked in step with the session's reads the same
    // gains: find the session's tick count, then walk on together.
    const reference = createBlink();
    let ticks = 0;
    while (
      ticks < 50 &&
      Array.from(reference.gains).join() !== Array.from(first).join()
    ) {
      reference.tick();
      ticks++;
    }
    expect(ticks).toBeLessThan(50);
    frames(40);
    for (let i = 0; i < 40; i++) reference.tick();
    expect(Array.from(blinkOf(-1))).toEqual(Array.from(reference.gains));
    // The same array every frame, not a copy per room or per draw.
    expect(blinkOf(-1)).toBe(first);
  });
});

describe("the GPU context", () => {
  it("pauses on a lost context and rebuilds the renderer on restore", () => {
    const canvas = document.createElement("canvas");
    const factory = vi.fn<RendererFactory>(() => ({
      renderer,
      color: "rgba8",
    }));
    const session = start({ client: null, canvas, factory });
    session.showCanned(CANNED_BRIDGE);
    frames(2);
    expect(renderer.draw).toHaveBeenCalled();
    expect(factory).toHaveBeenCalledTimes(1);

    // Lost: the default is prevented (or the browser never restores it),
    // the loop stops and the notice says why the screen froze.
    const lost = new Event("webglcontextlost", { cancelable: true });
    canvas.dispatchEvent(lost);
    expect(lost.defaultPrevented).toBe(true);
    // The loop cancelled its next frame: nothing is waiting on the clock.
    expect(pending).toBeNull();
    expect(hud.notice).toHaveBeenLastCalledWith(
      "SIGNAL LOST - WAITING FOR THE GPU",
    );
    renderer.draw.mockClear();
    frames(5);
    expect(renderer.draw).not.toHaveBeenCalled();

    // Restored: a fresh renderer, handed the room the player is in, sized,
    // and drawing again; the old one is not touched.
    const first = renderer;
    const second = stubRenderer();
    factory.mockImplementation(() => ({ renderer: second, color: "rgba8" }));
    canvas.dispatchEvent(new Event("webglcontextrestored"));
    expect(factory).toHaveBeenCalledTimes(2);
    expect(second.setRoom).toHaveBeenCalledTimes(1);
    expect(second.setRoom.mock.calls[0]?.[0].permalink).toBe("manifest");
    expect(second.resize).toHaveBeenCalledTimes(1);
    expect(hud.notice).toHaveBeenLastCalledWith(null);
    expect(pending).not.toBeNull();
    frames(2);
    expect(second.draw).toHaveBeenCalled();
    expect(first.draw).not.toHaveBeenCalled();
    expect(session.current).toEqual(engramAt("station", "manifest"));
  });
});

describe("a GPU that does not come back", () => {
  /** A canvas whose renderer is made once and never again, and its loss. */
  function losing() {
    const canvas = document.createElement("canvas");
    const factory = vi.fn<RendererFactory>(() => ({
      renderer,
      color: "rgba8",
    }));
    const { cues, sink } = recordSound();
    const lose = () => {
      canvas.dispatchEvent(new Event("webglcontextlost", { cancelable: true }));
      // It may still come back, and then all goes on.
      expect(heldOffs(cues)).toEqual([]);
      factory.mockImplementation(() => null);
      canvas.dispatchEvent(new Event("webglcontextrestored"));
    };
    return { options: { canvas, factory, sound: sink }, cues, lose };
  }
  /** The kinds of the cues that end a held sound. */
  const heldOffs = (cues: readonly Cue[]) =>
    cues.flatMap((c) =>
      c.kind === "klaxon" ||
      (c.kind === "hover" && !c.on) ||
      (c.kind === "ride" && c.phase === "arrive")
        ? [c.kind]
        : [],
    );

  it("ends the klaxon and the board's hum, once", () => {
    // Mutation caught: either sounding on for good over the notice, or once
    // more ended with the session.
    const { options, cues, lose } = losing();
    const session = start({ client: null, ...options });
    const at = atHatch(galleryRoom());
    const spawn = { ...at.spawn, yaw: at.spawn.yaw + Math.PI };
    session.showRoom(
      { ...withBoard({ ...at, spawn }), props: [], curios: [] },
      undefined,
      HALL_ADDRESS,
    );
    frames(2);
    tapSpace();
    frames(20);
    key("keydown", "ArrowLeft");
    for (
      let i = 0;
      i < 200 && hud.prompt.mock.calls.at(-1)?.[0] !== "SPACE OPEN";
      i++
    )
      frames(1);
    key("keyup", "ArrowLeft");
    tapSpace();
    frames(20);
    expect(hovers(cues)).toEqual([true]);
    expect(cues.filter((c) => c.kind === "escape")).toHaveLength(1);
    lose();
    expect(heldOffs(cues).sort()).toEqual(["hover", "klaxon"]);
    session.dispose();
    expect(heldOffs(cues)).toHaveLength(2);
  });

  it("ends the sounds of an open foam can, once", () => {
    // Mutation caught: the can's sound left on for good over the notice, or
    // once more ended with the session.
    const { options, cues, lose } = losing();
    const session = start({ client: null, ...options });
    const hall = heroHallRoom();
    const can = hall.curios.find((c) => c.kind === "foam-can")!;
    const spawn = { x: 11, y: 14, yaw: 0 };
    session.showRoom({
      ...hall,
      spawn,
      fixtures: [],
      heroes: [],
      decor: [],
      props: [],
      curios: [
        { ...can, x: spawn.x + 0.5, y: spawn.y + 0.5 - 1.2 / CELL, h: 0.8 },
      ],
    });
    frames(1);
    tapSpace();
    frames(20);
    const kinds = () => cues.map((c) => c.kind);
    expect(propSounds(cues)).toEqual(["can-open"]);
    expect(kinds()).not.toContain("can-gone");
    lose();
    expect(hud.notice).toHaveBeenLastCalledWith("?DEVICE NOT PRESENT ERROR");
    expect(kinds().filter((k) => k === "can-gone")).toHaveLength(1);
    session.dispose();
    expect(kinds().filter((k) => k === "can-gone")).toHaveLength(1);
  });

  /** Stands at a lift with its stops open; `pick` rides to one that is not here. */
  async function atOpenLift() {
    facing.edit = besideHatch("lift");
    const { options, cues, lose } = losing();
    const onLift =
      vi.fn<(open: { stops: { here?: boolean }[] } | null) => void>();
    const session = start({
      ...options,
      onLift,
      load: () =>
        Promise.resolve({ kind: "engram", place: CANNED_WORKSHOP, folder: "" }),
    });
    session.go(engramAt("station", "workshop"));
    await flush();
    frames(1);
    const past = lastRoom()!.escape!.slot.y > lastRoom()!.fixtures[0]!.slot.y;
    key("keydown", past ? "KeyA" : "KeyD");
    frames(2);
    tapSpace();
    key("keyup", past ? "KeyA" : "KeyD");
    const stops = onLift.mock.calls.at(-1)![0]!.stops;
    const pick = () => session.ride(stops.findIndex((s) => s.here !== true));
    return { options, cues, lose, onLift, pick };
  }

  it("ends the hum of a lift ride, which no tick will land", async () => {
    // Mutation caught: the ride's hum left on, since its landing is a tick's.
    const { cues, lose, pick } = await atOpenLift();
    pick();
    expect(cues.at(-1)).toEqual({ kind: "ride", phase: "depart" });
    lose();
    expect(hud.notice).toHaveBeenLastCalledWith("?DEVICE NOT PRESENT ERROR");
    expect(heldOffs(cues)).toEqual(["ride"]);
  });

  it("closes a lift's open stops and rides to none of them", async () => {
    // Mutations caught: the stops left open over the notice, a pick that
    // sets out all the same, whose hum no tick ever ends.
    const { cues, lose, onLift, pick } = await atOpenLift();
    lose();
    expect(onLift).toHaveBeenLastCalledWith(null);
    pick();
    await flush();
    expect(cues.filter((c) => c.kind === "ride")).toEqual([]);
    expect(hud.notice).toHaveBeenLastCalledWith("?DEVICE NOT PRESENT ERROR");
  });

  it("leaves the stops open while the GPU may still come back, and rides once it has", async () => {
    // Mutation caught: a ride that sets out with no screen, or stops that a
    // short loss closes.
    const { options, cues, onLift, pick } = await atOpenLift();
    options.canvas.dispatchEvent(
      new Event("webglcontextlost", { cancelable: true }),
    );
    pick();
    expect(onLift).not.toHaveBeenLastCalledWith(null);
    expect(cues.filter((c) => c.kind === "ride")).toEqual([]);
    options.canvas.dispatchEvent(new Event("webglcontextrestored"));
    pick();
    expect(onLift).toHaveBeenLastCalledWith(null);
    expect(cues.at(-1)).toEqual({ kind: "ride", phase: "depart" });
  });
});

describe("notices", () => {
  it("takes an in-room failure notice down after three seconds", () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const session = start({ client: null });
      session.showCanned(CANNED_BRIDGE);
      session.go({
        kind: "engram",
        domain: "station",
        permalink: "old-bridge",
      });
      expect(hud.notice).toHaveBeenLastCalledWith("SIGNAL LOST");
      vi.advanceTimersByTime(NOTICE_MS - 1);
      expect(hud.notice).toHaveBeenLastCalledWith("SIGNAL LOST");
      vi.advanceTimersByTime(1);
      expect(hud.notice).toHaveBeenLastCalledWith(null);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("flash", () => {
  // Mutation caught: the timer not set (the notice stays for good), or
  // the standing notice not brought back after it.
  it("shows a notice for NOTICE_MS, then the standing one or none (M4 C27)", () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const session = start({ client: null });
      session.showCanned(CANNED_BRIDGE);
      session.flash("NO CARRIER");
      expect(hud.notice).toHaveBeenLastCalledWith("NO CARRIER");
      vi.advanceTimersByTime(NOTICE_MS - 1);
      expect(hud.notice).toHaveBeenLastCalledWith("NO CARRIER");
      vi.advanceTimersByTime(1);
      expect(hud.notice).toHaveBeenLastCalledWith(null);
      session.dispose();

      // Before the first room, over a place that could not be entered:
      // that notice stands again after the flash.
      const dark = start({ client: null });
      dark.go({ kind: "engram", domain: "station", permalink: "old-bridge" });
      expect(hud.notice).toHaveBeenLastCalledWith("SIGNAL LOST");
      dark.flash("NO CARRIER");
      expect(hud.notice).toHaveBeenLastCalledWith("NO CARRIER");
      vi.advanceTimersByTime(NOTICE_MS);
      expect(hud.notice).toHaveBeenLastCalledWith("SIGNAL LOST");
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("showRoom", () => {
  it("shows a room built by hand with no load and no navigation", () => {
    const built: RoomSpec = {
      ...generateRoom(CANNED_BRIDGE),
      domain: "dev",
      permalink: "gallery",
      title: "Gallery",
    };
    const session = start();
    session.showRoom(built);
    expect(renderer.setRoom).toHaveBeenCalledTimes(1);
    expect(renderer.setRoom.mock.calls[0]?.[0]).toBe(built);
    // No address behind it (M3 C5), unless the caller names one.
    expect(session.current).toBeNull();
    session.showRoom(built, undefined, engramAt("dev", "gallery"));
    expect(session.current).toEqual(engramAt("dev", "gallery"));
    frames(3);
    expect(lastCamera().eye[0]).toBeCloseTo((built.spawn.x + 0.5) * 2);
    expect(navigate).not.toHaveBeenCalled();
    expect(apiMock).not.toHaveBeenCalled();
  });

  it("takes the view's pitch after entering (the dev seams only)", () => {
    const built: RoomSpec = {
      ...generateRoom(CANNED_BRIDGE),
      domain: "dev",
      permalink: "gallery",
      title: "Gallery",
    };
    const session = start();
    session.showRoom(built, { pitch: -0.4 });
    frames(1);
    expect(lastCamera().pitch).toBeCloseTo(-0.4);
  });

  it("clamps the view's pitch to MAX_PITCH", () => {
    const built: RoomSpec = {
      ...generateRoom(CANNED_BRIDGE),
      domain: "dev",
      permalink: "gallery",
      title: "Gallery",
    };
    const session = start();
    session.showRoom(built, { pitch: -2 });
    frames(1);
    expect(lastCamera().pitch).toBeCloseTo(-MAX_PITCH);
  });
});

describe("build timing", () => {
  it("times the last renderer.setRoom and appends BUILD <ms> MS to the frame line", () => {
    renderer.setRoom.mockImplementation(() => {
      now += 7;
    });
    const session = start({ client: null });
    session.showCanned(CANNED_BRIDGE);
    frames(12);
    const last = hud.frame.mock.calls.at(-1)?.[0];
    expect(last).toContain("BUILD 7.0 MS");
  });
});

/** The eye's floor position in the last frame drawn. */
function eyeAt(): [number, number] {
  const eye = lastCamera().eye;
  return [eye[0], eye[2]];
}

/**
 * Walks the canned bridge's entrance to the Scope terminal on the west wall
 * (its wall point at x 0, z 9) with the keys alone: turn to face west, sidle
 * north to the terminal's row, walk up until the prompt offers it, and stand
 * still.
 */
function walkToScope() {
  key("keydown", "ArrowLeft");
  frames(18);
  key("keyup", "ArrowLeft");
  key("keydown", "KeyD");
  for (let i = 0; i < 60 && eyeAt()[1] > 9.2; i++) frames(1);
  key("keyup", "KeyD");
  frames(10);
  key("keydown", "KeyW");
  const offered = () =>
    hud.prompt.mock.calls.at(-1)?.[0]?.startsWith("SPACE READ") === true;
  for (let i = 0; i < 80 && !offered(); i++) frames(1);
  key("keyup", "KeyW");
  frames(15);
  expect(hud.prompt).toHaveBeenLastCalledWith("SPACE READ Scope");
}

describe("the reader", () => {
  it("opens at Space, takes the keys while open and gives them back on close", () => {
    const session = start({ client: null });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    walkToScope();
    key("keydown", "Space");
    frames(1);
    expect(hud.reader).toHaveBeenLastCalledWith({
      title: "Station Crystalline",
      content: CANNED_BRIDGE.content,
      section: { heading: "Scope", occurrence: 0 },
    });
    frames(10);

    // Open: no walking, and F and I belong to the reader.
    const still = eyeAt();
    key("keydown", "KeyW");
    frames(10);
    expect(eyeAt()[0]).toBeCloseTo(still[0], 6);
    expect(eyeAt()[1]).toBeCloseTo(still[1], 6);
    key("keydown", "KeyF");
    key("keydown", "KeyI");
    frames(2);
    expect(openFluid).not.toHaveBeenCalled();
    expect(window.localStorage.getItem(INVERT_KEY)).toBe(null);
    expect(hud.notice).not.toHaveBeenCalledWith("LOOK INVERTED");

    // Closed: the W still down from before is forgotten, a new press walks.
    session.closeReader();
    expect(hud.reader).toHaveBeenLastCalledWith(null);
    frames(5);
    expect(eyeAt()[0]).toBeCloseTo(still[0], 6);
    expect(openFluid).not.toHaveBeenCalled();
    key("keyup", "KeyW");
    key("keydown", "KeyW");
    frames(5);
    expect(eyeAt()[0]).not.toBeCloseTo(still[0], 2);
    key("keyup", "KeyW");
    key("keydown", "KeyF");
    frames(1);
    expect(openFluid).toHaveBeenCalledWith("/d/station/e/manifest");
  });

  it("is closed by travel and by showing a place", () => {
    const session = start({ client: null });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    walkToScope();
    key("keydown", "Space");
    frames(1);
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: "Station Crystalline" }),
    );
    session.go({ kind: "engram", domain: "station", permalink: "old-bridge" });
    expect(hud.reader).toHaveBeenLastCalledWith(null);

    key("keydown", "Space");
    frames(1);
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: "Station Crystalline" }),
    );
    session.showCanned({ ...CANNED_BRIDGE, status: "archived" });
    expect(hud.reader).toHaveBeenLastCalledWith(null);
  });
});

describe("reading the walls (0.22 spec 3b)", () => {
  /** A loader that answers every engram with `place`. */
  const engramLoad =
    (place: PlaceInput): PlaceLoader =>
    () =>
      Promise.resolve({ kind: "engram", place, folder: "" });

  /**
   * A session standing in `place`'s room in front of its first fixture of
   * the kind `facing.kind` names (the `roomFor` seam).
   */
  async function standInPlace(place: PlaceInput): Promise<Session> {
    const session = start({ load: engramLoad(place) });
    const at: StationAddress = {
      kind: "engram",
      domain: place.domain,
      permalink: place.permalink,
    };
    session.go(at);
    await flush();
    frames(1);
    expect(session.current).toEqual(at);
    return session;
  }

  /** `room` shown by hand with the player in front of its first `kind`. */
  function standAt(room: RoomSpec, kind: Fixture["kind"]): Fixture {
    const fixture = room.fixtures.find((f) => f.kind === kind);
    if (fixture === undefined) throw new Error(`no ${kind}`);
    start({ client: null }).showRoom({
      ...room,
      spawn: wallFacingSpawn(fixture.slot),
    });
    frames(1);
    return fixture;
  }

  /** Presses and releases Space over one tick. */
  function use() {
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
  }

  it("opens the reader with the placard's reading at Space", () => {
    // Mutation caught: the placard offered but left out of the use branch,
    // so Space at it opens nothing.
    const room = generateRoom(CANNED_WORKSHOP);
    const placard = standAt(room, "placard");
    if (placard.kind !== "placard") throw new Error("not a placard");
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE READ PLACARD");
    use();
    expect(hud.reader).toHaveBeenLastCalledWith({
      title: room.title,
      content: placard.lines.join("\n\n"),
      section: null,
    });
  });

  it("opens the reader at the top of the engram at a machine", async () => {
    // Mutation caught: a machine opened through the terminal's reading,
    // which reads nothing for a fixture that is no terminal.
    facing.kind = "machine";
    const place = { ...CANNED_BRIDGE, permalink: "hall" };
    await standInPlace(place);
    expect(hud.prompt).toHaveBeenLastCalledWith(`SPACE READ ${place.title}`);
    use();
    expect(hud.reader).toHaveBeenLastCalledWith({
      title: place.title,
      content: place.content,
      section: null,
    });
  });

  it("opens the deck screen's reading at Space", () => {
    // Mutation caught: the screen left out of the use branch.
    const room = generateDeck(CANNED_DECK, 1);
    const screen = standAt(room, "screen");
    if (screen.kind !== "screen") throw new Error("not a screen");
    use();
    expect(hud.reader).toHaveBeenLastCalledWith({
      title: screen.lines[0],
      content: screen.lines.slice(1).join("\n\n"),
      section: null,
    });
  });

  it("closes a poster's reader on closeReader and gives the keys back", async () => {
    // Mutation caught: a reading opened without going modal, so the W
    // pressed while it is open walks.
    facing.kind = "poster";
    const session = await standInPlace(CANNED_WORKSHOP);
    use();
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: CANNED_WORKSHOP.title, section: null }),
    );
    frames(5);
    const still = eyeAt();
    key("keydown", "KeyS");
    frames(5);
    expect(eyeAt()[0]).toBeCloseTo(still[0], 6);
    expect(eyeAt()[1]).toBeCloseTo(still[1], 6);
    session.closeReader();
    expect(hud.reader).toHaveBeenLastCalledWith(null);
    // The S held from before is forgotten; a new press walks back.
    key("keyup", "KeyS");
    key("keydown", "KeyS");
    frames(5);
    key("keyup", "KeyS");
    const moved = eyeAt();
    expect(
      Math.hypot(moved[0] - still[0], moved[1] - still[1]),
    ).toBeGreaterThan(0.01);
  });
});

describe("the computers (0.22 spec 3a)", () => {
  /** A loader that answers every engram with `place`. */
  const engramLoad =
    (place: PlaceInput): PlaceLoader =>
    () =>
      Promise.resolve({ kind: "engram", place, folder: "" });

  /** Goes to `place`'s room through the `roomFor` seam and lands there. */
  async function enterPlace(place: PlaceInput): Promise<void> {
    start({ load: engramLoad(place) }).go({
      kind: "engram",
      domain: place.domain,
      permalink: place.permalink,
    });
    await flush();
    frames(1);
  }

  /** Where the player stands at `room`'s spawn, as `arrivalSpawn` puts it. */
  function spawnPlayer(room: RoomSpec): Player {
    return {
      x: (room.spawn.x + 0.5) * CELL,
      z: (room.spawn.y + 0.5) * CELL,
      vx: 0,
      vz: 0,
      yaw: room.spawn.yaw,
      pitch: 0,
      bob: 0,
    };
  }

  /** A curio computer standing `ahead` metres in front of `player`. */
  function laptopAhead(player: Player, ahead: number): Curio {
    return {
      kind: "beige-laptop",
      variant: 0,
      x: (player.x - Math.sin(player.yaw) * ahead) / CELL,
      y: (player.z - Math.cos(player.yaw) * ahead) / CELL,
      h: 0,
      turn: 0,
      seed: 1,
    };
  }

  /** Presses and releases Space over one tick. */
  function use() {
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
  }

  it("opens the reader at the top of the engram at a curio computer", async () => {
    // Mutation caught: the computer focus never consulted, or Space at it
    // left out of the use branch, so Space at the laptop opens nothing.
    const shown: { room: RoomSpec | null } = { room: null };
    facing.edit = (built) => {
      const faced = { ...built, spawn: { ...built.spawn, yaw: 0 } };
      const laptop = laptopAhead(spawnPlayer(faced), CELL);
      shown.room = { ...faced, curios: [...faced.curios, laptop] };
      return shown.room;
    };
    await enterPlace(CANNED_WORKSHOP);
    const room = shown.room;
    if (room === null) throw new Error("no room shown");
    // Nothing else is offered there, so only the laptop can answer Space.
    expect(focusOf(room, spawnPlayer(room))).toBeNull();
    expect(hud.prompt).toHaveBeenLastCalledWith(`SPACE READ ${room.title}`);
    use();
    expect(hud.reader).toHaveBeenLastCalledWith({
      title: CANNED_WORKSHOP.title,
      content: CANNED_WORKSHOP.content,
      section: null,
    });
  });

  it("reads the terminal in focus, not a nearer computer", async () => {
    // Mutation caught: the computer consulted before the fixture focus, so
    // the laptop in front of the terminal takes Space and the reader opens
    // at the top instead of at the terminal's section.
    facing.kind = "terminal";
    const shown: { room: RoomSpec | null } = { room: null };
    facing.edit = (built) => {
      const laptop = laptopAhead(spawnPlayer(built), 0.5);
      shown.room = { ...built, curios: [...built.curios, laptop] };
      return shown.room;
    };
    await enterPlace(CANNED_WORKSHOP);
    const room = shown.room;
    if (room === null) throw new Error("no room shown");
    const player = spawnPlayer(room);
    const terminal = focusOf(room, player);
    expect(terminal?.kind).toBe("terminal");
    const at = computerFocus(
      computersOf(room, CANNED_WORKSHOP),
      player,
      room.title,
    );
    expect(at).not.toBeNull();
    const fixture = room.fixtures[terminal?.index ?? -1];
    if (fixture?.kind !== "terminal") throw new Error("not a terminal");
    const w = wallPoint(fixture.slot);
    const p = at?.point.point ?? { x: Infinity, z: Infinity };
    expect(Math.hypot(p.x - player.x, p.z - player.z)).toBeLessThan(
      Math.hypot(w.x - player.x, w.z - player.z),
    );
    use();
    expect(hud.reader).toHaveBeenLastCalledWith({
      title: CANNED_WORKSHOP.title,
      content: CANNED_WORKSHOP.content,
      section: { heading: fixture.heading, occurrence: fixture.section },
    });
  });

  it("reads a deck screen in focus, not a nearer computer", () => {
    // Mutation caught: a computer ranked above the reading offers, so the
    // laptop in front of the screen reads the deck's listing instead.
    const deck = generateDeck(CANNED_DECK, 1);
    const screen = deck.fixtures.find((f) => f.kind === "screen");
    if (screen?.kind !== "screen") throw new Error("no screen");
    const faced = { ...deck, spawn: wallFacingSpawn(screen.slot) };
    const player = spawnPlayer(faced);
    const room = { ...faced, curios: [laptopAhead(player, 0.5)] };
    expect(focusOf(room, player)?.kind).toBe("screen");
    expect(
      computerFocus(computersOf(room, null), player, room.title),
    ).not.toBeNull();
    start({ client: null }).showRoom(room);
    frames(1);
    use();
    expect(hud.reader).toHaveBeenLastCalledWith({
      title: screen.lines[0],
      content: screen.lines.slice(1).join("\n\n"),
      section: null,
    });
  });

  it("opens the deck's listing at a wall monitor on a deck", () => {
    // Mutation caught: the wall monitor left out of the computer props, or
    // a deck given no use points since it has no place.
    const deck = generateDeck(CANNED_DECK, 1);
    const faced = { ...deck, spawn: { ...deck.spawn, yaw: 0 } };
    const at = wallAnchor({ x: faced.spawn.x, y: faced.spawn.y, side: "n" });
    const room: RoomSpec = {
      ...faced,
      props: [
        ...faced.props,
        { kind: "wall-monitor", variant: 0, anchor: "wall", ...at, seed: 1 },
      ],
    };
    expect(focusOf(room, spawnPlayer(room))).toBeNull();
    start({ client: null }).showRoom(room);
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith(`SPACE READ ${room.title}`);
    use();
    const listing = roomReading(room, null);
    expect(listing?.content).toContain("- ");
    expect(hud.reader).toHaveBeenLastCalledWith(listing);
  });

  it("drops a deck's computer use points on a move to a room with none", () => {
    // Mutation caught: the use points built only when there are none yet
    // (`computers.length === 0`), or once per session, so the wall monitor
    // of the deck left behind still answers Space at the same spot in the
    // airlock, which has no computer and reads nothing.
    // The airlock without its lift, so nothing else is offered where the
    // player lands, and with the deck's spawn.
    const airlock = airlockRoom({ domains: CANNED_DOMAINS, here: null });
    const deck = generateDeck(CANNED_DECK, 1);
    const spot = { x: deck.spawn.x, y: deck.spawn.y };
    const there: RoomSpec = {
      ...airlock,
      fixtures: [],
      spawn: { ...spot, yaw: 0 },
    };
    expect(roomReading(there, null)).toBeNull();
    expect(computersOf(there, null)).toEqual([]);
    expect(focusOf(there, spawnPlayer(there))).toBeNull();
    // A deck whose wall monitor is in reach of the same spot.
    const at = wallAnchor({ x: spot.x, y: spot.y, side: "n" });
    const withMonitor: RoomSpec = {
      ...deck,
      spawn: there.spawn,
      props: [
        ...deck.props,
        { kind: "wall-monitor", variant: 0, anchor: "wall", ...at, seed: 1 },
      ],
    };
    expect(
      computerFocus(
        computersOf(withMonitor, null),
        spawnPlayer(withMonitor),
        withMonitor.title,
      ),
    ).not.toBeNull();
    const session = start({ client: null });
    session.showRoom(withMonitor);
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith(
      `SPACE READ ${withMonitor.title}`,
    );
    session.showRoom(there);
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith(null);
    hud.reader.mockClear();
    use();
    expect(hud.reader).not.toHaveBeenCalled();
  });
});

describe("keys", () => {
  it("opens the current engram in Fluid on F", () => {
    const session = start({ client: null });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    key("keydown", "KeyF");
    frames(1);
    expect(openFluid).toHaveBeenCalledWith("/d/station/e/manifest");
  });

  it("inverts the vertical look on I and remembers it", () => {
    const first = start({ client: null });
    first.showCanned(CANNED_BRIDGE);
    frames(1);
    mouseLook(-48);
    frames(4);
    expect(lastCamera().pitch).toBeGreaterThan(0);

    key("keydown", "KeyI");
    frames(1);
    expect(hud.notice).toHaveBeenCalledWith("LOOK INVERTED");
    expect(window.localStorage.getItem(INVERT_KEY)).toBe("1");
    const before = lastCamera().pitch;
    mouseLook(-48);
    frames(4);
    expect(lastCamera().pitch).toBeLessThan(before);
    first.dispose();

    const second = start({ client: null });
    second.showCanned(CANNED_BRIDGE);
    frames(1);
    mouseLook(-48);
    frames(4);
    expect(lastCamera().pitch).toBeLessThan(0);

    key("keydown", "KeyI");
    frames(1);
    expect(hud.notice).toHaveBeenCalledWith("LOOK NORMAL");
    expect(window.localStorage.getItem(INVERT_KEY)).toBe("0");
  });

  it("takes the normal look when the storage cannot be read", () => {
    window.localStorage.setItem(INVERT_KEY, "1");
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    const session = start({ client: null });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    mouseLook(-48);
    frames(4);
    expect(lastCamera().pitch).toBeGreaterThan(0);
  });
});

describe("the classic controls", () => {
  /** A session on the canned bridge, one tick in, at the entrance. */
  function onBridge(): Session {
    const session = start({ client: null });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    return session;
  }

  it("uses on Space, and E does nothing", () => {
    onBridge();
    walkToScope();
    key("keydown", "KeyE");
    frames(2);
    key("keyup", "KeyE");
    expect(hud.reader).not.toHaveBeenCalled();
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: "Station Crystalline" }),
    );
  });

  /**
   * What holding `codes` for `ticks` does on a session of its own, from a
   * spot a few steps into the bridge's hall: how far the eye moved along x
   * and z, how far the view turned, and the pitch it ends at.
   */
  function holding(codes: string[], ticks = 8) {
    // The clock starts over for each, so every session runs the same
    // ticks in the same frames and the distances compare exactly.
    now = 0;
    const session = onBridge();
    key("keydown", "KeyW");
    frames(6);
    key("keyup", "KeyW");
    frames(20);
    const [x, z] = eyeAt();
    const yaw = lastCamera().yaw;
    for (const code of codes) key("keydown", code);
    frames(ticks);
    for (const code of codes) key("keyup", code);
    const [x1, z1] = eyeAt();
    const out = {
      dx: x1 - x,
      dz: z1 - z,
      turned: lastCamera().yaw - yaw,
      pitch: lastCamera().pitch,
    };
    session.dispose();
    return out;
  }

  it("walks on Up and Down, as on W and S, and never pitches with them", () => {
    const up = holding(["ArrowUp"]);
    expect(up.dz).toBeLessThan(-0.5);
    expect(up.dz).toBeCloseTo(holding(["KeyW"]).dz, 9);
    expect(up.pitch).toBe(0);
    const down = holding(["ArrowDown"]);
    expect(down.dz).toBeGreaterThan(0.5);
    expect(down.dz).toBeCloseTo(holding(["KeyS"]).dz, 9);
    expect(down.pitch).toBe(0);
  });

  it("turns on Left and Right, and strafes on them while Alt is held", () => {
    const left = holding(["ArrowLeft"]);
    expect(left.turned).toBeGreaterThan(0.1);
    expect(Math.abs(left.dx)).toBeLessThan(1e-9);
    expect(holding(["ArrowRight"]).turned).toBeLessThan(-0.1);

    for (const alt of ["AltLeft", "AltRight"]) {
      const sideLeft = holding([alt, "ArrowLeft"]);
      expect(sideLeft.turned).toBe(0);
      expect(sideLeft.dx).toBeLessThan(-0.5);
      expect(sideLeft.dx).toBeCloseTo(holding(["KeyA"]).dx, 9);
      const sideRight = holding([alt, "ArrowRight"]);
      expect(sideRight.turned).toBe(0);
      expect(sideRight.dx).toBeGreaterThan(0.5);
      expect(sideRight.dx).toBeCloseTo(holding(["KeyD"]).dx, 9);
    }
  });

  it("strafes on comma and period, and no faster on two keys at once", () => {
    const comma = holding(["Comma"]);
    expect(comma.turned).toBe(0);
    expect(comma.dx).toBeCloseTo(holding(["KeyA"]).dx, 9);
    expect(comma.dx).toBeLessThan(-0.5);
    const period = holding(["Period"]);
    expect(period.dx).toBeCloseTo(holding(["KeyD"]).dx, 9);
    expect(period.dx).toBeGreaterThan(0.5);
    expect(holding(["KeyD", "Period"]).dx).toBeCloseTo(period.dx, 9);
    expect(holding(["AltLeft", "ArrowRight", "KeyD"]).dx).toBeCloseTo(
      period.dx,
      9,
    );
  });

  // Walking forward, a strafe of 2 would tilt the walk further to the
  // side than a strafe of 1, even after the wish is cut to length 1, so
  // this sees two strafe keys for one side summed instead of taken once.
  it("strafes on two keys for one side exactly as on one, while walking", () => {
    const one = holding(["KeyW", "KeyD"]);
    expect(one.dx).toBeGreaterThan(0.3);
    expect(one.dz).toBeLessThan(-0.3);
    for (const two of [
      ["KeyW", "KeyD", "AltLeft", "ArrowRight"],
      ["KeyW", "KeyD", "Period"],
      ["KeyW", "Period", "AltRight", "ArrowRight"],
    ]) {
      const both = holding(two);
      expect(both.dx).toBeCloseTo(one.dx, 9);
      expect(both.dz).toBeCloseTo(one.dz, 9);
    }
  });

  it("looks up and down with the mouse alone", () => {
    onBridge();
    mouseLook(-48);
    frames(4);
    expect(lastCamera().pitch).toBeGreaterThan(0);
  });

  /** Sends a cancelable key event and says whether it was prevented. */
  function prevented(
    type: "keydown" | "keyup",
    code: string,
    mods: KeyboardEventInit = {},
  ): boolean {
    const event = new KeyboardEvent(type, {
      code,
      cancelable: true,
      ...mods,
    });
    window.dispatchEvent(event);
    return event.defaultPrevented;
  }

  // Mutation caught: the session's own `onClaimedKey` added before the
  // input's listener, which then finds every claimed key cancelled and
  // drops it (M4 C26's guard in `input.ts`): no turning on the arrows, no
  // Space, in play.
  it("still hands the game the keys its own handler cancels", () => {
    const session = onBridge();
    const yaw = lastCamera().yaw;
    expect(prevented("keydown", "ArrowLeft")).toBe(true);
    frames(10);
    prevented("keyup", "ArrowLeft");
    frames(1);
    expect(lastCamera().yaw).not.toBeCloseTo(yaw, 3);
    session.dispose();
  });

  it("keeps the browser from scrolling or going back on the game's keys", () => {
    const session = onBridge();
    expect(prevented("keydown", "Space")).toBe(true);
    expect(prevented("keydown", "ArrowUp")).toBe(true);
    expect(prevented("keydown", "ArrowLeft", { altKey: true })).toBe(true);
    expect(prevented("keydown", "AltLeft", { altKey: true })).toBe(true);
    expect(prevented("keyup", "AltLeft")).toBe(true);
    expect(prevented("keyup", "AltRight")).toBe(true);
    expect(prevented("keydown", "Comma")).toBe(true);
    expect(prevented("keydown", "Period")).toBe(true);
    // Letters, and every browser shortcut with Ctrl or Cmd, stay the
    // browser's.
    expect(prevented("keydown", "KeyW")).toBe(false);
    expect(prevented("keydown", "ArrowLeft", { ctrlKey: true })).toBe(false);
    expect(prevented("keydown", "ArrowLeft", { metaKey: true })).toBe(false);
    session.dispose();
    expect(prevented("keydown", "Space")).toBe(false);
  });

  it("leaves every key to the level select while it is open", () => {
    const session = start({ client: null, onLevels: () => {} });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    type("idclev");
    frames(1);
    expect(prevented("keydown", "Space")).toBe(false);
    expect(prevented("keydown", "ArrowDown")).toBe(false);
    expect(prevented("keyup", "AltLeft")).toBe(false);
    session.closeLevels();
    expect(prevented("keydown", "Space")).toBe(true);
  });

  it("runs at about twice the walk while Shift is held", () => {
    const walked = holding(["KeyW"]).dz;
    expect(walked).toBeLessThan(-0.5);
    expect(holding(["ShiftLeft", "KeyW"]).dz).toBeLessThan(1.8 * walked);
    expect(holding(["ShiftRight", "ArrowUp"]).dz).toBeLessThan(1.8 * walked);
  });
});

describe("the level cheat", () => {
  let levels: ReturnType<typeof vi.fn<(open: boolean) => void>>;
  beforeEach(() => {
    levels = vi.fn<(open: boolean) => void>();
  });

  /** A session on the canned bridge with the cheat on, one tick in. */
  function onBridge(): Session {
    const session = start({ client: null, onLevels: levels });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    return session;
  }

  it("opens the level select on idclev and takes the word's I back", () => {
    const session = onBridge();
    type("idclev");
    frames(1);
    expect(levels).toHaveBeenCalledTimes(1);
    expect(levels).toHaveBeenLastCalledWith(true);
    // The I toggled the look on its way through; the match took it back
    // and took its notice down with it (C6).
    expect(window.localStorage.getItem(INVERT_KEY)).toBe("0");
    expect(hud.notice).toHaveBeenLastCalledWith(null);

    session.closeLevels();
    expect(levels).toHaveBeenLastCalledWith(false);
    mouseLook(-48);
    frames(4);
    expect(lastCamera().pitch).toBeGreaterThan(0);
  });

  it("reads the word across ticks, letter by letter", () => {
    onBridge();
    for (const ch of "idclev") {
      type(ch);
      frames(3);
    }
    expect(levels).toHaveBeenLastCalledWith(true);
    expect(window.localStorage.getItem(INVERT_KEY)).toBe("0");
    expect(hud.notice).toHaveBeenLastCalledWith(null);
  });

  it("forgets a word paused for longer than the gap", () => {
    onBridge();
    type("idc");
    frames(CHEAT_GAP_TICKS + 2);
    type("lev");
    frames(1);
    expect(levels).not.toHaveBeenCalled();
    // A plain I: its toggle stays.
    expect(window.localStorage.getItem(INVERT_KEY)).toBe("1");
  });

  it("types the word in front of a terminal without reading it", () => {
    onBridge();
    walkToScope();
    hud.reader.mockClear();
    // E is no use any more: no E, inside the word or alone, reads.
    type("idcle");
    frames(2);
    type("e");
    frames(2);
    expect(hud.reader).not.toHaveBeenCalled();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE READ Scope");

    type("idclev");
    frames(1);
    expect(levels).toHaveBeenLastCalledWith(true);
    expect(hud.reader).not.toHaveBeenCalled();
  });

  it("does nothing without onLevels, as on the look demo and the gallery", () => {
    const plain = start({ client: null });
    plain.showCanned(CANNED_BRIDGE);
    frames(1);
    type("idclev");
    frames(1);
    // No select, and the I is a plain toggle that nothing takes back.
    expect(window.localStorage.getItem(INVERT_KEY)).toBe("1");
    expect(hud.notice).toHaveBeenLastCalledWith("LOOK INVERTED");

    walkToScope();
    type("idcle");
    frames(1);
    expect(hud.reader).not.toHaveBeenCalled();
    key("keydown", "Space");
    frames(1);
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: "Station Crystalline" }),
    );
  });

  // Review Focus 1.
  it("reads the word through auto-repeat and a held key", () => {
    const session = onBridge();
    key("keydown", "KeyW");
    for (const ch of "idclev") {
      const code = `Key${ch.toUpperCase()}`;
      key("keydown", code);
      key("keydown", code, true);
      key("keydown", "KeyW", true);
      key("keydown", code, true);
      key("keyup", code);
      frames(2);
    }
    expect(levels).toHaveBeenCalledTimes(1);
    expect(levels).toHaveBeenLastCalledWith(true);
    expect(window.localStorage.getItem(INVERT_KEY)).toBe("0");

    // Open: the held W walks no further, its repeats included. The walk's
    // momentum runs out first, as in the reader test. It was walking at
    // full speed when the select opened and loses only 45 % a tick, so it
    // takes about twenty ticks to fall below the checks' precision.
    frames(30);
    const still = eyeAt();
    key("keydown", "KeyW", true);
    frames(10);
    expect(eyeAt()[0]).toBeCloseTo(still[0], 6);
    expect(eyeAt()[1]).toBeCloseTo(still[1], 6);

    // Closed: the W taken on the way in is forgotten until pressed again.
    session.closeLevels();
    frames(5);
    expect(eyeAt()[0]).toBeCloseTo(still[0], 6);
    expect(eyeAt()[1]).toBeCloseTo(still[1], 6);
    key("keyup", "KeyW");
  });

  // Review Focus 2.
  it("ignores every key typed while the level select is open", () => {
    const session = onBridge();
    // In front of the Scope, so a use that got through would read it. The
    // walk's momentum runs out before the select opens.
    walkToScope();
    frames(20);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE READ Scope");
    type("idclev");
    frames(1);
    expect(levels).toHaveBeenLastCalledWith(true);
    expect(hud.reader).not.toHaveBeenCalled();
    const still = eyeAt();
    const pitch = lastCamera().pitch;
    const yaw = lastCamera().yaw;
    const rooms = renderer.setRoom.mock.calls.length;
    hud.status.mockClear();
    for (const code of [
      "KeyW",
      "KeyA",
      "KeyS",
      "KeyD",
      "ArrowLeft",
      "ArrowUp",
      "Space",
      "KeyF",
      "KeyI",
      "Digit1",
    ]) {
      key("keydown", code);
      frames(2);
      key("keyup", code);
    }
    type("idclev");
    frames(5);
    expect(eyeAt()[0]).toBeCloseTo(still[0], 6);
    expect(eyeAt()[1]).toBeCloseTo(still[1], 6);
    expect(lastCamera().pitch).toBeCloseTo(pitch, 6);
    expect(lastCamera().yaw).toBeCloseTo(yaw, 6);
    expect(levels).toHaveBeenCalledTimes(1);
    expect(window.localStorage.getItem(INVERT_KEY)).toBe("0");
    expect(openFluid).not.toHaveBeenCalled();
    expect(hud.reader).not.toHaveBeenCalled();
    expect(renderer.setRoom.mock.calls.length).toBe(rooms);
    // No key switches the look, so Digit1 does nothing here either.
    expect(hud.status).toHaveBeenCalled();

    // Closed: nothing typed inside comes back as a command or a step.
    session.closeLevels();
    frames(5);
    expect(eyeAt()[0]).toBeCloseTo(still[0], 6);
    expect(eyeAt()[1]).toBeCloseTo(still[1], 6);
    expect(openFluid).not.toHaveBeenCalled();
    expect(window.localStorage.getItem(INVERT_KEY)).toBe("0");
  });

  // Review Focus 3.
  it("reads no word while the CRT reader is open", () => {
    const session = onBridge();
    walkToScope();
    key("keydown", "Space");
    key("keyup", "Space");
    frames(1);
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: "Station Crystalline" }),
    );
    type("idclev");
    frames(2);
    expect(levels).not.toHaveBeenCalled();
    expect(window.localStorage.getItem(INVERT_KEY)).toBe(null);

    session.closeReader();
    type("idclev");
    frames(1);
    expect(levels).toHaveBeenLastCalledWith(true);
    expect(hud.reader).toHaveBeenLastCalledWith(null);
  });

  it("jumps to a domain's bridge with an ordinary go and closes the select", async () => {
    serve({
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "",
        folders: [],
        engrams: [
          {
            permalink: "manifest",
            title: "Eng",
            type: "manifest",
            status: "stable",
          },
        ],
        truncated: false,
        total: 1,
      }),
      "/domains/eng/engrams/manifest": () => detailResponse("manifest", "Eng"),
      "/domains/eng/inbound/manifest": () => EMPTY_INBOUND,
    });
    const session = start({ onLevels: levels });
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    await vi.waitFor(() => {
      expect(navigate).toHaveBeenCalledTimes(1);
    });
    frames(1);
    type("idclev");
    frames(1);
    expect(levels).toHaveBeenLastCalledWith(true);

    session.jump("eng");
    expect(levels).toHaveBeenLastCalledWith(false);
    // The connector names the domain, not the bridge's permalink (C10).
    expect(hud.connector).toHaveBeenLastCalledWith(true, "eng");
    await vi.waitFor(() => {
      expect(navigate).toHaveBeenCalledTimes(2);
    });
    expect(navigate).toHaveBeenLastCalledWith("/%CF%80/d/eng");
    expect(session.current).toEqual({ kind: "bridge", domain: "eng" });
    expect(roomsSet()).toEqual(["alpha", "manifest"]);
    // The connector's closing call names the domain too, not just the
    // opening one.
    expect(hud.connector).toHaveBeenCalledWith(false, "eng");
  });

  it("closes the select on a go from outside and on dispose", () => {
    const session = onBridge();
    type("idclev");
    frames(1);
    session.go({ kind: "engram", domain: "station", permalink: "old-bridge" });
    expect(levels).toHaveBeenLastCalledWith(false);

    type("idclev");
    frames(1);
    expect(levels).toHaveBeenLastCalledWith(true);
    session.dispose();
    expect(levels).toHaveBeenLastCalledWith(false);
  });

  it("opens on the dark screen before the first room (C5)", async () => {
    serve({
      "/domains/eng/engrams/alpha": () => {
        throw new ApiProblem(404, "not found", "no alpha");
      },
    });
    const session = start({ onLevels: levels });
    session.go({ kind: "engram", domain: "eng", permalink: "alpha" });
    await vi.waitFor(() => {
      expect(hud.notice).toHaveBeenLastCalledWith(NOT_FOUND);
    });
    type("idclev");
    frames(1);
    expect(levels).toHaveBeenLastCalledWith(true);
    // The standing notice comes back once the look notice is taken down.
    expect(hud.notice).toHaveBeenLastCalledWith(NOT_FOUND);
    expect(session.current).toBe(null);
  });
});

describe("malfunctions", () => {
  /** The index of the `n`th fixture of `kind`, in fixture order. */
  const nth = (room: RoomSpec, kind: Fixture["kind"], n: number) => {
    let seen = -1;
    const i = room.fixtures.findIndex((f) => f.kind === kind && ++seen === n);
    if (i < 0) throw new Error(`no ${kind} ${String(n)}`);
    return i;
  };

  /** The fixture at `i`, which must exist. */
  const fixtureAt = (room: RoomSpec, i: number): Fixture => {
    const f = room.fixtures[i];
    if (f === undefined) throw new Error(`no fixture ${String(i)}`);
    return f;
  };

  /** `room` with the player spawned in fixture `i`'s cell, facing it. */
  const before = (room: RoomSpec, i: number): RoomSpec => ({
    ...room,
    spawn: wallFacingSpawn(fixtureAt(room, i).slot),
  });

  const gallery = galleryRoom();
  const door0 = nth(gallery, "door", 0);
  const door1 = nth(gallery, "door", 1);
  const door3 = nth(gallery, "door", 3);
  const door4 = nth(gallery, "door", 4);
  const hatch0 = nth(gallery, "hatch", 0);
  const portal0 = nth(gallery, "portal", 0);

  /** The fault frames of every draw from call `from` on. */
  const faultsSince = (from = 0): ReadonlyMap<number, FaultFrame>[] =>
    renderer.draw.mock.calls.slice(from).map((c) => c[4]);

  /** The fault frames of the last draw. */
  const lastFaults = (): ReadonlyMap<number, FaultFrame> => {
    const call = renderer.draw.mock.calls.at(-1);
    if (call === undefined) throw new Error("nothing drawn");
    return call[4];
  };

  /** The door fractions of the last draw. */
  const lastDoors = (): ReadonlyMap<string, number> => {
    const call = renderer.draw.mock.calls.at(-1);
    if (call === undefined) throw new Error("nothing drawn");
    return call[3];
  };

  /** A loader that answers every travel with `kind` at once. */
  const failing =
    (kind: "missing" | "denied" | "offline"): PlaceLoader =>
    () =>
      Promise.resolve({ kind });

  /** How often the connector went up. */
  const connectorUps = () =>
    hud.connector.mock.calls.filter(([active]) => active).length;

  /** The HUD prompts written from call `from` on. */
  const promptsSince = (from: number) =>
    hud.prompt.mock.calls.slice(from).map(([text]) => text);

  /** How far in front of fixture `i`'s wall the eye of the last frame is. */
  const depthAt = (room: RoomSpec, i: number) => {
    const w = wallPoint(fixtureAt(room, i).slot);
    const eye = lastCamera().eye;
    return (eye[0] - w.x) * w.inward[0] + (eye[2] - w.z) * w.inward[1];
  };

  /** Presses Space, the use key, for one frame. */
  const pressUse = () => {
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
  };

  /**
   * Holds W until a travel starts, then lets go: until the connector goes
   * up, or, with `loads` false (no client and no loader, where `go` fails
   * at once), until a notice goes up.
   */
  const walkIn = (loads = true) => {
    const ups = connectorUps();
    const notices = hud.notice.mock.calls.length;
    const started = () =>
      loads
        ? connectorUps() > ups
        : hud.notice.mock.calls.slice(notices).some(([t]) => t !== null);
    key("keydown", "KeyW");
    for (let i = 0; i < 80 && !started(); i++) frames(1);
    key("keyup", "KeyW");
    expect(started()).toBe(true);
    expect(connectorUps()).toBe(loads ? ups + 1 : ups);
  };

  it("stutters a ?FILE NOT FOUND door while the player stands near it", () => {
    const session = start({ client: null });
    session.showRoom(before(gallery, door4));
    frames(60);
    const opens = faultsSince().flatMap((m) => {
      const f = m.get(door4);
      return f === undefined ? [] : [f.open];
    });
    expect(opens.some((o) => o >= 0.3 && o <= 0.54)).toBe(true);
    expect(hud.prompt).toHaveBeenCalledWith("SEALED ?FILE NOT FOUND");
  });

  it("sends one fault cue per run of a stuttering door, placed (M4 C23, F15)", () => {
    // Mutation caught: the fault cues not sent, or sent every frame.
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    session.showRoom(before(gallery, door4));
    frames(60);
    const runs = faultsSince().reduce(
      (n, m, i, all) => (m.has(door4) && !all[i - 1]?.has(door4) ? n + 1 : n),
      0,
    );
    expect(runs).toBeGreaterThanOrEqual(1);
    const faults = cues.filter(
      (c): c is Extract<Cue, { kind: "fault" }> => c.kind === "fault",
    );
    expect(faults).toHaveLength(runs);
    faults.forEach((c, i) => {
      expect(c).toMatchObject({ way: "door", run: i + 1 });
      expect(c.gain).toBeGreaterThan(0.3);
    });
  });

  it("leaves a NO ROUTE door still", () => {
    const session = start({ client: null });
    session.showRoom(before(gallery, door3));
    frames(60);
    expect(faultsSince().some((m) => m.has(door3))).toBe(false);
    expect(hud.prompt).toHaveBeenCalledWith("SEALED NO ROUTE");
  });

  it("a broken door stays shut to collision and never carries the player", async () => {
    const sealed = start({ client: null });
    sealed.showRoom(before(gallery, door4));
    key("keydown", "KeyW");
    for (let i = 0; i < 175; i++) {
      frames(1);
      expect(depthAt(gallery, door4)).toBeGreaterThanOrEqual(
        PLAYER_RADIUS - 1e-6,
      );
    }
    key("keyup", "KeyW");
    expect(hud.connector).not.toHaveBeenCalledWith(
      true,
      expect.anything(),
      expect.anything(),
    );
    expect(faultsSince().some((m) => m.has(door4))).toBe(true);
    sealed.dispose();

    const open = start({ client: null, load: failing("missing") });
    open.showRoom(before(gallery, door0));
    key("keydown", "KeyW");
    for (let i = 0; i < 80 && connectorUps() === 0; i++) {
      frames(1);
      expect(depthAt(gallery, door0)).toBeGreaterThanOrEqual(
        PLAYER_RADIUS - 1e-6,
      );
    }
    expect(connectorUps()).toBe(1);
    await flush();
    expect(hud.notice).toHaveBeenCalledWith("?FILE NOT FOUND");
    const calls = hud.connector.mock.calls.length;
    for (let i = 0; i < 175; i++) {
      frames(1);
      expect(depthAt(gallery, door0)).toBeGreaterThanOrEqual(
        PLAYER_RADIUS - 1e-6,
      );
    }
    key("keyup", "KeyW");
    expect(hud.connector.mock.calls.length).toBe(calls);
    expect(connectorUps()).toBe(1);
  });

  it("shuts a door that failed on travel, runs it once, then keeps it sealed", async () => {
    const session = start({ client: null, load: failing("denied") });
    session.showRoom(before(gallery, door1));
    pressUse();
    frames(15);
    expect(lastDoors().get(`door:${String(door1)}`)).toBe(1);
    walkIn();
    await flush();
    expect(hud.connector).toHaveBeenLastCalledWith(false, expect.any(String));
    expect(hud.notice).toHaveBeenCalledWith("ACCESS DENIED");

    const mark = renderer.draw.mock.calls.length;
    frames(60);
    const draws = renderer.draw.mock.calls.slice(mark);
    const shut = draws.findIndex(
      (c) => c[3].get(`door:${String(door1)}`) === 0,
    );
    expect(shut).toBeGreaterThanOrEqual(0);
    expect(shut).toBeLessThan(12);
    const first = draws.findIndex((c) => c[4].has(door1));
    expect(first).toBeGreaterThanOrEqual(shut);
    expect(first).toBeLessThanOrEqual(shut + 2);
    // No fault frame while the door was still shutting.
    expect(draws.slice(0, shut).some((c) => c[4].has(door1))).toBe(false);
    const peak = Math.max(
      ...draws.flatMap((c) => {
        const f = c[4].get(door1);
        return f === undefined ? [] : [f.open];
      }),
    );
    expect(peak).toBeGreaterThanOrEqual(0.3);
    expect(peak).toBeLessThanOrEqual(0.54);
    expect(hud.prompt).toHaveBeenCalledWith("SEALED ACCESS DENIED");

    // A use at the sealed door starts no travel and opens nothing.
    const ups = connectorUps();
    pressUse();
    frames(20);
    expect(connectorUps()).toBe(ups);
    expect(lastDoors().get(`door:${String(door1)}`)).toBe(0);
  });

  it("pops a hatch lid once when its crawl fails", async () => {
    const session = start({ client: null, load: failing("missing") });
    session.showRoom(before(gallery, hatch0));
    frames(2);
    expect(hud.prompt).toHaveBeenLastCalledWith(
      expect.stringMatching(/^SPACE CRAWL /),
    );
    pressUse();
    expect(connectorUps()).toBe(1);
    await flush();
    const mark = renderer.draw.mock.calls.length;
    frames(2);
    expect(faultsSince(mark).some((m) => m.has(hatch0))).toBe(true);
    expect(hud.prompt).toHaveBeenLastCalledWith("SEALED ?FILE NOT FOUND");

    // The failed hatch carries no one: hatchTravel reads the failed map.
    pressUse();
    frames(5);
    expect(connectorUps()).toBe(1);
  });

  it("collapses a portal that fails on travel", async () => {
    const session = start({ client: null, load: failing("missing") });
    session.showRoom(before(gallery, portal0));
    walkIn();
    await flush();
    const mark = renderer.draw.mock.calls.length;
    frames(60);
    expect(faultsSince(mark).some((m) => m.get(portal0)?.scale === 0)).toBe(
      true,
    );
    expect(hud.prompt).toHaveBeenLastCalledWith("SEALED ?FILE NOT FOUND");

    // Back off and walk in again: the failed portal carries no one, even
    // once the latch of the first travel is gone.
    key("keydown", "KeyS");
    frames(20);
    key("keyup", "KeyS");
    expect(depthAt(gallery, portal0)).toBeGreaterThan(1);
    key("keydown", "KeyW");
    frames(40);
    key("keyup", "KeyW");
    expect(depthAt(gallery, portal0)).toBeLessThan(0.5);
    expect(connectorUps()).toBe(1);
  });

  describe("only a missing or denied travel seals its way", () => {
    /**
     * Walks into door 0 of the gallery, waits for the answer and checks the
     * notice, then that the door never says SEALED, never runs a fault and
     * still opens for the player.
     */
    const walksIntoDoor0 = async (
      session: Session,
      notice: string,
      loads = true,
    ): Promise<void> => {
      session.showRoom(before(gallery, door0));
      walkIn(loads);
      const from = hud.prompt.mock.calls.length;
      const mark = renderer.draw.mock.calls.length;
      await flush();
      expect(hud.notice).toHaveBeenCalledWith(notice);
      frames(60);
      expect(
        promptsSince(from).some((p) => p?.startsWith("SEALED") === true),
      ).toBe(false);
      expect(faultsSince(mark).some((m) => m.has(door0))).toBe(false);
      expect(lastDoors().get(`door:${String(door0)}`)).toBe(1);
    };

    it("not SIGNAL LOST from the loader", async () => {
      await walksIntoDoor0(
        start({ client: null, load: failing("offline") }),
        "SIGNAL LOST",
      );
    });

    it("not a thrown ?LOAD ERROR", async () => {
      await walksIntoDoor0(
        start({ client: null, load: () => Promise.reject(new Error("x")) }),
        "?LOAD ERROR",
      );
    });

    it("not SIGNAL LOST with no client and no loader", async () => {
      await walksIntoDoor0(start({ client: null }), "SIGNAL LOST", false);
    });

    it("not an outside go that answers missing", async () => {
      const session = start({ client: null, load: failing("missing") });
      session.showRoom(before(gallery, door0));
      frames(20);
      const from = hud.prompt.mock.calls.length;
      const mark = renderer.draw.mock.calls.length;
      const door = fixtureAt(gallery, door0);
      if (door.kind !== "door" || door.address === null) {
        throw new Error("door 0 leads somewhere");
      }
      session.go(stationOfPlace(door.address));
      await flush();
      expect(hud.notice).toHaveBeenCalledWith("?FILE NOT FOUND");
      frames(60);
      expect(
        promptsSince(from).some((p) => p?.startsWith("SEALED") === true),
      ).toBe(false);
      // Only the ways sealed from the start run faults.
      const faulted = new Set(faultsSince(mark).flatMap((m) => [...m.keys()]));
      expect(faulted.has(door0)).toBe(false);
      expect(lastDoors().get(`door:${String(door0)}`)).toBe(1);
    });

    it("not a room the renderer refuses", async () => {
      let setRooms = 0;
      const refusing = stubRenderer();
      refusing.setRoom.mockImplementation(() => {
        if (++setRooms > 1) throw new Error("no layers left");
      });
      renderer = refusing;
      const session = start({
        client: null,
        load: () =>
          Promise.resolve({
            kind: "engram" as const,
            place: CANNED_BRIDGE,
            folder: "",
          }),
      });
      session.showRoom(before(gallery, door0));
      const here = session.current;
      walkIn();
      const from = hud.prompt.mock.calls.length;
      const mark = renderer.draw.mock.calls.length;
      await flush();
      expect(hud.notice).toHaveBeenCalledWith("?LOAD ERROR");
      expect(session.current).toEqual(here);
      frames(60);
      expect(
        promptsSince(from).some((p) => p?.startsWith("SEALED") === true),
      ).toBe(false);
      expect(faultsSince(mark).some((m) => m.has(door0))).toBe(false);
      expect(lastDoors().get(`door:${String(door0)}`)).toBe(1);
    });
  });

  it("a stale failure seals nothing in the room entered since", async () => {
    const answer = deferred<{ kind: "missing" }>();
    const session = start({ client: null, load: () => answer.promise });
    session.showRoom(before(gallery, door0));
    walkIn();
    session.showRoom(before(gallery, door4));
    answer.resolve({ kind: "missing" });
    await flush();
    frames(60);
    expect(faultsSince().some((m) => m.has(door0))).toBe(false);

    session.showRoom(before(gallery, door0));
    const from = hud.prompt.mock.calls.length;
    const mark = renderer.draw.mock.calls.length;
    frames(60);
    expect(
      promptsSince(from).some((p) => p?.startsWith("SEALED") === true),
    ).toBe(false);
    expect(faultsSince(mark).some((m) => m.has(door0))).toBe(false);
    expect(lastDoors().get(`door:${String(door0)}`)).toBe(1);
  });

  it("keeps a failure across a restored context, and clears it on re-entry", async () => {
    const canvas = document.createElement("canvas");
    const session = start({
      client: null,
      canvas,
      load: failing("missing"),
    });
    session.showRoom(before(gallery, door0));
    walkIn();
    await flush();
    // The door shuts over twelve ticks, then its run starts.
    for (let i = 0; i < 20 && !lastFaults().has(door0); i++) frames(1);
    expect(lastFaults().has(door0)).toBe(true);

    frames(4);
    expect(hud.prompt).toHaveBeenLastCalledWith("SEALED ?FILE NOT FOUND");
    const beforeLoss = lastFaults().get(door0);

    canvas.dispatchEvent(new Event("webglcontextlost", { cancelable: true }));
    canvas.dispatchEvent(new Event("webglcontextrestored"));
    frames(5);
    expect(hud.prompt).toHaveBeenLastCalledWith("SEALED ?FILE NOT FOUND");
    const afterRestore = lastFaults().get(door0);

    // The run picks up where it was: both frames are from the door's first
    // run, about five ticks apart, in its shudder where every frame differs.
    const door = fixtureAt(gallery, door0);
    if (door.kind !== "door") throw new Error("door 0 is a door");
    const run = planRun("door", faultSeed(door.slot, door.seed), 0);
    const at = (f: FaultFrame | undefined) =>
      run.findIndex((r) => JSON.stringify(r) === JSON.stringify(f));
    const was = at(beforeLoss);
    const is = at(afterRestore);
    expect(was).toBeGreaterThan(0);
    expect(is - was).toBeGreaterThanOrEqual(4);
    expect(is - was).toBeLessThanOrEqual(6);

    // A fresh entry of the same room forgets the failure.
    session.showRoom(before(gallery, door0));
    const mark = renderer.draw.mock.calls.length;
    frames(20);
    expect(hud.prompt).toHaveBeenLastCalledWith(null);
    expect(faultsSince(mark).some((m) => m.has(door0))).toBe(false);
    expect(lastDoors().get(`door:${String(door0)}`)).toBe(1);
  });

  describe("on the canned bridge", () => {
    const bridge = generateRoom(CANNED_BRIDGE);
    /** The blast door straight ahead of the bridge's entrance. */
    const blast = bridge.fixtures.findIndex(
      (f) => f.kind === "door" && f.style === "blast",
    );
    const blastKey = (() => {
      const f = bridge.fixtures[blast];
      if (f?.kind !== "door" || f.address === null) {
        throw new Error("the bridge has an open blast door");
      }
      return f.address.permalink;
    })();

    /**
     * Walks from the entrance up to the blast door, opens it with Space, walks
     * in and lets the failed answer land.
     */
    const failBlast = async () => {
      key("keydown", "KeyW");
      const offered = () =>
        hud.prompt.mock.calls.at(-1)?.[0]?.startsWith("SPACE OPEN") === true;
      for (let i = 0; i < 120 && !offered(); i++) frames(1);
      key("keyup", "KeyW");
      expect(offered()).toBe(true);
      pressUse();
      frames(15);
      walkIn();
      await flush();
      expect(hud.notice).toHaveBeenCalledWith("?FILE NOT FOUND");
      frames(2);
      expect(hud.prompt).toHaveBeenLastCalledWith("SEALED ?FILE NOT FOUND");
    };

    it("keeps a failed way when the same place is shown again", async () => {
      expect(blast).toBeGreaterThanOrEqual(0);
      const session = start({ client: null, load: failing("missing") });
      session.showCanned(CANNED_BRIDGE);
      frames(1);
      await failBlast();

      session.showCanned(CANNED_BRIDGE);
      const mark = renderer.draw.mock.calls.length;
      frames(60);
      expect(hud.prompt).toHaveBeenLastCalledWith("SEALED ?FILE NOT FOUND");
      expect(faultsSince(mark).some((m) => m.has(blast))).toBe(true);
      expect(lastDoors().get(`door:${String(blast)}`)).toBe(0);
    });

    it("warms the cache for a failed way no more", async () => {
      serve();
      const session = start({ load: failing("missing") });
      session.showCanned(CANNED_BRIDGE);
      frames(1);
      await failBlast();
      const warmed = () =>
        prefetchMock.mock.calls.filter(([, , permalink]) => {
          return permalink === blastKey;
        }).length;
      expect(warmed()).toBe(1);

      // Shown again, the visit keeps its failure but forgets what it
      // warmed: the player still stands at the failed door, which is not
      // warmed a second time.
      session.showCanned(CANNED_BRIDGE);
      frames(20);
      expect(warmed()).toBe(1);
    });
  });

  it("seals nothing when an outside go fails while a travel is pending", async () => {
    const first = deferred<{ kind: "missing" }>();
    let calls = 0;
    const session = start({
      client: null,
      load: () =>
        ++calls === 1 ? first.promise : Promise.resolve({ kind: "missing" }),
    });
    session.showRoom(before(gallery, door0));
    walkIn();
    session.go({ kind: "engram", domain: "dev", permalink: "elsewhere" });
    await flush();
    expect(hud.notice).toHaveBeenCalledWith("?FILE NOT FOUND");
    first.resolve({ kind: "missing" });
    await flush();
    const from = hud.prompt.mock.calls.length;
    const mark = renderer.draw.mock.calls.length;
    frames(60);
    expect(
      promptsSince(from).some((p) => p?.startsWith("SEALED") === true),
    ).toBe(false);
    expect(faultsSince(mark).some((m) => m.has(door0))).toBe(false);
    expect(lastDoors().get(`door:${String(door0)}`)).toBe(1);
  });

  it("gives the renderer the same frames for the same room on two sessions", () => {
    const seen: ReadonlyMap<number, FaultFrame>[] = [];
    for (let s = 0; s < 2; s++) {
      now = 0;
      renderer = stubRenderer();
      const session = start({ client: null });
      session.showRoom(before(gallery, door4));
      frames(20);
      seen.push(lastFaults());
      session.dispose();
    }
    expect(seen[0]?.size).toBeGreaterThan(0);
    expect(seen[1]).toEqual(seen[0]);
  });
});

describe("the police box's doors", () => {
  it("opens and closes on Space and draws the leaves by their fraction (2.6e C10)", () => {
    // Mutation caught: the box focus never read (the press drained by the
    // fixture branch), or doorOpen missing the box's key.
    const session = start();
    const i = standAtBox(session);
    expect(i).toBeGreaterThanOrEqual(0);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
    key("keydown", "Space");
    key("keyup", "Space");
    frames(19);
    expect(lastDoors().get(`box:${String(i)}`)).toBe(1);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE CLOSE");
    key("keydown", "Space");
    key("keyup", "Space");
    frames(19);
    expect(lastDoors().get(`box:${String(i)}`)).toBe(0);
  });

  it("keeps Space at the box with a placard nearer in reach (0.22 R13)", () => {
    // Mutation caught: the session taking any fixture focus before the box,
    // so the nearer placard opens the reader and the box never opens.
    const hall = heroHallRoom();
    const index = hall.heroes.findIndex((h) => h.kind === "police-box");
    expect(index).toBeGreaterThanOrEqual(0);
    const front = boxFront(hall.heroes[index]!);
    const dist = REACH - 0.4;
    // The spot `standAtBox` stands the player on, looking at the box.
    const player = {
      x: front.x + front.inward[0] * dist,
      z: front.z + front.inward[1] * dist,
      vx: 0,
      vz: 0,
      yaw: Math.atan2(front.inward[0], front.inward[1]),
      pitch: 0,
      bob: 0,
    };
    // A placard on the first wall edge near the player that `focusOf`
    // offers from there, nearer than the box's front.
    const sides = ["n", "e", "s", "w"] as const;
    let room: RoomSpec | null = null;
    for (let y = 0; y < hall.depth && room === null; y++) {
      for (let x = 0; x < hall.width && room === null; x++) {
        for (const side of sides) {
          const slot = { x, y, side };
          const w = wallPoint(slot);
          if (Math.hypot(w.x - player.x, w.z - player.z) >= dist) continue;
          const candidate: RoomSpec = {
            ...hall,
            fixtures: [
              ...hall.fixtures,
              { kind: "placard", slot, lines: ["NEAR"] },
            ],
          };
          if (focusOf(candidate, player)?.kind === "placard") {
            room = candidate;
            break;
          }
        }
      }
    }
    if (room === null) throw new Error("no placard spot nearer than the box");
    expect(boxFocus(room, player, new Map())).not.toBeNull();
    const session = start();
    const i = standAtBox(session, room);
    expect(i).toBe(index);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
    key("keydown", "Space");
    key("keyup", "Space");
    frames(19);
    expect(hud.reader).not.toHaveBeenCalled();
    expect(lastDoors().get(`box:${String(i)}`)).toBe(1);
  });

  it("never walks in without the console room option (2.6e C21)", () => {
    // Mutation caught: a walk-in on a dev route.
    const session = start();
    standAtBox(session);
    key("keydown", "Space");
    key("keyup", "Space");
    frames(19);
    const before = session.current;
    key("keydown", "ArrowUp");
    frames(60);
    key("keyup", "ArrowUp");
    expect(renderer.setRoom).toHaveBeenCalledTimes(1);
    expect(session.current).toEqual(before);
  });
});

const row = (
  name: string,
  canonicalName: string | null = null,
  aliases: string[] = [],
): DomainRow => ({ name, canonicalName, aliases });

/**
 * The hero hall's domain: the room left when the tests walk in from the hall.
 */
const HALL = heroHallRoom().domain;

/**
 * Answers every address as `stationLoad` does: a bridge (every jump and
 * every walk out of the console room goes to one) is the canned bridge
 * moved to its domain, with the canned bridge data.
 */
const okBridge: PlaceLoader = (a, signal) => stationLoad(a, signal);

/** The bridge room `okBridge` answers for `domain`, as `roomFor` builds it. */
function bridgeRoomOf(domain: string): RoomSpec {
  return roomFor(
    {
      kind: "bridge",
      place: { ...CANNED_BRIDGE, domain, permalink: "manifest" },
      bridge: { ...CANNED_BRIDGE_DATA, domain, display: domain },
    },
    null,
    null,
  ).room;
}

/**
 * A session with the console room switched on, its listing `rows` (a value
 * or a promise).
 */
function startWithConsole(
  rows: readonly DomainRow[] | null | Promise<readonly DomainRow[] | null>,
  load: PlaceLoader,
  onLevels?: (open: boolean) => void,
): Session {
  return start({
    load,
    consoleRoom: { domains: () => Promise.resolve(rows) },
    ...(onLevels === undefined ? {} : { onLevels }),
  });
}

/**
 * Opens the box in front and walks forward until the room changes (at most
 * 60 ticks).
 */
function walkIn() {
  key("keydown", "Space");
  key("keyup", "Space");
  frames(19);
  const before = renderer.setRoom.mock.calls.length;
  key("keydown", "ArrowUp");
  for (let t = 0; t < 60 && renderer.setRoom.mock.calls.length === before; t++)
    frames(1);
  key("keyup", "ArrowUp");
}

/** Backs from the console room's spawn into its inner doors. */
function backOut(ticks = 40) {
  key("keydown", "ArrowDown");
  frames(ticks);
  key("keyup", "ArrowDown");
}

/** The room the renderer was last handed. */
const lastRoom = () => renderer.setRoom.mock.calls.at(-1)?.[0];

describe("the console room", () => {
  it("cuts into the console room on walking in: no connector, no navigation, the room left kept as current (2.6e C12)", () => {
    // Mutation caught: the connector shown, navigate called, or current
    // moved to the console room; and the status line leading with an
    // empty title (its separator first).
    const session = startWithConsole([row(HALL), row("ops")], okBridge);
    standAtBox(session);
    const before = session.current;
    hud.connector.mockClear();
    walkIn();
    frames(1);
    expect(isConsole(lastRoom())).toBe(true);
    expect(hud.connector).not.toHaveBeenCalled();
    expect(navigate).not.toHaveBeenCalled();
    expect(session.current).toEqual(before);
    expect(lastCamera().yaw).toBe(0);
    const status = hud.status.mock.calls.at(-1)?.[0] ?? "";
    expect(status.startsWith("  |  ")).toBe(false);
    expect(
      status.startsWith(`${lastRoom()?.condition.toUpperCase() ?? "?"}  |  `),
    ).toBe(true);
  });

  it("walks out to another domain's bridge, the connector naming it, and steps out of a box there (2.6e C13, C14)", async () => {
    // Mutation caught: the exit going to the room left's own domain, the
    // connector showing the permalink, the landing without the box.
    const session = startWithConsole([row(HALL), row("ops")], okBridge);
    standAtBox(session);
    walkIn();
    await flush();
    backOut();
    expect(hud.connector).toHaveBeenCalledWith(true, "ops");
    await vi.waitFor(() => {
      expect(navigate).toHaveBeenCalledWith("/%CF%80/d/ops");
    });
    const bridge = lastRoom();
    const plain = bridgeRoomOf("ops");
    expect(bridge?.heroes.filter((h) => h.kind === "police-box").length).toBe(
      plain.heroes.filter((h) => h.kind === "police-box").length + 1,
    );
    expect(session.current).toEqual({ kind: "bridge", domain: "ops" });
  });

  it("a failed exit leaves the player inside and fires again only after the doorway is left (Review Focus 2)", async () => {
    // Mutation caught: no latch (a load every tick in the doorway), or the
    // player thrown out of the room on a failure.
    let calls = 0;
    const load: PlaceLoader = (a, signal) => {
      calls++;
      return calls === 1
        ? Promise.resolve({ kind: "missing" })
        : okBridge(a, signal);
    };
    const session = startWithConsole([row(HALL), row("ops")], load);
    standAtBox(session);
    walkIn();
    await flush();
    backOut();
    await flush();
    frames(30); // still pressed against the doors
    await flush();
    expect(calls).toBe(1);
    expect(hud.notice).toHaveBeenCalledWith(NOT_FOUND);
    expect(isConsole(lastRoom())).toBe(true);
    key("keydown", "ArrowUp");
    frames(20);
    key("keyup", "ArrowUp");
    backOut();
    await vi.waitFor(() => {
      expect(calls).toBe(2);
    });
    await vi.waitFor(() => {
      expect(navigate).toHaveBeenCalledWith("/%CF%80/d/ops");
    });
    expect(domainNow(session)).toBe("ops");
  });

  it("never cuts in while an overlay has the keys or a load is in flight, and a jump from inside leaves the room (Review Focus 4)", async () => {
    // Mutation caught: the walk-in without its modal or loading guard, or
    // a jump that lands with the arrival box.
    const levels = vi.fn<(open: boolean) => void>();
    const slow = deferred<LoadedStation>();
    const load: PlaceLoader = (a, signal) =>
      a.kind === "engram" && a.permalink === "slow"
        ? slow.promise
        : okBridge(a, signal);
    const session = startWithConsole([row(HALL), row("ops")], load, levels);
    // Stand in the walk-in zone itself, so only the guards keep the cut out.
    const i = standAtBox(session);
    const h = heroHallRoom().heroes[i]!;
    const f = boxFront(h);
    const at = { x: f.x + f.inward[0] * 0.36, z: f.z + f.inward[1] * 0.36 };
    session.showRoom(
      {
        ...heroHallRoom(),
        spawn: {
          x: at.x / CELL - 0.5,
          y: at.z / CELL - 0.5,
          yaw: Math.atan2(f.inward[0], f.inward[1]),
        },
      },
      undefined,
      HALL_ADDRESS,
    );
    const shown = renderer.setRoom.mock.calls.length;
    type("idclev");
    frames(1);
    expect(levels).toHaveBeenLastCalledWith(true);
    frames(30); // the doors could not be opened: the select has the keys
    expect(renderer.setRoom.mock.calls.length).toBe(shown);
    session.closeLevels();
    key("keydown", "Space");
    key("keyup", "Space");
    frames(10); // half open
    session.go({ kind: "engram", domain: HALL, permalink: "slow" });
    frames(20); // open now, the player in the zone, a load in flight
    expect(renderer.setRoom.mock.calls.length).toBe(shown);
    slow.resolve({
      kind: "engram",
      place: { ...CANNED_BRIDGE, domain: HALL, permalink: "slow" },
      folder: "",
    });
    await flush();
    // Inside, a jump leaves like any go and lands without a box.
    standAtBox(session);
    walkIn();
    await flush();
    session.jump("ops");
    await vi.waitFor(() => {
      expect(navigate).toHaveBeenCalledWith("/%CF%80/d/ops");
    });
    expect(lastRoom()).toEqual(bridgeRoomOf("ops"));
  });

  it("never cuts in while the level select is open, even with the doors swinging wide under it (Review Focus 4)", () => {
    // Mutation caught: the walk-in without its modal guard. The brief's
    // own test cannot catch it, since the select takes the key that would
    // open the doors; here the doors are already opening when it opens.
    const levels = vi.fn<(open: boolean) => void>();
    const session = startWithConsole([row(HALL), row("ops")], okBridge, levels);
    const i = standAtBox(session);
    const f = boxFront(heroHallRoom().heroes[i]!);
    const at = { x: f.x + f.inward[0] * 0.36, z: f.z + f.inward[1] * 0.36 };
    session.showRoom(
      {
        ...heroHallRoom(),
        spawn: {
          x: at.x / CELL - 0.5,
          y: at.z / CELL - 0.5,
          yaw: Math.atan2(f.inward[0], f.inward[1]),
        },
      },
      undefined,
      HALL_ADDRESS,
    );
    const shown = renderer.setRoom.mock.calls.length;
    key("keydown", "Space");
    key("keyup", "Space");
    frames(2); // the doors start to open, far from open enough
    type("idclev");
    frames(1);
    expect(levels).toHaveBeenLastCalledWith(true);
    frames(30); // fully open now, the player in the zone, the select up
    expect(lastDoors().get(`box:${String(i)}`)).toBe(1);
    expect(renderer.setRoom.mock.calls.length).toBe(shown);
    session.closeLevels();
    frames(2);
    // The guard was all that kept it out: with the select closed, it cuts.
    expect(renderer.setRoom.mock.calls.length).toBe(shown + 1);
    expect(isConsole(lastRoom())).toBe(true);
  });

  it("keeps the console room and the arrival box through a restored context (Review Focus 5)", async () => {
    // Mutation caught: a restore that rebuilds the room (the box would
    // vanish, the console room would drop its player).
    const session = startWithConsole([row(HALL), row("ops")], okBridge);
    standAtBox(session);
    walkIn();
    const inside = lastRoom();
    frames(1);
    expect(lastRoom()).toBe(inside);
    await flush();
    backOut();
    await vi.waitFor(() => {
      expect(domainNow(session)).toBe("ops");
    });
    const bridge = lastRoom();
    lastCanvas?.dispatchEvent(new Event("webglcontextlost"));
    lastCanvas?.dispatchEvent(new Event("webglcontextrestored"));
    expect(lastRoom()).toBe(bridge);
    expect(bridge?.heroes.some((h) => h.kind === "police-box")).toBe(true);
  });

  it("steps out of the arrival box with its doors wide open and swinging shut (2.6e C14)", async () => {
    // Mutation caught: the arrival box's doors starting shut (no door
    // state set on landing), or left open (heading open, not shut).
    const session = startWithConsole([row(HALL), row("ops")], okBridge);
    standAtBox(session);
    walkIn();
    await flush();
    backOut();
    await vi.waitFor(() => {
      expect(domainNow(session)).toBe("ops");
    });
    const expected = roomFor(
      {
        kind: "bridge",
        place: { ...CANNED_BRIDGE, domain: "ops", permalink: "manifest" },
        bridge: { ...CANNED_BRIDGE_DATA, domain: "ops", display: "ops" },
      },
      null,
      "box",
    );
    expect(expected.box).not.toBeNull();
    expect(lastRoom()).toEqual(expected.room);
    const key = `box:${String(expected.box)}`;
    frames(1);
    expect(lastDoors().get(key)).toBeGreaterThan(0.9);
    frames(19);
    expect(lastDoors().get(key)).toBe(0);
  });

  it("does not walk back into the arrival box on the spot: only after a step out of its doorway (2.6e C11, C14)", async () => {
    // Mutation caught: the walk-in latch cleared by the doors swinging
    // shut, not by the player leaving the doorway, so turning round at the
    // arrival spot and opening the box walks straight back in.
    const session = startWithConsole([row(HALL), row("ops")], okBridge);
    standAtBox(session);
    walkIn();
    await flush();
    backOut();
    await vi.waitFor(() => {
      expect(domainNow(session)).toBe("ops");
    });
    frames(20); // the arrival box's doors swing shut
    key("keydown", "ArrowLeft");
    frames(37); // about half a turn at 3 rad/s
    key("keyup", "ArrowLeft");
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
    const shown = renderer.setRoom.mock.calls.length;
    key("keydown", "Space");
    key("keyup", "Space");
    frames(19);
    expect(renderer.setRoom.mock.calls.length).toBe(shown);
    // A step back out of the doorway, then in again: now it walks in.
    key("keydown", "ArrowDown");
    frames(6);
    key("keyup", "ArrowDown");
    frames(10);
    key("keydown", "ArrowUp");
    for (let t = 0; t < 60 && renderer.setRoom.mock.calls.length === shown; t++)
      frames(1);
    key("keyup", "ArrowUp");
    expect(renderer.setRoom.mock.calls.length).toBe(shown + 1);
    expect(isConsole(lastRoom())).toBe(true);
  });

  it("walks back into the arrival box only after a step 1.2 m from its front, not a short one (2.6e C29)", async () => {
    // Mutation caught: the walk-in latch cleared once the player leaves
    // the 0.6 m doorway, or at any distance short of 1.2 m, so a short step
    // back and a push forward walks straight back in.
    const session = startWithConsole([row(HALL), row("ops")], okBridge);
    standAtBox(session);
    walkIn();
    await flush();
    backOut();
    await vi.waitFor(() => {
      expect(domainNow(session)).toBe("ops");
    });
    frames(20);
    key("keydown", "ArrowLeft");
    frames(37);
    key("keyup", "ArrowLeft");
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
    key("keydown", "Space");
    key("keyup", "Space");
    frames(19);
    const room = lastRoom();
    const box = room?.heroes.find((h) => h.kind === "police-box");
    if (box === undefined) throw new Error("no arrival box");
    const away = () => {
      const f = boxFront(box);
      const e = lastCamera().eye;
      return Math.hypot(e[0] - f.x, e[2] - f.z);
    };
    const shown = renderer.setRoom.mock.calls.length;
    const stepBackTo = (d: number) => {
      key("keydown", "ArrowDown");
      for (let t = 0; t < 60 && away() < d; t++) frames(1);
      key("keyup", "ArrowDown");
      frames(15);
    };
    // Walks forward until the player stands against the box's front (or
    // cuts in), then pushes three ticks more: long enough to walk in, too
    // short to slide along the front out of the doorway.
    const pushIn = () => {
      key("keydown", "ArrowUp");
      for (
        let t = 0;
        t < 40 && away() > 0.4 && renderer.setRoom.mock.calls.length === shown;
        t++
      )
        frames(1);
      frames(3);
      key("keyup", "ArrowUp");
      frames(2);
    };
    // A short step: out of the doorway, short of 1.2 m.
    stepBackTo(0.8);
    expect(away()).toBeGreaterThan(0.6);
    expect(away()).toBeLessThan(1.2);
    pushIn();
    // In the open doorway, against the box, and still outside.
    expect(away()).toBeLessThan(0.45);
    expect(renderer.setRoom.mock.calls.length).toBe(shown);
    // A real step away: past 1.2 m, then in again.
    stepBackTo(1.4);
    expect(away()).toBeGreaterThanOrEqual(1.2);
    pushIn();
    expect(renderer.setRoom.mock.calls.length).toBe(shown + 1);
    expect(isConsole(lastRoom())).toBe(true);
  });

  it("ends the console room's visit on any other entry: its doorway's spot in another room leads nowhere (Review Focus 4)", async () => {
    // Mutation caught: an entry that does not clear the visit, so the
    // exit still fires at (6, 12) m in the next room.
    const loads: string[] = [];
    const load: PlaceLoader = (a, signal) => {
      loads.push(domainOf(a) ?? "");
      return okBridge(a, signal);
    };
    const session = startWithConsole([row(HALL), row("ops")], load);
    standAtBox(session);
    walkIn();
    await flush(); // the listing has landed: the exit could fire
    const hall = heroHallRoom();
    expect(hall.grid[5]?.[3]).toBe(".");
    session.showRoom({ ...hall, spawn: { x: 2.5, y: 5.25, yaw: 0 } });
    hud.connector.mockClear();
    frames(3);
    const eye = lastCamera().eye;
    expect(atConsoleExit({ x: eye[0], z: eye[2] })).toBe(true);
    await flush();
    expect(loads).toEqual([]);
    expect(hud.connector).not.toHaveBeenCalled();
  });

  it("tries a console room the renderer refuses once, with one notice, until the player steps out and back in", () => {
    // Mutation caught: the walk-in latched only after a successful cut, so
    // a refused room is rebuilt and refused on every tick in the doorway.
    renderer.setRoom.mockImplementation((room) => {
      if (isConsole(room)) throw new Error("too many layers");
    });
    const session = startWithConsole([row(HALL), row("ops")], okBridge);
    standAtBox(session);
    const tries = () =>
      renderer.setRoom.mock.calls.filter(([r]) => isConsole(r)).length;
    const errors = () =>
      hud.notice.mock.calls.filter(([t]) => t === "?LOAD ERROR").length;
    key("keydown", "Space");
    key("keyup", "Space");
    frames(19);
    key("keydown", "ArrowUp");
    frames(30); // pressed against the open box, in its doorway
    key("keyup", "ArrowUp");
    expect(tries()).toBe(1);
    expect(errors()).toBe(1);
    expect(domainNow(session)).toBe(HALL);
    key("keydown", "ArrowDown");
    frames(10);
    key("keyup", "ArrowDown");
    frames(10);
    key("keydown", "ArrowUp");
    frames(30);
    key("keyup", "ArrowUp");
    expect(tries()).toBe(2);
  });

  it("aborts the listing's signal when the console room is left and on dispose", async () => {
    // Mutation caught: an entry or a dispose that leaves the listing read
    // running after the visit it was for.
    const signals: AbortSignal[] = [];
    const hung = {
      domains: (signal: AbortSignal) => {
        signals.push(signal);
        return new Promise<readonly DomainRow[] | null>(() => undefined);
      },
    };
    const session = start({ load: okBridge, consoleRoom: hung });
    standAtBox(session);
    walkIn();
    expect(signals).toHaveLength(1);
    expect(signals[0]?.aborted).toBe(false);
    session.jump("ops");
    await vi.waitFor(() => {
      expect(domainNow(session)).toBe("ops");
    });
    expect(signals[0]?.aborted).toBe(true);

    const other = start({ load: okBridge, consoleRoom: hung });
    standAtBox(other);
    walkIn();
    expect(signals).toHaveLength(2);
    other.dispose();
    expect(signals[1]?.aborted).toBe(true);
  });

  it("never fires the exit while a jump is loading, even when the listing lands during it", async () => {
    // Mutation caught: the exit without its loading guard, which would
    // abort the jump in favour of a random bridge.
    const listing = deferred<readonly DomainRow[] | null>();
    const far = deferred<LoadedStation>();
    const loads: string[] = [];
    const load: PlaceLoader = (a, signal) => {
      loads.push(domainOf(a) ?? "");
      return domainOf(a) === "far" ? far.promise : okBridge(a, signal);
    };
    const session = startWithConsole(listing.promise, load);
    standAtBox(session);
    walkIn();
    backOut(); // in the doorway, the listing still being read
    session.jump("far");
    listing.resolve([row(HALL), row("ops")]);
    await flush();
    frames(5);
    await flush();
    expect(loads).toEqual(["far"]);
    far.resolve({
      kind: "bridge",
      place: { ...CANNED_BRIDGE, domain: "far", permalink: "manifest" },
      bridge: { ...CANNED_BRIDGE_DATA, domain: "far", display: "far" },
    });
    await vi.waitFor(() => {
      expect(domainNow(session)).toBe("far");
    });
    expect(loads).toEqual(["far"]);
  });

  it("gives up on a listing that has not answered in five seconds and leads to the room left's domain", async () => {
    // Mutation caught: no wait limit (the inner doors dead for good while
    // the listing hangs), or a limit that fires early.
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const loads: string[] = [];
      const load: PlaceLoader = (a, signal) => {
        loads.push(domainOf(a) ?? "");
        return okBridge(a, signal);
      };
      const session = start({
        load,
        consoleRoom: {
          domains: () =>
            new Promise<readonly DomainRow[] | null>(() => undefined),
        },
      });
      standAtBox(session);
      walkIn();
      backOut(); // in the doorway
      await vi.advanceTimersByTimeAsync(LISTING_WAIT_MS - 100);
      frames(2);
      expect(loads).toEqual([]);
      await vi.advanceTimersByTimeAsync(100);
      frames(2);
      expect(loads).toEqual([HALL]);
      await vi.advanceTimersByTimeAsync(10);
      expect(session.current).toEqual({ kind: "bridge", domain: HALL });
    } finally {
      vi.useRealTimers();
    }
  });

  it("waits for the listing and falls back to the room left's domain when it fails (2.6e C13)", async () => {
    // Mutation caught: an exit fired (and latched) before the listing
    // landed, or a failed listing that strands the player.
    const listing = deferred<readonly DomainRow[] | null>();
    const loads: string[] = [];
    const load: PlaceLoader = (a, signal) => {
      loads.push(domainOf(a) ?? "");
      return okBridge(a, signal);
    };
    const session = startWithConsole(listing.promise, load);
    standAtBox(session);
    walkIn();
    backOut();
    expect(loads).toEqual([]);
    listing.resolve(null);
    await flush();
    frames(2); // still in the doorway, not latched: it fires now
    await vi.waitFor(() => {
      expect(loads).toEqual([HALL]);
    });
    await vi.waitFor(() => {
      expect(session.current).toEqual({ kind: "bridge", domain: HALL });
    });
  });
});

/** A notes deck's rows: `count` engrams in `notes`, in permalink order. */
function notesRows(count: number): DeckRow[] {
  return Array.from({ length: count }, (_, i) => {
    const n = String(i).padStart(2, "0");
    return {
      permalink: `notes/n${n}`,
      title: `Note ${n}`,
      type: "engram",
      status: "stable",
    };
  });
}

/**
 * Answers every station address kind at once: the airlock over the canned
 * listing, a bridge from the canned bridge moved to its domain, a deck of
 * 60 engrams (three sections) for `notes` and of two for the root, and an
 * engram from the canned bridge moved to its address.
 */
const stationLoad: PlaceLoader = (a) => {
  switch (a.kind) {
    case "airlock":
      return Promise.resolve({
        kind: "airlock",
        input: { domains: CANNED_DOMAINS, here: null },
      });
    case "bridge":
      return Promise.resolve({
        kind: "bridge",
        place: { ...CANNED_BRIDGE, domain: a.domain, permalink: "manifest" },
        bridge: { ...CANNED_BRIDGE_DATA, domain: a.domain, display: a.domain },
      });
    case "deck": {
      const rows = a.folder === "notes" ? notesRows(60) : notesRows(2);
      return Promise.resolve({
        kind: "deck",
        input: {
          domain: a.domain,
          folder: a.folder,
          rows,
          subfolders: [],
          total: rows.length,
          truncated: false,
        },
        section: a.section,
      });
    }
    case "engram":
      return Promise.resolve({
        kind: "engram",
        place: { ...CANNED_BRIDGE, domain: a.domain, permalink: a.permalink },
        folder: "",
      });
  }
};

/** Whether `room` is the console room: its own seed, not its fittings. */
const isConsole = (room: RoomSpec | undefined) =>
  room?.seed === consoleRoom().seed;

describe("station addresses (M3)", () => {
  it("lands on every address kind and replaces each URL at most once (Review Focus 3)", async () => {
    // Mutation caught: the landing compared by pathname alone (a deck's
    // `?path=` replaced on every landing), `current` read back from the
    // `RoomSpec` or from the address asked for instead of the one entered
    // (the MANIFEST route would stay an engram, an oversized or fractional
    // section would never be clamped), or the built route compared to the
    // location bar without itself being read back through `URL` first (M3
    // fix wave, M10b): the `it's` folder below has a `'` `encodeURIComponent`
    // leaves unescaped while `window.history.replaceState` normalises it to
    // `%27`, so an unnormalised compare would replace the URL on every
    // landing, this one included, instead of never.
    const starts: [string, StationAddress, string | null][] = [
      ["/π", { kind: "airlock" }, null],
      ["/π/d/eng", { kind: "bridge", domain: "eng" }, null],
      [
        "/π/d/eng?path=",
        { kind: "deck", domain: "eng", folder: "", section: 0 },
        null,
      ],
      [
        "/π/d/eng?path=notes&section=3",
        { kind: "deck", domain: "eng", folder: "notes", section: 2 },
        null,
      ],
      [
        "/π/d/eng/e/MANIFEST",
        { kind: "bridge", domain: "eng" },
        "/%CF%80/d/eng",
      ],
      // Past the last section: clamped to it when the deck is built (C8).
      [
        "/π/d/eng?path=notes&section=9",
        { kind: "deck", domain: "eng", folder: "notes", section: 2 },
        "/%CF%80/d/eng?path=notes&section=3",
      ],
      // Not a whole number: read as the first section.
      [
        "/π/d/eng?path=notes&section=1.5",
        { kind: "deck", domain: "eng", folder: "notes", section: 0 },
        "/%CF%80/d/eng?path=notes",
      ],
      // A folder with a `'`: normalised the same way on both sides, so it
      // never replaces the URL (M3 fix wave, M10b).
      [
        "/π/d/eng?path=it's",
        { kind: "deck", domain: "eng", folder: "it's", section: 0 },
        null,
      ],
    ];
    expect(starts.length).toBeGreaterThan(0);
    for (const [url, entered, replaced] of starts) {
      navigate.mockClear();
      window.history.replaceState(null, "", url);
      const asked = addressOfGameLocation(
        window.location.pathname,
        window.location.search,
      );
      if (asked === null) throw new Error(`not a game location: ${url}`);
      const session = start({ load: stationLoad });
      session.go(asked);
      await vi.waitFor(() => {
        expect(session.current, url).not.toBeNull();
      });
      expect(session.current, url).toEqual(entered);
      if (replaced === null) {
        expect(navigate, url).not.toHaveBeenCalled();
      } else {
        expect(navigate, url).toHaveBeenCalledTimes(1);
        expect(navigate, url).toHaveBeenCalledWith(replaced);
      }
      // Landing there again replaces nothing: the URL names it now.
      navigate.mockClear();
      session.go(entered);
      await flush();
      expect(navigate, url).not.toHaveBeenCalled();
      session.dispose();
    }
  });

  it("enters the police box from a deck and walks out to a bridge (M3 T10-2)", async () => {
    // Mutation caught: `cutIn` reading a permalink the address does not
    // have (a deck has none, so the console room would lose the room's own
    // key), or `current` moved off the deck while inside.
    const hangar = generateDeck(CANNED_HANGAR, 0);
    const pad = hangar.hangar?.pads[0];
    if (pad === undefined) throw new Error("the hangar has no pad");
    const box: Hero = {
      kind: "police-box",
      variant: 0,
      x: (pad.x0 + pad.x1) / 2,
      y: (pad.y0 + pad.y1) / 2,
      turn: 0,
      seed: pad.seed,
    };
    const room = withHallHeroes(hangar, [...hangar.heroes, box]);
    const at: StationAddress = {
      kind: "deck",
      domain: CANNED_HANGAR.domain,
      folder: CANNED_HANGAR.folder,
      section: 0,
    };
    const session = startWithConsole(
      [row(CANNED_HANGAR.domain), row("ops")],
      stationLoad,
    );
    standAtBox(session, room, at);
    walkIn();
    expect(isConsole(lastRoom())).toBe(true);
    expect(lastRoom()?.domain).toBe(CANNED_HANGAR.domain);
    expect(lastRoom()?.permalink).toBe(hangar.permalink);
    expect(hangar.permalink).toBe("cargo/flight-deck/");
    expect(session.current).toEqual(at);
    await flush();
    backOut();
    await vi.waitFor(() => {
      expect(session.current).toEqual({ kind: "bridge", domain: "ops" });
    });
    expect(navigate).toHaveBeenLastCalledWith("/%CF%80/d/ops");
  });

  it("shows a deck door's engram title on the connector (M3 T10)", () => {
    // Mutation caught: `labelFor` falling back to the permalink when the
    // room's own door names the place (a deck carries no place to ask).
    const deck = generateDeck(CANNED_DECK, 0);
    const i = deck.fixtures.findIndex(
      (f) => f.kind === "door" && f.address !== null,
    );
    const door = deck.fixtures[i];
    if (door?.kind !== "door" || door.address === null) {
      throw new Error("the deck has no door");
    }
    expect(door.label).not.toBe(door.address.permalink);
    const session = start({ load: () => new Promise(() => undefined) });
    session.showRoom(
      { ...deck, spawn: wallFacingSpawn(door.slot) },
      undefined,
      {
        kind: "deck",
        domain: deck.domain,
        folder: CANNED_DECK.folder,
        section: 0,
      },
    );
    key("keydown", "KeyW");
    for (let t = 0; t < 80 && hud.connector.mock.calls.length === 0; t++)
      frames(1);
    key("keyup", "KeyW");
    expect(hud.connector).toHaveBeenCalledWith(true, door.label);
  });

  it("says where the player is, as the status line does (M4's pause screen)", async () => {
    // Mutation caught: `where` answering the raw title or the permalink
    // instead of the status line's own upper-cased title, or a title for
    // the console room, which the status line leaves out.
    const session = startWithConsole([row(HALL), row("ops")], stationLoad);
    expect(session.where).toBeNull();
    session.showCanned(CANNED_BRIDGE);
    expect(session.where).toBe(CANNED_BRIDGE.title.toUpperCase());
    expect(session.where).not.toBe(CANNED_BRIDGE.title);
    const status = () => hud.status.mock.calls.at(-1)?.[0] ?? "";
    expect(status().startsWith(`${session.where ?? "?"}  |  `)).toBe(true);
    session.go({ kind: "airlock" });
    await vi.waitFor(() => {
      expect(session.current).toEqual({ kind: "airlock" });
    });
    expect(session.where).toBe("AIRLOCK");
    standAtBox(session);
    walkIn();
    expect(isConsole(lastRoom())).toBe(true);
    expect(session.where).toBeNull();
  });

  it("never takes the airlock for the console room, though both carry fittings", async () => {
    // Mutation caught: the console room told apart by `interior` (the
    // airlock has one too), so a renderer that refuses the console room
    // refuses the airlock with it.
    const airlock = airlockRoom({ domains: CANNED_DOMAINS, here: null });
    expect(airlock.interior?.length).toBeGreaterThan(0);
    expect(isConsole(airlock)).toBe(false);
    expect(isConsole(consoleRoom())).toBe(true);
    renderer.setRoom.mockImplementation((room) => {
      if (isConsole(room)) throw new Error("too many layers");
    });
    const session = start({ load: stationLoad });
    session.go({ kind: "airlock" });
    await vi.waitFor(() => {
      expect(session.current).toEqual({ kind: "airlock" });
    });
    expect(hud.notice).not.toHaveBeenCalledWith("?LOAD ERROR");
  });

  it("starts the airlock facing the lift, offering SPACE LIFT on the first tick (0.22 R2)", async () => {
    // Mutation caught: the session placing the start through `spawnPlayer`
    // (the room's spawn, facing the hatch) instead of `arrivalSpawn`.
    const session = start({ load: stationLoad });
    session.go({ kind: "airlock" });
    await vi.waitFor(() => {
      expect(session.current).toEqual({ kind: "airlock" });
    });
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE LIFT");
  });
});

describe("the lifts and the exit (M3 C26 to C29)", () => {
  const deck = generateDeck(CANNED_DECK, 0);
  const DECK_AT: StationAddress = {
    kind: "deck",
    domain: CANNED_DECK.domain,
    folder: CANNED_DECK.folder,
    section: 0,
  };

  /** The one lift of `room`, which must have one. */
  const liftOf = (room: RoomSpec): Extract<Fixture, { kind: "lift" }> => {
    const f = room.fixtures.find((x) => x.kind === "lift");
    if (f?.kind !== "lift") throw new Error("no lift");
    return f;
  };

  /** `room` with the player spawned in its lift's cell, facing the lift. */
  const facingLift = (room: RoomSpec): RoomSpec => ({
    ...room,
    spawn: wallFacingSpawn(liftOf(room).slot),
  });

  /** Presses Space, the use key, for one frame. */
  const pressUse = () => {
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
  };

  type LiftCall = Parameters<NonNullable<SessionOptions["onLift"]>>[0];
  const liftSpy = () => vi.fn<(lift: LiftCall) => void>();
  /** The calls that opened the overlay. */
  const opened = (spy: ReturnType<typeof liftSpy>) =>
    spy.mock.calls.filter(([lift]) => lift !== null);

  /** The index of the deck lift's stop that rides to `kind`. */
  const stopTo = (kind: StationAddress["kind"]) => {
    const i = liftOf(deck).stops.findIndex((s) => s.to.kind === kind);
    expect(i).toBeGreaterThanOrEqual(0);
    return i;
  };

  /** A session with a lift spy, standing at the deck's lift. */
  const atDeckLift = (
    load: PlaceLoader,
    onLevels?: (open: boolean) => void,
    sound?: SessionOptions["sound"],
  ) => {
    const onLift = liftSpy();
    const session = start({
      load,
      onLift,
      ...(onLevels === undefined ? {} : { onLevels }),
      ...(sound === undefined ? {} : { sound }),
    });
    session.showRoom(facingLift(deck), undefined, DECK_AT);
    frames(1);
    return { session, onLift };
  };

  /** Cranks the clock by `ms`, a tick at a time. */
  const crank = (ms: number) => {
    const until = now + ms;
    while (now < until) frames(1);
  };

  /** How far in front of the exit's wall the eye of the last frame is. */
  const exitDepth = () => {
    const room = lastRoom();
    const exit = room?.fixtures.find((f) => f.kind === "exit");
    if (exit === undefined) throw new Error("no exit");
    const w = wallPoint(exit.slot);
    const eye = lastCamera().eye;
    return (eye[0] - w.x) * w.inward[0] + (eye[2] - w.z) * w.inward[1];
  };

  /** Holds `code` until `done` or `max` frames, then lets go. */
  const holdUntil = (code: string, done: () => boolean, max = 200) => {
    key("keydown", code);
    for (let t = 0; t < max && !done(); t++) frames(1);
    key("keyup", code);
  };

  const connectorUps = () =>
    hud.connector.mock.calls.filter(([active]) => active).length;

  it("opens the lift's stops on Space and holds the keys while they are open (C26)", () => {
    // Mutation caught: the lift overlay left out of `modal()` (a second
    // Space opens it again and the player walks off under it).
    const { session, onLift } = atDeckLift(() => new Promise(() => undefined));
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE LIFT");
    pressUse();
    const lift = liftOf(deck);
    expect(lift.stops.length).toBeGreaterThan(0);
    expect(opened(onLift)).toEqual([[{ stops: lift.stops, note: lift.note }]]);
    const eye = lastCamera().eye;
    pressUse();
    key("keydown", "KeyW");
    frames(10);
    key("keyup", "KeyW");
    expect(opened(onLift)).toHaveLength(1);
    expect(lastCamera().eye).toEqual(eye);
    session.closeLift();
    expect(onLift).toHaveBeenLastCalledWith(null);
    pressUse();
    expect(opened(onLift)).toHaveLength(2);
  });

  it("refuses the lift while busy and settles a failed stop or exit with a notice only (Review Focus 4)", async () => {
    // Mutation caught: the modal check dropped (the overlay opened under
    // a load in flight or the level select), the held result not dropped
    // on `leave`, a failed exit marking its way (it would never open
    // again). A failed stop marking the lift is not visible from outside:
    // a lift's offer and its doors ignore `failed`.
    // A load in flight.
    {
      const { session, onLift } = atDeckLift(
        () => new Promise(() => undefined),
      );
      session.go({ kind: "bridge", domain: "ops" });
      pressUse();
      frames(2);
      expect(opened(onLift)).toHaveLength(0);
      session.dispose();
    }
    // The level select.
    {
      const onLevels = vi.fn<(open: boolean) => void>();
      const { session, onLift } = atDeckLift(stationLoad, onLevels);
      type("idclev");
      frames(1);
      expect(onLevels).toHaveBeenLastCalledWith(true);
      pressUse();
      frames(2);
      expect(opened(onLift)).toHaveLength(0);
      session.dispose();
    }
    // A failed stop: the notice, and nothing else changes.
    const answers: Record<string, string> = {
      missing: NOT_FOUND,
      denied: ACCESS_DENIED,
      offline: "SIGNAL LOST",
    };
    let answer: "missing" | "denied" | "offline" = "missing";
    const failing: PlaceLoader = () => Promise.resolve({ kind: answer });
    const { session, onLift } = atDeckLift(failing);
    for (const kind of ["missing", "denied", "offline"] as const) {
      answer = kind;
      pressUse();
      const opens = opened(onLift).length;
      expect(opens).toBeGreaterThan(0);
      const rooms = renderer.setRoom.mock.calls.length;
      hud.notice.mockClear();
      session.ride(stopTo("bridge"));
      await flush();
      crank(1300);
      expect(hud.notice, kind).toHaveBeenCalledWith(answers[kind]);
      expect(session.current, kind).toEqual(DECK_AT);
      expect(renderer.setRoom.mock.calls.length, kind).toBe(rooms);
      pressUse();
      expect(opened(onLift).length, kind).toBe(opens + 1);
      session.closeLift();
    }
    session.dispose();

    // A ride's held result is dropped by a go from outside.
    {
      const load: PlaceLoader = (a, signal) =>
        a.kind === "engram"
          ? new Promise(() => undefined)
          : stationLoad(a, signal);
      const { session: s, onLift: spy } = atDeckLift(load);
      pressUse();
      expect(opened(spy)).toHaveLength(1);
      s.ride(stopTo("bridge"));
      await flush();
      s.go(engramAt("station", "elsewhere"));
      crank(1500);
      await flush();
      expect(s.current).toEqual(DECK_AT);
      s.dispose();
    }

    // A second ride aborts the first and lands only the second.
    {
      const signals: AbortSignal[] = [];
      const load: PlaceLoader = (a, signal) => {
        if (a.kind === "bridge") {
          signals.push(signal);
          return new Promise(() => undefined);
        }
        return stationLoad(a, signal);
      };
      const { session: s, onLift: spy } = atDeckLift(load);
      pressUse();
      expect(opened(spy)).toHaveLength(1);
      const rooms = renderer.setRoom.mock.calls.length;
      s.ride(stopTo("bridge"));
      const up = liftOf(deck).stops.findIndex((x) => x.label === "UP");
      expect(up).toBeGreaterThanOrEqual(0);
      s.ride(up);
      expect(signals).toHaveLength(1);
      expect(signals[0]?.aborted).toBe(true);
      await flush();
      crank(1300);
      await flush();
      expect(s.current).toEqual({
        ...liftOf(deck).stops[up]!.to,
        section: 0,
      });
      expect(renderer.setRoom.mock.calls.length).toBe(rooms + 1);
      s.dispose();
    }

    // A failed exit: the notice, and the exit opens and carries again.
    {
      const load: PlaceLoader = (a, signal) =>
        a.kind === "deck"
          ? Promise.resolve({ kind: "missing" })
          : stationLoad(a, signal);
      const s = start({ load, onLift: liftSpy() });
      s.go(engramAt("station", "alpha"));
      await vi.waitFor(() => {
        expect(s.current).toEqual(engramAt("station", "alpha"));
      });
      frames(1);
      holdUntil("ArrowUp", () => exitDepth() > 2.5);
      frames(10);
      const ups = connectorUps();
      hud.notice.mockClear();
      holdUntil("ArrowDown", () => connectorUps() > ups);
      expect(connectorUps()).toBe(ups + 1);
      await flush();
      expect(hud.notice).toHaveBeenCalledWith(NOT_FOUND);
      expect(s.current).toEqual(engramAt("station", "alpha"));
      holdUntil("ArrowUp", () => exitDepth() > 1.5);
      frames(10);
      holdUntil("ArrowDown", () => connectorUps() > ups + 1);
      expect(connectorUps()).toBe(ups + 2);
      s.dispose();
    }
  });

  it("lands a ride at LIFT_RIDE_MS after it started, its lift's doors open and heading shut (C27)", async () => {
    // Mutation caught: the result entered as soon as the load settles, or
    // the arrival's lift doors starting shut.
    const settled = deferred<LoadedStation>();
    const load: PlaceLoader = (a, signal) =>
      a.kind === "bridge" ? settled.promise : stationLoad(a, signal);
    const { session, onLift } = atDeckLift(load);
    pressUse();
    expect(opened(onLift)).toHaveLength(1);
    const i = stopTo("bridge");
    const stop = liftOf(deck).stops[i]!;
    const t0 = now;
    session.ride(i);
    expect(onLift).toHaveBeenLastCalledWith(null);
    expect(hud.connector).toHaveBeenLastCalledWith(true, stop.label);
    crank(200);
    settled.resolve(await stationLoad(stop.to, new AbortController().signal));
    await flush();
    let landedAt: number | null = null;
    for (let t = 0; t < 100 && landedAt === null; t++) {
      frames(1);
      if (session.current?.kind === "bridge") landedAt = now;
    }
    expect(landedAt).not.toBeNull();
    expect(landedAt ?? 0).toBeGreaterThanOrEqual(t0 + LIFT_RIDE_MS);
    expect(landedAt ?? 0).toBeLessThan(t0 + LIFT_RIDE_MS + 3 * TICK_MS);
    expect(hud.connector).toHaveBeenLastCalledWith(false, stop.label);
    const bridge = lastRoom();
    if (bridge === undefined) throw new Error("no room");
    const lift = bridge.fixtures.findIndex((f) => f.kind === "lift");
    expect(lift).toBeGreaterThanOrEqual(0);
    // The landing frame itself draws the lift open, never shut for a frame.
    expect(lastDoors().get(`door:${String(lift)}`)).toBe(1);
    frames(2);
    const open = lastDoors().get(`door:${String(lift)}`) ?? 0;
    expect(open).toBeGreaterThan(0.5);
    expect(open).toBeLessThan(1);
    frames(20);
    expect(lastDoors().get(`door:${String(lift)}`)).toBe(0);
  });

  it("sends the ride's depart, and its arrive whether the landing was held or not (M4 C23, F16)", async () => {
    // Mutation caught: the arrive sent only for a held landing (a load
    // slower than the ride keeps the hum going for good), or sent before
    // the landing.
    for (const lateMs of [200, LIFT_RIDE_MS + 500]) {
      const settled = deferred<LoadedStation>();
      const load: PlaceLoader = (a, signal) =>
        a.kind === "bridge" ? settled.promise : stationLoad(a, signal);
      const { cues, sink } = recordSound();
      const { session } = atDeckLift(load, undefined, sink);
      pressUse();
      // The lift's stops open with a terminal cue.
      expect(cues.at(-1)).toEqual({ kind: "terminal" });
      const i = stopTo("bridge");
      const stop = liftOf(deck).stops[i]!;
      cues.length = 0;
      session.ride(i);
      expect(cues).toEqual([
        { kind: "travel", via: "lift" },
        { kind: "ride", phase: "depart" },
      ]);
      crank(lateMs);
      settled.resolve(await stationLoad(stop.to, new AbortController().signal));
      await flush();
      expect(cues.some((c) => c.kind === "ride" && c.phase === "arrive")).toBe(
        session.current?.kind === "bridge",
      );
      for (let t = 0; t < 100 && session.current?.kind !== "bridge"; t++)
        frames(1);
      expect(session.current?.kind).toBe("bridge");
      const arrive = cues.findIndex(
        (c) => c.kind === "ride" && c.phase === "arrive",
      );
      expect(arrive).toBeGreaterThan(0);
      expect(
        cues.filter((c) => c.kind === "ride" && c.phase === "arrive"),
      ).toHaveLength(1);
      expect(cues.slice(arrive).some((c) => c.kind === "room")).toBe(true);
      session.dispose();
    }
  });

  it("ends the ride's sound once when the stop fails, the load errors or a new place drops the ride (M4 F16)", async () => {
    // Mutation caught: the arrive sent only for a landing that enters a
    // room (a failed stop keeps the hum), or dropped from the load's
    // error path or from `leave`.
    const arrives = (cues: readonly Cue[]) =>
      cues.filter((c) => c.kind === "ride" && c.phase === "arrive").length;
    const cases: {
      name: string;
      load: PlaceLoader;
      after: (session: Session) => void;
    }[] = [
      {
        name: "missing",
        load: (a, signal) =>
          a.kind === "bridge"
            ? Promise.resolve({ kind: "missing" })
            : stationLoad(a, signal),
        after: () => undefined,
      },
      {
        name: "error",
        load: (a, signal) =>
          a.kind === "bridge"
            ? Promise.reject(new Error("broken"))
            : stationLoad(a, signal),
        after: () => undefined,
      },
      {
        name: "leave",
        load: (a, signal) =>
          a.kind === "bridge"
            ? new Promise<LoadedStation>(() => undefined)
            : stationLoad(a, signal),
        after: (session) => {
          session.jump("eng");
        },
      },
    ];
    for (const c of cases) {
      const { cues, sink } = recordSound();
      const { session } = atDeckLift(c.load, undefined, sink);
      pressUse();
      session.ride(stopTo("bridge"));
      expect(cues.at(-1), c.name).toEqual({ kind: "ride", phase: "depart" });
      expect(arrives(cues), c.name).toBe(0);
      c.after(session);
      await flush();
      crank(LIFT_RIDE_MS + 200);
      await flush();
      expect(arrives(cues), c.name).toBe(1);
      expect(session.current?.kind, c.name).toBe("deck");
      session.dispose();
    }
  });

  it("rides to the stop the lift already stands at by only closing the overlay", () => {
    // Mutation caught: `stop.here` ignored, so picking the current section
    // starts a ride and reloads the deck the player is already standing in
    // instead of just closing the overlay.
    const { session, onLift } = atDeckLift(stationLoad);
    pressUse();
    expect(opened(onLift)).toHaveLength(1);
    const stops = liftOf(deck).stops;
    const here = stops.findIndex((s) => s.here);
    expect(here).toBeGreaterThanOrEqual(0);
    const rooms = renderer.setRoom.mock.calls.length;
    session.ride(here);
    expect(onLift).toHaveBeenLastCalledWith(null);
    expect(hud.connector).not.toHaveBeenCalledWith(true, stops[here]?.label);
    expect(renderer.setRoom.mock.calls.length).toBe(rooms);
    expect(session.current).toEqual(DECK_AT);
  });

  it("re-reads a failed airlock listing from its lift", () => {
    // Mutation caught: the overlay opened with no stops.
    const airlock = airlockRoom({ domains: null, here: null });
    expect(liftOf(airlock).note).toBe(LIFT_WORDS.domainError);
    const load = vi.fn<PlaceLoader>(() => new Promise(() => undefined));
    const onLift = liftSpy();
    const session = start({ load, onLift });
    session.showRoom(facingLift(airlock), undefined, { kind: "airlock" });
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE LIFT");
    expect(load).not.toHaveBeenCalled();
    pressUse();
    expect(load).toHaveBeenCalledTimes(1);
    expect(load.mock.calls[0]?.[0]).toEqual({ kind: "airlock" });
    expect(onLift).not.toHaveBeenCalled();
  });

  it("latches the exit on entry: a step back does nothing, a walk in and back out goes up (C28)", async () => {
    // Mutation caught: the latch dropped (the exit, still open from the
    // walk in, carries the player straight back up) or never released.
    const door = deck.fixtures.findIndex(
      (f) => f.kind === "door" && f.address !== null,
    );
    const through = deck.fixtures[door];
    if (through?.kind !== "door" || through.address === null)
      throw new Error("the deck has no door");
    const session = start({ load: stationLoad, onLift: liftSpy() });
    session.showRoom(
      { ...deck, spawn: wallFacingSpawn(through.slot) },
      undefined,
      DECK_AT,
    );
    holdUntil("KeyW", () => connectorUps() > 0, 80);
    const target = stationOfPlace(through.address);
    await vi.waitFor(() => {
      expect(session.current).toEqual(target);
    });
    frames(2);
    const room = lastRoom();
    const exit = room?.fixtures.findIndex((f) => f.kind === "exit") ?? -1;
    expect(exit).toBeGreaterThanOrEqual(0);
    // Out of the deck's door means in through the exit: open, heading shut.
    const open = lastDoors().get(`door:${String(exit)}`) ?? 0;
    expect(open).toBeGreaterThan(0.5);
    // A step straight back reaches the doorway and goes nowhere.
    const ups = connectorUps();
    let nearest = Infinity;
    key("keydown", "ArrowDown");
    for (let t = 0; t < 40; t++) {
      frames(1);
      nearest = Math.min(nearest, exitDepth());
    }
    key("keyup", "ArrowDown");
    expect(nearest).toBeLessThan(0.6);
    expect(connectorUps()).toBe(ups);
    expect(session.current).toEqual(target);
    // In past UP_LATCH_CLEAR and back out: up to the deck.
    holdUntil("ArrowUp", () => exitDepth() > UP_LATCH_CLEAR + 0.5);
    expect(exitDepth()).toBeGreaterThan(UP_LATCH_CLEAR);
    frames(10);
    holdUntil("ArrowDown", () => connectorUps() > ups);
    expect(connectorUps()).toBe(ups + 1);
    await vi.waitFor(() => {
      expect(session.current?.kind).toBe("deck");
    });
  });

  it("walks backwards up through the exit and stays on the deck (0.22 R1)", async () => {
    // Mutation caught: the latch not set on an exit arrival (the deck's
    // door back, right behind the player, slides open and carries the
    // player still walking backwards straight back into the room).
    // `stationLoad` answers every engram in the root folder, whose deck
    // holds `notes/n00`, so the deck has a door back to this room.
    const from = engramAt("station", "notes/n00");
    const session = start({ load: stationLoad, onLift: liftSpy() });
    session.go(from);
    await vi.waitFor(() => {
      frames(1);
      expect(session.current).toEqual(from);
    });
    frames(1);
    // In past UP_LATCH_CLEAR, facing into the room with the exit behind.
    holdUntil("ArrowUp", () => exitDepth() > UP_LATCH_CLEAR + 0.5);
    expect(exitDepth()).toBeGreaterThan(UP_LATCH_CLEAR);
    frames(10);
    const ups = connectorUps();
    // Backwards out through the exit, the back key held across the travel.
    key("keydown", "ArrowDown");
    for (let t = 0; t < 200 && session.current?.kind !== "deck"; t++) {
      frames(1);
      await flush();
    }
    expect(session.current?.kind).toBe("deck");
    const deckNow = lastRoom();
    const back = deckNow?.fixtures.findIndex(
      (f) =>
        f.kind === "door" &&
        f.address !== null &&
        sameStation(stationOfPlace(f.address), from),
    );
    if (deckNow === undefined || back === undefined || back < 0)
      throw new Error("the deck has no door back");
    // The arrival stands in front of that door (one tick of walking back
    // on): the match placed it there.
    const w = wallPoint(deckNow.fixtures[back]!.slot);
    frames(1);
    const eye = lastCamera().eye;
    expect(
      (eye[0] - w.x) * w.inward[0] + (eye[2] - w.z) * w.inward[1],
    ).toBeLessThan(ARRIVAL_DISTANCE + 0.5);
    // Three seconds more with the back key held.
    for (let t = 0; t < 105; t++) {
      frames(1);
      await flush();
    }
    key("keyup", "ArrowDown");
    expect(connectorUps()).toBe(ups + 1);
    expect(session.current?.kind).toBe("deck");
    expect(lastDoors().get(`door:${String(back)}`) ?? 0).toBe(0);
  });

  it("keeps the way behind a hatch crawl shut until the player stepped clear (0.22 R1)", async () => {
    // Mutation caught: the latch cleared on the first tick, or the portal
    // left out of `shut` (a step back from the arrival touches the portal
    // and carries the player straight back).
    const from = engramAt("logistics", "cargo-manifest");
    const to = engramAt("station", "crew-handbook");
    const start0 = roomFor(
      {
        kind: "engram",
        place: {
          ...CANNED_BRIDGE,
          domain: "logistics",
          permalink: "cargo-manifest",
        },
        folder: "",
      },
      null,
      null,
    ).room;
    const hatch = start0.fixtures.find((f) => f.kind === "hatch");
    if (hatch?.kind !== "hatch") throw new Error("no hatch");
    expect(stationOfPlace(hatch.address)).toEqual(to);
    const session = start({ load: stationLoad, onLift: liftSpy() });
    session.showRoom(
      { ...start0, spawn: wallFacingSpawn(hatch.slot) },
      undefined,
      from,
    );
    frames(1);
    pressUse();
    await vi.waitFor(() => {
      frames(1);
      expect(session.current).toEqual(to);
    });
    frames(1);
    const room = lastRoom();
    const portal =
      room?.fixtures.findIndex(
        (f) =>
          f.kind === "portal" &&
          f.address !== null &&
          sameStation(stationOfPlace(f.address), from),
      ) ?? -1;
    expect(portal).toBeGreaterThanOrEqual(0);
    /** How far in front of the portal's wall the eye is. */
    const portalDepth = () => {
      const w = wallPoint(room!.fixtures[portal]!.slot);
      const eye = lastCamera().eye;
      return (eye[0] - w.x) * w.inward[0] + (eye[2] - w.z) * w.inward[1];
    };
    // The crawl stands the player in front of the portal back, facing away.
    expect(portalDepth()).toBeLessThan(ARRIVAL_DISTANCE + 0.1);
    // A walk straight back reaches the portal and goes nowhere.
    const ups = connectorUps();
    let nearest = Infinity;
    key("keydown", "ArrowDown");
    for (let t = 0; t < 60; t++) {
      frames(1);
      nearest = Math.min(nearest, portalDepth());
    }
    key("keyup", "ArrowDown");
    await flush();
    expect(nearest).toBeLessThan(0.6);
    expect(connectorUps()).toBe(ups);
    expect(session.current).toEqual(to);
    // Out past UP_LATCH_CLEAR and back in: through the portal.
    holdUntil("ArrowUp", () => portalDepth() > UP_LATCH_CLEAR + 0.5);
    expect(portalDepth()).toBeGreaterThan(UP_LATCH_CLEAR);
    frames(10);
    holdUntil("ArrowDown", () => connectorUps() > ups);
    expect(connectorUps()).toBe(ups + 1);
    await vi.waitFor(() => {
      expect(session.current).toEqual(from);
    });
  });

  it("opens a blast door behind a hatch crawl on the first Space (0.22 R1)", async () => {
    // Mutation caught: `arrivalWay` latching a door that does not slide.
    // A bulkhead or blast door only opens on Space, so the latch kept it
    // shut while the HUD still offered it, and the press did nothing.
    const from = engramAt("station", "reactor-core");
    const to = engramAt("station", "crew-handbook");
    const start0 = roomFor(
      {
        kind: "engram",
        place: {
          ...CANNED_BRIDGE,
          domain: "station",
          permalink: "reactor-core",
        },
        folder: "",
      },
      null,
      null,
    ).room;
    const hatch = start0.fixtures.find((f) => f.kind === "hatch");
    if (hatch?.kind !== "hatch") throw new Error("no hatch");
    expect(stationOfPlace(hatch.address)).toEqual(to);
    const session = start({ load: stationLoad, onLift: liftSpy() });
    session.showRoom(
      { ...start0, spawn: wallFacingSpawn(hatch.slot) },
      undefined,
      from,
    );
    frames(1);
    pressUse();
    await vi.waitFor(() => {
      frames(1);
      expect(session.current).toEqual(to);
    });
    frames(1);
    const room = lastRoom();
    const back =
      room?.fixtures.findIndex(
        (f) =>
          f.kind === "door" &&
          f.address !== null &&
          sameStation(stationOfPlace(f.address), from),
      ) ?? -1;
    expect(back).toBeGreaterThanOrEqual(0);
    const door = room!.fixtures[back]!;
    expect(door.kind === "door" ? door.style : null).toBe("blast");
    // Turn round on the spot until the door is offered, then press Space.
    holdUntil(
      "ArrowLeft",
      () =>
        hud.prompt.mock.calls.at(-1)?.[0]?.startsWith("SPACE OPEN") === true,
    );
    expect(hud.prompt.mock.calls.at(-1)?.[0]).toMatch(
      /^SPACE OPEN depends_on /,
    );
    pressUse();
    frames(10);
    expect(lastDoors().get(`door:${String(back)}`) ?? 0).toBeGreaterThan(0);
  });
});

describe("the pause (M4 C6 to C9)", () => {
  /** Holds the pointer locked to the newest session's canvas. */
  function lock() {
    Object.defineProperty(document, "pointerLockElement", {
      configurable: true,
      get: () => lastCanvas,
    });
    document.dispatchEvent(new Event("pointerlockchange"));
  }

  /** Ends the lock, as the browser does on Esc or a lost focus. */
  function unlock() {
    Reflect.deleteProperty(document, "pointerLockElement");
    document.dispatchEvent(new Event("pointerlockchange"));
  }

  /**
   * An Esc keydown sent from the page's body, as a browser sends it, so a
   * listener on the body can cancel it before the window hears it.
   */
  function esc(options: { repeat?: boolean; prevented?: boolean } = {}) {
    const prevent = (e: Event) => {
      e.preventDefault();
    };
    if (options.prevented === true)
      document.body.addEventListener("keydown", prevent);
    document.body.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Escape",
        code: "Escape",
        repeat: options.repeat ?? false,
        bubbles: true,
        cancelable: true,
      }),
    );
    document.body.removeEventListener("keydown", prevent);
  }

  const pauseSpy = () => vi.fn<(paused: boolean) => void>();
  const pauses = (spy: ReturnType<typeof pauseSpy>) =>
    spy.mock.calls.filter(([p]) => p).length;

  afterEach(() => {
    Reflect.deleteProperty(document, "pointerLockElement");
  });

  it("pauses on a lost lock and an unlocked Esc only when nothing is modal", () => {
    // Mutation caught: the modal check dropped (the reader's lock release
    // or a busy screen would pause), `repeat` or `defaultPrevented` not
    // checked, `!loading` added back (a lost lock during a load would not
    // pause).
    const onPause = pauseSpy();
    const session = start({ client: null, onPause });
    session.showCanned(CANNED_BRIDGE);
    frames(1);

    // (a) The lock ends with nothing open: paused.
    lock();
    unlock();
    expect(onPause).toHaveBeenLastCalledWith(true);
    expect(session.paused).toBe(true);
    session.resume();
    expect(onPause).toHaveBeenLastCalledWith(false);
    expect(session.paused).toBe(false);

    // (b) With the reader open, the same loss pauses nothing.
    walkToScope();
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: "Station Crystalline" }),
    );
    lock();
    unlock();
    esc();
    expect(pauses(onPause)).toBe(1);
    session.closeReader();

    // (c) An Esc while unlocked pauses.
    esc();
    expect(pauses(onPause)).toBe(2);
    session.resume();

    // (d) An auto-repeated one does not.
    esc({ repeat: true });
    expect(pauses(onPause)).toBe(2);

    // (e) Nor one something else already took.
    esc({ prevented: true });
    expect(pauses(onPause)).toBe(2);

    // (f) While busy, nothing pauses.
    session.setBusy(true);
    lock();
    unlock();
    esc();
    expect(pauses(onPause)).toBe(2);
    session.setBusy(false);
    esc();
    expect(pauses(onPause)).toBe(3);
    session.resume();
  });

  it("never pauses without onPause, as on the look demo and the gallery", () => {
    // Mutation caught: the pause listeners registered whatever the host
    // passed (a lost lock or an Esc would freeze a screen that shows no
    // pause and never resumes).
    const session = start({ client: null });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    lock();
    unlock();
    esc();
    expect(session.paused).toBe(false);
    const eye = lastCamera().eye;
    key("keydown", "KeyW");
    frames(5);
    key("keyup", "KeyW");
    expect(lastCamera().eye).not.toEqual(eye);
  });

  it("pauses on a lost lock while a load is in flight (C6a)", () => {
    const onPause = pauseSpy();
    const session = start({
      load: () => new Promise(() => undefined),
      onPause,
    });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    session.go({ kind: "airlock" });
    expect(hud.connector).toHaveBeenLastCalledWith(true, expect.any(String));
    lock();
    unlock();
    expect(onPause).toHaveBeenLastCalledWith(true);
  });

  it("freezes the station while paused", () => {
    // Mutation caught: the tick not returning early while paused (the W
    // walks, the door slides open).
    const deck = generateDeck(CANNED_DECK, 0);
    const i = deck.fixtures.findIndex(
      (f) => f.kind === "door" && f.address !== null,
    );
    const door = deck.fixtures[i];
    if (door?.kind !== "door") throw new Error("the deck has no door");
    const onPause = pauseSpy();
    const session = start({
      load: () => new Promise(() => undefined),
      onPause,
    });
    session.showRoom(
      { ...deck, spawn: wallFacingSpawn(door.slot) },
      undefined,
      {
        kind: "deck",
        domain: deck.domain,
        folder: CANNED_DECK.folder,
        section: 0,
      },
    );
    frames(1);
    const eye = lastCamera().eye;
    const shut = lastDoors().get(`door:${String(i)}`) ?? 0;
    expect(shut).toBeLessThan(0.5);
    session.pause();
    expect(onPause).toHaveBeenLastCalledWith(true);
    key("keydown", "KeyW");
    frames(35);
    expect(lastCamera().eye).toEqual(eye);
    expect(lastDoors().get(`door:${String(i)}`) ?? 0).toBe(shut);
    expect(hud.connector).not.toHaveBeenCalledWith(true, expect.any(String));

    session.resume();
    expect(onPause).toHaveBeenLastCalledWith(false);
    // The W held across the pause was forgotten; a new press walks.
    key("keyup", "KeyW");
    key("keydown", "KeyW");
    frames(5);
    key("keyup", "KeyW");
    expect(lastCamera().eye).not.toEqual(eye);
    expect(lastDoors().get(`door:${String(i)}`) ?? 0).toBeGreaterThan(shut);
  });

  it("closes the pause on a new place", () => {
    // Mutation caught: `leave` not closing the pause.
    const onPause = pauseSpy();
    const session = start({ client: null, onPause });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    session.pause();
    expect(onPause).toHaveBeenLastCalledWith(true);
    session.go({ kind: "airlock" });
    expect(onPause).toHaveBeenLastCalledWith(false);
    expect(session.paused).toBe(false);
  });

  it("pauses nothing while it is disposed", () => {
    // Mutation caught: the pause listeners removed after `input.dispose()`
    // and the handler not guarded by `disposed` (F18): `input.dispose()`
    // releases the lock, and that loss would pause a session going down.
    const onPause = pauseSpy();
    const session = start({ client: null, onPause });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    lock();
    const exit = vi.fn(() => {
      unlock();
    });
    Object.defineProperty(document, "exitPointerLock", {
      configurable: true,
      value: exit,
    });
    try {
      session.dispose();
    } finally {
      Reflect.deleteProperty(document, "exitPointerLock");
    }
    expect(exit).toHaveBeenCalledTimes(1);
    expect(pauses(onPause)).toBe(0);
  });

  it("releases the lock when paused from outside and is modal until resumed", () => {
    const onPause = pauseSpy();
    const session = start({ client: null, onPause });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    lock();
    const exit = vi.fn(() => {
      unlock();
    });
    Object.defineProperty(document, "exitPointerLock", {
      configurable: true,
      value: exit,
    });
    try {
      session.pause();
    } finally {
      Reflect.deleteProperty(document, "exitPointerLock");
    }
    expect(exit).toHaveBeenCalledTimes(1);
    // The lost lock that followed is the pause's own, not a second one.
    expect(onPause.mock.calls).toEqual([[true]]);
    // Resuming twice tells the host once.
    session.resume();
    session.resume();
    expect(onPause.mock.calls).toEqual([[true], [false]]);
  });

  it("asks for the lock again on resume, once (C8)", () => {
    // Mutation caught: `resume` ending the pause without asking for the
    // lock (CONT would leave the player unlocked, to click once more).
    const onPause = pauseSpy();
    const session = start({ client: null, onPause });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    const canvas = lastCanvas;
    if (canvas === null) throw new Error("no canvas");
    const request = vi.fn(() => Promise.resolve());
    Object.defineProperty(canvas, "requestPointerLock", {
      configurable: true,
      value: request,
    });
    lock();
    unlock();
    expect(session.paused).toBe(true);
    // Past the browser's wait for a new lock.
    const later = session.lockEndedAt + RELOCK_DELAY_MS + 1;
    vi.spyOn(performance, "now").mockReturnValue(later);
    session.resume();
    expect(request).toHaveBeenCalledTimes(1);
    session.resume();
    expect(request).toHaveBeenCalledTimes(1);
  });

  it("forgets a key pressed on the pause screen when it resumes", () => {
    // Mutation caught: `closePause` not clearing the input (a W pressed
    // while paused and still held would walk the player off on resume).
    const session = start({ client: null, onPause: pauseSpy() });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    session.pause();
    key("keydown", "KeyW");
    frames(2);
    const eye = lastCamera().eye;
    session.resume();
    frames(10);
    key("keyup", "KeyW");
    expect(lastCamera().eye).toEqual(eye);
  });

  it("draws nothing while paused and holds the shader's time across it (M4 C6)", () => {
    // Mutation caught: the draw not skipped while paused, or the paused
    // span not taken off the time (the effects would jump on resume).
    const session = start({ client: null, onPause: pauseSpy() });
    session.showCanned(CANNED_BRIDGE);
    frames(3);
    const drawn = renderer.draw.mock.calls.length;
    const before = renderer.draw.mock.calls.at(-1)?.[2] ?? NaN;
    session.pause();
    frames(35);
    now += 5000;
    frames(35);
    expect(renderer.draw.mock.calls.length).toBe(drawn);
    session.resume();
    frames(1);
    expect(renderer.draw.mock.calls.length).toBe(drawn + 1);
    const after = renderer.draw.mock.calls.at(-1)?.[2] ?? NaN;
    expect(after).toBeGreaterThan(before);
    expect(after - before).toBeLessThan(0.1);
  });

  it("stamps when the lock ended, for the pause screen's wait (C8)", () => {
    const session = start({ client: null });
    expect(session.lockEndedAt).toBe(-Infinity);
    lock();
    const before = performance.now();
    unlock();
    expect(session.lockEndedAt).toBeGreaterThanOrEqual(before);
    expect(session.lockEndedAt).toBeLessThanOrEqual(performance.now());
  });
});

describe("live changes (M4 C13 to C19)", () => {
  /** The engram room the live-change tests stand in. */
  const ROOM_AT = engramAt("station", "hall");

  /** The canned bridge's place moved to `station/hall`, with changes. */
  const placeOf = (o: Partial<PlaceInput> = {}): PlaceInput => ({
    ...CANNED_BRIDGE,
    domain: "station",
    permalink: "hall",
    ...o,
  });

  /** The place with one routing line changed: a text change. */
  const retexted = (word = "new") =>
    placeOf({
      content: CANNED_BRIDGE.content.replace(
        "Engineering questions go to the reactor deck.",
        `Engineering questions go to the ${word} reactor deck.`,
      ),
    });

  /** The place with one more relation: a new door, a shape change. */
  const redoored = (n = 1) =>
    placeOf({
      relations: [
        ...CANNED_BRIDGE.relations,
        ...Array.from({ length: n }, (_, i) => ({
          relType: "relates_to",
          target: { domain: null, target: `annex-${String(i)}` },
          resolved: true,
          address: { domain: "station", permalink: `annex-${String(i)}` },
          targetTitle: `Annex ${String(i)}`,
          targetSalience: 3,
        })),
      ],
    });

  const engramOf = (
    place: PlaceInput,
  ): Extract<LoadedStation, { kind: "engram" }> => ({
    kind: "engram",
    place,
    folder: "",
  });

  /** What the loader answers for an engram, by permalink. */
  let answers: Map<string, LoadedStation>;
  /** Every address the loader was asked for, with the clock at the time. */
  let asked: { address: StationAddress; at: number }[];
  /** A load held open for an engram, by permalink: answered once. */
  let holds: Map<string, Promise<LoadedStation>>;

  const liveLoad: PlaceLoader = (a, signal) => {
    asked.push({ address: a, at: now });
    if (a.kind !== "engram") return stationLoad(a, signal);
    const held = holds.get(a.permalink);
    if (held !== undefined) {
      holds.delete(a.permalink);
      return held;
    }
    const answer = answers.get(a.permalink);
    return Promise.resolve(answer ?? { kind: "missing" });
  };

  /** How many times the loader was asked for `permalink`. */
  const loadsOf = (permalink: string) =>
    asked.filter(
      (c) => c.address.kind === "engram" && c.address.permalink === permalink,
    ).length;

  /** An engram frame of `station/hall`, with changes. */
  const frameOf = (o: Partial<EngramChange> = {}): ChangeEvent => ({
    event: "engram",
    change: {
      domain: "station",
      permalink: "hall",
      path: "hall.md",
      kind: "modified",
      from: null,
      checksum: "1",
      actor: null,
      draftOf: null,
      ...o,
    },
  });

  /** Lets every settled promise run its callbacks, with no timer. */
  async function micro() {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  }

  /**
   * Runs `ms` of the station: the loop's clock and the timers step
   * together, a tick at a time, and every settled load lands.
   */
  async function run(ms: number) {
    const until = now + ms;
    while (now < until) {
      vi.advanceTimersByTime(TICK_MS);
      await micro();
      frames(1);
    }
  }

  /** The room `roomFor` builds from `place`, as the session would. */
  const built = (place: PlaceInput) =>
    roomFor(engramOf(place), null, null).room;

  /** Starts a session standing in `station/hall`, its first answer `place`. */
  async function standIn(
    place: PlaceInput = placeOf(),
    extra: Parameters<typeof start>[0] = {},
  ): Promise<Session> {
    answers.set("hall", engramOf(place));
    const session = start({ load: liveLoad, ...extra });
    session.go(ROOM_AT);
    await micro();
    frames(1);
    expect(session.current).toEqual(ROOM_AT);
    return session;
  }

  /** Every level array drawn, copied as it was drawn. */
  let drawn: {
    at: number;
    levels: Float32Array;
    camera: Camera;
    doors: Map<string, number>;
  }[];
  /** The clock at every `setRoom`, with the room. */
  let rooms: { at: number; room: RoomSpec }[];
  /** The clock at every notice, with its text. */
  let notices: { at: number; text: string | null }[];

  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    answers = new Map();
    holds = new Map();
    asked = [];
    drawn = [];
    rooms = [];
    notices = [];
    renderer.draw.mockImplementation((camera, levels, _t, doors) => {
      drawn.push({
        at: now,
        levels: Float32Array.from(levels),
        camera,
        doors: new Map(doors),
      });
    });
    renderer.setRoom.mockImplementation((room) => {
      rooms.push({ at: now, room });
    });
    hud.notice.mockImplementation((text) => {
      notices.push({ at: now, text });
    });
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  /** The room the renderer was last handed. */
  const shown = (): RoomSpec => {
    const room = rooms.at(-1)?.room;
    if (room === undefined) throw new Error("no room");
    return room;
  };

  describe("holds a re-check while busy and applies the latest once (Review Focus 3)", () => {
    // Mutation caught: no pending flag (the change lost), no coalescing,
    // no reshape throttle.
    it("while a door's load is in flight", async () => {
      const session = await standIn();
      const other = deferred<LoadedStation>();
      holds.set("beta", other.promise);
      asked = [];
      session.go(engramAt("station", "beta"));
      answers.set("hall", engramOf(retexted()));
      session.changed(frameOf());
      await run(1000);
      expect(loadsOf("hall")).toBe(0);
      other.resolve({ kind: "offline" });
      await run(500);
      expect(loadsOf("hall")).toBe(1);
      expect(shown()).toEqual(built(retexted()));
    });

    it("while the reader is open", async () => {
      facing.kind = "terminal";
      const session = await standIn();
      key("keydown", "Space");
      frames(1);
      key("keyup", "Space");
      expect(hud.reader.mock.calls.at(-1)?.[0]).not.toBeNull();
      asked = [];
      answers.set("hall", engramOf(retexted()));
      session.changed(frameOf());
      await run(1000);
      expect(loadsOf("hall")).toBe(0);
      session.closeReader();
      await run(500);
      expect(loadsOf("hall")).toBe(1);
      expect(shown()).toEqual(built(retexted()));
    });

    it("while paused, and a re-check already in flight when the pause starts lands on resume", async () => {
      const onPause = vi.fn<(paused: boolean) => void>();
      const session = await standIn(placeOf(), { onPause });
      asked = [];
      answers.set("hall", engramOf(retexted()));
      session.pause();
      session.changed(frameOf());
      await run(1000);
      expect(loadsOf("hall")).toBe(0);
      const before = rooms.length;
      session.resume();
      await run(500);
      expect(loadsOf("hall")).toBe(1);
      expect(rooms.length).toBe(before + 1);
      expect(shown()).toEqual(built(retexted()));

      // A re-check whose answer lands under the pause changes nothing
      // there: the room under the pause screen stays the one it names,
      // and the latest answer is entered on resume.
      const slow = deferred<LoadedStation>();
      holds.set("hall", slow.promise);
      asked = [];
      session.changed(frameOf());
      await run(300);
      expect(loadsOf("hall")).toBe(1);
      session.pause();
      slow.resolve(engramOf(retexted("third")));
      const count = rooms.length;
      await run(1000);
      expect(rooms.length).toBe(count);
      answers.set("hall", engramOf(retexted("fourth")));
      session.resume();
      await run(500);
      expect(shown()).toEqual(built(retexted("fourth")));
    });

    it("during a lift ride's hold", async () => {
      const deckRoom = generateDeck(CANNED_DECK, 0);
      const lift = deckRoom.fixtures.find((f) => f.kind === "lift");
      if (lift?.kind !== "lift") throw new Error("no lift");
      const stop = lift.stops.findIndex((s) => s.to.kind === "bridge");
      expect(stop).toBeGreaterThanOrEqual(0);
      const onLift = vi.fn();
      const session = start({ load: liveLoad, onLift });
      const at: StationAddress = {
        kind: "deck",
        domain: CANNED_DECK.domain,
        folder: CANNED_DECK.folder,
        section: 0,
      };
      session.showRoom(
        { ...deckRoom, spawn: wallFacingSpawn(lift.slot) },
        undefined,
        at,
      );
      frames(1);
      key("keydown", "Space");
      frames(1);
      key("keyup", "Space");
      expect(onLift.mock.calls.at(-1)?.[0]).not.toBeNull();
      session.ride(stop);
      await micro();
      asked = [];
      session.changed({
        event: "domain",
        change: { domain: CANNED_DECK.domain, actor: null },
      });
      // The ride's load has settled; its landing is held for the ride.
      await run(LIFT_RIDE_MS - 2 * TICK_MS);
      expect(session.current?.kind).toBe("deck");
      expect(asked).toHaveLength(0);
      await run(500);
      expect(session.current?.kind).toBe("bridge");
      expect(asked).toHaveLength(1);
    });

    it("gives 20 frames within 2 s one re-check per coalesce window, at most one reshape per 3 s, and enters the last answer", async () => {
      const session = await standIn();
      // Twenty frames of a save that changed nothing: one re-check per
      // window, never one per frame.
      asked = [];
      for (let i = 0; i < 20; i++) {
        session.changed(frameOf());
        await run(100);
      }
      await run(1000);
      expect(asked.length).toBeGreaterThan(1);
      expect(asked.length).toBeLessThanOrEqual(
        Math.ceil(2000 / COALESCE_MS) + 1,
      );
      // Twenty frames of changes that each reshape the room.
      asked = [];
      for (let i = 0; i < 20; i++) {
        answers.set("hall", engramOf(redoored(1 + (i % 3))));
        session.changed(frameOf());
        await run(100);
      }
      const last = redoored(1 + (19 % 3));
      answers.set("hall", engramOf(last));
      await run(8000);
      // One re-check per window at most while the frames come, and the
      // ones they left owed after them.
      const starts = asked.map((c) => c.at);
      expect(starts.length).toBeGreaterThan(1);
      expect(starts.length).toBeLessThanOrEqual(Math.ceil(2000 / COALESCE_MS));
      const dips = notices.filter((n) => n.text === RECONFIGURING);
      expect(dips.length).toBeGreaterThanOrEqual(1);
      for (let i = 1; i < dips.length; i++) {
        expect(dips[i]!.at - dips[i - 1]!.at).toBeGreaterThanOrEqual(
          RESHAPE_MIN_MS,
        );
      }
      expect(shown()).toEqual(built(last));
    });
  });

  it("follows a move, a delete and a re-add (Review Focus 3)", async () => {
    // Mutation caught: the move not followed, the URL not replaced,
    // darkening that also changes the URL.
    const session = await standIn();
    expect(navigate).toHaveBeenCalledTimes(1);
    asked = [];
    const moved = placeOf({ permalink: "annex/hall" });
    answers.set("annex/hall", engramOf(moved));
    session.changed(
      frameOf({
        kind: "moved",
        permalink: "annex/hall",
        path: "annex/hall.md",
        from: { path: "hall.md", permalink: "hall" },
      }),
    );
    await run(2000);
    expect(loadsOf("annex/hall")).toBe(1);
    expect(notices.some((n) => n.text === RECONFIGURING)).toBe(true);
    expect(session.current).toEqual(engramAt("station", "annex/hall"));
    expect(navigate).toHaveBeenCalledTimes(2);
    expect(navigate).toHaveBeenLastCalledWith(
      gameRouteOf(engramAt("station", "annex/hall")),
    );
    const url = window.location.pathname + window.location.search;

    // Deleted: the room goes dark in place, the URL stays.
    const lit = shown();
    answers.delete("annex/hall");
    session.changed(
      frameOf({
        kind: "deleted",
        permalink: "annex/hall",
        path: "annex/hall.md",
      }),
    );
    await run(2000);
    const dark = shown();
    expect(dark.lights.map((z) => z.level)).toEqual(
      lit.lights.map((z) => Math.round(z.level / 4)),
    );
    const levels = drawn.at(-1)?.levels;
    if (levels === undefined) throw new Error("nothing drawn");
    dark.lights.forEach((z, i) => {
      expect(levels[i]).toBeLessThanOrEqual(z.level);
    });
    expect(
      dark.fixtures.some(
        (f) => f.kind === "hatch" && f.label === LIFT_WORDS.bridge,
      ),
    ).toBe(true);
    expect(hud.notice).toHaveBeenLastCalledWith(NOT_FOUND);
    expect(window.location.pathname + window.location.search).toBe(url);
    expect(navigate).toHaveBeenCalledTimes(2);
    expect(session.current).toEqual(engramAt("station", "annex/hall"));

    // A second delete while dark changes nothing.
    const darkCount = rooms.length;
    session.changed(
      frameOf({
        kind: "deleted",
        permalink: "annex/hall",
        path: "annex/hall.md",
      }),
    );
    await run(1000);
    expect(rooms.length).toBe(darkCount);

    // Added again: the room comes back through a dip.
    notices = [];
    answers.set("annex/hall", engramOf(moved));
    session.changed(
      frameOf({
        kind: "added",
        permalink: "annex/hall",
        path: "annex/hall.md",
      }),
    );
    await run(RESHAPE_MIN_MS + 2000);
    expect(notices.some((n) => n.text === RECONFIGURING)).toBe(true);
    expect(shown()).toEqual(built(moved));
  });

  it("flickers on a text change and keeps everything", async () => {
    // Mutation caught: a text change reshaping, the doors reset.
    facing.kind = "door";
    const session = await standIn();
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    await run(300);
    // A turn away from the entrance's heading, so an entry that put the
    // player back at the spawn would show.
    key("keydown", "ArrowLeft");
    frames(3);
    key("keyup", "ArrowLeft");
    await run(1000);
    const doorsBefore = new Map(lastDoors());
    expect([...doorsBefore.values()].some((v) => v > 0)).toBe(true);
    const cam = lastCamera();
    expect(diffRooms(shown(), built(retexted()))).toBe("text");
    notices = [];
    const drawnBefore = drawn.length;
    const base = Math.max(
      ...drawn.slice(-20).map((d) => d.levels.reduce((a, b) => a + b, 0)),
    );
    answers.set("hall", engramOf(retexted()));
    session.changed(frameOf());
    await run(COALESCE_MS + FLICKER_MS + 200);
    expect(notices.some((n) => n.text === RECONFIGURING)).toBe(false);
    expect(shown()).toEqual(built(retexted()));
    expect(lastCamera().eye).toEqual(cam.eye);
    expect(lastCamera().yaw).toBe(cam.yaw);
    // Every frame from the change on draws the doors as they stood.
    for (const d of drawn.slice(drawnBefore))
      expect(d.doors).toEqual(doorsBefore);
    const low = drawn
      .slice(drawnBefore)
      .filter((d) => d.levels.reduce((a, b) => a + b, 0) < 0.8 * base);
    expect(low.length).toBeGreaterThan(0);
    const first = low[0]!.at;
    expect(low.every((d) => d.at - first < FLICKER_MS)).toBe(true);
    expect(session.current).toEqual(ROOM_AT);
  });

  it("takes a changed lead paragraph as a text change: flicker, cue and the reader's new text", async () => {
    // Mutation caught: `same` returning whatever the markdown (the lead
    // paragraph before the first heading builds no room text, so the room
    // serialises equal: no flicker, no cue, and the reader keeps the old
    // text until a later change re-enters the room).
    const releaded = placeOf({
      content: CANNED_BRIDGE.content.replace(
        "# Station Crystalline\n",
        "# Station Crystalline\n\nA lead paragraph, written since.\n",
      ),
    });
    expect(releaded.content).not.toBe(CANNED_BRIDGE.content);
    expect(diffRooms(built(placeOf()), built(releaded))).toBe("same");
    facing.kind = "terminal";
    const { cues, sink } = recordSound();
    const session = await standIn(placeOf(), { sound: sink });
    const drawnBefore = drawn.length;
    const base = Math.max(
      ...drawn.slice(-20).map((d) => d.levels.reduce((a, b) => a + b, 0)),
    );
    cues.length = 0;
    answers.set("hall", engramOf(releaded));
    session.changed(frameOf());
    await run(COALESCE_MS + FLICKER_MS + 200);
    expect(cues).toContainEqual({ kind: "terminal" });
    const low = drawn
      .slice(drawnBefore)
      .filter((d) => d.levels.reduce((a, b) => a + b, 0) < 0.8 * base);
    expect(low.length).toBeGreaterThan(0);
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    expect(hud.reader.mock.calls.at(-1)?.[0]?.content).toBe(releaded.content);

    // The same markdown again: nothing to do.
    cues.length = 0;
    session.closeReader();
    session.changed(frameOf());
    await run(COALESCE_MS + FLICKER_MS + 200);
    expect(cues).not.toContainEqual({ kind: "terminal" });
  });

  it("takes a change to the frontmatter alone as no change", async () => {
    // Mutation caught: the whole markdown compared, frontmatter and all (a
    // verified stamp or a status change would flicker and cue, while the
    // reader, which never shows the frontmatter, shows the same text).
    const restamped = placeOf({
      content: CANNED_BRIDGE.content.replace(
        "status: stable\n",
        "status: stable\nverified: 2026-09-29\n",
      ),
    });
    expect(restamped.content).not.toBe(CANNED_BRIDGE.content);
    expect(diffRooms(built(placeOf()), built(restamped))).toBe("same");
    const { cues, sink } = recordSound();
    const session = await standIn(placeOf(), { sound: sink });
    const before = rooms.length;
    cues.length = 0;
    asked = [];
    answers.set("hall", engramOf(restamped));
    session.changed(frameOf());
    await run(COALESCE_MS + FLICKER_MS + 200);
    expect(loadsOf("hall")).toBeGreaterThan(0);
    expect(cues).not.toContainEqual({ kind: "terminal" });
    expect(rooms.length).toBe(before);
  });

  it("sends a terminal cue on a text change and the dark room's ambience when the room goes dark (M4 C17, C19, C22)", async () => {
    // Mutation caught: the text change silent, the dark room entered with
    // its lit ambience.
    const { cues, sink } = recordSound();
    const session = await standIn(placeOf(), { sound: sink });
    cues.length = 0;
    answers.set("hall", engramOf(retexted()));
    session.changed(frameOf());
    await run(COALESCE_MS + FLICKER_MS + 200);
    expect(cues).toContainEqual({ kind: "terminal" });

    cues.length = 0;
    answers.set("hall", { kind: "denied" });
    session.changed(frameOf());
    await run(2000);
    const ambiences = cues.flatMap((c) =>
      c.kind === "room" ? [c.ambience] : [],
    );
    expect(ambiences).toEqual(["dark"]);
  });

  it("keeps the latches on a text change: a player left in a doorway is not carried through", async () => {
    // Mutation caught: the keep path resetting the way latch (the player
    // standing in the doorway of a travel that failed is sent again).
    facing.kind = "door";
    const session = await standIn();
    const door = shown().fixtures.find((f) => f.kind === "door");
    if (door?.kind !== "door" || door.address === null)
      throw new Error("no door with an address");
    const to = door.address.permalink;
    holds.set(to, Promise.resolve({ kind: "offline" }));
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    await run(500);
    key("keydown", "KeyW");
    for (let i = 0; i < 120 && loadsOf(to) === 0; i++) await run(TICK_MS);
    key("keyup", "KeyW");
    expect(loadsOf(to)).toBe(1);
    await run(500);
    expect(hud.notice).toHaveBeenCalledWith("SIGNAL LOST");
    expect(session.current).toEqual(ROOM_AT);
    answers.set("hall", engramOf(retexted()));
    session.changed(frameOf());
    await run(1500);
    expect(shown()).toEqual(built(retexted()));
    expect(loadsOf(to)).toBe(1);
  });

  it("keeps the way latch through a text change (0.22 R1)", async () => {
    // Mutation caught: `wayLatched` left out of `latches()` (the keep
    // path's entry latches the way behind the arrival again, so a player
    // who had stepped clear and walks back in is held at a shut way).
    const cargo = engramAt("logistics", "cargo-manifest");
    answers.set("hall", engramOf(placeOf()));
    const session = start({ load: liveLoad });
    session.go(ROOM_AT, { via: "hatch", from: cargo });
    await micro();
    frames(1);
    expect(session.current).toEqual(ROOM_AT);
    const room = shown();
    const portal = room.fixtures.findIndex(
      (f) =>
        f.kind === "portal" &&
        f.address !== null &&
        sameStation(stationOfPlace(f.address), cargo),
    );
    expect(portal).toBeGreaterThanOrEqual(0);
    /** How far in front of the portal's wall the eye is. */
    const depth = () => {
      const w = wallPoint(room.fixtures[portal]!.slot);
      const eye = lastCamera().eye;
      return (eye[0] - w.x) * w.inward[0] + (eye[2] - w.z) * w.inward[1];
    };
    expect(depth()).toBeLessThan(ARRIVAL_DISTANCE + 0.1);
    // A text change while latched: a step back still goes nowhere.
    answers.set("hall", engramOf(retexted()));
    session.changed(frameOf());
    await run(1500);
    expect(shown()).toEqual(built(retexted()));
    key("keydown", "ArrowDown");
    for (let i = 0; i < 60; i++) await run(TICK_MS);
    key("keyup", "ArrowDown");
    expect(depth()).toBeLessThan(0.6);
    expect(loadsOf("cargo-manifest")).toBe(0);
    // Clear of the latch, a step back towards the portal, a text change
    // there: the way stays open, and walking on goes through.
    key("keydown", "ArrowUp");
    for (let i = 0; i < 200 && depth() <= UP_LATCH_CLEAR + 0.5; i++)
      await run(TICK_MS);
    key("keyup", "ArrowUp");
    expect(depth()).toBeGreaterThan(UP_LATCH_CLEAR);
    await run(500);
    key("keydown", "ArrowDown");
    for (let i = 0; i < 200 && depth() > 1.4; i++) await run(TICK_MS);
    key("keyup", "ArrowDown");
    await run(500);
    expect(depth()).toBeGreaterThan(0.6);
    expect(depth()).toBeLessThan(UP_LATCH_CLEAR);
    answers.set("hall", engramOf(retexted("newer")));
    session.changed(frameOf({ checksum: "2" }));
    await run(1500);
    expect(shown()).toEqual(built(retexted("newer")));
    expect(loadsOf("cargo-manifest")).toBe(0);
    key("keydown", "ArrowDown");
    for (let i = 0; i < 120 && loadsOf("cargo-manifest") === 0; i++)
      await run(TICK_MS);
    key("keyup", "ArrowDown");
    expect(loadsOf("cargo-manifest")).toBe(1);
  });

  describe("reshapes behind the dip and keeps the player on free floor", () => {
    // Mutation caught: the room swapped at 0 ms, the entrance spawn used.
    const next = () => built(redoored());

    /** A spot on free floor in both `a` and `b`, away from `a`'s spawn. */
    function freeInBoth(a: RoomSpec, b: RoomSpec): { x: number; z: number } {
      const clear = (r: RoomSpec, x: number, z: number) =>
        settleSpot(r, x, z).x === x && settleSpot(r, x, z).z === z;
      for (let cy = 0; cy < a.grid.length; cy++) {
        for (let cx = 0; cx < (a.grid[cy]?.length ?? 0); cx++) {
          const x = (cx + 0.3) * CELL;
          const z = (cy + 0.7) * CELL;
          if (cx === a.spawn.x && cy === a.spawn.y) continue;
          if (clear(a, x, z) && clear(b, x, z)) return { x, z };
        }
      }
      throw new Error("no free spot");
    }

    /**
     * A spot on free floor in `a` that a blocker of `b` covers: a point of
     * a grid over each of `b`'s blockers, its centre first, with the
     * player's whole circle clear of `a`'s blockers, so the walk never
     * pushes them off it before the swap.
     */
    function blockedInB(
      a: RoomSpec,
      b: RoomSpec,
    ): { x: number; z: number } | null {
      const lit = blockersFor(a);
      const roomy = (x: number, z: number) =>
        lit.every(
          (o) =>
            Math.hypot(
              x - Math.max(o.x0, Math.min(x, o.x1)),
              z - Math.max(o.z0, Math.min(z, o.z1)),
            ) >= PLAYER_RADIUS,
        );
      const steps = [0.5, 0.1, 0.3, 0.7, 0.9];
      for (const box of blockersFor(b))
        for (const fx of steps)
          for (const fz of steps) {
            const x = box.x0 + (box.x1 - box.x0) * fx;
            const z = box.z0 + (box.z1 - box.z0) * fz;
            const s = settleSpot(a, x, z);
            if (s.x === x && s.z === z && roomy(x, z)) return { x, z };
          }
      return null;
    }

    function standAt(spot: { x: number; z: number }): Session {
      answers.set("hall", engramOf(placeOf()));
      const session = start({ load: liveLoad });
      const a = built(placeOf());
      session.showRoom(
        {
          ...a,
          spawn: { x: spot.x / CELL - 0.5, y: spot.z / CELL - 0.5, yaw: 0.5 },
        },
        { pitch: 0.3 },
        ROOM_AT,
      );
      frames(2);
      return session;
    }

    it("keeps the player's x and z on free floor, and swaps at 500 ms", async () => {
      const a = built(placeOf());
      const b = next();
      expect(diffRooms(a, b)).toBe("shape");
      const spot = freeInBoth(a, b);
      const session = standAt(spot);
      const pitch = lastCamera().pitch;
      expect(pitch).toBeCloseTo(0.3, 6);
      answers.set("hall", engramOf(redoored()));
      rooms = [];
      session.changed(frameOf());
      await run(2000);
      const dip = notices.find((n) => n.text === RECONFIGURING);
      if (dip === undefined) throw new Error("no dip notice");
      expect(rooms).toHaveLength(1);
      expect(rooms[0]!.room).toEqual(b);
      expect(rooms[0]!.at - dip.at).toBeGreaterThanOrEqual(DIP_SWAP_MS);
      expect(rooms[0]!.at - dip.at).toBeLessThan(DIP_SWAP_MS + 2 * TICK_MS);
      const [x, z] = eyeAt();
      expect(x).toBeCloseTo(spot.x, 6);
      expect(z).toBeCloseTo(spot.z, 6);
      expect(lastCamera().yaw).toBeCloseTo(0.5, 6);
      expect(lastCamera().pitch).toBe(pitch);
      // The lights fell to a tenth in the dip's dark stretch.
      const inDip = drawn.filter(
        (d) => d.at > dip.at + 420 && d.at < dip.at + 580,
      );
      expect(inDip.length).toBeGreaterThan(0);
      const lit = drawn.at(-1)!.levels.reduce((p, q) => p + q, 0);
      for (const d of inDip)
        expect(d.levels.reduce((p, q) => p + q, 0)).toBeLessThan(0.2 * lit);
      expect(session.current).toEqual(ROOM_AT);
    });

    /** The keys that take the player somewhere: the farthest they get. */
    function farthest(): number {
      const from = eyeAt();
      let far = 0;
      for (const code of ["KeyW", "KeyA", "KeyS", "KeyD"]) {
        key("keydown", code);
        for (let i = 0; i < 90; i++) {
          frames(1);
          const at = eyeAt();
          far = Math.max(far, Math.hypot(at[0] - from[0], at[1] - from[1]));
        }
        key("keyup", code);
      }
      return far;
    }

    it("puts a player on foot clear of a prop that came up in their corner", async () => {
      // Mutation caught: only a rider put clear. The point is free, but the
      // gap between the prop and the wall is too narrow for the player, and
      // the walk's push-out gives up in it on every tick.
      const a = built(placeOf());
      const lit = blockersFor(a);
      const empty = (cx: number, cy: number) =>
        lit.every(
          (b) =>
            b.x1 <= cx * CELL ||
            b.x0 >= (cx + 1) * CELL ||
            b.z1 <= cy * CELL ||
            b.z0 >= (cy + 1) * CELL,
        );
      /** A corner cell, and the sides its two walls stand on. */
      let corner: { x: number; y: number; sx: number; sy: number } | null =
        null;
      for (let y = 0; y < a.depth && corner === null; y++)
        for (let x = 0; x < a.width; x++)
          for (const sx of [-1, 1])
            for (const sy of [-1, 1])
              if (
                isFloor(a.grid, x, y) &&
                !isFloor(a.grid, x + sx, y) &&
                !isFloor(a.grid, x, y + sy) &&
                empty(x, y)
              )
                corner = { x, y, sx, sy };
      if (corner === null) throw new Error("no empty corner");
      const { x, y, sx, sy } = corner;
      const session = standAt({
        x: (x + 0.5) * CELL + sx * 0.6,
        z: (y + 0.5) * CELL + sy * 0.6,
      });
      const spot = eyeAt();
      facing.edit = (r) => ({
        ...r,
        props: [
          ...r.props,
          {
            kind: "potted-tree",
            variant: 0,
            anchor: "floor",
            x: x + 0.5,
            y: y + 0.5,
            turn: 0,
            seed: 1,
          },
        ],
      });
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(2000);
      expect(inBlocker(shown(), spot)).toBe(true);
      expect(inBlocker(shown(), eyeAt())).toBe(false);
      expect(farthest()).toBeGreaterThan(1);
    });

    it("puts a player on foot clear of a prop when the room goes dark", async () => {
      // Mutation caught: as above, in the dark room.
      const ahead: Intent = {
        forward: 1,
        strafe: 0,
        turn: 0,
        lookDx: 0,
        lookDy: 0,
        run: false,
      };
      const stuckIn = (r: RoomSpec, x: number, z: number) => {
        const blockers = blockersFor(r);
        return (
          inBlocker(r, [x, z]) &&
          [0, 1, 2, 3, 4, 5, 6, 7].every((turn) => {
            const yaw = (turn * Math.PI) / 4;
            let p: Player = { ...spawnPlayer(r), x, z, yaw };
            for (let i = 0; i < 40; i++) p = stepPlayer(p, ahead, r, blockers);
            return Math.hypot(p.x - x, p.z - z) < 0.1;
          })
        );
      };
      let found: {
        place: PlaceInput;
        room: RoomSpec;
        x: number;
        z: number;
      } | null = null;
      for (const base of [CANNED_WORKSHOP, CANNED_HUB]) {
        for (let i = 0; i < 200 && found === null; i++) {
          const place = {
            ...base,
            domain: "station",
            permalink: `p${String(i)}`,
          };
          const room = built(place);
          const dark = darkened(room, "station");
          for (const b of blockersFor(dark)) {
            for (const [x, z] of [
              [b.x0 - 0.1, b.z0 - 0.1],
              [b.x0 - 0.1, (b.z0 + b.z1) / 2],
              [b.x0 - 0.1, b.z1 + 0.1],
              [b.x1 + 0.1, b.z0 - 0.1],
              [b.x1 + 0.1, (b.z0 + b.z1) / 2],
              [b.x1 + 0.1, b.z1 + 0.1],
              [(b.x0 + b.x1) / 2, b.z0 - 0.1],
              [(b.x0 + b.x1) / 2, b.z1 + 0.1],
            ] as const) {
              const free = [room, dark].every((r) => {
                const s = settleSpot(r, x, z);
                return s.x === x && s.z === z;
              });
              if (!free || inBlocker(room, [x, z]) || !stuckIn(dark, x, z))
                continue;
              const clear = freeSpot(room, blockersFor(room), x, z);
              if (clear?.x !== x || clear.z !== z) continue;
              found = { place, room, x, z };
              break;
            }
            if (found !== null) break;
          }
        }
      }
      if (found === null) throw new Error("no such corner");
      const { place, room, x, z } = found;
      const session = start({ load: liveLoad });
      session.showRoom(
        { ...room, spawn: { x: x / CELL - 0.5, y: z / CELL - 0.5, yaw: 0.7 } },
        { pitch: 0 },
        engramAt("station", place.permalink),
      );
      frames(2);
      session.changed(frameOf({ permalink: place.permalink, kind: "deleted" }));
      await run(1000);
      expect(inBlocker(shown(), [x, z])).toBe(true);
      expect(inBlocker(shown(), eyeAt())).toBe(false);
      expect(farthest()).toBeGreaterThan(1);
    });

    it("moves the player to the nearest free cell when their spot is blocked", async () => {
      const a = built(placeOf());
      // The first change whose re-dressing covers a spot of `a`'s free
      // floor with a blocker: a few new doors, or another type, whose room
      // has other furniture (no count of doors did at GAME_VERSION 5).
      const changed = [
        ...[1, 2, 3, 4].map((n) => redoored(n)),
        ...["decision", "runbook", "reference", "guide"].map((type) =>
          placeOf({ type }),
        ),
      ].find((p) => {
        // One whose free cell's centre has room for the player's whole
        // circle, so that they stand right there and are not pushed on.
        const b = built(p);
        const at = blockedInB(a, b);
        if (at === null) return false;
        const cell = settleSpot(b, at.x, at.z);
        return !inBlocker(b, [cell.x, cell.z]);
      });
      if (changed === undefined)
        throw new Error("no spot blocked in the new room only");
      const b = built(changed);
      expect(diffRooms(a, b)).toBe("shape");
      const spot = blockedInB(a, b);
      if (spot === null)
        throw new Error("no spot blocked in the new room only");
      const session = standAt(spot);
      answers.set("hall", engramOf(changed));
      session.changed(frameOf());
      await run(2000);
      expect(shown()).toEqual(b);
      const want = settleSpot(b, spot.x, spot.z);
      expect(want).not.toEqual(spot);
      // The first frame drawn in the new room stands at the spot; the
      // walk's own collision may nudge it afterwards.
      const swappedAt = rooms.at(-1)?.at ?? Infinity;
      const first = drawn.find((d) => d.at >= swappedAt);
      if (first === undefined) throw new Error("nothing drawn after the swap");
      expect(first.camera.eye[0]).toBeCloseTo(want.x, 6);
      expect(first.camera.eye[2]).toBeCloseTo(want.z, 6);
      expect(session.current).toEqual(ROOM_AT);
    });
  });

  it("closes a lift overlay opened during the dip when the room is swapped", async () => {
    // Mutation caught: the swap leaving the old room's stops open over the
    // new room, where a pick rides nowhere.
    const deckRoom = generateDeck(CANNED_DECK, 0);
    const lift = deckRoom.fixtures.find((f) => f.kind === "lift");
    if (lift?.kind !== "lift") throw new Error("no lift");
    const onLift = vi.fn();
    const session = start({ load: liveLoad, onLift });
    session.showRoom(
      { ...deckRoom, spawn: wallFacingSpawn(lift.slot) },
      undefined,
      {
        kind: "deck",
        domain: CANNED_DECK.domain,
        folder: CANNED_DECK.folder,
        section: 0,
      },
    );
    frames(1);
    session.changed({
      event: "domain",
      change: { domain: CANNED_DECK.domain, actor: null },
    });
    await run(COALESCE_MS + 2 * TICK_MS);
    const dip = notices.find((n) => n.text === RECONFIGURING);
    if (dip === undefined) throw new Error("no dip");
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    expect(onLift.mock.calls.at(-1)?.[0]).not.toBeNull();
    expect(now - dip.at).toBeLessThan(DIP_SWAP_MS);
    await run(DIP_SWAP_MS);
    expect(rooms.at(-1)?.at).toBeGreaterThanOrEqual(dip.at + DIP_SWAP_MS);
    expect(onLift).toHaveBeenLastCalledWith(null);
  });

  it("ignores frames that do not concern the room, and every frame inside the console room", async () => {
    // Mutation caught: `concerns` bypassed.
    const session = await standIn();
    asked = [];
    session.changed(frameOf({ domain: "far", permalink: "x", path: "x.md" }));
    await run(1000);
    expect(asked).toHaveLength(0);
    // The control: a frame of the room's own domain is read.
    session.changed(frameOf());
    await run(1000);
    expect(asked).toHaveLength(1);

    const inside = startWithConsole([row(HALL), row("ops")], liveLoad);
    standAtBox(inside);
    walkIn();
    frames(1);
    expect(isConsole(lastRoom())).toBe(true);
    asked = [];
    inside.changed(frameOf({ domain: HALL, permalink: "x", path: "x.md" }));
    inside.changed({ event: "domain", change: { domain: HALL, actor: null } });
    inside.changed({ event: "reset" });
    await run(1000);
    expect(asked).toHaveLength(0);
  });

  describe("the snow screen's line", () => {
    const SCREEN_ROOM = cannedDeckRoom(0);
    const DECK_AT: StationAddress = {
      kind: "deck",
      domain: CANNED_DECK.domain,
      folder: CANNED_DECK.folder,
      section: 0,
    };
    /** A change in the deck's own domain, or in `domain`. */
    const change = (domain = CANNED_DECK.domain) =>
      frameOf({ domain, permalink: "x", path: "x.md" });

    /**
     * On the canned deck, with or without its screen. No re-check ever
     * answers, so the room stays the one shown.
     */
    const standOnDeck = (room: RoomSpec = SCREEN_ROOM) => {
      const { cues, sink } = recordSound();
      const session = start({
        load: () => new Promise<LoadedStation>(() => undefined),
        sound: sink,
        onPause: () => undefined,
      });
      session.showRoom(room, undefined, DECK_AT);
      frames(1);
      const snows = () =>
        cues.filter((c) => c.kind === "prop" && c.sound === "snow");
      return { session, snows };
    };
    const line = () => renderer.draw.mock.calls.at(-1)?.[6].screen.line;

    it("comes with a change, with one sound from the set, and goes after its time", async () => {
      // Mutation caught: no line, a line that stays, or a sound from
      // anywhere but the set.
      const { session, snows } = standOnDeck();
      expect(line()).toBe(false);
      expect(snows()).toEqual([]);
      session.changed(change());
      frames(1);
      expect(line()).toBe(true);
      const set = SCREEN_ROOM.heroes.find((h) => h.kind === "snow-screen");
      const at = heroPoint(set!, true)!;
      const from = spawnPlayer(SCREEN_ROOM);
      expect(snows()).toEqual([
        { kind: "prop", sound: "snow", ...placeCue(from, at.x, at.z) },
      ]);
      await run(SNOW_LINE_S * 1000 - 200);
      expect(line()).toBe(true);
      await run(300);
      expect(line()).toBe(false);
      expect(snows()).toHaveLength(1);
    });

    it("stays longer for a second change, with no second sound", async () => {
      // Mutation caught: a cue for every frame of a burst, or the end left
      // where the first change set it.
      const { session, snows } = standOnDeck();
      session.changed(change());
      await run(1000);
      session.changed(change());
      expect(snows()).toHaveLength(1);
      await run(SNOW_LINE_S * 1000 - 200);
      expect(line()).toBe(true);
      await run(300);
      expect(line()).toBe(false);
    });

    it("does not come in a room with no screen", () => {
      const { session, snows } = standOnDeck({
        ...SCREEN_ROOM,
        heroes: SCREEN_ROOM.heroes.filter((h) => h.kind !== "snow-screen"),
      });
      session.changed(change());
      frames(1);
      expect(line()).toBe(false);
      expect(snows()).toEqual([]);
    });

    it("does not come for a change that does not concern the place", () => {
      // Mutation caught: the line set before `concerns` is asked.
      const { session, snows } = standOnDeck();
      session.changed(change("far"));
      frames(1);
      expect(line()).toBe(false);
      expect(snows()).toEqual([]);
    });

    it("does not come for a reset, which says nothing about a change", async () => {
      // Mutation caught: the line shown after every gap in the stream, or a
      // reset that keeps a standing line longer.
      const { session, snows } = standOnDeck();
      session.changed({ event: "reset" });
      frames(1);
      expect(line()).toBe(false);
      expect(snows()).toEqual([]);
      session.changed(change());
      await run(SNOW_LINE_S * 1000 - 1000);
      expect(line()).toBe(true);
      session.changed({ event: "reset" });
      await run(1200);
      expect(line()).toBe(false);
    });

    /** A change every 2 s for `seconds`, each step's line in order. */
    const busy = async (session: Session, seconds: number) => {
      const seen: boolean[] = [];
      for (let t = 0; t < seconds; t += 2) {
        session.changed(change());
        await run(2000);
        seen.push(line() === true);
      }
      return seen;
    };

    it("goes after its longest time, however many changes come", async () => {
      // Mutation caught: a busy domain that holds the line for good, or a
      // longest time counted from the last change instead of the start.
      const { session, snows } = standOnDeck();
      const seen = await busy(session, SNOW_LINE_MAX_S - 2);
      expect(seen).not.toContain(false);
      session.changed(change());
      await run(1800);
      expect(line()).toBe(true);
      await run(300);
      expect(line()).toBe(false);
      expect(snows()).toHaveLength(1);
    });

    it("leaves the snow alone for a while after every line", async () => {
      // Mutation caught: a rest after the longest line only, so that a change
      // every 7 s brings the line and its sound back each time.
      const { session, snows } = standOnDeck();
      session.changed(change());
      await run((SNOW_LINE_S + 1) * 1000);
      session.changed(change());
      frames(1);
      expect(line()).toBe(false);
      expect(snows()).toHaveLength(1);
      await run(SNOW_REST_S * 1000);
      expect(line()).toBe(false);
      session.changed(change());
      frames(1);
      expect(line()).toBe(true);
      expect(snows()).toHaveLength(2);
    });

    it("does not count a pause as part of the snow's rest", async () => {
      // Mutation caught: a rest counted on a clock that runs on under the
      // pause, for a change that comes under it or after it.
      const { session, snows } = standOnDeck();
      session.changed(change());
      await run((SNOW_LINE_S + 1) * 1000);
      session.pause();
      await run(SNOW_REST_S * 2000);
      session.changed(change());
      session.resume();
      frames(1);
      expect(line()).toBe(false);
      session.changed(change());
      frames(1);
      expect(line()).toBe(false);
      expect(snows()).toHaveLength(1);
      await run(SNOW_REST_S * 1000);
      session.changed(change());
      frames(1);
      expect(line()).toBe(true);
      expect(snows()).toHaveLength(2);
    });

    it("leaves the snow alone for a while after its longest time", async () => {
      // Mutation caught: the line and its sound back with the next change,
      // or a rest that every change in it starts anew.
      const { session, snows } = standOnDeck();
      await busy(session, SNOW_LINE_MAX_S);
      await run(200);
      expect(line()).toBe(false);
      const seen = await busy(session, SNOW_REST_S - 2);
      expect(seen).not.toContain(true);
      expect(snows()).toHaveLength(1);
      await run(2000);
      expect(line()).toBe(false);
      session.changed(change());
      frames(1);
      expect(line()).toBe(true);
      expect(snows()).toHaveLength(2);
    });

    it("is shown the same with reduced motion, on a screen that holds still", () => {
      // Mutation caught: the line dropped with the motion, or `still` lost
      // from the extras that carry it.
      stubReducedMotion({ on: true });
      try {
        const { session, snows } = standOnDeck();
        session.changed(change());
        frames(1);
        expect(line()).toBe(true);
        expect(renderer.draw.mock.calls.at(-1)?.[6].still).toBe(true);
        expect(snows()).toHaveLength(1);
      } finally {
        vi.unstubAllGlobals();
      }
    });

    it("is left behind with the room, and kept through a re-check of it", async () => {
      // Mutation caught: the line read in the next room, or dropped by the
      // re-check that the same change starts.
      const { session } = standOnDeck();
      session.changed(change());
      frames(1);
      expect(line()).toBe(true);
      session.showRoom(SCREEN_ROOM, undefined, DECK_AT);
      frames(1);
      expect(line()).toBe(false);

      facing.edit = (room) => ({ ...room, heroes: SCREEN_ROOM.heroes });
      const hall = await standIn();
      expect(line()).toBe(false);
      answers.set("hall", engramOf(redoored()));
      const before = rooms.length;
      hall.changed(frameOf());
      await run(COALESCE_MS + DIP_SWAP_MS + 200);
      expect(rooms.length).toBeGreaterThan(before);
      expect(line()).toBe(true);
    });

    it("keeps its rest through a re-check of the room", async () => {
      // Mutation caught: a rest forgotten, or a line brought back, by the
      // room built anew for the change that came in it.
      facing.edit = (room) => ({ ...room, heroes: SCREEN_ROOM.heroes });
      const { cues, sink } = recordSound();
      const hall = await standIn(placeOf(), { sound: sink });
      const snows = () =>
        cues.filter((c) => c.kind === "prop" && c.sound === "snow");
      hall.changed(frameOf());
      await run((SNOW_LINE_S + 1) * 1000);
      expect(line()).toBe(false);
      expect(snows()).toHaveLength(1);
      answers.set("hall", engramOf(redoored()));
      const before = rooms.length;
      hall.changed(frameOf());
      await run(COALESCE_MS + DIP_SWAP_MS + 200);
      expect(rooms.length).toBeGreaterThan(before);
      expect(line()).toBe(false);
      hall.changed(frameOf());
      frames(1);
      expect(line()).toBe(false);
      expect(snows()).toHaveLength(1);
      await run(SNOW_REST_S * 1000);
      hall.changed(frameOf());
      frames(1);
      expect(line()).toBe(true);
      expect(snows()).toHaveLength(2);
    });

    it("comes at once in the next place, whatever rest the last one had", async () => {
      // Mutation caught: a rest that goes along to a set that read nothing.
      const { session, snows } = standOnDeck();
      session.changed(change());
      await run((SNOW_LINE_S + 1) * 1000);
      session.changed(change());
      frames(1);
      expect(line()).toBe(false);
      const next = { ...DECK_AT, domain: "annex" };
      session.showRoom(SCREEN_ROOM, undefined, next);
      frames(1);
      expect(line()).toBe(false);
      session.changed(change(next.domain));
      frames(1);
      expect(line()).toBe(true);
      expect(snows()).toHaveLength(2);
    });

    it("stands still through a pause and reads the rest of its time after it", async () => {
      // Mutation caught: a line whose end runs on under the pause, or one
      // that begins anew, with its sound, when the pause ends.
      const { session, snows } = standOnDeck();
      session.changed(change());
      await run(2000);
      session.pause();
      await run(SNOW_LINE_S * 2000);
      session.resume();
      frames(1);
      expect(line()).toBe(true);
      await run((SNOW_LINE_S - 2) * 1000 - 300);
      expect(line()).toBe(true);
      await run(500);
      expect(line()).toBe(false);
      expect(snows()).toHaveLength(1);
    });

    it("waits out a pause in silence and is read after it", async () => {
      // Mutation caught: a sound under the pause, or an end counted on a
      // clock that runs on under it.
      const { session, snows } = standOnDeck();
      session.pause();
      await run(20_000);
      session.changed(change());
      await run(20_000);
      expect(snows()).toEqual([]);
      session.resume();
      frames(1);
      expect(line()).toBe(true);
      await run(SNOW_LINE_S * 1000 - 200);
      expect(line()).toBe(true);
      await run(300);
      expect(line()).toBe(false);
    });
  });

  describe("the cup of water", () => {
    const SEED = 7;
    /** When the thud `n` falls, in seconds in the room. */
    const thudTime = (n: number, seed = SEED) => {
      let t = 0;
      while ((lastThud(t, seed)?.index ?? -1) < n) t += 0.005;
      return t;
    };
    const hall = heroHallRoom();
    const cup: Curio = {
      ...hall.curios.find((c) => c.kind === "water-cup")!,
      seed: SEED,
    };
    /** The hero hall bare but for its cup, or with none. */
    const cupRoom = (curios: Curio[] = [cup]): RoomSpec => ({
      ...hall,
      heroes: [],
      props: [],
      curios,
    });
    const thudsOf = (cues: readonly Cue[]) =>
      cues.filter((c) => c.kind === "prop" && c.sound === "thud");
    const stand = (room = cupRoom()) => {
      const { cues, sink } = recordSound();
      const session = start({
        client: null,
        load: () => new Promise<LoadedStation>(() => undefined),
        sound: sink,
        onPause: () => undefined,
      });
      session.showRoom(room, undefined, HALL_ADDRESS);
      const from = now;
      /** Runs the frames up to `t` seconds after the room was shown. */
      const until = (t: number) => {
        while (now - from < t * 1000) frames(1);
      };
      return { session, thuds: () => thudsOf(cues), until };
    };
    const pose = () => bladeOf(0);
    const extras = () => renderer.draw.mock.calls.at(-1)![6];

    it("sounds once for each thud, from its place, with its rings", () => {
      // Mutation caught: a cue a frame, a thud with no rings or rings with
      // no thud, or a sound from anywhere but the cup.
      const { thuds, until } = stand();
      const first = thudTime(0);
      until(first - 0.1);
      expect(thuds()).toEqual([]);
      expect(pose()).toBeUndefined();
      until(first + 0.1);
      const from = spawnPlayer(cupRoom());
      expect(thuds()).toEqual([
        {
          kind: "prop",
          sound: "thud",
          ...placeCue(from, cup.x * CELL, cup.y * CELL),
        },
      ]);
      expect(pose()?.offset[1]).toBeGreaterThan(0.003);
      until(first + RING_S + 0.1);
      expect(pose()).toBeUndefined();
      expect(thuds()).toHaveLength(1);
      until(thudTime(3) + 0.1);
      expect(thuds()).toHaveLength(4);
      expect(pose()).toBeDefined();
    });

    it("is silent in a room with no cup", () => {
      const { thuds, until } = stand(cupRoom([]));
      until(thudTime(2));
      expect(thuds()).toEqual([]);
      expect(extras().poses.size).toBe(0);
    });

    it("is silent and flat with reduced motion, also for a thud it was switched off in", () => {
      // Mutation caught: the sound left on without its rings, or a thud
      // kept for when the setting goes.
      const motion = { on: true };
      stubReducedMotion(motion);
      try {
        const { thuds, until } = stand();
        until(thudTime(0) + 0.1);
        expect(thuds()).toEqual([]);
        expect(pose()).toBeUndefined();
        motion.on = false;
        until(thudTime(0) + 0.3);
        expect(thuds()).toEqual([]);
        expect(pose()).toBeUndefined();
        until(thudTime(1) + 0.1);
        expect(thuds()).toHaveLength(1);
        expect(pose()).toBeDefined();
      } finally {
        vi.unstubAllGlobals();
      }
    });

    it("waits out a pause and goes on where it was", () => {
      // Mutation caught: a clock that runs on under the pause, so that the
      // thuds of that time come at its end.
      const { session, thuds, until } = stand();
      until(thudTime(0) - 0.5);
      session.pause();
      frames(35 * 120);
      expect(thuds()).toEqual([]);
      session.resume();
      frames(1);
      expect(thuds()).toEqual([]);
      frames(10);
      expect(thuds()).toEqual([]);
      frames(10);
      expect(thuds()).toHaveLength(1);
    });

    it("sounds once, with its rings, in a slow frame", () => {
      // Mutation caught: a limit for a tab that slept that also drops the
      // thud of a frame that only took long.
      for (const ms of [100, 200, 240]) {
        const { thuds, until } = stand();
        until(thudTime(0) - 0.06);
        expect(thuds()).toEqual([]);
        now += ms - 1000 / 35;
        frames(1);
        expect(thuds(), `${String(ms)} ms`).toHaveLength(1);
        expect(pose()).toBeDefined();
        frames(3);
        expect(thuds()).toHaveLength(1);
      }
    });

    it("starts its time with a room that lands under a pause, at the pause's end", async () => {
      // Mutation caught: a start read from the clock before the pause is cut
      // out of it, which has the first thud late by the pause.
      const { cues, sink } = recordSound();
      facing.edit = (room) => ({ ...room, curios: [cup] });
      const landing = deferred<LoadedStation>();
      const session = start({
        client: null,
        load: () => landing.promise,
        sound: sink,
        onPause: () => undefined,
      });
      session.go(ROOM_AT);
      session.pause();
      now += 60 * 1000;
      landing.resolve(engramOf(placeOf()));
      await micro();
      expect(session.current).toEqual(ROOM_AT);
      now += 30 * 1000;
      session.resume();
      const from = now;
      while (now - from < (thudTime(0) - 0.1) * 1000) frames(1);
      expect(thudsOf(cues)).toEqual([]);
      frames(7);
      expect(thudsOf(cues)).toHaveLength(1);
    });

    it("drops the thuds of a tab that slept, their rings too", () => {
      // Mutation caught: a stored thud, or several, as the tab wakes.
      const { thuds, until } = stand();
      const second = thudTime(1);
      until(thudTime(0) - 0.5);
      now += (second - thudTime(0) + 0.5) * 1000 + 100;
      frames(1);
      // It wakes just after the second thud, in the time of its rings.
      expect(thuds()).toEqual([]);
      expect(pose()).toBeUndefined();
      until(thudTime(2) + 0.1);
      expect(thuds()).toHaveLength(1);
      expect(pose()).toBeDefined();
      now += 3600 * 1000;
      frames(1);
      expect(thuds()).toHaveLength(1);
    });

    it("starts its time over in a new place", () => {
      // Mutation caught: a room clock that is the station's.
      const { session, thuds, until } = stand();
      until(thudTime(0) + 0.1);
      expect(thuds()).toHaveLength(1);
      session.showRoom(cupRoom(), undefined, HALL_ADDRESS);
      frames(1);
      expect(pose()).toBeUndefined();
      const quiet = now + (thudTime(0) - 0.2) * 1000;
      while (now < quiet) frames(1);
      expect(thuds()).toHaveLength(1);
      frames(12);
      expect(thuds()).toHaveLength(2);
    });

    it("keeps its time through a re-check of the same place", async () => {
      // Mutation caught: a re-check that starts the time over, or one that
      // sounds a thud again.
      const { cues, sink } = recordSound();
      facing.edit = (room) => ({ ...room, curios: [cup] });
      const hall = await standIn(undefined, { client: null, sound: sink });
      const entered = now;
      const until = async (t: number) => run(t * 1000 - (now - entered));
      await until(4);
      answers.set("hall", engramOf(redoored()));
      const before = rooms.length;
      hall.changed(frameOf());
      await until(thudTime(0) - 0.4);
      expect(rooms.length).toBeGreaterThan(before);
      expect(thudsOf(cues)).toEqual([]);
      await until(thudTime(0) + 0.2);
      expect(thudsOf(cues)).toHaveLength(1);
      answers.set("hall", engramOf(redoored(2)));
      hall.changed(frameOf());
      await until(thudTime(1) - 0.3);
      expect(thudsOf(cues)).toHaveLength(1);
    });

    it("is not heard in the console room", async () => {
      // Mutation caught: the thuds of the room left behind heard inside.
      const { cues, sink } = recordSound();
      const inside = start({
        load: liveLoad,
        consoleRoom: {
          domains: () => Promise.resolve([row(HALL), row("ops")]),
        },
        sound: sink,
      });
      standAtBox(inside, { ...heroHallRoom(), curios: [cup] });
      walkIn();
      frames(1);
      expect(isConsole(lastRoom())).toBe(true);
      const heard = thudsOf(cues).length;
      await run(thudTime(2) * 1000);
      expect(isConsole(lastRoom())).toBe(true);
      expect(thudsOf(cues)).toHaveLength(heard);
      expect(heard).toBe(0);
    });
  });

  it("re-reads the airlock as it was entered, so a frame changes nothing there", async () => {
    // Mutation caught: the re-check built with no arrival (the stop the
    // player came from loses its mark: a shape change on every frame).
    // The precondition: the stop the player came from is marked, so a
    // build with no arrival differs from the room entered.
    const airlock: Extract<LoadedStation, { kind: "airlock" }> = {
      kind: "airlock",
      input: { domains: CANNED_DOMAINS, here: null },
    };
    const from: StationAddress = { kind: "bridge", domain: "orbit" };
    expect(
      diffRooms(
        roomFor(airlock, { from }, null).room,
        roomFor(airlock, null, null).room,
      ),
    ).not.toBe("same");
    const session = start({ load: liveLoad });
    session.go(from);
    await micro();
    frames(1);
    session.go({ kind: "airlock" }, { via: "lift", from: session.current! });
    await micro();
    frames(1);
    expect(session.current).toEqual({ kind: "airlock" });
    const count = rooms.length;
    notices = [];
    session.changed({
      event: "domain",
      change: { domain: "ops", actor: null },
    });
    await run(2000);
    expect(rooms.length).toBe(count);
    expect(notices.some((n) => n.text === RECONFIGURING)).toBe(false);
  });

  describe("the escape hatch across a re-check", () => {
    /** Stands in the hall with a hatch in every room built, its lid open. */
    async function openLid(extra: Parameters<typeof start>[0] = {}) {
      facing.edit = (r) => {
        // The dark room: `roomFor` built it without one, and it stays so.
        if (r.title === NOT_FOUND) return r;
        const bare = { ...r, props: [], curios: [], heroes: [], decals: [] };
        const slot = dressingSites(bare).runs.flat().find(escapeFits(bare));
        if (slot === undefined) throw new Error("no edge for a hatch");
        return atHatch({
          ...bare,
          escape: {
            slot,
            variant: 0,
            outside: OUTSIDE_IDS.indexOf("crawl"),
            seed: 1,
          },
        });
      };
      const session = await standIn(undefined, { client: null, ...extra });
      frames(2);
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
      tapSpace();
      frames(60);
      expect(lidOpen()).toBe(1);
      return session;
    }

    it("stays open through a text change", async () => {
      // Mutation caught: the lid falling shut each time somebody saves.
      const session = await openLid();
      const count = rooms.length;
      answers.set("hall", engramOf(retexted()));
      session.changed(frameOf());
      await run(2000);
      expect(rooms.length).toBeGreaterThan(count);
      expect(shown().escape).toBeDefined();
      expect(lidOpen()).toBe(1);
      // The words behind it stay too: the last call set them.
      expect(renderer.setOutside.mock.calls.at(-1)?.[0]).toEqual(["STATION"]);
    });

    it("is shut after a reshape", async () => {
      // Mutation caught: an open lid on a hatch that hangs somewhere else.
      const session = await openLid();
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(2000);
      expect(shown().escape).toBeDefined();
      expect(lidOpen() ?? 0).toBe(0);
    });

    /** Every klaxon cue sent from now on. */
    const klaxons = async (
      act: () => void,
      frame: Partial<EngramChange> = {},
    ) => {
      const { cues, sink } = recordSound();
      const session = await openLid({ sound: sink });
      cues.length = 0;
      act();
      session.changed(frameOf(frame));
      await run(2000);
      return cues.filter((c) => c.kind === "klaxon" || c.kind === "escape");
    };

    it("sounds on through a text change", async () => {
      // Mutation caught: the klaxon stopped by the `room` cue's company.
      expect(
        await klaxons(() => answers.set("hall", engramOf(retexted()))),
      ).toEqual([]);
    });

    it("is silenced once by a reshape", async () => {
      expect(
        await klaxons(() => answers.set("hall", engramOf(redoored()))),
      ).toEqual([{ kind: "klaxon", on: false }]);
    });

    it("is silenced once when the room goes dark", async () => {
      expect(
        await klaxons(() => answers.delete("hall"), { kind: "deleted" }),
      ).toEqual([{ kind: "klaxon", on: false }]);
    });

    it("is gone with its lid when the room goes dark", async () => {
      // Mutation caught: the lid's fraction kept for a room without one.
      const session = await openLid();
      answers.delete("hall");
      session.changed(frameOf({ kind: "deleted" }));
      await run(2000);
      expect(hud.notice).toHaveBeenLastCalledWith(NOT_FOUND);
      expect(shown().escape).toBeUndefined();
      expect(lidOpen()).toBeUndefined();
      expect(hud.prompt.mock.calls.at(-1)?.[0]).not.toBe("SPACE CLOSE");
    });
  });

  describe("the gravity console across a reshape", () => {
    /** The room with a console 1.2 m ahead of its spawn. */
    const withConsole = (r: RoomSpec): RoomSpec => {
      const x = (r.spawn.x + 0.5) * CELL - Math.sin(r.spawn.yaw) * 1.2;
      const z = (r.spawn.y + 0.5) * CELL - Math.cos(r.spawn.yaw) * 1.2;
      return {
        ...r,
        props: [
          ...r.props,
          {
            kind: "gravity-console",
            variant: 0,
            anchor: "floor",
            x: x / CELL,
            y: z / CELL,
            turn: 0,
            seed: 1,
          },
        ],
      };
    };
    const lampGain = () => gravityGain(GRAVITY_GROUP.red);
    /** How many distinct lamp gains the next 60 frames show. */
    const lampLevels = () => {
      const seen = new Set<number | undefined>();
      for (let i = 0; i < 60; i++) {
        frames(1);
        seen.add(lampGain());
      }
      return seen;
    };

    /** Heavy on in a room with a console, then one reshape; `keepConsole` says if the new room has it. */
    async function reshaped(keepConsole: boolean) {
      let builds = 0;
      facing.edit = (r) => (++builds === 1 || keepConsole ? withConsole(r) : r);
      const session = await standIn();
      frames(2);
      key("keydown", "Space");
      frames(1);
      key("keyup", "Space");
      expect(hud.notice).toHaveBeenLastCalledWith("GRAVITY 300G");
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(2000);
      expect(shown().props.some((p) => p.kind === "gravity-console")).toBe(
        keepConsole,
      );
      return session;
    }

    it("makes the player light at once, with no notice, when the reshape drops the console", async () => {
      // Mutation caught: heavy kept across a same-room reshape that removed
      // the console, so nothing could ever switch it off.
      await reshaped(false);
      expect(notices.map((n) => n.text)).not.toContain("GRAVITY 1G");
      expect(readout()).toBe("1G");
      expect(lampLevels().size).toBeGreaterThan(1);
    });

    /**
     * A heavy walker's session, with a console in the first room only, and
     * no poster there: the dark room needs a free wall for its hatch, or it
     * is not dressed again and keeps the console.
     */
    async function heavyWalker() {
      let builds = 0;
      facing.edit = (r) =>
        ++builds === 1
          ? withConsole({
              ...r,
              fixtures: r.fixtures.filter((f) => f.kind !== "poster"),
            })
          : r;
      const session = await standIn();
      frames(2);
      tapSpace();
      key("keydown", "KeyA");
      frames(3);
      expect(eyeCall.weight).toBe(1);
      expect(eyeHeight()).toBe(EYE_HEIGHT + headBob(eyeCall.player!, true));
      return session;
    }

    it.each([
      ["a reshape", () => engramOf(redoored())],
      ["the dark room", (): LoadedStation => ({ kind: "missing" })],
    ])(
      "gives a heavy walker the plain bob at once when %s takes the console away",
      async (_what, answer) => {
        // Mutation caught: the heavy bob faded out over half a second, as
        // around a ride, for a walker who never rode.
        const session = await heavyWalker();
        answers.set("hall", answer());
        session.changed(frameOf());
        const count = rooms.length;
        for (let i = 0; i < 100 && rooms.length === count; i++) await run(30);
        expect(rooms).toHaveLength(count + 1);
        expect(
          rooms.at(-1)?.room.props.some((p) => p.kind === "gravity-console"),
        ).toBe(false);
        frames(2);
        expect(eyeCall.weight).toBe(0);
        expect(eyeHeight()).toBe(EYE_HEIGHT + headBob(eyeCall.player!));
        key("keyup", "KeyA");
      },
    );

    it("keeps the player heavy through a reshape that keeps the console", async () => {
      // Mutation caught: heavy cleared on every reshape.
      await reshaped(true);
      const seen = lampLevels();
      expect([...seen]).toEqual([1]);
      expect(readout()).toBe("300G");
      expect(notices.map((n) => n.text)).not.toContain("GRAVITY 1G");
    });
  });

  describe("the cloud and the swords across a re-check", () => {
    /** What the rooms after the first have of the cloud, the board and the sword. */
    type Later = "cloud" | "cloud first" | "no cloud";

    /**
     * In `station/hall` with a cloud 1.8 m ahead, a board behind the player
     * when `ride`, and the cloud sent off; `later` says what of the cloud
     * the rooms built after the first have.
     */
    async function cloudless(later: Later, ride = false) {
      const { cues, sink } = recordSound();
      let mine: Hero[] | undefined;
      facing.edit = (r) => {
        const others = r.heroes.filter(
          (h) => h.kind !== "hoverboard" && h.kind !== "flying-cloud",
        );
        if (mine === undefined) {
          const first = withCloud({ ...r, heroes: [] });
          mine = ride ? withBoard(first, -1.2).heroes : first.heroes;
          return { ...r, heroes: [...others, ...mine] };
        }
        if (later === "no cloud")
          return {
            ...r,
            heroes: [
              ...others,
              ...mine.filter((h) => h.kind !== "flying-cloud"),
            ],
          };
        const heroes =
          later === "cloud first"
            ? [...mine].reverse().concat(others)
            : [...others, ...mine];
        return { ...r, heroes };
      };
      const session = await standIn(placeOf(), { sound: sink });
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE SEND OFF");
      tapSpace();
      if (ride) {
        turnRound();
        expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RIDE");
        tapSpace();
      }
      return { session, cues };
    }

    const goneAfterRoom = () =>
      (renderer.setGone.mock.invocationCallOrder.at(-1) ?? 0) >
      (renderer.setRoom.mock.invocationCallOrder.at(-1) ?? 0);

    it.each(["cloud", "cloud first"] as const)(
      "keeps a cloud away through a reshape (%s)",
      async (later) => {
        // Mutations caught: the cloud back at its place after a reshape, its
        // shadow painted again, another hero hidden in its stead.
        const { session, cues } = await cloudless(later);
        await run(FLIGHT_S * 1000 + 200);
        const count = rooms.length;
        answers.set("hall", engramOf(redoored()));
        session.changed(frameOf());
        await run(3000);
        expect(rooms.length).toBe(count + 1);
        expect(lastGone()).toEqual([cloudOf(shown())]);
        expect(goneAfterRoom()).toBe(true);
        expect(poseOf(cloudOf(shown()))).toBeNull();
        expect(renderer.draw.mock.calls.at(-1)?.[6].poses.size).toBe(1);
        expect(hud.prompt).not.toHaveBeenLastCalledWith("SPACE SEND OFF");
        expect(propSounds(cues)).toEqual(["cloud"]);
        // Its place is free floor: the player walks through it.
        const from = eyeAt();
        key("keydown", "KeyW");
        await run(20 * TICK_MS);
        key("keyup", "KeyW");
        expect(
          Math.hypot(eyeAt()[0] - from[0], eyeAt()[1] - from[1]),
        ).toBeGreaterThan(1.2);
      },
    );

    it("leaves a player who stands where the cloud was in their place", async () => {
      // Mutation caught: the free spot of a reshape looked for among the
      // cloud's box, which pushes the player aside.
      const { session } = await cloudless("cloud");
      key("keydown", "KeyW");
      for (let i = 0; i < 60 && !inBlocker(shown(), eyeAt()); i++) frames(1);
      frames(2);
      key("keyup", "KeyW");
      frames(30);
      const [x, z] = eyeAt();
      expect(inBlocker(shown(), [x, z])).toBe(true);
      const count = rooms.length;
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(3000);
      expect(rooms.length).toBe(count + 1);
      expect(eyeAt()[0]).toBeCloseTo(x, 3);
      expect(eyeAt()[1]).toBeCloseTo(z, 3);
    });

    it("lets a cloud in flight fly on through a reshape", async () => {
      const { session } = await cloudless("cloud");
      answers.set("hall", engramOf(redoored()));
      const count = rooms.length;
      session.changed(frameOf());
      for (let i = 0; i < 100 && rooms.length === count; i++) await run(30);
      await run(2 * TICK_MS);
      expect(rooms.length).toBe(count + 1);
      expect(lastGone()).toEqual([cloudOf(shown())]);
      expect(poseOf(cloudOf(shown()))?.offset[1]).toBeGreaterThan(0.1);
      await run(FLIGHT_S * 1000);
      expect(poseOf(cloudOf(shown()))).toBeNull();
    });

    it.each(["cloud", "cloud first"] as const)(
      "keeps the ride and the cloud apart through a reshape (%s)",
      async (later) => {
        const { session, cues } = await cloudless(later, true);
        const from = lastGone();
        expect(from).toHaveLength(2);
        answers.set("hall", engramOf(redoored()));
        session.changed(frameOf());
        await run(8000);
        const [board, cloud] = [boardOf(shown()), cloudOf(shown())];
        expect(lastGone().sort()).toEqual([board, cloud].sort());
        expect(goneAfterRoom()).toBe(true);
        expect(poseOf(board)).toBeNull();
        expect(poseOf(cloud)).toBeNull();
        expect(hovers(cues)).toEqual([true]);
        // Off the board, where nothing else is on offer: the cloud stays
        // away.
        const offers = () => hud.prompt.mock.calls.at(-1)?.[0] != null;
        key("keydown", "ArrowLeft");
        for (let i = 0; i < 75 && offers(); i++) frames(1);
        key("keyup", "ArrowLeft");
        expect(offers()).toBe(false);
        tapSpace();
        expect(hovers(cues)).toEqual([true, false]);
        expect(lastGone()).toEqual([cloud]);
        expect(poseOf(board)).toBeUndefined();
        expect(poseOf(cloud)).toBeNull();
      },
    );

    it("flashes the big gun at half the strength once the room has gone dark", async () => {
      // Mutation caught: only the room's condition asked, which stays as it
      // was when the room goes dark in place.
      facing.edit = (r) => withGun({ ...r, heroes: [] });
      const session = await standIn(placeOf());
      const peak = async () => {
        await run(FLASH_PAUSE_S * 1000 + 100);
        expect(hud.prompt).toHaveBeenLastCalledWith("SPACE FIRE");
        const from = renderer.draw.mock.calls.length;
        tapSpace();
        await run(1000);
        const shown = renderer.draw.mock.calls.slice(from);
        return Math.max(...shown.map((c) => c[6].flash));
      };
      expect(await peak()).toBeGreaterThan(0.3);
      answers.set("hall", { kind: "missing" });
      session.changed(frameOf());
      await run(2000);
      const dark = await peak();
      expect(dark).toBeGreaterThan(0.15);
      expect(dark).toBeLessThanOrEqual(FLASH_PEAK_DARK);
    });

    it("forgets the cloud when the reshape has none", async () => {
      // Mutation caught: whatever stands at the cloud's index hidden.
      const { session } = await cloudless("no cloud");
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(3000);
      expect(cloudOf(shown())).toBe(-1);
      expect(renderer.draw.mock.calls.at(-1)?.[6].poses.size).toBe(0);
      const said = renderer.setGone.mock.invocationCallOrder.at(-1) ?? 0;
      const built = renderer.setRoom.mock.invocationCallOrder.at(-1) ?? 0;
      expect(said).toBeGreaterThan(0);
      expect(said).toBeLessThan(built);
    });

    it.each([
      ["a text change", (): LoadedStation => engramOf(retexted())],
      ["the dark room", (): LoadedStation => ({ kind: "missing" })],
    ])("keeps a cloud away through %s", async (_what, answer) => {
      const { session } = await cloudless("cloud");
      const count = rooms.length;
      answers.set("hall", answer());
      session.changed(frameOf());
      await run(3000);
      expect(rooms.length).toBe(count + 1);
      expect(lastGone()).toEqual([cloudOf(shown())]);
      expect(goneAfterRoom()).toBe(true);
      expect(poseOf(cloudOf(shown()))).toBeDefined();
    });

    /** In `station/hall` with the gun's bench 1.6 m ahead, just fired. */
    async function fired(extra: Parameters<typeof start>[0] = {}) {
      const { cues, sink } = recordSound();
      let gun: Hero | undefined;
      facing.edit = (r) => {
        gun ??= {
          kind: "gun-bench",
          variant: 0,
          x: r.spawn.x + 0.5 - (Math.sin(r.spawn.yaw) * 1.6) / CELL,
          y: r.spawn.y + 0.5 - (Math.cos(r.spawn.yaw) * 1.6) / CELL,
          turn: 0,
          seed: 1,
        };
        return { ...r, curios: [], heroes: [gun] };
      };
      const session = await standIn(placeOf(), { sound: sink, ...extra });
      await run(FLASH_PAUSE_S * 1000 + 100);
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE FIRE");
      tapSpace();
      expect(propSounds(cues)).toEqual(["gun"]);
      return { session, cues };
    }

    /** Still paused 1.5 s on, and on offer again once the pause is over. */
    async function stillPaused(cues: readonly Cue[]) {
      await run(500);
      expect(hud.prompt).not.toHaveBeenLastCalledWith("SPACE FIRE");
      tapSpace();
      expect(propSounds(cues)).toEqual(["gun"]);
      await run(FLASH_PAUSE_S * 1000);
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE FIRE");
    }

    it.each([
      ["a reshape", redoored],
      ["a text change", retexted],
    ])("keeps the gun's pause through %s", async (_what, changed) => {
      // Mutation caught: a room entered again that forgets the shot.
      const { session, cues } = await fired();
      const count = rooms.length;
      answers.set("hall", engramOf(changed()));
      session.changed(frameOf());
      await run(1000);
      expect(rooms.length).toBe(count + 1);
      await stillPaused(cues);
    });

    it("keeps the gun's pause through a restored GPU", async () => {
      const canvas = document.createElement("canvas");
      const factory = vi.fn<RendererFactory>(() => ({
        renderer,
        color: "rgba8",
      }));
      const { cues } = await fired({ canvas, factory });
      canvas.dispatchEvent(new Event("webglcontextlost", { cancelable: true }));
      canvas.dispatchEvent(new Event("webglcontextrestored"));
      expect(factory).toHaveBeenCalledTimes(2);
      await run(1000);
      await stillPaused(cues);
    });

    /** In `station/hall` with a sword 1.2 m ahead, its blade drawn in. */
    async function bladeless() {
      let sword: Curio | undefined;
      facing.edit = (r) => {
        const lit = galleryRoom().curios.find(
          (c) => c.kind === "light-sword" && c.variant > 0,
        )!;
        sword ??= {
          ...lit,
          x: r.spawn.x + 0.5 - (Math.sin(r.spawn.yaw) * 1.2) / CELL,
          y: r.spawn.y + 0.5 - (Math.cos(r.spawn.yaw) * 1.2) / CELL,
          h: 0.8,
        };
        return { ...r, curios: [sword] };
      };
      const session = await standIn();
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RETRACT");
      tapSpace();
      frames(20);
      expect(bladeOf(0)?.stretch).toBe(0);
      return session;
    }

    it("keeps a blade in through a text change", async () => {
      const session = await bladeless();
      answers.set("hall", engramOf(retexted()));
      session.changed(frameOf());
      await run(1000);
      expect(bladeOf(0)?.stretch).toBe(0);
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE EXTEND");
    });

    it("keeps a can open through a text change and forgets it with a reshape that takes it away", async () => {
      // Mutation caught: the can shut by a re-check, or its pose left on
      // whatever curio takes its place in the list.
      let there = true;
      facing.edit = (r) => {
        const can: Curio = {
          ...heroHallRoom().curios.find((c) => c.kind === "foam-can")!,
          x: r.spawn.x + 0.5 - (Math.sin(r.spawn.yaw) * 1.2) / CELL,
          y: r.spawn.y + 0.5 - (Math.cos(r.spawn.yaw) * 1.2) / CELL,
          h: 0.8,
        };
        return { ...r, curios: there ? [can] : [] };
      };
      const { cues, sink } = recordSound();
      const goneCues = () => cues.filter((c) => c.kind === "can-gone").length;
      const session = await standIn(placeOf(), { sound: sink });
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
      tapSpace();
      frames(40);
      answers.set("hall", engramOf(retexted()));
      session.changed(frameOf());
      await run(1000);
      expect(bladeOf(0)?.offset[1]).toBeCloseTo(0.07, 9);
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE CLOSE");
      expect(goneCues()).toBe(0);
      there = false;
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(3000);
      expect(bladeOf(0)).toBeUndefined();
      expect(renderer.draw.mock.calls.at(-1)?.[6].poses.has(insideKey(0))).toBe(
        false,
      );
      expect(goneCues()).toBe(1);
    });

    it("follows an open can to its new place in the dark room's list", async () => {
      // Mutation caught: the switch kept by index, so the can that stands
      // first in the new list opens and the player's own is shut.
      const can = (r: RoomSpec, ahead: number): Curio => ({
        ...heroHallRoom().curios.find((c) => c.kind === "foam-can")!,
        x: r.spawn.x + 0.5 - (Math.sin(r.spawn.yaw) * ahead) / CELL,
        y: r.spawn.y + 0.5 - (Math.cos(r.spawn.yaw) * ahead) / CELL,
        h: 0.8,
      });
      let own: Curio | undefined;
      let other: Curio | undefined;
      facing.edit = (r) => {
        own ??= can(r, 1.2);
        other ??= can(r, -3);
        return { ...r, curios: [own, other] };
      };
      facing.dark = (r) => ({ ...r, curios: [other!, own!] });
      const session = await standIn();
      tapSpace();
      frames(40);
      expect(bladeOf(0)?.offset[1]).toBeCloseTo(0.07, 9);
      const count = rooms.length;
      answers.set("hall", { kind: "missing" });
      session.changed(frameOf());
      await run(3000);
      expect(rooms.length).toBe(count + 1);
      expect(bladeOf(0)).toBeUndefined();
      expect(bladeOf(1)?.offset[1]).toBeCloseTo(0.07, 9);
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE CLOSE");
    });

    it("puts the blades out again with a reshape", async () => {
      const session = await bladeless();
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(3000);
      expect(bladeOf(0)).toBeUndefined();
    });
  });

  describe("the hoverboard across a re-check", () => {
    /**
     * On the board in `station/hall`, the board standing `ahead` metres
     * from the spawn; the rooms built after the first have it in the very
     * same place when `keep`, else none.
     */
    async function riding(keep: boolean, ahead = 1.2) {
      const { cues, sink } = recordSound();
      let board: Hero | undefined;
      facing.edit = (r) => {
        if (board === undefined) {
          const first = withBoard(r, ahead);
          board = first.heroes.at(-1);
          return first;
        }
        const others = r.heroes.filter((h) => h.kind !== "hoverboard");
        return { ...r, heroes: keep ? [...others, board] : others };
      };
      const session = await standIn(placeOf(), { sound: sink });
      tapSpace();
      frames(30);
      expect(hovers(cues)).toEqual([true]);
      expect(eyeHeight()).toBeGreaterThan(1.9);
      if (ahead === ON_BOARD) {
        glideOver();
        expect(inBlocker(shown(), eyeAt())).toBe(true);
      }
      return { session, cues };
    }

    /** How far the rider is from `spot`, in metres. */
    const movedFrom = (spot: readonly [number, number]) =>
      Math.hypot(eyeAt()[0] - spot[0], eyeAt()[1] - spot[1]);

    /** The order in which the renderer was handed its last room and its last gone set. */
    const goneAfterRoom = () =>
      (renderer.setGone.mock.invocationCallOrder.at(-1) ?? 0) >
      (renderer.setRoom.mock.invocationCallOrder.at(-1) ?? 0);

    /** What a ride that goes on looks like, one tick later. */
    const expectRiding = (cues: readonly Cue[]) => {
      frames(1);
      expect(hovers(cues)).toEqual([true]);
      expect(poseOf(boardOf(shown()))).toBeNull();
      expect(lastGone()).toEqual([boardOf(shown())]);
      // `setRoom` paints every shadow again: the set must come after it.
      expect(goneAfterRoom()).toBe(true);
      expect(eyeHeight()).toBeGreaterThan(1.9);
    };

    it("keeps the ride through a text change", async () => {
      // Mutation caught: the ride ended by every entry, or the board's
      // shadow back on the floor after the room was built again.
      const { session, cues } = await riding(true, ON_BOARD);
      const spot = eyeAt();
      const count = rooms.length;
      answers.set("hall", engramOf(retexted()));
      session.changed(frameOf());
      await run(1000);
      expect(rooms).toHaveLength(count + 1);
      expectRiding(cues);
      expect(movedFrom(spot)).toBeLessThan(0.01);
    });

    it("keeps the ride when the room goes dark, over the board's own place", async () => {
      // Mutation caught: the dark room's floor looked at with the board in
      // its place, which moves the player who floats there.
      const { session, cues } = await riding(true, ON_BOARD);
      const spot = eyeAt();
      answers.set("hall", { kind: "missing" });
      session.changed(frameOf());
      await run(2000);
      expect(notices.map((n) => n.text)).toContain(NOT_FOUND);
      expectRiding(cues);
      expect(movedFrom(spot)).toBeLessThan(0.01);
    });

    it("keeps the ride through a reshape with a board, at the same height", async () => {
      // Mutation caught: the ride ended and begun again (two swells), the
      // eye back on the floor for half a second, the player put off the
      // board's own place.
      const { session, cues } = await riding(true, ON_BOARD);
      const spot = eyeAt();
      const count = rooms.length;
      const from = drawn.length;
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(2000);
      expect(rooms).toHaveLength(count + 1);
      expectRiding(cues);
      expect(movedFrom(spot)).toBeLessThan(0.01);
      for (const d of drawn.slice(from))
        expect(d.camera.eye[1]).toBeGreaterThan(1.9);
      // The ride can still be ended, and the board is back then.
      tapSpace();
      frames(2);
      expect(hovers(cues)).toEqual([true, false]);
      expect(inBlocker(shown(), eyeAt())).toBe(false);
    });

    it("puts a rider clear of a thing the reshape stood too near, without launching them", async () => {
      // Mutation caught: the push-out of the next tick kept as speed, which
      // on the board is a glide of metres.
      const { sink } = recordSound();
      let first: RoomSpec["spawn"] | null = null;
      facing.edit = (r) => {
        const next = withBoard(r);
        if (first === null) {
          first = r.spawn;
          return next;
        }
        const crate: Prop = {
          kind: "crate",
          variant: 0,
          anchor: "floor",
          x: first.x + 0.5 + 0.55 / CELL,
          y: first.y + 0.5,
          turn: 0,
          seed: 1,
        };
        return { ...next, props: [...next.props, crate] };
      };
      const session = await standIn(placeOf(), { sound: sink });
      tapSpace();
      frames(30);
      const spot = eyeAt();
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(3000);
      expect(inBlocker(shown(), spot)).toBe(true);
      expect(inBlocker(shown(), eyeAt())).toBe(false);
      expect(eyeHeight()).toBeGreaterThan(1.9);
      expect(movedFrom(spot)).toBeLessThan(0.4);
    });

    it("ends the ride on a reshape without a board, with no notice of its own", async () => {
      // Mutation caught: a hum with no board left to get off.
      const { session, cues } = await riding(false);
      const said = notices.length;
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(2000);
      expect(boardOf(shown())).toBe(-1);
      expect(hovers(cues)).toEqual([true, false]);
      expect(lastGone()).toEqual([]);
      expect(renderer.draw.mock.calls.at(-1)?.[6].poses.size).toBe(0);
      expect(eyeHeight()).toBeCloseTo(1.6, 6);
      expect(new Set(notices.slice(said).map((n) => n.text))).toEqual(
        new Set([RECONFIGURING, null]),
      );
    });

    it("keeps the ride when the renderer refuses the new room", async () => {
      // Mutation caught: the ride put aside before the room was taken.
      const { session, cues } = await riding(false);
      const index = boardOf(shown());
      renderer.setRoom.mockImplementation(() => {
        throw new Error("no");
      });
      answers.set("hall", engramOf(redoored()));
      session.changed(frameOf());
      await run(2000);
      expect(notices.map((n) => n.text)).toContain("?LOAD ERROR");
      expect(hovers(cues)).toEqual([true]);
      expect(poseOf(index)).toBeNull();
      expect(eyeHeight()).toBeGreaterThan(1.9);
    });
  });

  describe("fix round 1", () => {
    /** A promise that rejects once asked, as a load the server fails. */
    function failing(): { promise: Promise<LoadedStation>; fail(): void } {
      let reject!: (e: unknown) => void;
      const promise = new Promise<LoadedStation>((_, r) => {
        reject = r;
      });
      return {
        promise,
        fail: () => {
          reject(new Error("boom"));
        },
      };
    }

    it("never puts the player inside a prop when the room goes dark (I1)", async () => {
      // Mutation caught: the dark room entered with the player kept where
      // they stood, inside a prop its re-dressing moved.
      const cases: {
        place: PlaceInput;
        room: RoomSpec;
        x: number;
        z: number;
      }[] = [];
      for (const base of [CANNED_WORKSHOP, CANNED_HUB]) {
        for (let i = 0; i < 60 && cases.length < 4; i++) {
          const place = {
            ...base,
            domain: "station",
            permalink: `p${String(i)}`,
          };
          const room = built(place);
          const dark = darkened(room, "station");
          // A point a prop of the dark room covers is the only candidate:
          // cheap to find, then checked free before the dark with
          // `settleSpot`, and with the player's whole circle clear of the
          // lit room's blockers, so the walk never pushes them off it
          // before the room goes dark.
          const props = blockersFor(dark);
          const covered = (x: number, z: number) =>
            props.some((p) => x >= p.x0 && x <= p.x1 && z >= p.z0 && z <= p.z1);
          const lit = blockersFor(room);
          const roomy = (x: number, z: number) =>
            lit.every(
              (b) =>
                Math.hypot(
                  x - Math.max(b.x0, Math.min(x, b.x1)),
                  z - Math.max(b.z0, Math.min(z, b.z1)),
                ) >= PLAYER_RADIUS,
            );
          let found: { x: number; z: number } | null = null;
          for (
            let z = 0.125;
            z < room.grid.length * CELL && !found;
            z += 0.25
          ) {
            for (
              let x = 0.125;
              x < (room.grid[0]?.length ?? 0) * CELL;
              x += 0.25
            ) {
              if (!covered(x, z) || !roomy(x, z)) continue;
              const kept = settleSpot(room, x, z);
              if (kept.x === x && kept.z === z) {
                found = { x, z };
                break;
              }
            }
          }
          if (found) cases.push({ place, room, ...found });
        }
      }
      expect(cases.length).toBeGreaterThanOrEqual(2);
      for (const c of cases) {
        const session = start({ load: liveLoad });
        session.showRoom(
          {
            ...c.room,
            spawn: { x: c.x / CELL - 0.5, y: c.z / CELL - 0.5, yaw: 0.7 },
          },
          { pitch: -0.2 },
          engramAt("station", c.place.permalink),
        );
        frames(2);
        const count = rooms.length;
        session.changed(
          frameOf({ permalink: c.place.permalink, kind: "deleted" }),
        );
        await run(1000);
        expect(rooms.length).toBe(count + 1);
        const dark = shown();
        const want = settleSpot(dark, c.x, c.z);
        // The room went dark between two ticks: the first frame drawn
        // after it stands at the spot, or within the walk's own push off a
        // prop's edge of it, and inside no prop.
        const swappedAt = rooms.at(-1)!.at;
        const first = drawn.find((d) => d.at > swappedAt);
        if (first === undefined) throw new Error("nothing drawn");
        const [ex, , ez] = first.camera.eye;
        expect(Math.hypot(ex - want.x, ez - want.z)).toBeLessThanOrEqual(
          PLAYER_RADIUS + 1e-6,
        );
        for (const b of blockersFor(dark)) {
          const inside = ex > b.x0 && ex < b.x1 && ez > b.z0 && ez < b.z1;
          expect(inside).toBe(false);
        }
        expect(first.camera.yaw).toBeCloseTo(0.7, 6);
        expect(first.camera.pitch).toBeCloseTo(-0.2, 6);
        session.dispose();
      }
    });

    it("drops a live change a new place overtakes: its answer, its dip and its move (I2, M8)", async () => {
      // Mutation caught: `settled` without its generation and abort guard,
      // `leave` keeping the dip, `leave` keeping the move's target, the
      // dip's notice left up over the journey.
      const beta = placeOf({ permalink: "beta" });
      answers.set("beta", engramOf(beta));
      const session = await standIn();

      // (a) A move whose load a door's journey overtakes.
      const late = deferred<LoadedStation>();
      holds.set("annex/hall", late.promise);
      session.changed(
        frameOf({
          kind: "moved",
          permalink: "annex/hall",
          path: "annex/hall.md",
          from: { path: "hall.md", permalink: "hall" },
        }),
      );
      await run(COALESCE_MS + 2 * TICK_MS);
      expect(loadsOf("annex/hall")).toBe(1);
      session.go(engramAt("station", "beta"));
      await run(100);
      expect(session.current).toEqual(engramAt("station", "beta"));
      const navigations = navigate.mock.calls.length;
      late.resolve(engramOf(placeOf({ permalink: "annex/hall" })));
      await run(2000);
      expect(shown()).toEqual(built(beta));
      expect(navigate.mock.calls.length).toBe(navigations);
      // A frame for the room now shown reads that room, not the move.
      asked = [];
      session.changed(frameOf({ permalink: "beta", path: "beta.md" }));
      await run(1000);
      expect(loadsOf("beta")).toBe(1);
      expect(loadsOf("annex/hall")).toBe(0);
      expect(session.current).toEqual(engramAt("station", "beta"));

      // (b) A dip a journey overtakes before its swap.
      answers.set("beta", engramOf({ ...redoored(), permalink: "beta" }));
      session.changed(frameOf({ permalink: "beta", path: "beta.md" }));
      await run(COALESCE_MS + 2 * TICK_MS);
      const dip = notices.find((n) => n.text === RECONFIGURING);
      if (dip === undefined) throw new Error("no dip");
      const other = deferred<LoadedStation>();
      holds.set("gamma", other.promise);
      session.go(engramAt("station", "gamma"));
      // The dip's notice goes with it.
      expect(hud.notice).toHaveBeenLastCalledWith(null);
      const gamma = placeOf({ permalink: "gamma" });
      other.resolve(engramOf(gamma));
      await run(DIP_SWAP_MS + 500);
      expect(shown()).toEqual(built(gamma));
      expect(session.current).toEqual(engramAt("station", "gamma"));
    });

    it("runs a re-check held by a busy screen, the level select or a failed journey once each ends (I3)", async () => {
      // Mutation caught: `retryCheck` removed from `setBusy(false)`,
      // `closeLevels` or the travel's reject branch.
      const onLevels = vi.fn<(open: boolean) => void>();
      const session = await standIn(placeOf(), { onLevels });

      session.setBusy(true);
      asked = [];
      session.changed(frameOf());
      await run(1000);
      expect(loadsOf("hall")).toBe(0);
      session.setBusy(false);
      await run(200);
      expect(loadsOf("hall")).toBe(1);

      type("idclev");
      frames(1);
      expect(onLevels).toHaveBeenLastCalledWith(true);
      asked = [];
      session.changed(frameOf());
      await run(1000);
      expect(loadsOf("hall")).toBe(0);
      session.closeLevels();
      await run(200);
      expect(loadsOf("hall")).toBe(1);

      const broken = failing();
      holds.set("beta", broken.promise);
      session.go(engramAt("station", "beta"));
      asked = [];
      session.changed(frameOf());
      await run(1000);
      expect(loadsOf("hall")).toBe(0);
      broken.fail();
      await run(200);
      expect(hud.notice).toHaveBeenCalledWith("?LOAD ERROR");
      expect(loadsOf("hall")).toBe(1);
    });

    it("flashes SIGNAL LOST, darkens with ACCESS DENIED and never darkens the airlock (M4)", async () => {
      // Mutation caught: the offline flash removed, the denied notice
      // taken for the missing one, the airlock guard removed.
      const session = await standIn();
      const count = rooms.length;
      answers.set("hall", { kind: "offline" });
      session.changed(frameOf());
      await run(1000);
      expect(hud.notice).toHaveBeenCalledWith("SIGNAL LOST");
      expect(rooms.length).toBe(count);

      answers.set("hall", { kind: "denied" });
      session.changed(frameOf());
      await run(4000);
      expect(rooms.length).toBe(count + 1);
      expect(hud.notice).toHaveBeenLastCalledWith(ACCESS_DENIED);

      let asks = 0;
      const load: PlaceLoader = (a, signal) => {
        if (a.kind !== "airlock") return liveLoad(a, signal);
        asks++;
        return asks > 1
          ? Promise.resolve({ kind: "missing" })
          : liveLoad(a, signal);
      };
      const airlock = start({ load });
      airlock.go({ kind: "airlock" });
      await micro();
      frames(1);
      expect(airlock.current).toEqual({ kind: "airlock" });
      const before = rooms.length;
      notices = [];
      airlock.changed({
        event: "domain",
        change: { domain: "ops", actor: null },
      });
      await run(1000);
      expect(asks).toBe(2);
      expect(rooms.length).toBe(before);
      expect(notices.some((n) => n.text === NOT_FOUND)).toBe(false);
    });

    it("runs one re-check at a time and the one owed after it (M5)", async () => {
      // Mutation caught: `checking` dropped from the hold (two loads of
      // the same room at once).
      const session = await standIn();
      const slow = deferred<LoadedStation>();
      holds.set("hall", slow.promise);
      asked = [];
      session.changed(frameOf());
      await run(COALESCE_MS + 2 * TICK_MS);
      expect(loadsOf("hall")).toBe(1);
      session.changed(frameOf());
      await run(1000);
      expect(loadsOf("hall")).toBe(1);
      slow.resolve(engramOf(placeOf()));
      await run(200);
      expect(loadsOf("hall")).toBe(2);
    });

    it("opens the Fluid page of a move not yet followed on F, and ignores moves inside the console room (M6, M7)", async () => {
      // Mutation caught: F reading `current` alone (the old permalink's
      // page, a 404 after the move), a move taken inside the console room.
      const session = await standIn();
      const late = deferred<LoadedStation>();
      holds.set("annex/hall", late.promise);
      session.changed(
        frameOf({
          kind: "moved",
          permalink: "annex/hall",
          path: "annex/hall.md",
          from: { path: "hall.md", permalink: "hall" },
        }),
      );
      await run(COALESCE_MS + 2 * TICK_MS);
      expect(session.current).toEqual(ROOM_AT);
      expect(session.page).toEqual(engramAt("station", "annex/hall"));
      key("keydown", "KeyF");
      frames(1);
      key("keyup", "KeyF");
      expect(openFluid).toHaveBeenLastCalledWith(
        fluidRouteOfStation(engramAt("station", "annex/hall")),
      );
      session.dispose();

      const inside = startWithConsole([row(HALL), row("ops")], liveLoad);
      standAtBox(inside);
      walkIn();
      frames(1);
      expect(isConsole(lastRoom())).toBe(true);
      inside.changed(
        frameOf({
          domain: HALL,
          kind: "moved",
          permalink: "elsewhere",
          path: "elsewhere.md",
          from: { path: "x.md", permalink: heroHallRoom().permalink },
        }),
      );
      expect(inside.page).toEqual(HALL_ADDRESS);
      openFluid.mockClear();
      key("keydown", "KeyF");
      frames(1);
      key("keyup", "KeyF");
      expect(openFluid).toHaveBeenLastCalledWith(
        fluidRouteOfStation(HALL_ADDRESS),
      );
    });
  });
});

describe("sound cues (M4 Task 7)", () => {
  const gallery = galleryRoom();
  const GALLERY_AT = engramAt(gallery.domain, gallery.permalink);

  /** The gallery's bulkhead door that leads somewhere. */
  const bulkhead = gallery.fixtures.findIndex(
    (f) => f.kind === "door" && f.style === "bulkhead" && f.address !== null,
  );

  /**
   * The gallery with the player three cells back from the bulkhead's
   * cell, facing it, so the walk up to it takes a few strides.
   */
  const backFromBulkhead = (): RoomSpec => {
    const f = gallery.fixtures[bulkhead];
    if (f === undefined) throw new Error("no bulkhead");
    const spawn = wallFacingSpawn(f.slot);
    const w = wallPoint(f.slot);
    const back = {
      ...spawn,
      x: spawn.x + w.inward[0] * 3,
      y: spawn.y + w.inward[1] * 3,
    };
    expect(gallery.grid[back.y]?.[back.x]).toBe(".");
    return { ...gallery, spawn: back };
  };

  const kinds = (cues: readonly Cue[]) => cues.map((c) => c.kind);

  it("sends the cues of a walk through a door", async () => {
    // Mutation caught: a cue missing at any of these points, the entry
    // cue after the first step.
    expect(bulkhead).toBeGreaterThanOrEqual(0);
    const { cues, sink } = recordSound();
    const session = start({ client: null, load: stationLoad, sound: sink });
    session.showRoom(backFromBulkhead(), undefined, GALLERY_AT);
    expect(cues[0]).toEqual({
      kind: "room",
      ambience: gallery.condition,
      seed: gallery.seed,
    });

    // Up to the shut bulkhead: footsteps, feet alternating.
    key("keydown", "KeyW");
    frames(70);
    key("keyup", "KeyW");
    frames(10);
    const steps = cues.filter(
      (c): c is Extract<Cue, { kind: "step" }> => c.kind === "step",
    );
    expect(steps.length).toBeGreaterThanOrEqual(2);
    steps.forEach((s, i) => {
      expect(s.foot).toBe(i % 2);
      expect(s.run).toBe(false);
      if (i > 0) expect(s.n).toBe(steps[i - 1]!.n + 1);
    });
    expect(kinds(cues).indexOf("room")).toBeLessThan(
      kinds(cues).indexOf("step"),
    );
    expect(hud.prompt).toHaveBeenLastCalledWith(
      expect.stringMatching(/^SPACE /),
    );

    // Space opens it: one door cue, open, placed ahead.
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    frames(20);
    const doors = cues.filter((c) => c.kind === "door");
    expect(doors).toHaveLength(1);
    expect(doors[0]).toMatchObject({
      kind: "door",
      sound: "bulkhead",
      open: true,
    });
    const placed = doors[0] as Extract<Cue, { kind: "door" }>;
    expect(Math.abs(placed.pan)).toBeLessThan(0.5);
    expect(placed.gain).toBeGreaterThan(0.3);
    expect(placed.gain).toBeLessThanOrEqual(1);

    // Through it: the travel, then the room it lands in.
    const ups = () =>
      hud.connector.mock.calls.filter(([active]) => active).length;
    key("keydown", "KeyW");
    for (let t = 0; t < 80 && ups() === 0; t++) frames(1);
    key("keyup", "KeyW");
    expect(cues.at(-1)).toEqual({ kind: "travel", via: "door" });
    const travelAt = cues.length - 1;
    await flush();
    frames(1);
    const landed = cues.slice(travelAt).find((c) => c.kind === "room");
    expect(landed).toBeDefined();
    const order = kinds(cues);
    expect(order.indexOf("door")).toBeLessThan(order.indexOf("travel"));
    expect(order.lastIndexOf("room")).toBeGreaterThan(order.indexOf("travel"));
  });

  it("sends no step while anything is modal or a place loads", () => {
    // Mutation caught: steps sent while the player may not move (the
    // stride still drifts on after the keys are taken).
    const takes: { name: string; take: (s: Session) => void }[] = [
      {
        name: "busy",
        take: (s) => {
          s.setBusy(true);
        },
      },
      {
        name: "loading",
        take: (s) => {
          s.go(engramAt("eng", "beta"));
        },
      },
    ];
    for (const { name, take } of takes) {
      for (let walk = 6; walk <= 40; walk += 2) {
        const { cues, sink } = recordSound();
        const session = start({
          client: null,
          load: () => new Promise<LoadedStation>(() => undefined),
          sound: sink,
        });
        session.showRoom(backFromBulkhead(), undefined, GALLERY_AT);
        key("keydown", "ShiftLeft");
        key("keydown", "KeyW");
        frames(walk);
        const mark = cues.length;
        take(session);
        frames(20);
        key("keyup", "KeyW");
        key("keyup", "ShiftLeft");
        expect(
          cues.slice(mark).some((c) => c.kind === "step"),
          `${name} after ${String(walk)}`,
        ).toBe(false);
        session.dispose();
      }
    }
  });

  it("marks a running step, and a walking one not", () => {
    // Mutation caught: the run flag not carried.
    for (const running of [false, true]) {
      const { cues, sink } = recordSound();
      const session = start({ client: null, sound: sink });
      session.showRoom(backFromBulkhead(), undefined, GALLERY_AT);
      if (running) key("keydown", "ShiftLeft");
      key("keydown", "KeyW");
      frames(30);
      key("keyup", "KeyW");
      key("keyup", "ShiftLeft");
      const steps = cues.filter(
        (c): c is Extract<Cue, { kind: "step" }> => c.kind === "step",
      );
      expect(steps.length).toBeGreaterThanOrEqual(2);
      expect(steps.every((c) => c.run === running)).toBe(true);
      session.dispose();
    }
  });

  it("sends the police box's doors as they turn", () => {
    // Mutation caught: the boxes' doors left out of the cues.
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    standAtBox(session);
    cues.length = 0;
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    frames(20);
    const doors = cues.filter((c) => c.kind === "door");
    expect(doors).toHaveLength(1);
    expect(doors[0]).toMatchObject({ sound: "box", open: true });
  });

  it("sends nothing once disposed", () => {
    // Mutation caught: the dispose guard on the cues removed.
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    session.dispose();
    cues.length = 0;
    session.jump("eng");
    expect(cues).toEqual([]);
  });

  it("keeps the mute notice up for LOOK_NOTICE_MS", () => {
    // Mutation caught: the notice held for the failure notice's length.
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const { sink } = recordSound([true]);
      const session = start({ client: null, sound: sink });
      session.showCanned(CANNED_BRIDGE);
      frames(1);
      key("keydown", "KeyM");
      frames(1);
      key("keyup", "KeyM");
      expect(hud.notice).toHaveBeenLastCalledWith("SOUND OFF");
      vi.advanceTimersByTime(LOOK_NOTICE_MS - 1);
      expect(hud.notice).toHaveBeenLastCalledWith("SOUND OFF");
      vi.advanceTimersByTime(1);
      expect(hud.notice).toHaveBeenLastCalledWith(null);
    } finally {
      vi.useRealTimers();
    }
  });

  it("mutes on M and flashes the state", () => {
    // Mutation caught: M read while modal; the reader's terminal cue
    // missing.
    const { cues, sink } = recordSound([true, false]);
    const session = start({ client: null, sound: sink });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    const pressM = () => {
      key("keydown", "KeyM");
      frames(1);
      key("keyup", "KeyM");
    };
    pressM();
    expect(sink.toggleMute).toHaveBeenCalledTimes(1);
    expect(hud.notice).toHaveBeenLastCalledWith("SOUND OFF");
    pressM();
    expect(sink.toggleMute).toHaveBeenCalledTimes(2);
    expect(hud.notice).toHaveBeenLastCalledWith("SOUND ON");

    // With the reader open, M is the reader's, and not replayed after.
    walkToScope();
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: "Station Crystalline" }),
    );
    expect(cues.at(-1)).toEqual({ kind: "terminal" });
    const notices = hud.notice.mock.calls.length;
    pressM();
    frames(2);
    session.closeReader();
    frames(3);
    expect(sink.toggleMute).toHaveBeenCalledTimes(2);
    expect(hud.notice.mock.calls.length).toBe(notices);
    session.dispose();

    // Without a sink, M is nothing at all.
    hud.notice.mockClear();
    const silent = start({ client: null });
    silent.showCanned(CANNED_BRIDGE);
    frames(1);
    pressM();
    frames(2);
    expect(
      hud.notice.mock.calls.some(([t]) => t !== null && t.startsWith("SOUND")),
    ).toBe(false);
  });

  it("switches the ambience on N, on its own beside M", () => {
    // Mutation caught: N unhandled or wired to the master, a notice
    // missing, a sink-less N doing something, N handled while the reader
    // is open or replayed when it closes, M and N sharing one toggle.
    // (Dropping "KeyN" from COMMAND_KEYS alone survives: every way out of
    // a modal state clears the input's presses, so the drain is belt and
    // braces.)
    const { cues, sink } = recordSound([true], [true, false]);
    const session = start({ client: null, sound: sink });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    const press = (code: string) => {
      key("keydown", code);
      frames(1);
      key("keyup", code);
    };
    press("KeyN");
    expect(sink.toggleAmbience).toHaveBeenCalledTimes(1);
    expect(sink.toggleMute).not.toHaveBeenCalled();
    expect(hud.notice).toHaveBeenLastCalledWith("AMBIENCE OFF");
    press("KeyN");
    expect(sink.toggleAmbience).toHaveBeenCalledTimes(2);
    expect(hud.notice).toHaveBeenLastCalledWith("AMBIENCE ON");
    press("KeyM");
    expect(sink.toggleMute).toHaveBeenCalledTimes(1);
    expect(sink.toggleAmbience).toHaveBeenCalledTimes(2);
    expect(hud.notice).toHaveBeenLastCalledWith("SOUND OFF");

    // With the reader open, N is the reader's, and not replayed after.
    walkToScope();
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
    expect(cues.at(-1)).toEqual({ kind: "terminal" });
    const notices = hud.notice.mock.calls.length;
    press("KeyN");
    frames(2);
    session.closeReader();
    frames(3);
    expect(sink.toggleAmbience).toHaveBeenCalledTimes(2);
    expect(hud.notice.mock.calls.length).toBe(notices);
    session.dispose();

    // Without a sink, N is nothing at all.
    hud.notice.mockClear();
    const silent = start({ client: null });
    silent.showCanned(CANNED_BRIDGE);
    frames(1);
    press("KeyN");
    frames(2);
    expect(
      hud.notice.mock.calls.some(
        ([t]) => t !== null && t.startsWith("AMBIENCE"),
      ),
    ).toBe(false);
  });

  it("sends a terminal cue when the level select opens", () => {
    // Mutation caught: the level select opening silently.
    const { cues, sink } = recordSound();
    const session = start({ client: null, onLevels: vi.fn(), sound: sink });
    session.showCanned(CANNED_BRIDGE);
    frames(1);
    cues.length = 0;
    type("idclev");
    frames(1);
    expect(cues).toEqual([{ kind: "terminal" }]);
  });

  /**
   * The canned bridge with its Scope terminal given the first seed that
   * answers (M4 C25), the player spawned facing it, and its address.
   */
  const answeringBridge = () => {
    const built = generateRoom(CANNED_BRIDGE);
    const index = built.fixtures.findIndex(
      (f) => f.kind === "terminal" && f.heading === "Scope",
    );
    const scope = built.fixtures[index];
    if (scope?.kind !== "terminal") throw new Error("no Scope terminal");
    let seed = -1;
    for (let s = 0; s < 10000 && seed < 0; s++) {
      if (answers({ ...scope, seed: s })) seed = s;
    }
    expect(seed).toBeGreaterThanOrEqual(0);
    const room: RoomSpec = {
      ...built,
      fixtures: built.fixtures.map((f, i) =>
        i === index ? { ...f, seed } : f,
      ),
      spawn: wallFacingSpawn(scope.slot),
    };
    const at = engramAt(CANNED_BRIDGE.domain, CANNED_BRIDGE.permalink);
    return { room, at };
  };

  /** Cranks until `ms` have passed since `from`. */
  const until = (from: number, ms: number) => {
    while (now - from < ms) frames(1);
  };

  const facingScope = () =>
    hud.prompt.mock.calls.at(-1)?.[0] === "SPACE READ Scope";

  it("answers once per visit after the wait (M4 C25)", () => {
    // Mutation caught: the timer not reset when the focus leaves, a cue
    // per tick, the visit's answer not cleared on entry.
    const { room, at } = answeringBridge();
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    const answered = () => cues.filter((c) => c.kind === "answer");
    const facing = facingScope;

    session.showRoom(room, { pitch: 0 }, at);
    frames(1);
    expect(facing()).toBe(true);
    let t0 = now;

    // Faced for a while, then looked away and back: the wait starts over.
    until(t0, 1000);
    key("keydown", "ArrowLeft");
    let turned = 0;
    for (; turned < 60 && facing(); turned++) frames(1);
    key("keyup", "ArrowLeft");
    expect(facing()).toBe(false);
    expect(answered()).toEqual([]);
    // Back the same way, from the first tick it is in focus again.
    key("keydown", "ArrowRight");
    t0 = -1;
    for (let i = 0; i < turned; i++) {
      frames(1);
      if (t0 < 0 && facing()) t0 = now;
    }
    key("keyup", "ArrowRight");
    expect(facing()).toBe(true);
    until(t0, ANSWER_WAIT_MS - 100);
    expect(answered()).toEqual([]);
    until(t0, ANSWER_WAIT_MS);
    expect(answered()).toHaveLength(1);
    const cue = answered()[0] as Extract<Cue, { kind: "answer" }>;
    expect(Math.abs(cue.pan)).toBeLessThan(0.3);
    expect(cue.gain).toBeGreaterThan(0.5);

    // Standing on: no second.
    until(t0, ANSWER_WAIT_MS * 3);
    expect(answered()).toHaveLength(1);

    // Entered again: one more, after the wait.
    session.showRoom(room, { pitch: 0 }, at);
    frames(1);
    t0 = now;
    until(t0, ANSWER_WAIT_MS - 100);
    expect(answered()).toHaveLength(1);
    until(t0, ANSWER_WAIT_MS);
    expect(answered()).toHaveLength(2);
    until(t0, ANSWER_WAIT_MS * 3);
    expect(answered()).toHaveLength(2);
  });

  it("starts the answering console's wait over after a pause (M4 C25)", () => {
    // Mutation caught: the time before the pause counted towards the wait
    // (the console answering on the first tick after the resume).
    const { room, at } = answeringBridge();
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    const answered = () => cues.filter((c) => c.kind === "answer");
    session.showRoom(room, { pitch: 0 }, at);
    frames(1);
    expect(facingScope()).toBe(true);
    until(now, 1000);
    session.pause();
    until(now, 3000);
    session.resume();
    frames(1);
    expect(facingScope()).toBe(true);
    const t0 = now;
    expect(answered()).toEqual([]);
    until(t0, ANSWER_WAIT_MS - 100);
    expect(answered()).toEqual([]);
    until(t0, ANSWER_WAIT_MS);
    expect(answered()).toHaveLength(1);
  });

  it("never answers while a place loads (M4 C25)", () => {
    // Mutation caught: the console timed while the room it stands in is
    // being left.
    const { room, at } = answeringBridge();
    const { cues, sink } = recordSound();
    const session = start({
      client: null,
      load: () => new Promise<LoadedStation>(() => undefined),
      sound: sink,
    });
    session.showRoom(room, { pitch: 0 }, at);
    frames(1);
    expect(facingScope()).toBe(true);
    until(now, 500);
    session.go(engramAt("eng", "beta"));
    until(now, ANSWER_WAIT_MS * 3);
    expect(cues.filter((c) => c.kind === "answer")).toEqual([]);
  });

  it("starts the answering console's wait over after a hidden tab (M4 C25)", () => {
    // Mutation caught: the time before the tab was hidden counted towards
    // the wait (the console answering on the first tick back).
    const { room, at } = answeringBridge();
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    const answered = () => cues.filter((c) => c.kind === "answer");
    const visibility = (state: DocumentVisibilityState) => {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        get: () => state,
      });
      document.dispatchEvent(new Event("visibilitychange"));
    };
    try {
      session.showRoom(room, { pitch: 0 }, at);
      frames(1);
      expect(facingScope()).toBe(true);
      until(now, 1000);
      // Hidden: no frames run while the clock goes on.
      visibility("hidden");
      now += 3000;
      visibility("visible");
      frames(1);
      expect(facingScope()).toBe(true);
      const t0 = now;
      expect(answered()).toEqual([]);
      until(t0, ANSWER_WAIT_MS - 100);
      expect(answered()).toEqual([]);
      until(t0, ANSWER_WAIT_MS);
      expect(answered()).toHaveLength(1);
    } finally {
      Reflect.deleteProperty(document, "visibilityState");
    }
  });

  it("sends the police box's take-off and landing, and the jump", async () => {
    // Mutation caught: the landing cue on any bridge arrival.
    const { cues, sink } = recordSound();
    const session = start({
      load: okBridge,
      consoleRoom: { domains: () => Promise.resolve([row(HALL), row("ops")]) },
      sound: sink,
    });
    standAtBox(session);
    walkIn();
    expect(isConsole(lastRoom())).toBe(true);
    expect(cues).toContainEqual({ kind: "box", phase: "takeoff" });
    // The cut in is an entry: the console room's hum.
    expect(cues).toContainEqual({
      kind: "room",
      ambience: "console",
      seed: consoleRoom().seed,
    });
    expect(cues).not.toContainEqual({ kind: "box", phase: "landing" });
    await flush();
    backOut();
    await vi.waitFor(() => {
      expect(navigate).toHaveBeenCalledWith("/%CF%80/d/ops");
    });
    expect(
      cues.filter((c) => c.kind === "box" && c.phase === "landing"),
    ).toHaveLength(1);

    cues.length = 0;
    session.jump("eng");
    await vi.waitFor(() => {
      expect(session.current).toEqual({ kind: "bridge", domain: "eng" });
    });
    expect(cues[0]).toEqual({ kind: "jump" });
    expect(kinds(cues)).toContain("room");
    expect(kinds(cues)).not.toContain("box");
    expect(kinds(cues)).not.toContain("answer");
  });
});

describe("the gravity console (spec D-9)", () => {
  const bridge = generateRoom(CANNED_BRIDGE);

  /** The player at `room`'s spawn, as `arrivalSpawn` puts it. */
  const standing = (room: RoomSpec) => ({
    x: (room.spawn.x + 0.5) * CELL,
    z: (room.spawn.y + 0.5) * CELL,
    yaw: room.spawn.yaw,
  });

  /** A prop of `kind` standing `ahead` metres in front of the spawn. */
  const propAhead = (room: RoomSpec, kind: Prop["kind"], ahead: number) => {
    const at = standing(room);
    return {
      kind,
      variant: 0,
      anchor: "floor",
      x: (at.x - Math.sin(at.yaw) * ahead) / CELL,
      y: (at.z - Math.cos(at.yaw) * ahead) / CELL,
      turn: 0,
      seed: 1,
    } satisfies Prop;
  };

  /** The bridge with a console (or another prop) ahead of the spawn. */
  const withProp = (kind: Prop["kind"]): RoomSpec => ({
    ...bridge,
    props: [propAhead(bridge, kind, 1.2)],
  });

  /** Space pressed and released over one tick. */
  function tapSpace() {
    key("keydown", "Space");
    frames(1);
    key("keyup", "Space");
  }

  /** How far the eye strafes in `n` ticks from where the session stands. */
  function strafed(n: number) {
    const before = eyeAt();
    key("keydown", "KeyD");
    frames(n);
    key("keyup", "KeyD");
    const after = eyeAt();
    return Math.hypot(after[0] - before[0], after[1] - before[1]);
  }

  /** The strafe of a fresh session in `room`, heavy first or not. */
  function walkedIn(room: RoomSpec, uses: number) {
    const session = start({ client: null });
    session.showRoom(room);
    frames(4);
    for (let i = 0; i < uses; i++) tapSpace();
    const walked = strafed(12);
    session.dispose();
    return walked;
  }

  /** The red lamp's gain in the last frame. */
  const lamp = () => gravityGain(GRAVITY_GROUP.red);

  it("switches heavy gravity on and off with Space, with a notice, a cue and the lamp", () => {
    // Mutation caught: Space at the console read as the room's reading,
    // the notice or the cue missing, the lamp not held lit while heavy.
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    session.showRoom(withProp("gravity-console"));
    frames(1);
    expect(readout()).toBe("1G");
    tapSpace();
    expect(readout()).toBe("300G");
    expect(hud.notice).toHaveBeenLastCalledWith("GRAVITY 300G");
    expect(cues.filter((c) => c.kind === "gravity")).toEqual([
      { kind: "gravity", on: true },
    ]);
    expect(hud.reader.mock.calls.filter(([r]) => r !== null)).toEqual([]);
    const others = new Set<number | undefined>();
    for (let i = 0; i < 60; i++) {
      frames(1);
      expect(lamp()).toBe(1);
      expect(readout()).toBe("300G");
      others.add(
        renderer.draw.mock.calls.at(-1)?.[5][
          bankSlot("status") * BLINK_GROUPS + 2
        ],
      );
    }
    // The other things on the status bank strobe on.
    expect(others.size).toBeGreaterThan(1);
    tapSpace();
    expect(hud.notice).toHaveBeenLastCalledWith("GRAVITY 1G");
    expect(cues.filter((c) => c.kind === "gravity").at(-1)).toEqual({
      kind: "gravity",
      on: false,
    });
    const unlit = new Set<number | undefined>();
    for (let i = 0; i < 60; i++) {
      frames(1);
      unlit.add(lamp());
      expect(readout()).toBe("1G");
    }
    expect(unlit.size).toBeGreaterThan(1);
  });

  it("switches the bob with the press, both ways", () => {
    // Mutation caught: the bob eased for a player who never rode, or a tick
    // late.
    const session = start({ client: null });
    session.showRoom(withProp("gravity-console"));
    frames(1);
    expect(eyeCall.weight).toBe(0);
    tapSpace();
    expect(eyeCall.weight).toBe(1);
    tapSpace();
    expect(eyeCall.weight).toBe(0);
  });

  it("makes the walk slower while heavy and plain again after the second Space", () => {
    // Mutation caught: the flag never reaching the movement step, or never
    // cleared by the second use.
    const room = withProp("gravity-console");
    const light = walkedIn(room, 0);
    expect(light).toBeGreaterThan(0.5);
    const heavy = walkedIn(room, 1);
    expect(heavy / light).toBeLessThan(0.7);
    expect(heavy / light).toBeGreaterThan(0.3);
    expect(walkedIn(room, 2) / light).toBeCloseTo(1, 6);
  });

  it("leaves the weight alone for Space at another prop", () => {
    // Mutation caught: any prop, not just the console, switching gravity.
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    session.showRoom(withProp("crate"));
    frames(1);
    tapSpace();
    expect(cues.filter((c) => c.kind === "gravity")).toEqual([]);
    expect(hud.notice).not.toHaveBeenCalledWith("GRAVITY 300G");
  });

  it("ends heavy gravity on entering another room, with no notice", () => {
    // Mutation caught: the weight carried into the next room.
    const light = walkedIn(bridge, 0);
    const session = start({ client: null });
    session.showRoom(withProp("gravity-console"));
    frames(4);
    tapSpace();
    hud.notice.mockClear();
    session.showRoom(bridge);
    frames(1);
    expect(readout()).toBe("1G");
    frames(3);
    // A heavy walk covers about half; a plain one (give or take a tick of
    // the camera's lag) more than 0.9 of the baseline.
    expect(strafed(12) / light).toBeGreaterThan(0.9);
    expect(hud.notice).not.toHaveBeenCalled();
  });

  it("does not switch while a screen is open over the station", () => {
    // Mutation caught: the use key read while the level select is modal.
    const { cues, sink } = recordSound();
    const session = start({ client: null, onLevels: () => {}, sound: sink });
    session.showRoom(withProp("gravity-console"));
    frames(1);
    type("idclev");
    frames(1);
    tapSpace();
    expect(cues.filter((c) => c.kind === "gravity")).toEqual([]);
    expect(hud.notice).not.toHaveBeenCalledWith("GRAVITY 300G");
  });

  /** The gravity cues a recording sink has heard. */
  const gravityCues = (cues: Cue[]) => cues.filter((c) => c.kind === "gravity");

  it("leaves no weight or held lamp behind a disposed session", () => {
    // Mutation caught: the weight or the lit lamp outliving the session
    // (a new session must start light, its lamp strobing).
    const room = withProp("gravity-console");
    const first = start({ client: null });
    first.showRoom(room);
    frames(4);
    tapSpace();
    first.dispose();
    const light = walkedIn(room, 0);
    const again = walkedIn(room, 1);
    expect(again / light).toBeLessThan(0.7);
    const fresh = start({ client: null });
    fresh.showRoom(room);
    frames(4);
    const seen = new Set<number | undefined>();
    for (let i = 0; i < 60; i++) {
      frames(1);
      seen.add(lamp());
    }
    expect(seen.size).toBeGreaterThan(1);
    expect(strafed(12) / light).toBeGreaterThan(0.9);
  });

  it("lets a terminal in focus win over the console, and keeps Space from it while the reader is open", async () => {
    // Mutation caught: a fixture in focus losing to the console (the first
    // Space, checked on its own before the reader is open); the use key
    // read for the console while the reader is open, or kept until the
    // reader closes (checked by closing it and looking for a late switch).
    const { cues, sink } = recordSound();
    facing.kind = "terminal";
    facing.edit = (built) => {
      const at = {
        x: (built.spawn.x + 0.5) * CELL,
        z: (built.spawn.y + 0.5) * CELL,
      };
      return {
        ...built,
        props: [
          ...built.props,
          {
            kind: "gravity-console",
            variant: 0,
            anchor: "floor",
            x: (at.x - Math.sin(built.spawn.yaw) * 1.2) / CELL,
            y: (at.z - Math.cos(built.spawn.yaw) * 1.2) / CELL,
            turn: 0,
            seed: 1,
          },
        ],
      };
    };
    const session = start({
      sound: sink,
      load: () =>
        Promise.resolve({
          kind: "engram",
          place: CANNED_WORKSHOP,
          folder: "",
        }),
    });
    session.go({
      kind: "engram",
      domain: CANNED_WORKSHOP.domain,
      permalink: CANNED_WORKSHOP.permalink,
    });
    await flush();
    frames(1);
    tapSpace();
    // The terminal won this Space, with the reader still shut before it.
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: CANNED_WORKSHOP.title }),
    );
    expect(gravityCues(cues)).toEqual([]);
    // Open now: the console is not the reader's to switch, and no Space
    // pressed under it waits for the close.
    tapSpace();
    tapSpace();
    expect(gravityCues(cues)).toEqual([]);
    session.closeReader();
    frames(3);
    expect(gravityCues(cues)).toEqual([]);
    expect(hud.notice).not.toHaveBeenCalledWith("GRAVITY 300G");
  });

  it("lets a door in focus win over the console", () => {
    // Mutation caught: the console ranked above the room's doors, so Space
    // at a door with a console in front of it switches the weight and the
    // door stays shut.
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    const index = bridge.fixtures.findIndex(
      (f) => f.kind === "door" && f.address !== null && f.style !== "sliding",
    );
    const door = bridge.fixtures[index];
    if (door === undefined) throw new Error("no door in the bridge");
    const facing_ = { ...bridge, spawn: wallFacingSpawn(door.slot) };
    session.showRoom({
      ...facing_,
      props: [propAhead(facing_, "gravity-console", 0.5)],
    });
    frames(1);
    expect(hud.prompt.mock.calls.at(-1)?.[0]).toMatch(/^SPACE OPEN/);
    tapSpace();
    frames(10);
    expect(lastDoors().get(`door:${String(index)}`) ?? 0).toBeGreaterThan(0);
    expect(gravityCues(cues)).toEqual([]);
    expect(hud.notice).not.toHaveBeenCalledWith("GRAVITY 300G");
  });

  it("lets a police box in focus win over the console", () => {
    // Mutation caught: the console ranked above the box's doors.
    const { cues, sink } = recordSound();
    const session = start({ sound: sink });
    const hall = heroHallRoom();
    const i = standAtBox(session, hall);
    const front = boxFront(hall.heroes[i]!);
    const dist = REACH - 0.4;
    const player = {
      x: front.x + front.inward[0] * dist,
      z: front.z + front.inward[1] * dist,
    };
    // A console between the player and the box, closer than the box.
    const console_ = {
      kind: "gravity-console",
      variant: 0,
      anchor: "floor",
      x: (player.x + (front.x - player.x) * 0.3) / CELL,
      y: (player.z + (front.z - player.z) * 0.3) / CELL,
      turn: 0,
      seed: 1,
    } satisfies Prop;
    session.showRoom(
      {
        ...hall,
        props: [console_],
        spawn: {
          x: player.x / CELL - 0.5,
          y: player.z / CELL - 0.5,
          yaw: Math.atan2(front.inward[0], front.inward[1]),
        },
      },
      { pitch: 0 },
      HALL_ADDRESS,
    );
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
    tapSpace();
    frames(19);
    expect(lastDoors().get(`box:${String(i)}`)).toBe(1);
    expect(gravityCues(cues)).toEqual([]);
  });

  it("still opens the room reading at a computer that is not the console", async () => {
    // Mutation caught: the gravity branch taking Space from every
    // computer, not just the console.
    const { cues, sink } = recordSound();
    facing.edit = (built) => {
      const x = (built.spawn.x + 0.5) * CELL - Math.sin(built.spawn.yaw) * 0.5;
      const z = (built.spawn.y + 0.5) * CELL - Math.cos(built.spawn.yaw) * 0.5;
      return {
        ...built,
        curios: [
          ...built.curios,
          {
            kind: "beige-laptop",
            variant: 0,
            x: x / CELL,
            y: z / CELL,
            h: 0,
            turn: 0,
            seed: 1,
          },
        ],
      };
    };
    start({
      sound: sink,
      load: () =>
        Promise.resolve({
          kind: "engram",
          place: CANNED_WORKSHOP,
          folder: "",
        }),
    }).go({
      kind: "engram",
      domain: CANNED_WORKSHOP.domain,
      permalink: CANNED_WORKSHOP.permalink,
    });
    await flush();
    frames(1);
    tapSpace();
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: CANNED_WORKSHOP.title }),
    );
    expect(gravityCues(cues)).toEqual([]);
  });
});

describe("riding the hoverboard", () => {
  /** An open hall: its only hero a board 1.2 m north of the player. */
  const hall = heroHallRoom();
  const open = (ahead = 1.2, spawn = { x: 11, y: 14, yaw: 0 }): RoomSpec =>
    withBoard(
      { ...hall, spawn, heroes: [], decor: [], curios: [], props: [] },
      ahead,
    );

  /** `room` with its spawn turned round, and a board in front of the player then. */
  const turnedAway = (room: RoomSpec): RoomSpec =>
    withBoard({
      ...room,
      spawn: { ...room.spawn, yaw: room.spawn.yaw + Math.PI },
    });

  /** Shows `room` with the player on its board, the eye fully up. */
  function ride(
    room: RoomSpec,
    options: Parameters<typeof start>[0] = {},
    at: StationAddress = HALL_ADDRESS,
  ) {
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink, ...options });
    session.showRoom(room, undefined, at);
    frames(2);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RIDE");
    tapSpace();
    frames(20);
    expect(hovers(cues)).toEqual([true]);
    return { session, cues };
  }

  /** Off the board and back on the floor, one hum stopped. */
  const expectEnded = (cues: readonly Cue[]) => {
    expect(hovers(cues)).toEqual([true, false]);
    frames(1);
    expect(eyeHeight()).toBeCloseTo(1.6, 1);
    expect(eyeHeight()).toBeLessThan(1.7);
    expect(renderer.draw.mock.calls.at(-1)?.[6].poses.size).toBe(0);
  };

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("rides on Space", () => {
    // Mutation caught: the board drawn, or its shadow left, under the
    // rider; the eye on the floor; footsteps on the board; a prompt that
    // stands for the whole ride.
    const room = open();
    const i = boardOf(room);
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    session.showRoom(room);
    frames(1);
    expect(poseOf(i)).toBeUndefined();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RIDE");
    tapSpace();
    expect(hud.notice).toHaveBeenLastCalledWith("SPACE GETS OFF");
    expect(poseOf(i)).toBeNull();
    expect(lastGone()).toEqual([i]);
    const heights = [eyeHeight()];
    for (let t = 0; t < 19; t++) {
      frames(1);
      heights.push(eyeHeight());
    }
    // It rises evenly enough to be a rise, not a jump.
    expect(heights[0]).toBeCloseTo(1.6, 2);
    expect(heights[9]).toBeGreaterThan(1.7);
    expect(heights[9]).toBeLessThan(1.85);
    expect(heights.at(-1)).toBeGreaterThan(1.91);
    expect(heights.at(-1)).toBeLessThan(1.99);
    expect(hud.prompt).toHaveBeenLastCalledWith(null);
    // Straight over the board's own place, farther than a walk would get.
    const from = eyeAt()[1];
    key("keydown", "KeyW");
    frames(35);
    key("keyup", "KeyW");
    expect(from - eyeAt()[1]).toBeGreaterThan(3);
    expect(cues.filter((c) => c.kind === "step")).toEqual([]);
    expect(hovers(cues)).toEqual([true]);
  });

  it("gets off on Space when nothing is in focus", () => {
    const room = open();
    const { cues } = ride(room);
    tapSpace();
    expect(hovers(cues)).toEqual([true, false]);
    expect(poseOf(boardOf(room))).toBeUndefined();
    expect(lastGone()).toEqual([]);
    frames(20);
    expect(eyeHeight()).toBe(1.6);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RIDE");
    // And on again, with one more hum.
    tapSpace();
    expect(hovers(cues)).toEqual([true, false, true]);
  });

  it("aims at a small thing from the eye's own height", () => {
    // A handheld on a terminal's desk, 2.1 m off and the view all the way
    // down: right under a rider's view, too low in a walker's. Mutations
    // caught: the eye of a walker used on the board; a handheld that is
    // never on offer.
    const gallery = galleryRoom();
    const handheld = gallery.curios.find((c) => c.kind === "pocket-console")!;
    const [hx, hz] = [handheld.x * CELL, handheld.y * CELL];
    const desk = gallery.fixtures
      .filter((f) => f.kind === "terminal")
      .map((f) => wallPoint(f.slot))
      .find((w) => Math.hypot(w.x - hx, w.z - hz) < 1)!;
    // From the desk's other half, so the terminal is in reach as well.
    const side = Math.sign(
      (hx - desk.x) * desk.along[0] + (hz - desk.z) * desk.along[1],
    );
    const x = desk.x + desk.inward[0] * 1.9 - desk.along[0] * side * 0.8;
    const z = desk.z + desk.inward[1] * 1.9 - desk.along[1] * side * 0.8;
    const room: RoomSpec = {
      ...gallery,
      heroes: [],
      decor: [],
      props: [],
      spawn: {
        x: x / CELL - 0.5,
        y: z / CELL - 0.5,
        yaw: Math.atan2(x - hx, z - hz),
      },
    };
    const prompt = () => hud.prompt.mock.calls.at(-1)?.[0];
    const down = { pitch: -MAX_PITCH };
    const walker = start({ client: null });
    walker.showRoom(room, down);
    frames(2);
    expect(prompt()).toMatch(/^SPACE READ/);
    walker.dispose();
    const rider = start({ client: null });
    rider.showRoom(turnedAway(room), down);
    frames(2);
    expect(prompt()).toBe("SPACE RIDE");
    tapSpace();
    turnRound();
    expect(prompt()).toBe("SPACE START");
    rider.dispose();
  });

  it("turns the eye round soon after a quick second Space", () => {
    // Mutation caught: the eye going all the way up before it sinks.
    for (const up of [1, 5, 10, 15]) {
      const { cues, sink } = recordSound();
      const session = start({ client: null, sound: sink });
      session.showRoom(open());
      midTick();
      frames(1);
      tapSpace();
      let last = smooth(up - 1, 0);
      key("keydown", "Space");
      last = smooth(1, last);
      key("keyup", "Space");
      expect(hovers(cues)).toEqual([true, false]);
      last = smooth(6, last);
      expect(last).toBeLessThan(up === 1 ? 1e-9 : 0);
      smooth(20, last);
      expect(eyeHeight()).toBe(EYE_HEIGHT);
      session.dispose();
    }
  });

  it("opens a terminal in focus and rides on", async () => {
    // Mutation caught: getting off ranked before what the player faces.
    const { cues, sink } = recordSound();
    facing.kind = "terminal";
    facing.edit = turnedAway;
    const session = start({
      sound: sink,
      load: () =>
        Promise.resolve({ kind: "engram", place: CANNED_WORKSHOP, folder: "" }),
    });
    session.go(engramAt(CANNED_WORKSHOP.domain, CANNED_WORKSHOP.permalink));
    await flush();
    // The terminal pushes the player a little off the cell's middle first.
    frames(20);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RIDE");
    tapSpace();
    turnRound();
    expect(hud.prompt.mock.calls.at(-1)?.[0]).toMatch(/^SPACE READ/);
    tapSpace();
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: CANNED_WORKSHOP.title }),
    );
    expect(hovers(cues)).toEqual([true]);
    frames(30);
    expect(eyeHeight()).toBeGreaterThan(1.9);
    session.closeReader();
    // Facing nothing, the same key gets off.
    turnRound();
    tapSpace();
    expect(hovers(cues)).toEqual([true, false]);
  });

  it("does not get off again while Space is held down", () => {
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    session.showRoom(open());
    frames(1);
    key("keydown", "Space");
    for (let t = 0; t < 40; t++) {
      frames(1);
      key("keydown", "Space", true);
    }
    expect(hovers(cues)).toEqual([true]);
    key("keyup", "Space");
    frames(5);
    expect(hovers(cues)).toEqual([true]);
  });

  it("gets off at another board, and never changes boards in one press", () => {
    // Mutation caught: a second board offered to a rider (two starts).
    const { cues } = ride(withBoard(open(), 1.8));
    expect(hud.prompt).toHaveBeenLastCalledWith(null);
    tapSpace();
    expect(hovers(cues)).toEqual([true, false]);
  });

  it("puts the board back under a player who stands there", () => {
    // Mutation caught: the board's box back with the player inside it.
    for (const turn of [0, 1])
      for (const aside of [0, 0.1, 0.4]) {
        const placed = open(ON_BOARD);
        const room = {
          ...placed,
          heroes: placed.heroes.map((h) => ({ ...h, turn })),
          spawn: { ...placed.spawn, x: placed.spawn.x + aside / CELL },
        };
        const { session } = ride(room);
        glideOver();
        const spot = eyeAt();
        expect(inBlocker(room, spot)).toBe(true);
        tapSpace();
        frames(2);
        expect(inBlocker(room, eyeAt())).toBe(false);
        // Beside it, and standing there: the way out is no push that sends
        // the player on.
        const beside = freeSpot(room, blockersFor(room), spot[0], spot[1])!;
        frames(20);
        expect(eyeAt()[0]).toBeCloseTo(beside.x, 2);
        expect(eyeAt()[1]).toBeCloseTo(beside.z, 2);
        session.dispose();
      }
  });

  /** The open hall with a gravity console `dx` east and `dz` south of the player, behind them unless given. */
  const withConsole = (dx = 0, dz = 1.2): RoomSpec => {
    const room = open();
    const console_: Prop = {
      kind: "gravity-console",
      variant: 0,
      anchor: "floor",
      x: room.spawn.x + 0.5 + dx / CELL,
      y: room.spawn.y + 0.5 + dz / CELL,
      turn: 0,
      seed: 1,
    };
    return { ...room, props: [console_] };
  };
  const gravities = (cues: readonly Cue[]) =>
    cues.flatMap((c) => (c.kind === "gravity" ? [c.on] : []));

  /**
   * Half a tick on, so every frame after it is drawn between two ticks. On
   * the tick itself rounding decides whether a frame gets one, and the bob,
   * which is not drawn between ticks, would then make a double step.
   */
  function midTick() {
    now += TICK_MS / 2;
    const cb = pending;
    pending = null;
    cb?.(now);
  }

  /**
   * Runs `n` ticks and checks the eye never jumps: how much one tick's move
   * differs from the one before it stays under 1 cm. `last` is the move
   * before, as the call before this one answered it.
   */
  function smooth(n: number, last: number): number {
    for (let t = 0; t < n; t++) {
      const before = eyeHeight();
      frames(1);
      const moved = eyeHeight() - before;
      expect(Math.abs(moved - last)).toBeLessThan(0.01);
      last = moved;
    }
    return last;
  }

  it("ends the ride by 300G, the eye going over into the heavy bob without a jump", () => {
    // Mutation caught: both at once, a hum left over, the heavy bob taken
    // whole while the board sinks.
    // The console stands to the left, out of view until the player turns a
    // little, so it can be used while the board still rises.
    for (const up of [7, 9, 12, 16]) {
      const { cues, sink } = recordSound();
      const session = start({ client: null, sound: sink });
      const room = withConsole(-1.93, -0.52);
      session.showRoom(room);
      midTick();
      frames(1);
      key("keydown", "KeyA");
      frames(1);
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RIDE");
      tapSpace();
      key("keyup", "KeyA");
      key("keydown", "ArrowLeft");
      let last = smooth(up, 0);
      key("keyup", "ArrowLeft");
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE GRAVITY");
      key("keydown", "KeyS");
      key("keydown", "Space");
      last = smooth(1, last);
      key("keyup", "Space");
      smooth(30, last);
      key("keyup", "KeyS");
      expect(hud.notice).toHaveBeenLastCalledWith("GRAVITY 300G");
      expect(hovers(cues)).toEqual([true, false]);
      expect(gravities(cues)).toEqual([true]);
      expect(poseOf(boardOf(room))).toBeUndefined();
      session.dispose();
      expect(hovers(cues)).toEqual([true, false]);
    }
  });

  it("ends 300G by riding, with no gravity cue and no jump of the eye", () => {
    // Mutation caught: the heavy step or the lit lamp kept on the board,
    // the heavy bob cut off at once (seen at the crest of the stride, where
    // it is 3 cm over the light one).
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink });
    const room = withConsole();
    session.showRoom({ ...room, spawn: { ...room.spawn, yaw: Math.PI } });
    midTick();
    frames(1);
    tapSpace();
    expect(gravities(cues)).toEqual([true]);
    turnRound();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RIDE");
    key("keydown", "KeyD");
    for (let t = 0; t < 12 && eyeHeight() < 1.65; t++) frames(1);
    const before = eyeHeight();
    expect(before).toBeGreaterThan(1.65);
    frames(1);
    let last = eyeHeight() - before;
    key("keydown", "Space");
    last = smooth(1, last);
    key("keyup", "Space");
    smooth(30, last);
    key("keyup", "KeyD");
    expect(hud.notice).toHaveBeenLastCalledWith("SPACE GETS OFF");
    expect(gravities(cues)).toEqual([true]);
    expect(hovers(cues)).toEqual([true]);
    const lamps = new Set<number | undefined>();
    for (let t = 0; t < 60; t++) {
      frames(1);
      lamps.add(gravityGain(GRAVITY_GROUP.red));
    }
    expect(lamps.size).toBeGreaterThan(1);
    // Off again: a plain walk, not the heavy one.
    tapSpace();
    expect(hovers(cues)).toEqual([true, false]);
    expect(gravities(cues)).toEqual([true]);
  });

  describe("ends the ride with the room", () => {
    it("through a door, once its room is entered", async () => {
      // Mutation caught: the ride ended as the load starts, or carried
      // into the next room.
      const gallery = galleryRoom();
      const door = gallery.fixtures.find(
        (f) => f.kind === "door" && f.style === "sliding" && f.address !== null,
      );
      if (door === undefined) throw new Error("no sliding door");
      const load = deferred<LoadedStation>();
      const { cues } = ride(
        turnedAway({
          ...gallery,
          heroes: [],
          props: [],
          decor: [],
          curios: [],
          spawn: wallFacingSpawn(door.slot),
        }),
        { load: () => load.promise },
      );
      turnRound();
      key("keydown", "KeyW");
      const up = () => hud.connector.mock.calls.at(-1)?.[0] === true;
      for (let t = 0; t < 80 && !up(); t++) frames(1);
      key("keyup", "KeyW");
      expect(up()).toBe(true);
      frames(10);
      expect(hovers(cues)).toEqual([true]);
      expect(eyeHeight()).toBeGreaterThan(1.9);
      load.resolve(
        await stationLoad(HALL_ADDRESS, new AbortController().signal),
      );
      await flush();
      expectEnded(cues);
    });

    it("through a lift, once it has landed", async () => {
      const deck = generateDeck(CANNED_DECK, 0);
      const lift = deck.fixtures.find((f) => f.kind === "lift");
      if (lift?.kind !== "lift") throw new Error("no lift");
      const { session, cues } = ride(
        turnedAway({
          ...deck,
          heroes: [],
          props: [],
          decor: [],
          curios: [],
          spawn: wallFacingSpawn(lift.slot),
        }),
        { load: stationLoad, onLift: () => undefined },
        { kind: "deck", domain: CANNED_DECK.domain, folder: "", section: 0 },
      );
      turnRound();
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE LIFT");
      tapSpace();
      session.ride(lift.stops.findIndex((s) => s.to.kind === "bridge"));
      await flush();
      frames(5);
      expect(hovers(cues)).toEqual([true]);
      frames(Math.ceil(LIFT_RIDE_MS / TICK_MS) + 1);
      expect(session.current?.kind).toBe("bridge");
      expectEnded(cues);
    });

    it("by the level select's jump", async () => {
      const { session, cues } = ride(open(), { load: stationLoad });
      session.jump("ops");
      expect(hovers(cues)).toEqual([true]);
      await flush();
      expect(domainNow(session)).toBe("ops");
      expectEnded(cues);
    });

    it("into the police box", () => {
      const front = boxFront(
        hall.heroes[hall.heroes.findIndex((h) => h.kind === "police-box")]!,
      );
      const dist = REACH - 0.4;
      const box = hall.heroes.filter((h) => h.kind === "police-box");
      const { cues } = ride(
        turnedAway({
          ...hall,
          heroes: box,
          decor: [],
          curios: [],
          spawn: {
            x: (front.x + front.inward[0] * dist) / CELL - 0.5,
            y: (front.z + front.inward[1] * dist) / CELL - 0.5,
            yaw: Math.atan2(front.inward[0], front.inward[1]),
          },
        }),
        {
          load: okBridge,
          consoleRoom: { domains: () => Promise.resolve([row(HALL)]) },
        },
      );
      turnRound();
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
      walkIn();
      expect(isConsole(lastRoom())).toBe(true);
      expectEnded(cues);
    });
  });

  it("keeps the ride when the load fails", async () => {
    // Mutation caught: the ride ended by `leave` instead of by the entry.
    const answers: (() => Promise<LoadedStation>)[] = [
      () => Promise.resolve({ kind: "missing" }),
      () => Promise.resolve({ kind: "offline" }),
      () => Promise.reject(new Error("boom")),
      () => stationLoad(HALL_ADDRESS, new AbortController().signal),
    ];
    let next = 0;
    const room = open();
    const { session, cues } = ride(room, { load: () => answers[next++]!() });
    for (let i = 0; i < answers.length; i++) {
      // The last one is a room the renderer refuses.
      if (i === answers.length - 1)
        renderer.setRoom.mockImplementation(() => {
          throw new Error("no");
        });
      session.go(engramAt("eng", `n${String(i)}`));
      await flush();
      frames(3);
      expect(hud.connector).toHaveBeenLastCalledWith(false, expect.anything());
      expect(hovers(cues)).toEqual([true]);
      expect(poseOf(boardOf(room))).toBeNull();
      expect(eyeHeight()).toBeGreaterThan(1.9);
    }
    expect(next).toBe(answers.length);
    tapSpace();
    expect(hovers(cues)).toEqual([true, false]);
  });

  it("holds the ride in a pause", () => {
    // Mutation caught: the float run on the wall clock, so the eye jumps by
    // up to 6 cm on resume.
    const { session, cues } = ride(open(), { onPause: () => undefined });
    // Up to the top of the float, where half a period more is the bottom.
    let best = 0;
    for (let t = 0; t < 120 && eyeHeight() >= best; t++) {
      best = eyeHeight();
      frames(1);
    }
    const before = eyeHeight();
    const seen = cues.length;
    session.pause();
    now += 1600;
    frames(20);
    now += 3200 * 4 - 20 * TICK_MS;
    session.resume();
    frames(1);
    expect(Math.abs(eyeHeight() - before)).toBeLessThan(0.003);
    expect(cues).toHaveLength(seen);
  });

  it("leaves the float out with reduced motion, read as it changes", () => {
    const reduced = { on: true };
    stubReducedMotion(reduced);
    ride(open());
    const spread = () => {
      const seen: number[] = [];
      for (let t = 0; t < 115; t++) {
        frames(1);
        seen.push(eyeHeight());
      }
      return Math.max(...seen) - Math.min(...seen);
    };
    expect(spread()).toBe(0);
    expect(eyeHeight()).toBeCloseTo(1.95, 9);
    reduced.on = false;
    expect(spread()).toBeGreaterThan(0.05);
    reduced.on = true;
    expect(spread()).toBe(0);
  });

  it("tells a restored GPU which board is gone", () => {
    // Mutation caught: the shadow back on the floor under a rider after a
    // lost context.
    const canvas = document.createElement("canvas");
    const factory = vi.fn<RendererFactory>(() => ({
      renderer,
      color: "rgba8",
    }));
    const room = open();
    const { cues } = ride(room, { canvas, factory });
    const second = stubRenderer();
    factory.mockImplementation(() => ({ renderer: second, color: "rgba8" }));
    canvas.dispatchEvent(new Event("webglcontextlost", { cancelable: true }));
    canvas.dispatchEvent(new Event("webglcontextrestored"));
    expect(second.setGone).toHaveBeenCalledTimes(1);
    expect([...second.setGone.mock.calls[0]![0]]).toEqual([boardOf(room)]);
    expect(second.setGone.mock.invocationCallOrder[0]).toBeGreaterThan(
      second.setRoom.mock.invocationCallOrder[0]!,
    );
    renderer = second;
    frames(2);
    expect(poseOf(boardOf(room))).toBeNull();
    expect(hovers(cues)).toEqual([true]);
  });

  it("stops the hum on dispose, once", () => {
    // Mutation caught: the last cue sent after `disposed` is set (dropped).
    const { session, cues } = ride(open());
    session.dispose();
    session.dispose();
    expect(hovers(cues)).toEqual([true, false]);
    const { session: walker, cues: none } = (() => {
      const { cues: c, sink } = recordSound();
      const s = start({ client: null, sound: sink });
      s.showRoom(open());
      return { session: s, cues: c };
    })();
    frames(2);
    walker.dispose();
    expect(hovers(none)).toEqual([]);
  });
});

describe("the flying cloud", () => {
  /** An open hall: its only hero a cloud 1.8 m north of the player. */
  const hall = heroHallRoom();
  const empty: RoomSpec = {
    ...hall,
    spawn: { x: 11, y: 14, yaw: 0 },
    heroes: [],
    decor: [],
    curios: [],
    props: [],
  };
  const open = withCloud(empty);

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  /** Shows `room` and sends off the cloud in front of the player. */
  function sendOff(
    room: RoomSpec = open,
    options: Parameters<typeof start>[0] = {},
  ) {
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink, ...options });
    session.showRoom(room);
    frames(2);
    expect(poseOf(cloudOf(room))).toBeUndefined();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE SEND OFF");
    tapSpace();
    return { session, cues };
  }

  it("flies off once and is offered no more", () => {
    // Mutations caught: the cloud hidden as it leaves instead of flown, its
    // shadow or its prompt left behind, a second start.
    const { cues } = sendOff();
    expect(cues.filter((c) => c.kind === "prop")).toEqual([
      {
        kind: "prop",
        sound: "cloud",
        pan: expect.closeTo(0, 6) as number,
        gain: expect.closeTo(1 / (1 + 1.8 / 6), 6) as number,
      },
    ]);
    expect(lastGone()).toEqual([0]);
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith(null);
    frames(34);
    expect(poseOf(0)?.offset[1]).toBeGreaterThan(1.6);
    const before = poseOf(0)!;
    frames(1);
    expect(poseOf(0)).not.toEqual(before);
    tapSpace();
    frames(5 * 35 - 60);
    expect(poseOf(0)).not.toBeNull();
    frames(30);
    expect(poseOf(0)).toBeNull();
    tapSpace();
    frames(300);
    expect(poseOf(0)).toBeNull();
    expect(propSounds(cues)).toEqual(["cloud"]);
    expect(renderer.setGone).toHaveBeenCalledTimes(1);
  });

  it("moves between two ticks too", () => {
    // Mutation caught: the pose worked out once a tick, which stutters on
    // a screen faster than 35 frames a second.
    sendOff();
    frames(10);
    const at = poseOf(0)!.offset[1];
    now += TICK_MS / 3;
    const cb = pending;
    pending = null;
    cb?.(now);
    expect(poseOf(0)!.offset[1]).toBeGreaterThan(at);
  });

  it("leaves its place free to walk through", () => {
    // Mutation caught: the box left where the cloud was.
    const walked = () => {
      const from = eyeAt()[1];
      key("keydown", "KeyW");
      frames(30);
      key("keyup", "KeyW");
      return from - eyeAt()[1];
    };
    const session = start({ client: null });
    session.showRoom(open);
    frames(1);
    expect(walked()).toBeLessThan(1.8);
    session.dispose();
    sendOff();
    expect(walked()).toBeGreaterThan(4);
  });

  it("hangs in the air through a pause", () => {
    // Mutation caught: the flight timed on the wall clock.
    const { session } = sendOff(open, { onPause: () => undefined });
    frames(60);
    const before = poseOf(0)!;
    session.pause();
    frames(20);
    now += 60_000;
    session.resume();
    frames(1);
    const after = poseOf(0)!;
    expect(after).not.toBeNull();
    for (const i of [0, 1, 2] as const)
      expect(Math.abs(after.offset[i] - before.offset[i])).toBeLessThan(0.4);
    frames(5 * 35);
    expect(poseOf(0)).toBeNull();
  });

  it("is gone on the tick with reduced motion, also when asked for in flight", () => {
    const reduced = { on: true };
    stubReducedMotion(reduced);
    const { session, cues } = sendOff();
    expect(poseOf(0)).toBeNull();
    expect(lastGone()).toEqual([0]);
    expect(propSounds(cues)).toEqual(["cloud"]);
    session.dispose();
    reduced.on = false;
    sendOff();
    frames(20);
    expect(poseOf(0)).not.toBeNull();
    reduced.on = true;
    frames(1);
    expect(poseOf(0)).toBeNull();
  });

  it("stays gone once reduced motion has seen it", () => {
    // Mutation caught: the pose worked out again from the start time when the
    // setting is switched off, so the cloud is back in mid air.
    const reduced = { on: false };
    stubReducedMotion(reduced);
    sendOff();
    frames(20);
    reduced.on = true;
    frames(1);
    reduced.on = false;
    frames(1);
    expect(poseOf(0)).toBeNull();
    expect(lastGone()).toEqual([0]);
  });

  it("is back on the next visit", () => {
    const { session } = sendOff();
    frames(10);
    session.showRoom(open);
    frames(1);
    expect(poseOf(0)).toBeUndefined();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE SEND OFF");
    // And its box with it.
    key("keydown", "KeyW");
    frames(30);
    key("keyup", "KeyW");
    expect(open.spawn.y * CELL + CELL / 2 - eyeAt()[1]).toBeLessThan(1.8);
    tapSpace();
    frames(1);
    expect(poseOf(0)).not.toBeNull();
    expect(poseOf(0)).toBeDefined();
  });

  describe("together with the hoverboard", () => {
    /** The board in front of the player, the cloud behind them. */
    const room = withCloud(withBoard(empty), -1.8);
    const [board, cloud] = [boardOf(room), cloudOf(room)];

    /** Shows `room` and uses both, in either order; the player rides then. */
    function both(cloudFirst: boolean, options = {}) {
      const { cues, sink } = recordSound();
      const session = start({ client: null, sound: sink, ...options });
      const { spawn } = room;
      session.showRoom({
        ...room,
        spawn: cloudFirst ? { ...spawn, yaw: Math.PI } : spawn,
      });
      frames(1);
      const [first, second] = cloudFirst
        ? ["SPACE SEND OFF", "SPACE RIDE"]
        : ["SPACE RIDE", "SPACE SEND OFF"];
      expect(hud.prompt).toHaveBeenLastCalledWith(first);
      tapSpace();
      turnRound();
      expect(hud.prompt).toHaveBeenLastCalledWith(second);
      tapSpace();
      expect(hovers(cues)).toEqual([true]);
      expect(propSounds(cues)).toEqual(["cloud"]);
      return { session, cues };
    }

    it.each([true, false])(
      "keeps each as it is while the other changes (cloud first: %s)",
      (cloudFirst) => {
        // Mutations caught: getting on or off that puts the cloud back, a
        // cloud sent off that puts the board back under the rider.
        const { cues } = both(cloudFirst);
        expect(lastGone().sort()).toEqual([board, cloud].sort());
        expect(poseOf(board)).toBeNull();
        expect(poseOf(cloud)?.offset[1]).toBeGreaterThanOrEqual(0);
        frames(5 * 35 + 3);
        expect(poseOf(board)).toBeNull();
        expect(poseOf(cloud)).toBeNull();
        tapSpace();
        expect(hovers(cues)).toEqual([true, false]);
        expect(lastGone()).toEqual([cloud]);
        expect(poseOf(board)).toBeUndefined();
        expect(poseOf(cloud)).toBeNull();
      },
    );

    it.each([true, false])(
      "tells a restored GPU about both (cloud first: %s)",
      (cloudFirst) => {
        const canvas = document.createElement("canvas");
        const factory = vi.fn<RendererFactory>(() => ({
          renderer,
          color: "rgba8",
        }));
        both(cloudFirst, { canvas, factory });
        const second = stubRenderer();
        factory.mockImplementation(() => ({
          renderer: second,
          color: "rgba8",
        }));
        canvas.dispatchEvent(
          new Event("webglcontextlost", { cancelable: true }),
        );
        canvas.dispatchEvent(new Event("webglcontextrestored"));
        renderer = second;
        expect(second.setGone).toHaveBeenCalledTimes(1);
        expect(lastGone().sort()).toEqual([board, cloud].sort());
        frames(2);
        expect(poseOf(board)).toBeNull();
        expect(poseOf(cloud)?.offset[1]).toBeGreaterThan(0);
      },
    );
  });
});

/**
 * `room` with a gun `ahead` metres north of its spawn, a rack turned so
 * that its front faces the player, behind them when `ahead` is below 0.
 */
function withGun(
  room: RoomSpec,
  ahead = 1.6,
  kind: "gun-rack" | "gun-bench" = "gun-rack",
): RoomSpec {
  const gun = {
    kind,
    variant: 0,
    x: room.spawn.x + 0.5,
    y: room.spawn.y + 0.5 - ahead / CELL,
    seed: 1,
  };
  const toPlayer = Math.sign(ahead);
  const turn = [0, 1, 2, 3].find(
    (turn) => heroPoint({ ...gun, turn }, true)!.inward[1] * toPlayer > 0.5,
  )!;
  return { ...room, heroes: [...room.heroes, { ...gun, turn }] };
}

describe("the big gun", () => {
  const hall = heroHallRoom();
  const empty: RoomSpec = {
    ...hall,
    spawn: { x: 11, y: 14, yaw: 0 },
    heroes: [],
    decor: [],
    curios: [],
    props: [],
  };

  const gunRoom = withGun(empty);

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  /** The flash in the last frame drawn. */
  const flash = () => renderer.draw.mock.calls.at(-1)?.[6].flash;
  const shots = (cues: readonly Cue[]) =>
    propSounds(cues).filter((s) => s === "gun").length;

  /**
   * Shows `room` in a new session and, unless `young`, lets the pause every
   * session starts with pass.
   */
  function stand(
    room: RoomSpec = gunRoom,
    options: Parameters<typeof start>[0] = {},
    young = false,
  ) {
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink, ...options });
    session.showRoom(room);
    frames(young ? 1 : FLASH_PAUSE_S * 35 + 1);
    return { session, cues, sink };
  }

  it("offers no shot in a new session until the pause has passed", () => {
    // Mutation caught: a pause that a reload, or leaving the page and coming
    // back, starts over at nothing.
    now = 500_000;
    const { cues } = stand(gunRoom, {}, true);
    expect(hud.prompt).not.toHaveBeenCalledWith("SPACE FIRE");
    tapSpace();
    frames(FLASH_PAUSE_S * 35 - 5);
    tapSpace();
    expect(hud.prompt).not.toHaveBeenCalledWith("SPACE FIRE");
    expect(shots(cues)).toBe(0);
    frames(4);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE FIRE");
    tapSpace();
    expect(shots(cues)).toBe(1);
  });

  it.each(["gun-rack", "gun-bench"] as const)(
    "fires at the %s: one flash up and down, and its sound at the gun",
    (kind) => {
      // Mutations caught: no flash handed on, one that stays, the sound not
      // placed, the prompt left up while the gun is busy.
      const { cues } = stand(withGun(empty, 1.6, kind));
      expect(flash()).toBe(0);
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE FIRE");
      tapSpace();
      expect(cues.filter((c) => c.kind === "prop")).toEqual([
        {
          kind: "prop",
          sound: "gun",
          pan: expect.closeTo(0, 6) as number,
          gain: expect.any(Number) as number,
        },
      ]);
      let peak = 0;
      for (let t = 0; t < 6; t++) {
        frames(1);
        peak = Math.max(peak, flash()!);
      }
      expect(peak).toBeGreaterThan(0.3);
      expect(peak).toBeLessThanOrEqual(FLASH_PEAK);
      expect(hud.prompt).toHaveBeenLastCalledWith(null);
      frames(36);
      expect(flash()).toBe(0);
      frames(70);
      expect(hud.prompt).toHaveBeenLastCalledWith("SPACE FIRE");
      // Nothing of the room is gone or posed.
      expect(renderer.setGone).not.toHaveBeenCalled();
      expect(renderer.draw.mock.calls.at(-1)?.[6].poses.size).toBe(0);
    },
  );

  it("flashes at half the strength in a dark room", () => {
    // Mutation caught: the flash of a bright room in the dark, where the
    // same green is much brighter than the room.
    const peakIn = (condition: RoomSpec["condition"]) => {
      const { session } = stand({ ...gunRoom, condition });
      tapSpace();
      let peak = 0;
      for (let t = 0; t < 40; t++) {
        frames(1);
        peak = Math.max(peak, flash()!);
      }
      session.dispose();
      return peak;
    };
    for (const lit of ["clean", "construction", "dim"] as const) {
      const peak = peakIn(lit);
      expect(peak).toBeGreaterThan(0.3);
      expect(peak).toBeLessThanOrEqual(FLASH_PEAK);
    }
    const dark = peakIn("derelict");
    expect(dark).toBeGreaterThan(0.15);
    expect(dark).toBeLessThanOrEqual(FLASH_PEAK_DARK);
  });

  it("fires at most four times in 10 s of Space, never sooner than 3 s apart", () => {
    // Mutation caught: no pause, or one that a press restarts.
    const { cues, sink } = stand();
    // When each shot's cue arrived.
    const fired: number[] = [];
    sink.cue.mockImplementation((c) => {
      cues.push(c);
      if (c.kind === "prop" && c.sound === "gun") fired.push(now);
    });
    const from = now;
    while (now - from < 10_000) {
      // A press every second tick, more than ten a second, so that a pause
      // a tenth short would show.
      tapSpace();
      frames(1);
    }
    expect(fired).toHaveLength(4);
    for (let i = 1; i < fired.length; i++)
      expect(fired[i]! - fired[i - 1]!).toBeGreaterThanOrEqual(
        FLASH_PAUSE_S * 1000 - 1e-6,
      );
  });

  it("keeps the pause into another room with a gun, and drops the flash", () => {
    // Mutations caught: the pause kept by the gun or the room, a flash that
    // goes on into the next place.
    const { session, cues } = stand();
    tapSpace();
    frames(4);
    expect(flash()).toBeGreaterThan(0);
    session.showRoom(withGun(empty, 1.6, "gun-bench"));
    frames(1);
    expect(flash()).toBe(0);
    expect(hud.prompt).toHaveBeenLastCalledWith(null);
    tapSpace();
    expect(shots(cues)).toBe(1);
    frames(FLASH_PAUSE_S * 35);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE FIRE");
    tapSpace();
    expect(shots(cues)).toBe(2);
  });

  it("holds the flash and the pause through a pause", () => {
    // Mutation caught: either of them timed on the wall clock.
    const { session, cues } = stand(gunRoom, { onPause: () => undefined });
    tapSpace();
    frames(10);
    const mid = flash()!;
    expect(mid).toBeGreaterThan(0.1);
    session.pause();
    frames(5);
    now += 60_000;
    session.resume();
    frames(1);
    expect(Math.abs(flash()! - mid)).toBeLessThan(0.05);
    tapSpace();
    expect(shots(cues)).toBe(1);
  });

  it("sends its sound and no flash with reduced motion", () => {
    const reduced = { on: true };
    stubReducedMotion(reduced);
    const { cues } = stand();
    tapSpace();
    for (let t = 0; t < 10; t++) {
      frames(1);
      expect(flash()).toBe(0);
    }
    expect(shots(cues)).toBe(1);
    expect(hud.prompt).toHaveBeenLastCalledWith(null);
    // Nor does it show up when the setting is switched off.
    reduced.on = false;
    frames(1);
    expect(flash()).toBe(0);
  });

  it("does not come back once reduced motion has seen it", () => {
    const reduced = { on: false };
    stubReducedMotion(reduced);
    stand();
    tapSpace();
    frames(3);
    reduced.on = true;
    frames(1);
    expect(flash()).toBe(0);
    reduced.on = false;
    frames(1);
    expect(flash()).toBe(0);
  });

  it("lets a rider off behind a busy gun, as if it were not there", () => {
    // Mutation caught: the busy gun still taking Space.
    const room = withBoard(gunRoom, -1.2);
    const { cues } = stand({ ...room, spawn: { ...room.spawn, yaw: Math.PI } });
    tapSpace();
    turnRound();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE FIRE");
    tapSpace();
    expect(shots(cues)).toBe(1);
    expect(hovers(cues)).toEqual([true]);
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith(null);
    tapSpace();
    expect(hovers(cues)).toEqual([true, false]);
    expect(shots(cues)).toBe(1);
  });
});

describe("the swords", () => {
  const gallery = galleryRoom();
  const found = gallery.curios.find((c) => c.kind === "light-sword")!;
  const hall = heroHallRoom();
  /** An open hall with one sword on nothing, 1.5 m north of the player. */
  const withSword = (variant: number): RoomSpec => {
    const spawn = { x: 11, y: 14, yaw: 0 };
    return {
      ...hall,
      spawn,
      heroes: [],
      decor: [],
      props: [],
      curios: [
        {
          ...found,
          variant,
          x: spawn.x + 0.5,
          y: spawn.y + 0.5 - 1.5 / CELL,
          h: 0.8,
        },
      ],
    };
  };

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function stand(variant = 1, options: Parameters<typeof start>[0] = {}) {
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink, ...options });
    session.showRoom(withSword(variant));
    frames(1);
    return { session, cues };
  }
  const stretch = () => bladeOf(0)?.stretch;

  it.each([1, 2])("draws the blade of variant %i in and out again", (v) => {
    // Mutations caught: the prompt the wrong way round, the wrong sound, a
    // blade that jumps or stops short.
    const { cues } = stand(v);
    expect(bladeOf(0)).toBeUndefined();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RETRACT");
    tapSpace();
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE EXTEND");
    let last = stretch()!;
    expect(last).toBeGreaterThan(0.8);
    for (let t = 0; t < 14; t++) {
      frames(1);
      expect(stretch()!).toBeLessThan(last);
      last = stretch()!;
    }
    frames(2);
    expect(stretch()).toBe(0);
    frames(50);
    expect(stretch()).toBe(0);
    tapSpace();
    frames(5);
    expect(stretch()!).toBeGreaterThan(0.2);
    expect(stretch()!).toBeLessThan(0.7);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RETRACT");
    frames(10);
    expect(bladeOf(0)?.stretch ?? 1).toBe(1);
    const placed = {
      pan: expect.closeTo(0, 6) as number,
      gain: expect.closeTo(0.8, 6) as number,
    };
    expect(cues.filter((c) => c.kind === "prop")).toEqual([
      { kind: "prop", sound: "blade-in", ...placed },
      { kind: "prop", sound: "blade-out", ...placed },
    ]);
    // Only the blade moves: nothing of the room is gone.
    expect(renderer.setGone).not.toHaveBeenCalled();
  });

  it("turns round where it is on a press in the middle", () => {
    // Mutation caught: a press that lets the blade finish first, or starts
    // from one of its ends.
    const { cues } = stand();
    tapSpace();
    frames(7);
    const mid = stretch()!;
    expect(mid).toBeGreaterThan(0.4);
    expect(mid).toBeLessThan(0.65);
    // The press may fall on the next frame's tick.
    tapSpace();
    frames(1);
    const turned = stretch()!;
    expect(Math.abs(turned - mid)).toBeLessThan(0.15);
    frames(2);
    expect(stretch()!).toBeGreaterThan(turned + 0.1);
    expect(stretch()!).toBeLessThan(1);
    frames(8);
    expect(bladeOf(0)?.stretch ?? 1).toBe(1);
    expect(propSounds(cues)).toEqual(["blade-in", "blade-out"]);
  });

  it("switches at once with reduced motion", () => {
    stubReducedMotion({ on: true });
    stand();
    tapSpace();
    expect(stretch()).toBe(0);
    tapSpace();
    expect(bladeOf(0)?.stretch ?? 1).toBe(1);
  });

  it("does not run again once reduced motion has seen it", () => {
    // Mutation caught: the stretch worked out again from the start time when
    // the setting is switched off, in mid run or right after a press.
    const reduced = { on: false };
    stubReducedMotion(reduced);
    stand();
    tapSpace();
    frames(5);
    reduced.on = true;
    frames(1);
    reduced.on = false;
    frames(1);
    expect(stretch()).toBe(0);
    // A press under it, drawn once (the press may fall on the next tick).
    reduced.on = true;
    tapSpace();
    frames(1);
    reduced.on = false;
    frames(1);
    expect(bladeOf(0)?.stretch ?? 1).toBe(1);
  });

  it("holds still in a pause", () => {
    const { session } = stand(1, { onPause: () => undefined });
    tapSpace();
    frames(6);
    const mid = stretch()!;
    session.pause();
    now += 10_000;
    session.resume();
    frames(1);
    expect(Math.abs(stretch()! - mid)).toBeLessThan(0.1);
    // And a press after it starts from where the blade is.
    frames(20);
    tapSpace();
    frames(3);
    expect(stretch()!).toBeGreaterThan(0.1);
    expect(stretch()!).toBeLessThan(0.7);
  });

  it("is out again on the next visit", () => {
    const { session } = stand();
    tapSpace();
    frames(30);
    expect(stretch()).toBe(0);
    session.showRoom(withSword(1));
    frames(1);
    expect(bladeOf(0)).toBeUndefined();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE RETRACT");
  });

  it("offers nothing at a sword without a blade", () => {
    const { cues } = stand(0);
    expect(hud.prompt).not.toHaveBeenCalledWith(
      expect.stringMatching(/^SPACE/),
    );
    tapSpace();
    expect(propSounds(cues)).toEqual([]);
    expect(renderer.draw.mock.calls.at(-1)?.[6].poses.size).toBe(0);
  });
});

describe("the foam can", () => {
  const hall = heroHallRoom();
  const found = hall.curios.find((c) => c.kind === "foam-can")!;
  const spawn = { x: 11, y: 14, yaw: 0 };
  /** An open hall with one can on nothing, 1.2 m north of the player. */
  const withCan: RoomSpec = {
    ...hall,
    spawn,
    fixtures: [],
    heroes: [],
    decor: [],
    props: [],
    curios: [
      { ...found, x: spawn.x + 0.5, y: spawn.y + 0.5 - 1.2 / CELL, h: 0.8 },
    ],
  };

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function stand(options: Parameters<typeof start>[0] = {}) {
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink, ...options });
    session.showRoom(withCan);
    frames(1);
    return { session, cues };
  }
  const lift = () => bladeOf(0)?.offset[1];
  const yaw = () => bladeOf(0)?.yaw;
  const inside = () =>
    renderer.draw.mock.calls.at(-1)?.[6].poses.get(insideKey(0));
  /** The travel each press at the can told the sound of. */
  const travels = (cues: readonly Cue[]) =>
    cues.flatMap((c) => (c.kind === "prop" ? [c.travel] : []));
  const goneCues = (cues: readonly Cue[]) =>
    cues.filter((c) => c.kind === "can-gone").length;
  /** 0.9 s at the tick's rate, a few over for the press's own tick. */
  const WHOLE = Math.ceil(CAN_S * 35) + 3;

  it("starts shut, turns, rises and shuts again, with one sound a press", () => {
    // Mutations caught: the prompt the wrong way round, the wrong sound or
    // two of them, a can that jumps, stops short or rises before it turned.
    const { cues } = stand();
    expect(bladeOf(0)).toBeUndefined();
    expect(inside()).toBeUndefined();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
    tapSpace();
    frames(5);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE CLOSE");
    expect(yaw()!).toBeGreaterThan(0.05);
    expect(lift()).toBe(0);
    expect(inside()).toBeNull();
    let last = 0;
    frames(5);
    // Its twist is at its most here, and goes back while the can rises.
    expect(yaw()!).toBeGreaterThan(0.6);
    for (let t = 0; t < 15; t++) {
      frames(1);
      expect(lift()!).toBeGreaterThan(last);
      last = lift()!;
    }
    frames(WHOLE);
    expect(yaw()).toBeCloseTo(0, 9);
    expect(lift()).toBeCloseTo(0.07, 9);
    expect(inside()).toEqual(REST_POSE);
    expect(propSounds(cues)).toEqual(["can-open"]);
    tapSpace();
    frames(1);
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
    frames(WHOLE);
    expect(bladeOf(0)).toEqual(REST_POSE);
    expect(inside()).toBeNull();
    expect(propSounds(cues)).toEqual(["can-open", "can-close"]);
    expect(renderer.setGone).not.toHaveBeenCalled();
  });

  it("turns round where it is on a press in the middle", () => {
    // Mutation caught: a press that lets the can finish first, or starts
    // from one of its ends.
    const { cues } = stand();
    tapSpace();
    frames(18);
    const mid = lift()!;
    expect(mid).toBeGreaterThan(0.01);
    expect(mid).toBeLessThan(0.06);
    tapSpace();
    frames(1);
    expect(Math.abs(lift()! - mid)).toBeLessThan(0.01);
    frames(4);
    expect(lift()!).toBeLessThan(mid);
    frames(WHOLE);
    expect(bladeOf(0)).toEqual(REST_POSE);
    expect(propSounds(cues)).toEqual(["can-open", "can-close"]);
    // Mutation caught: a click for the whole way after a press midway.
    const [first, second] = travels(cues);
    expect(first).toBeCloseTo(CAN_S, 9);
    expect(second).toBeGreaterThan(0.4);
    expect(second).toBeLessThan(0.6);
  });

  it("changes at once with reduced motion, and does not run later", () => {
    const reduced = { on: true };
    stubReducedMotion(reduced);
    const { cues } = stand();
    tapSpace();
    expect(lift()).toBeCloseTo(0.07, 9);
    expect(travels(cues)).toEqual([0]);
    reduced.on = false;
    frames(1);
    expect(lift()).toBeCloseTo(0.07, 9);
    reduced.on = true;
    tapSpace();
    frames(1);
    expect(lift()).toBe(0);
    expect(inside()).toBeNull();
  });

  it("holds still in a pause", () => {
    const { session } = stand({ onPause: () => undefined });
    tapSpace();
    frames(18);
    const mid = lift()!;
    session.pause();
    now += 10_000;
    session.resume();
    frames(1);
    expect(Math.abs(lift()! - mid)).toBeLessThan(0.01);
  });

  it("is shut again on the next visit", () => {
    const { session, cues } = stand();
    session.showRoom(withCan);
    frames(1);
    // Mutation caught: a can nobody touched said to be gone, or the sound of
    // one that was opened not told that it is.
    expect(goneCues(cues)).toBe(0);
    tapSpace();
    frames(WHOLE);
    expect(lift()).toBeCloseTo(0.07, 9);
    session.showRoom(withCan);
    frames(1);
    expect(goneCues(cues)).toBe(1);
    expect(bladeOf(0)).toBeUndefined();
    expect(inside()).toBeUndefined();
    expect(hud.prompt).toHaveBeenLastCalledWith("SPACE OPEN");
  });

  it("falls silent with the session", () => {
    // Mutation caught: the click of a can that nobody moves any more.
    const { session, cues } = stand();
    tapSpace();
    frames(5);
    session.dispose();
    expect(goneCues(cues)).toBe(1);
  });
});

describe("the start-ups", () => {
  const hall = heroHallRoom();
  const spawn = { x: 11, y: 14, yaw: 0 };
  /** An open hall with nothing in it, the player looking north. */
  const bare: RoomSpec = {
    ...hall,
    spawn,
    fixtures: [],
    heroes: [],
    decor: [],
    props: [],
    curios: [],
  };
  const pocket = galleryRoom().curios.find((c) => c.kind === "pocket-console")!;
  /** The place `ahead` metres in front of the spawn, `side` metres to its right. */
  const spot = (ahead: number, side = 0) => ({
    x: spawn.x + 0.5 + side / CELL,
    y: spawn.y + 0.5 - ahead / CELL,
    turn: 0,
    seed: 1,
  });
  const withPack: RoomSpec = {
    ...bare,
    heroes: [{ ...spot(1.5), kind: "field-pack", variant: 1 }],
  };
  const handheld = (side: number): Curio => ({
    ...pocket,
    ...spot(1.5, side),
    h: 0.8,
  });
  const withHandheld: RoomSpec = { ...bare, curios: [handheld(0)] };
  const tower: Prop = {
    ...spot(1.5),
    kind: "designer-tower",
    variant: 0,
    anchor: "floor",
  };
  const withTower: RoomSpec = { ...bare, props: [tower] };

  /** How many frames outlast `sound`, a few over for the press's own tick. */
  const over = (sound: PropSound) =>
    Math.ceil(patchLength(propPatch(sound)) * 35) + 3;
  const lastPrompt = () => hud.prompt.mock.calls.at(-1)?.[0];
  const terminals = (cues: readonly Cue[]) =>
    cues.filter((c) => c.kind === "terminal").length;

  function stand(
    room: RoomSpec,
    options: Parameters<typeof start>[0] = {},
    pitch = -0.4,
  ) {
    const { cues, sink } = recordSound();
    const session = start({ client: null, sound: sink, ...options });
    session.showRoom(room, { pitch });
    frames(1);
    return { session, cues };
  }

  const CASES = [
    ["pack", withPack, "SPACE POWER"],
    ["handheld", withHandheld, "SPACE START"],
    ["tower", withTower, "SPACE START"],
  ] as const;

  it.each(CASES)(
    "starts the %s with one placed sound, and not again until it ended",
    (sound, room, prompt) => {
      // Mutations caught: no sound, one not placed, a start-up that can be
      // laid over itself, a thing busy for ever or for a shorter time than
      // its patch.
      const { cues } = stand(room);
      expect(lastPrompt()).toBe(prompt);
      tapSpace();
      expect(cues.filter((c) => c.kind === "prop")).toEqual([
        {
          kind: "prop",
          sound,
          pan: expect.closeTo(0, 6) as number,
          gain: expect.any(Number) as number,
        },
      ]);
      frames(1);
      expect(lastPrompt()).toBeNull();
      const length = patchLength(propPatch(sound));
      frames(Math.floor(length * 35) - 4);
      tapSpace();
      expect(propSounds(cues)).toEqual([sound]);
      frames(8);
      expect(lastPrompt()).toBe(prompt);
      tapSpace();
      expect(propSounds(cues)).toEqual([sound, sound]);
      // Nothing is read, and nothing of the room moves.
      expect(hud.reader).not.toHaveBeenCalledWith(expect.anything());
      expect(terminals(cues)).toBe(0);
      expect(renderer.setGone).not.toHaveBeenCalled();
    },
  );

  it("shares one start-up between two handhelds", () => {
    // Mutation caught: a busy time per thing, so two of them sound at once.
    const room = { ...bare, curios: [handheld(-0.25), handheld(0.25)] };
    const { cues } = stand(room);
    tapSpace();
    frames(2);
    expect(lastPrompt()).toBeNull();
    tapSpace();
    expect(propSounds(cues)).toEqual(["handheld"]);
  });

  it("keeps the pack busy into the next room, and no longer than its sound", () => {
    // Mutations caught: a new place that lays a second start-up over the one
    // still playing, or that leaves the pack busy for good.
    const { session, cues } = stand(withPack);
    tapSpace();
    session.showRoom(withPack, { pitch: -0.4 });
    frames(1);
    expect(lastPrompt()).toBeNull();
    tapSpace();
    expect(propSounds(cues)).toEqual(["pack"]);
    frames(over("pack"));
    expect(lastPrompt()).toBe("SPACE POWER");
  });

  it("holds the busy time through a pause", () => {
    // Mutation caught: timed on the wall clock, while the sound stands still.
    const { session, cues } = stand(withPack, { onPause: () => undefined });
    tapSpace();
    frames(5);
    session.pause();
    now += 60_000;
    session.resume();
    frames(1);
    tapSpace();
    expect(propSounds(cues)).toEqual(["pack"]);
    expect(lastPrompt()).toBeNull();
    frames(over("pack"));
    expect(lastPrompt()).toBe("SPACE POWER");
  });

  it("shows the same prompts with no sound to play", () => {
    // Mutation caught: the busy time taken from a sound that was played.
    const session = start({ client: null });
    session.showRoom(withPack, { pitch: -0.4 });
    frames(1);
    tapSpace();
    frames(1);
    expect(lastPrompt()).toBeNull();
    frames(over("pack"));
    expect(lastPrompt()).toBe("SPACE POWER");
  });

  /** The workshop with `kind` standing in front of the player. */
  async function standInPlace(edit: (room: RoomSpec) => RoomSpec) {
    const { cues, sink } = recordSound();
    facing.edit = edit;
    const session = start({
      sound: sink,
      load: () =>
        Promise.resolve({ kind: "engram", place: CANNED_WORKSHOP, folder: "" }),
    });
    session.go(engramAt(CANNED_WORKSHOP.domain, CANNED_WORKSHOP.permalink));
    await flush();
    frames(1);
    return { session, cues };
  }

  /** `built` with nothing but its spawn's surroundings and `more` in it. */
  const only =
    (more: (built: RoomSpec) => Partial<RoomSpec>) =>
    (built: RoomSpec): RoomSpec => ({
      ...built,
      fixtures: [],
      heroes: [],
      decor: [],
      props: [],
      curios: [],
      ...more(built),
    });
  /** The place 0.8 m ahead of the spawn of `built`. */
  const ahead = (built: RoomSpec) => ({
    x: built.spawn.x + 0.5 - (Math.sin(built.spawn.yaw) * 0.8) / CELL,
    y: built.spawn.y + 0.5 - (Math.cos(built.spawn.yaw) * 0.8) / CELL,
    turn: 0,
    seed: 1,
  });

  it("reads the room at a tower, with its start-up in place of the beep", async () => {
    // Mutations caught: the terminal's beep, or both sounds; a tower that is
    // also a prop use, so it opens nothing; a start-up laid over itself; a
    // tower not on offer while it sounds, so the room cannot be read.
    const { session, cues } = await standInPlace(
      only((built) => ({ props: [{ ...tower, ...ahead(built) }] })),
    );
    expect(lastPrompt()).toMatch(/^SPACE READ/);
    tapSpace();
    frames(1);
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: CANNED_WORKSHOP.title }),
    );
    expect(propSounds(cues)).toEqual(["tower"]);
    expect(terminals(cues)).toBe(0);
    // (The press may fall on the next frame's tick.)
    session.closeReader();
    frames(2);
    // Still starting: it reads again, without a second start-up.
    expect(lastPrompt()).toMatch(/^SPACE READ/);
    hud.reader.mockClear();
    tapSpace();
    frames(1);
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: CANNED_WORKSHOP.title }),
    );
    expect(propSounds(cues)).toEqual(["tower"]);
    expect(terminals(cues)).toBe(0);
    session.closeReader();
    frames(over("tower"));
    tapSpace();
    frames(1);
    expect(propSounds(cues)).toEqual(["tower", "tower"]);
    expect(terminals(cues)).toBe(0);
  });

  it("keeps the terminal's beep at every other computer", async () => {
    // Mutation caught: every computer sounding as the tower.
    const { cues } = await standInPlace(
      only((built) => ({
        curios: [
          {
            ...ahead(built),
            kind: "beige-laptop",
            variant: 0,
            h: 0,
          },
        ],
      })),
    );
    tapSpace();
    expect(hud.reader).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: CANNED_WORKSHOP.title }),
    );
    expect(terminals(cues)).toBe(1);
    expect(propSounds(cues)).toEqual([]);
  });
});

describe("what Space means", () => {
  const gallery = galleryRoom();
  const NO_KEYS: ReadonlySet<string> = new Set();
  /** Eye heights: on foot and up on the board. */
  const EYES = [EYE_HEIGHT, EYE_HEIGHT + HOVER_LIFT] as const;

  /**
   * `room` as `spaceTarget` sees it in the session, with everything in it
   * on offer; `place` is what an engram's room was made from.
   */
  const viewOf = (
    room: RoomSpec,
    player: Player,
    eye: number = EYE_HEIGHT,
    place: PlaceInput | null = null,
  ): SpaceView => {
    const computers = computersOf(room, place);
    return {
      room,
      player,
      eye,
      doors: new Map(),
      failed: new Map(),
      boxes: new Map(),
      consoles: gravityConsolesOf(room),
      uses: propUsesOf(room, computers),
      busy: NO_KEYS,
      switched: NO_KEYS,
      computers,
      escape: undefined,
      riding: false,
    };
  };

  /** A player at (x, z) with the view on the point (tx, ty, tz), as far as it tilts. */
  const looking = (
    [x, z]: readonly [number, number],
    [tx, ty, tz]: readonly [number, number, number],
    eye: number,
  ): Player => ({
    x,
    z,
    vx: 0,
    vz: 0,
    bob: 0,
    yaw: Math.atan2(x - tx, z - tz),
    pitch: Math.max(
      -MAX_PITCH,
      Math.min(MAX_PITCH, Math.atan2(ty - eye, Math.hypot(tx - x, tz - z))),
    ),
  });

  describe("in one spot with everything in reach", () => {
    /** The wall the player faces, 2 m off, and the player, looking level. */
    const slot = { x: 8, y: 8, side: "n" } as const;
    const w = wallPoint(slot);
    const player = looking([w.x, w.z + 2], [w.x, 0, w.z], 0);
    const empty: RoomSpec = {
      ...gallery,
      fixtures: [],
      heroes: [],
      props: [],
      curios: [],
      decor: [],
    };
    const fixture = (kind: Fixture["kind"]): Fixture => {
      const found = [
        gallery,
        airlockRoom({ domains: CANNED_DOMAINS, here: null }),
      ]
        .flatMap((r) => r.fixtures)
        .find(
          (f) =>
            f.kind === kind && (f.kind !== "door" || f.style !== "sliding"),
        );
      if (found === undefined) throw new Error(`no ${kind}`);
      return { ...found, slot };
    };
    /** A police box whose front is 1.6 m off and faces the player. */
    const box = ((): Hero => {
      const hall = heroHallRoom();
      const found = hall.heroes.find((h) => h.kind === "police-box")!;
      for (const turn of [0, 1, 2, 3]) {
        const h = { ...found, turn };
        const f = boxFront(h);
        if (f.inward[1] < 0.5) continue;
        return {
          ...h,
          x: h.x + (w.x - f.x) / CELL,
          y: h.y + (w.z + 0.4 - f.z) / CELL,
        };
      }
      throw new Error("no turn faces south");
    })();
    const near = (dz: number) => ({
      x: w.x / CELL,
      y: (w.z + dz) / CELL,
      turn: 0,
      seed: 1,
    });
    const console_: Prop = {
      ...near(0.9),
      kind: "gravity-console",
      variant: 0,
      anchor: "floor",
    };
    const board: Hero = { ...near(1.2), kind: "hoverboard", variant: 0 };
    const cloud: Hero = { ...board, kind: "flying-cloud" };
    const laptop: ComputerPoint = {
      list: "curios",
      index: 0,
      point: { ...w, z: w.z + 1.5 },
      wall: false,
    };

    const gun: Hero = { ...board, kind: "gun-bench" };
    /** A lit sword that a level look takes in. */
    const blade: Curio = {
      ...near(0.3),
      kind: "light-sword",
      variant: 1,
      h: 0.78,
    };

    /** Everything there is, the first in the order the farthest away. */
    const PARTS = {
      way: (v: SpaceView) => with_(v, { fixtures: [fixture("door")] }),
      lift: (v: SpaceView) => with_(v, { fixtures: [fixture("lift")] }),
      terminal: (v: SpaceView) => with_(v, { fixtures: [fixture("terminal")] }),
      box: (v: SpaceView) => with_(v, { heroes: [box] }),
      escape: (v: SpaceView) =>
        with_(v, { escape: { slot, variant: 0, outside: 0, seed: 1 } }),
      reading: (v: SpaceView) => with_(v, { fixtures: [fixture("machine")] }),
      gravity: (v: SpaceView) => with_(v, { props: [console_] }),
      prop: (v: SpaceView) => with_(v, { heroes: [board] }),
      cloud: (v: SpaceView) => with_(v, { heroes: [cloud] }),
      gun: (v: SpaceView) => with_(v, { heroes: [gun] }),
      blade: (v: SpaceView) => with_(v, { curios: [blade] }),
      computer: (v: SpaceView) => ({ ...v, computers: [laptop] }),
      ride: (v: SpaceView) => ({ ...v, riding: true }),
    } satisfies Record<string, (v: SpaceView) => SpaceView>;

    /** `v` with the things of `more` added to its room. */
    function with_(v: SpaceView, more: Partial<RoomSpec>): SpaceView {
      const room: RoomSpec = {
        ...v.room,
        fixtures: [...v.room.fixtures, ...(more.fixtures ?? [])],
        heroes: [...v.room.heroes, ...(more.heroes ?? [])],
        props: [...v.room.props, ...(more.props ?? [])],
        curios: [...v.room.curios, ...(more.curios ?? [])],
        ...(more.escape === undefined ? {} : { escape: more.escape }),
      };
      return {
        ...v,
        room,
        consoles: gravityConsolesOf(room),
        uses: propUsesOf(room, v.computers),
      };
    }
    const targetOf = (...parts: (keyof typeof PARTS)[]) =>
      spaceTarget(
        parts.reduce((v, part) => PARTS[part](v), viewOf(empty, player)),
      );

    it.each([
      ["way", "box", "fixture", /^SPACE OPEN/, "box"],
      ["lift", "box", "fixture", /^SPACE LIFT$/, "box"],
      ["terminal", "box", "fixture", /^SPACE READ/, "box"],
      ["way", "escape", "fixture", /^SPACE OPEN/, "escape"],
      ["terminal", "escape", "fixture", /^SPACE READ/, "escape"],
      ["box", "escape", "box", /^SPACE OPEN$/, "escape"],
      ["box", "reading", "box", /^SPACE OPEN$/, "fixture"],
      ["escape", "reading", "escape", /^SPACE OPEN$/, "fixture"],
      ["escape", "gravity", "escape", /^SPACE OPEN$/, "gravity"],
      ["escape", "blade", "escape", /^SPACE OPEN$/, "prop"],
      ["reading", "gravity", "fixture", /^SPACE READ/, "gravity"],
      ["gravity", "prop", "gravity", /^SPACE GRAVITY$/, "prop"],
      ["gravity", "blade", "gravity", /^SPACE GRAVITY$/, "prop"],
      ["blade", "prop", "prop", /^SPACE RETRACT$/, "prop"],
      ["blade", "cloud", "prop", /^SPACE RETRACT$/, "prop"],
      ["blade", "gun", "prop", /^SPACE RETRACT$/, "prop"],
      ["prop", "computer", "prop", /^SPACE RIDE$/, "computer"],
      ["cloud", "computer", "prop", /^SPACE SEND OFF$/, "computer"],
      ["computer", "ride", "computer", /^SPACE READ/, "offBoard"],
    ] as const)("%s goes before %s", (first, next, kind, prompt, nextKind) => {
      // Mutation caught, one a row: the two swapped, in either order of the
      // room's lists; the loser is always the nearer one.
      for (const both of [
        [first, next],
        [next, first],
      ] as const) {
        const won = targetOf(...both);
        expect(won.kind).toBe(kind);
        expect(won.prompt).toMatch(prompt);
      }
      expect(targetOf(next).kind).toBe(nextKind);
    });

    it("offers what is behind a busy gun as if the gun were not there", () => {
      // Mutation caught: a busy gun that still keeps the computer or the
      // way off the board from Space.
      const gun: Hero = { ...near(1.2), kind: "gun-bench", variant: 0 };
      const target = (busy: boolean, ...parts: (keyof typeof PARTS)[]) => {
        const v = parts.reduce(
          (all, part) => PARTS[part](all),
          with_(viewOf(empty, player), { heroes: [gun] }),
        );
        return spaceTarget({
          ...v,
          busy: busy ? new Set([poseKey("heroes", 0)]) : NO_KEYS,
        }).kind;
      };
      expect(target(false, "computer", "ride")).toBe("prop");
      expect(target(true, "computer", "ride")).toBe("computer");
      expect(target(true, "ride")).toBe("offBoard");
      expect(target(true)).toBe("none");
    });

    it("is nothing on foot with nothing in focus", () => {
      expect(targetOf()).toEqual({ kind: "none", prompt: null });
      expect(targetOf("ride")).toEqual({ kind: "offBoard", prompt: null });
    });

    it("words the hatch by where its lid is going", () => {
      // Mutation caught: the prompt read off the fraction, so a press while
      // the lid moves says the opposite of what the next one does.
      const v = PARTS.escape(viewOf(empty, player));
      const at = (open: number, target: 0 | 1) =>
        spaceTarget({ ...v, escape: { open, target } });
      expect(spaceTarget(v)).toEqual({ kind: "escape", prompt: "SPACE OPEN" });
      expect(at(0.1, 1).prompt).toBe("SPACE CLOSE");
      expect(at(1, 1).prompt).toBe("SPACE CLOSE");
      expect(at(0.9, 0).prompt).toBe("SPACE OPEN");
    });

    it("keeps a way, the hatch and the police box from a small thing looked right at", () => {
      // Mutation caught: the exception for small things taken before the
      // ways, or before the box, also with a terminal in front of the box.
      const handheld: Curio = {
        ...near(0.3),
        kind: "pocket-console",
        variant: 0,
        h: 0.78,
      };
      const aimed = (...parts: (keyof typeof PARTS)[]) => {
        const v = parts.reduce(
          (all, part) => PARTS[part](all),
          with_(viewOf(empty, player), { curios: [handheld] }),
        );
        const at = [w.x, curioMid(handheld), w.z + 0.3] as const;
        const eyed = looking([player.x, player.z], at, EYE_HEIGHT);
        return spaceTarget({ ...v, player: eyed }).kind;
      };
      expect(aimed("terminal")).toBe("prop");
      expect(aimed("reading")).toBe("prop");
      for (const way of ["way", "lift"] as const)
        expect(aimed(way)).toBe("fixture");
      expect(aimed("box")).toBe("box");
      expect(aimed("box", "reading")).toBe("box");
      expect(aimed("box", "terminal")).toBe("fixture");
      expect(aimed("escape")).toBe("escape");
      expect(aimed("escape", "reading")).toBe("escape");
      expect(aimed("escape", "terminal")).toBe("fixture");
      // The exception is for what hangs on a wall: the switch stays first.
      expect(aimed("gravity")).toBe("gravity");
    });
  });

  it("gives a lit sword on the gun's bench to who looks at it, the gun to who looks at that", () => {
    // Mutation caught: the nearer use point taking Space, so the bench's
    // gun is fired at by a player who looks right at the sword beside it.
    const bench = heroHallRoom().heroes.find((h) => h.kind === "gun-bench")!;
    const bare: RoomSpec = {
      ...gallery,
      fixtures: [],
      heroes: [bench],
      props: [],
      curios: [],
      decor: [],
    };
    const top = hostSurfaces(bare).find((s) => s.cls === "bench")!;
    const sword: Curio = {
      ...gallery.curios.find((c) => c.kind === "light-sword")!,
      variant: 1,
      x: (top.box.x0 + top.box.x1) / 2 / CELL,
      y: (top.box.z0 + top.box.z1) / 2 / CELL,
      h: top.h,
    };
    const room = { ...bare, curios: [sword] };
    const gun = propUsesOf(room).find((u) => u.kind === "gun")!;
    const { x, z, inward } = gun.point;
    // In front of the middle of the bench: the gun's use point is nearer.
    const spot = [x + inward[0] * 1.5, z + inward[1] * 1.5] as const;
    const seen = (at: readonly [number, number, number]) =>
      spaceTarget(viewOf(room, looking(spot, at, EYE_HEIGHT))).prompt;
    expect(seen([sword.x * CELL, curioMid(sword), sword.y * CELL])).toBe(
      "SPACE RETRACT",
    );
    expect(seen([x, 1.2, z])).toBe("SPACE FIRE");
  });

  it("finds a sword by its hilt, the blade in or out, beside a terminal", () => {
    // Mutations caught: the hilt left out, taken only once the blade is in,
    // or instead of the middle of the whole sword.
    const terminal: Fixture = {
      ...gallery.fixtures.find((f) => f.kind === "terminal")!,
      slot: { x: 8, y: 8, side: "n" },
    };
    const w = wallPoint(terminal.slot);
    const sword: Curio = {
      ...gallery.curios.find((c) => c.kind === "light-sword")!,
      variant: 1,
      x: (w.x + w.inward[0] * 0.3) / CELL,
      y: (w.z + w.inward[1] * 0.3) / CELL,
      h: 0.78,
    };
    const room: RoomSpec = {
      ...gallery,
      fixtures: [terminal],
      heroes: [],
      props: [],
      curios: [sword],
      decor: [],
    };
    const spot = [w.x + w.inward[0] * 1.5, w.z + w.inward[1] * 1.5] as const;
    const seen = (height: number, switched: ReadonlySet<string>) => {
      const at = [sword.x * CELL, height, sword.y * CELL] as const;
      const player = looking(spot, at, EYE_HEIGHT);
      return spaceTarget({ ...viewOf(room, player), switched }).prompt;
    };
    const hilt = sword.h + SWORD_HILT_MID;
    const drawn = new Set([poseKey("curios", 0)]);
    expect(seen(hilt, drawn)).toBe("SPACE EXTEND");
    expect(seen(curioMid(sword), drawn)).toBe("SPACE EXTEND");
    expect(seen(hilt, NO_KEYS)).toBe("SPACE RETRACT");
    expect(seen(curioMid(sword), NO_KEYS)).toBe("SPACE RETRACT");
  });

  it("offers a sword all the way down its length, and the screen beside it to who looks at that", () => {
    // Mutations caught: a gap between the hilt and the middle of the sword,
    // where the terminal takes the Space; a sword that takes the terminal's.
    const terminal: Fixture = {
      ...gallery.fixtures.find((f) => f.kind === "terminal")!,
      slot: { x: 8, y: 8, side: "n" },
    };
    const w = wallPoint(terminal.slot);
    /** `out` metres in front of the terminal and `aside` metres beside it. */
    const by = (out: number, aside: number) =>
      [
        w.x + w.inward[0] * out + w.along[0] * aside,
        w.z + w.inward[1] * out + w.along[1] * aside,
      ] as const;
    // Where the generator puts one on a terminal's desk.
    const [x, z] = by(0.35, 0.55);
    const sword: Curio = {
      ...gallery.curios.find((c) => c.kind === "light-sword")!,
      variant: 2,
      x: x / CELL,
      y: z / CELL,
      h: 0.78,
    };
    const room: RoomSpec = {
      ...gallery,
      fixtures: [terminal],
      heroes: [],
      props: [],
      curios: [sword],
      decor: [],
    };
    const spot = by(0.35 + 1.1, 0.55);
    for (const [switched, words] of [
      [NO_KEYS, "SPACE RETRACT"],
      [new Set([poseKey("curios", 0)]), "SPACE EXTEND"],
    ] as const) {
      const seen = (player: Player) =>
        spaceTarget({ ...viewOf(room, player), switched }).prompt;
      const ahead = looking(spot, [x, EYE_HEIGHT, z], EYE_HEIGHT);
      for (let down = 3; down <= 30; down += 0.5)
        expect(
          seen({ ...ahead, pitch: (-down * Math.PI) / 180 }),
          `${String(down)} degrees down`,
        ).toBe(words);
      for (const height of [1, 1.15, 1.3, 1.45])
        expect(
          seen(looking(spot, [w.x, height, w.z], EYE_HEIGHT)),
          `the screen at ${String(height)} m`,
        ).toMatch(/^SPACE READ/);
    }
  });

  it.each([
    ["handheld", "terminal"],
    ["sword", "machine"],
  ] as const)(
    "gives a %s on its host to who looks at it, and the %s to who looks ahead",
    (small, host) => {
      // Mutation caught: the thing never on offer, or always.
      const use = propUsesOf(gallery).find((u) => u.kind === small)!;
      const at = [use.point.x, use.mid!, use.point.z] as const;
      const index = gallery.fixtures.findIndex(
        (f) =>
          f.kind === host &&
          Math.hypot(
            wallPoint(f.slot).x - use.point.x,
            wallPoint(f.slot).z - use.point.z,
          ) < 1,
      );
      const w = wallPoint(gallery.fixtures[index]!.slot);
      const spot = [w.x + w.inward[0] * 1.8, w.z + w.inward[1] * 1.8] as const;
      for (const eye of EYES) {
        const ahead = { ...looking(spot, [w.x, 0, w.z], eye), pitch: 0 };
        expect(spaceTarget(viewOf(gallery, ahead, eye))).toMatchObject({
          kind: "fixture",
          focus: { kind: host, index },
        });
        const down = looking(spot, at, eye);
        expect(spaceTarget(viewOf(gallery, down, eye))).toMatchObject({
          kind: "prop",
          use,
        });
      }
    },
  );

  it("can offer every small thing, also where a terminal or a reading wants Space too", () => {
    // Mutation caught: the exception for small things taken out, so their
    // host always takes Space. Where a terminal or a reading has it from a
    // player looking level, at the thing or a little beside it (a lit blade
    // is as high as the eye), only such spots count; a thing nothing of the
    // kind competes with must be on offer from some free spot too.
    const engrams: PlaceInput[] = [
      CANNED_BRIDGE,
      CANNED_WORKSHOP,
      CANNED_HUB,
      ...Array.from({ length: 10 }, (_, i) => ({
        ...CANNED_WORKSHOP,
        permalink: `small-${String(i)}`,
      })),
    ];
    const rooms: readonly (readonly [RoomSpec, PlaceInput | null])[] = [
      [gallery, null],
      [heroHallRoom(), null],
      [liftsHallRoom(), null],
      [variantsHallRoom(), null],
      [generateDeck(CANNED_DECK, 0), null],
      ...engrams.map((place) => [generateRoom(place), place] as const),
    ];
    const seen: string[] = [];
    const alone: string[] = [];
    for (const [r, [room, place]] of rooms.entries()) {
      const blockers = blockersFor(room);
      for (const use of propUsesOf(room, computersOf(room, place))) {
        if (use.mid === null) continue;
        /** What Space means at `spot` with `pitch`, `aside` radians beside the thing. */
        const targetAt = (
          spot: readonly [number, number],
          pitch: number,
          aside = 0,
        ) => {
          const at = looking(spot, [use.point.x, 0, use.point.z], 0);
          return spaceTarget(
            viewOf(
              room,
              { ...at, yaw: at.yaw + aside, pitch },
              EYE_HEIGHT,
              place,
            ),
          );
        };
        const contested: [number, number][] = [];
        const spots: [number, number][] = [];
        for (const out of [0.8, 1.2, 1.6, 2])
          for (let turn = 0; turn < 24; turn++) {
            const a = (turn / 24) * 2 * Math.PI;
            const x = use.point.x + Math.cos(a) * out;
            const z = use.point.z + Math.sin(a) * out;
            const free = freeSpot(room, blockers, x, z);
            if (free?.x !== x || free.z !== z) continue;
            spots.push([x, z]);
            const wanted = [0, 0.35, -0.35].some((aside) => {
              const level = targetAt([x, z], 0, aside);
              return (
                level.kind === "fixture" &&
                (level.focus.kind === "terminal" ||
                  isReadingKind(level.focus.kind))
              );
            });
            if (wanted) contested.push([x, z]);
          }
        const name = `${use.kind} ${String(use.index)} in room ${String(r)}`;
        (contested.length > 0 ? seen : alone).push(name);
        const from = contested.length > 0 ? contested : spots;
        const offers = from.some((spot) => {
          for (let deg = -30; deg <= 30; deg += 2) {
            const target = targetAt(spot, (deg * Math.PI) / 180);
            if (target.kind === "prop" && target.use.index === use.index)
              return true;
          }
          return false;
        });
        expect(offers, name).toBe(true);
      }
    }
    expect(seen.length).toBeGreaterThanOrEqual(3);
    // Mutation caught: the handheld not a use, so no room is looked at for it.
    expect([...seen, ...alone].some((n) => n.startsWith("handheld "))).toBe(
      true,
    );
    expect(alone.length).toBeGreaterThanOrEqual(3);
  });
});
