/**
 * The renderer's textures over a room's life, on a WebGL2 context that only
 * keeps a log: every call answers a fresh object or a yes, and what is
 * uploaded to and deleted from is written down in order. Nothing is drawn;
 * a look at the picture is the stills' job. The text layers need a 2D
 * canvas, which jsdom has not, so they are blank here.
 */

import { describe, expect, it, vi } from "vitest";

import { galleryRoom, heroHallRoom } from "../world/canned";
import { ESCAPE_KEY, OUTSIDE_IDS, type OutsideId } from "../world/escape";
import type { RoomSpec } from "../world/types";
import { BLINK_CHANNELS, BLINK_LOW } from "./blink";
import { FLASH_TINT } from "./flash";
import { layerPlan } from "./layers";
import { stillAt } from "./outside";
import { createRenderer, type Camera } from "./renderer";
import { NO_SCREEN_STATE, screenStillAt, type ScreenState } from "./screens";
import { contactShadows } from "./shadows";

/** Every picture outside that was asked for: the view, its time, its words. */
const outside = vi.hoisted(() => ({
  asked: [] as { id: string; t: number; lines: readonly string[] }[],
  pixels: new Uint8Array(256 * 256 * 4),
}));

/** Every picture of a live screen that was asked for. */
const live = vi.hoisted(() => ({
  asked: [] as { id: string; t: number; line: boolean }[],
}));

vi.mock("./text", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./text")>()),
  drawPictogramLayer: () => new Uint8Array(0),
  drawTextLayers: () => [],
  outsidePainter: () => (id: string, t: number, lines: readonly string[]) => {
    outside.asked.push({ id, t, lines });
    return outside.pixels;
  },
  screenPainter: () => (id: string, t: number, state: { line: boolean }) => {
    live.asked.push({ id, t, line: state.line });
    return outside.pixels;
  },
}));

/**
 * One thing that happened to a texture. An upload says what it was: the
 * hall's whole shadow, the one without its board, or something else (a
 * name, so a failing check does not print fifty thousand texels).
 */
type Entry =
  | { did: "create" | "delete"; texture: object }
  | { did: "upload"; texture: object; what: string };

const hall = heroHallRoom();
const gone = new Set([hall.heroes.findIndex((h) => h.kind === "hoverboard")]);
const whole = contactShadows(hall).texels;
const without = contactShadows(hall, gone).texels;

const same = (a: Uint8Array, b: Uint8Array) =>
  a.length === b.length && a.every((v, i) => v === b[i]);

const nameOf = (bytes: unknown): string =>
  !(bytes instanceof Uint8Array)
    ? "nothing"
    : same(bytes, whole)
      ? "whole"
      : same(bytes, without)
        ? "without the board"
        : "other";

/** A context that logs what happens to its textures, and that log. */
function loggingGl() {
  const log: Entry[] = [];
  let bound: object = {};
  const special: Record<string, unknown> = {
    createTexture: () => {
      const texture = {};
      log.push({ did: "create", texture });
      return texture;
    },
    deleteTexture: (texture: object) => {
      log.push({ did: "delete", texture });
    },
    bindTexture: (_target: unknown, texture: object | null) => {
      bound = texture ?? {};
    },
    texSubImage2D: (...args: unknown[]) => {
      log.push({ did: "upload", texture: bound, what: nameOf(args.at(-1)) });
    },
    getExtension: () => null,
    getShaderParameter: () => true,
    getProgramParameter: () => true,
  };
  const gl = new Proxy(special, {
    get: (known, name) => {
      if (typeof name !== "string") return undefined;
      if (name in known) return known[name];
      // A constant is its own name; anything else is a call that answers
      // an object nobody else holds.
      return /^[A-Z0-9_]+$/.test(name) ? name : () => ({});
    },
  }) as unknown as WebGL2RenderingContext;
  return { gl, log };
}

