/**
 * The renderer's textures over a room's life, on a WebGL2 context that only
 * keeps a log: every call answers a fresh object or a yes, and what is
 * uploaded to and deleted from is written down in order. Nothing is drawn;
 * a look at the picture is the stills' job. The text layers need a 2D
 * canvas, which jsdom has not, so they are blank here.
 */

import { describe, expect, it, vi } from "vitest";

import { galleryRoom, heroHallRoom } from "../world/canned";
import { ESCAPE_KEY } from "../world/escape";
import { BLINK_CHANNELS, BLINK_LOW } from "./blink";
import { FLASH_TINT } from "./flash";
import { createRenderer } from "./renderer";
import { contactShadows } from "./shadows";

vi.mock("./text", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./text")>()),
  drawPictogramLayer: () => new Uint8Array(0),
  drawTextLayers: () => [],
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
