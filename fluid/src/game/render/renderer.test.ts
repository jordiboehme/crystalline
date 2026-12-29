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
import { createRenderer } from "./renderer";
import { contactShadows } from "./shadows";

/** Every picture outside that was asked for: the view, its time, its words. */
const outside = vi.hoisted(() => ({
  asked: [] as { id: string; t: number; lines: readonly string[] }[],
  pixels: new Uint8Array(256 * 256 * 4),
}));

vi.mock("./text", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./text")>()),
  drawPictogramLayer: () => new Uint8Array(0),
  drawTextLayers: () => [],
  outsidePainter: () => (id: string, t: number, lines: readonly string[]) => {
    outside.asked.push({ id, t, lines });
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
        { poses: new Map(), flash: 0, still },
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
        { poses: new Map(), flash, still: false },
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
  /** The gallery with view `id` behind its hatch. */
  const roomWith = (id: OutsideId): RoomSpec => {
    const room = galleryRoom();
    if (room.escape === undefined) throw new Error("no hatch");
    return {
      ...room,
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
        { poses: new Map(), flash: 0, still },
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