const make = () => {
  const { gl, log } = loggingGl();
  const renderer = createRenderer(gl, { color: "rgba8", maxLayers: 256 });
  return { renderer, log };
};

describe("setGone", () => {
  it("paints the new shadow before it lets the old one go", () => {
    // Mutations caught: the old texture deleted first (a failure in between
    // would leave the room drawn with a dead texture), the old one never
    // deleted, the gone heroes not handed to the painter.
    expect(same(without, whole)).toBe(false);
    const { renderer, log } = make();
    renderer.setRoom(hall);
    const old = log.at(-1);
    expect(old).toMatchObject({ did: "upload", what: "whole" });
    log.length = 0;
    renderer.setGone(gone);
    expect(log.map((e) => e.did)).toEqual(["create", "upload", "delete"]);
    expect(log[1]).toEqual({
      did: "upload",
      texture: log[0]?.texture,
      what: "without the board",
    });
    expect(log[2]?.texture).toBe(old?.texture);
    expect(log[0]?.texture).not.toBe(old?.texture);
    log.length = 0;
    renderer.setGone(new Set());
    expect(log[1]).toMatchObject({ did: "upload", what: "whole" });
  });

  it("does nothing without a room, nor once disposed", () => {
    // Mutation caught: a shadow painted for a room that is not there.
    const { renderer, log } = make();
    log.length = 0;
    renderer.setGone(gone);
    expect(log).toEqual([]);
    renderer.setRoom(hall);
    renderer.dispose();
    log.length = 0;
    renderer.setGone(gone);
    expect(log).toEqual([]);
  });

  it("is forgotten by the next setRoom, the same room included", () => {
    // Mutation caught: `setRoom` painting without the heroes that were gone.
    const { renderer, log } = make();
    renderer.setRoom(hall);
    renderer.setGone(gone);
    log.length = 0;
    renderer.setRoom(hall);
    expect(log.at(-1)).toMatchObject({ did: "upload", what: "whole" });
  });
});

describe("the escape hatch's light", () => {
  it("is drawn only while the lid is open, flashing, and steady when told to hold still", () => {
    // Mutation caught: `extras.still` not handed on to the movers.
    const { gl } = loggingGl();
    let gains: number[] = [];
    const answers: Record<string, unknown> = {
      getUniformLocation: (_program: unknown, name: string) => name,
      uniform1f: (name: string, v: number) => {
        if (name === "uGain") gains.push(v);
      },
      checkFramebufferStatus: () => "FRAMEBUFFER_COMPLETE",
    };
    const spy = new Proxy(gl, {
      get: (target, name): unknown =>
        answers[name as string] ?? Reflect.get(target, name),
    });
    const room = galleryRoom();
    const renderer = createRenderer(spy, { color: "rgba8", maxLayers: 256 });
    renderer.setRoom(room);
    renderer.resize(320, 200);
    const lows = (open: number, seconds: number, still: boolean) => {
      gains = [];
      renderer.draw(
        { eye: [2, 1.6, 2], yaw: 0, pitch: 0 },
        new Float32Array(room.lights.length),
        seconds,
        new Map([[ESCAPE_KEY, open]]),
        new Map(),
        new Float32Array(BLINK_CHANNELS),
        { poses: new Map(), flash: 0, still, screen: NO_SCREEN_STATE },
      );
      return {
        drawn: gains.length,
        low: gains.filter((g) => g === BLINK_LOW).length,
      };
    };
    const shut = lows(0, 0.7, false);
    const lit = lows(1, 0.2, false);
    const dim = lows(1, 0.7, false);
    const still = lows(1, 0.7, true);
    expect(lit.drawn).toBe(shut.drawn + 1);
    expect(dim).toEqual({ drawn: lit.drawn, low: lit.low + 1 });
    expect(still).toEqual(lit);
  });
});

describe("the flash", () => {
  /** A renderer on a context that writes down the flash's uniforms. */
  const flashing = () => {
    const { gl } = loggingGl();
    const sent: unknown[][] = [];
    const uniform = (name: string, ...values: unknown[]) => {
      if (name.startsWith("uFlash")) sent.push([name, ...values]);
    };
    const answers: Record<string, unknown> = {
      getUniformLocation: (_program: unknown, name: string) => name,
      uniform1f: uniform,
      uniform3f: uniform,
      checkFramebufferStatus: () => "FRAMEBUFFER_COMPLETE",
    };
    const spy = new Proxy(gl, {
      get: (target, name): unknown =>
        answers[name as string] ?? Reflect.get(target, name),
    });
    const renderer = createRenderer(spy, { color: "rgba8", maxLayers: 256 });
    renderer.setRoom(hall);
    renderer.resize(320, 200);
    const draw = (flash: number) =>
      renderer.draw(
        { eye: [2, 1.6, 2], yaw: 0, pitch: 0 },
        new Float32Array(hall.lights.length),
        0,
        new Map(),
        new Map(),
        new Float32Array(BLINK_CHANNELS),
        { poses: new Map(), flash, still: false, screen: NO_SCREEN_STATE },
      );
    return { draw, sent };
  };

  it("sets the flash on every frame, the ones without one too", () => {
    // Mutation caught: the uniform set only while there is a flash, which
    // leaves the last one standing over every later frame.
    const { draw, sent } = flashing();
    for (const flash of [0, 0.4, 0]) {
      sent.length = 0;
      draw(flash);
      expect(sent).toEqual([
        ["uFlashTint", ...FLASH_TINT],
        ["uFlash", flash],
      ]);
    }
  });
});

describe("the view behind the escape hatch", () => {
  /** The gallery with view `id` behind its hatch, without its live screen. */
  const roomWith = (id: OutsideId): RoomSpec => {
    const room = galleryRoom();
    if (room.escape === undefined) throw new Error("no hatch");
    return {
      ...room,
      props: [],
      escape: { ...room.escape, outside: OUTSIDE_IDS.indexOf(id) },
    };
  };

  /** A renderer in `room` that writes down which layers get new pixels. */
  const watching = (room: RoomSpec) => {
    const { gl } = loggingGl();
    const layers: number[] = [];
    const answers: Record<string, unknown> = {
      checkFramebufferStatus: () => "FRAMEBUFFER_COMPLETE",
      texSubImage3D: (...args: unknown[]) => {
        if (args[1] === 0) layers.push(args[4] as number);
      },
    };
    const spy = new Proxy(gl, {
      get: (target, name): unknown =>
        answers[name as string] ?? Reflect.get(target, name),
    });
    const renderer = createRenderer(spy, { color: "rgba8", maxLayers: 256 });
    renderer.setRoom(room);
    renderer.resize(320, 200);
    layers.length = 0;
    outside.asked.length = 0;
    const draw = (seconds: number, open: number | null, still = false) => {
      const before = outside.asked.length;
      renderer.draw(
        { eye: [2, 1.6, 2], yaw: 0, pitch: 0 },
        new Float32Array(room.lights.length),
        seconds,
        new Map(open === null ? [] : [[ESCAPE_KEY, open]]),
        new Map(),
        new Float32Array(BLINK_CHANNELS),
        { poses: new Map(), flash: 0, still, screen: NO_SCREEN_STATE },
      );
      return outside.asked.slice(before);
    };
    return { renderer, draw, layers };
  };

  it("is never drawn while the hatch is shut", () => {
    // Mutation caught: the view drawn on every frame, or once at the start.
    const { draw, layers } = watching(roomWith("garden"));
    for (let i = 0; i < 120; i++) draw(i / 60, i % 2 === 0 ? null : 0);
    expect(outside.asked).toEqual([]);
    expect(layers).toEqual([]);
  });

  it("is drawn at once when the lid moves, then at most 12 times a second, into its own layer", () => {
    // Mutation caught: a view drawn on every frame, a first frame that shows
    // the pane empty, a wrong layer.
    const room = roomWith("garden");
    const { draw, layers } = watching(room);
    expect(draw(5, 0.07)).toEqual([{ id: "garden", t: 0, lines: [] }]);
    for (let i = 1; i <= 120; i++) draw(5 + i / 60, 1);
    expect(outside.asked.length).toBeGreaterThanOrEqual(24);
    expect(outside.asked.length).toBeLessThanOrEqual(25);
    const times = outside.asked.map((a) => a.t);
    expect(times).toEqual([...times].sort((a, b) => a - b));
    expect(times.at(-1)).toBeCloseTo(2, 1);
    const own = layerPlan(room).lookup("outside").layer;
    expect(new Set(layers)).toEqual(new Set([own]));
    expect(layers).toHaveLength(outside.asked.length);
  });

  it("starts from the beginning each time the hatch is opened", () => {
    const { draw } = watching(roomWith("light-dome"));
    draw(1, 1);
    draw(4, 1);
    draw(5, 0);
    expect(draw(9, 0.07)).toEqual([{ id: "light-dome", t: 0, lines: [] }]);
  });

  it("is drawn once with reduced motion, at a time with something to see", () => {
    // Mutation caught: `extras.still` ignored, or the empty first moment.
    const { draw } = watching(roomWith("falling-whale"));
    for (let i = 0; i < 90; i++) draw(i / 60, 1, true);
    expect(outside.asked).toEqual([
      { id: "falling-whale", t: stillAt("falling-whale"), lines: [] },
    ]);
    expect(stillAt("falling-whale")).toBeGreaterThan(0);
  });

  it("takes the crawl's words, also when they come late to a still picture", () => {
    const { renderer, draw } = watching(roomWith("crawl"));
    renderer.setOutside(["ENG"]);
    expect(draw(0, 1, true)[0]?.lines).toEqual(["ENG"]);
    expect(draw(1, 1, true)).toEqual([]);
    renderer.setOutside(["ENG", "FOR BUILDS"]);
    expect(draw(2, 1, true)[0]?.lines).toEqual(["ENG", "FOR BUILDS"]);
    expect(draw(3, 1, true)).toEqual([]);
  });

  it("is drawn again on the new textures after a text change, and goes on in time", () => {
    // `setRoom` makes the layers anew while the lid stays open. Mutation
    // caught: an empty pane until the next twelfth, or for good when still.
    for (const still of [false, true]) {
      const room = roomWith("garden");
      const { renderer, draw } = watching(room);
      draw(0, 1, still);
      draw(3, 1, still);
      renderer.setRoom({ ...room });
      const again = draw(3.001, 1, still);
      expect(again).toHaveLength(1);
      expect(again[0]?.t).toBe(still ? stillAt("garden") : 3);
    }
  });

  it("does nothing in a room without a hatch, nor once disposed", () => {
    const { renderer, draw } = watching(heroHallRoom());
    draw(0, 1);
    expect(outside.asked).toEqual([]);
    renderer.dispose();
    expect(() => {
      renderer.setOutside(["ENG"]);
      draw(1, 1);
    }).not.toThrow();
    expect(outside.asked).toEqual([]);
  });
});

describe("the live screens", () => {
  /**
   * The gallery's room with the screens of `ids` in it and no other, side by
   * side and facing north.
   */
  const roomWith = (...ids: ("defrag" | "snow")[]): RoomSpec => {
    const room = galleryRoom();
    return {
      ...room,
      props: ids.includes("defrag")
        ? room.props
            .filter((p) => p.kind === "designer-tower" && p.variant === 1)
            .map((p) => ({ ...p, x: 10, y: 10, turn: 0 }))
        : [],
      heroes: ids.includes("snow")
        ? hall.heroes
            .filter((h) => h.kind === "snow-screen")
            .map((h) => ({ ...h, x: 11, y: 10, turn: 0 }))
        : [],
    };
  };
  /** 3 m in front of both, looking at them. */
  const BEFORE: Camera = { eye: [21, 1.6, 17], yaw: Math.PI, pitch: 0 };
  /** The same place, looking the other way. */
  const AWAY: Camera = { ...BEFORE, yaw: 0 };

  /** A renderer in `room` that writes down which layers get new pixels. */
  const watching = (room: RoomSpec) => {
    const { gl } = loggingGl();
    const layers: number[] = [];
    const answers: Record<string, unknown> = {
      checkFramebufferStatus: () => "FRAMEBUFFER_COMPLETE",
      texSubImage3D: (...args: unknown[]) => {
        if (args[1] === 0) layers.push(args[4] as number);
      },
    };
    const spy = new Proxy(gl, {
      get: (target, name): unknown =>
        answers[name as string] ?? Reflect.get(target, name),
    });
    const renderer = createRenderer(spy, { color: "rgba8", maxLayers: 256 });
    renderer.setRoom(room);
    renderer.resize(320, 200);
    layers.length = 0;
    live.asked.length = 0;
    const draw = (
      seconds: number,
      {
        still = false,
        line = false,
        camera = BEFORE,
      }: { still?: boolean; line?: boolean; camera?: Camera } = {},
    ) => {
      const before = live.asked.length;
      const screen: ScreenState = { line };
      renderer.draw(
        camera,
        new Float32Array(room.lights.length),
        seconds,
        new Map(),
        new Map(),
        new Float32Array(BLINK_CHANNELS),
        { poses: new Map(), flash: 0, still, screen },
      );
      return live.asked.slice(before);
    };
    return { renderer, draw, layers };
  };

  const count = (id: string) => live.asked.filter((a) => a.id === id).length;

  it("upload nothing in a room without one", () => {
    // Mutation caught: a picture painted for every room.
    const { draw, layers } = watching(roomWith());
    for (let i = 0; i < 120; i++) draw(i / 60, { line: i > 60 });
    expect(live.asked).toEqual([]);
    expect(layers).toEqual([]);
  });

  it.each([0, 1000, 86_400])(
    "upload 12 pictures of snow and 4 of the block map a second, each into its own layer (from %i s)",
    (from) => {
      // Mutation caught: a picture for every frame, one rate for both, a
      // twelfth that falls short by a hair, the layers swapped.
      const room = roomWith("defrag", "snow");
      const { draw, layers } = watching(room);
      for (let i = 0; i < 60; i++) draw(from + i / 60);
      expect(count("snow")).toBe(12);
      expect(count("defrag")).toBe(4);
      const plan = layerPlan(room);
      expect(layers).toEqual(
        live.asked.map((a) => plan.lookup(`screen:${a.id}`).layer),
      );
      const times = live.asked.filter((a) => a.id === "defrag").map((a) => a.t);
      expect(times).toEqual([0, 0.25, 0.5, 0.75].map((t) => from + t));
    },
  );

  it("are painted once with reduced motion, and again only when the line comes or goes", () => {
    // Mutation caught: `still` ignored, the line not looked at, or a picture
    // that moves on when the line flips.
    const { draw } = watching(roomWith("snow"));
    const at = { id: "snow", t: screenStillAt("snow") };
    for (let i = 0; i < 60; i++) draw(i / 60, { still: true });
    expect(live.asked).toEqual([{ ...at, line: false }]);
    for (let i = 60; i < 120; i++) draw(i / 60, { still: true, line: true });
    expect(live.asked).toEqual([
      { ...at, line: false },
      { ...at, line: true },
    ]);
    expect(draw(3, { still: true })).toEqual([{ ...at, line: false }]);
  });

  it.each([
    ["behind the player", AWAY],
    ["left of the view", { ...BEFORE, yaw: Math.PI - 1.6 }],
    ["right of the view", { ...BEFORE, yaw: Math.PI + 1.6 }],
    ["under the view", { ...BEFORE, pitch: 1.4 }],
    ["over the view", { ...BEFORE, pitch: -1.5 }],
    ["seen from the back", { eye: [21, 1.6, 23], yaw: 0, pitch: 0 }],
  ] as [string, Camera][])("are not painted while %s", (_, camera) => {
    // Mutation caught: a set that paints for nobody, twelve times a second.
    const { draw, layers } = watching(roomWith("defrag", "snow"));
    for (let i = 0; i < 60; i++) draw(i / 60, { camera, line: i > 30 });
    expect(live.asked).toEqual([]);
    expect(layers).toEqual([]);
  });

  it("show the picture that is due in the first frame in view", () => {
    // Mutation caught: the old picture for up to a quarter of a second after
    // the player turned round, or for good while it holds still.
    for (const still of [false, true]) {
      const { draw } = watching(roomWith("snow"));
      draw(1, { still });
      for (let i = 0; i < 60; i++)
        draw(1 + i / 60, { still, line: true, camera: AWAY });
      expect(live.asked).toHaveLength(1);
      const t = still ? screenStillAt("snow") : 2;
      expect(draw(2.01, { still, line: true })).toEqual([
        { id: "snow", t, line: true },
      ]);
    }
  });

  it("show their picture on turning to a set that was out of view from the start", () => {
    // Mutation caught: a picture written down as shown though it was never
    // painted, which leaves a still glass empty for good.
    for (const still of [false, true]) {
      const { draw } = watching(roomWith("snow"));
      expect(draw(1, { still, camera: AWAY })).toEqual([]);
      const t = still ? screenStillAt("snow") : 1;
      expect(draw(1.01, { still })).toEqual([{ id: "snow", t, line: false }]);
    }
  });

  it("are not painted again for a look away within one picture", () => {
    const { draw } = watching(roomWith("snow"));
    draw(1);
    draw(1.01, { camera: AWAY });
    expect(draw(1.02)).toEqual([]);
  });

  it("are painted each by its own place, and with a corner in view", () => {
    // Mutation caught: one answer for every screen, or a glass that counts
    // only while its middle is in view.
    const { draw } = watching(roomWith("defrag", "snow"));
    const ids = (yaw: number) => {
      const asked = draw(yaw * 100, { camera: { ...BEFORE, yaw } });
      return asked.map((a) => a.id);
    };
    expect(ids(Math.PI)).toEqual(["defrag", "snow"]);
    // Half the view is 48 degrees wide; east of south is a larger yaw.
    const seen = Array.from({ length: 40 }, (_, i) => ids(Math.PI + i / 20));
    expect(seen).toContainEqual(["snow"]);
    expect(seen.at(-1)).toEqual([]);
  });

  it("show the line at once, between two pictures", () => {
    // Mutation caught: the line held back until the next twelfth.
    const { draw } = watching(roomWith("snow"));
    draw(1);
    expect(draw(1.01, { line: true })).toEqual([
      { id: "snow", t: 1, line: true },
    ]);
    expect(draw(1.02, { line: true })).toEqual([]);
  });

  it("are painted again on the new textures, and never for a room that was left", () => {
    // Mutation caught: a pane left empty by `setRoom`, for good when still,
    // or the old room's layer written in the new one's array.
    for (const still of [false, true]) {
      const room = roomWith("defrag");
      const { renderer, draw } = watching(room);
      expect(draw(1, { still })).toHaveLength(1);
      expect(draw(1.01, { still })).toHaveLength(0);
      renderer.setRoom({ ...room });
      expect(draw(1.02, { still })).toHaveLength(1);
      renderer.setRoom(roomWith());
      expect(draw(2, { still })).toEqual([]);
      renderer.dispose();
      expect(draw(3, { still })).toEqual([]);
    }
  });
});
