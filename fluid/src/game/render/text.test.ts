import { afterEach, describe, expect, it, vi } from "vitest";

import { createTextureArray } from "../gl/textureArray";
import { PROP_CATALOGUE } from "../world/props";
import { LAYER_SIZE } from "./layers";
import { NO_SCREEN_STATE } from "./screens";
import { LOOK } from "./looks";
import { LIFT_LINES, SCREEN_LINES } from "../world/lifts";
import { OUTSIDE_SIZE } from "./outside";
import { recordingContext } from "./outside/recorder";
import {
  colours,
  doubled,
  flipRows,
  outsidePainter,
  PICTOGRAM,
  ROWS,
  SIGN_PICTOGRAMS,
  screenPainter,
} from "./text";

describe("flipRows", () => {
  it("turns the image upside down so row 0 is the bottom, as GL expects", () => {
    // 1 x 2 image: top pixel red, bottom pixel blue.
    const data = new Uint8ClampedArray([255, 0, 0, 255, 0, 0, 255, 255]);
    expect(Array.from(flipRows(data, 1, 2))).toEqual([
      0, 0, 255, 255, 255, 0, 0, 255,
    ]);
  });
});

describe("doubled", () => {
  it("makes every pixel four, without smoothing, and turns the rows for GL", () => {
    // 2 x 2 image: red and green over blue and white.
    const [r, g, b, w] = [
      [255, 0, 0, 255],
      [0, 255, 0, 255],
      [0, 0, 255, 255],
      [255, 255, 255, 255],
    ] as const;
    const out = doubled(new Uint8ClampedArray([...r, ...g, ...b, ...w]), 2);
    const rows = [
      [b, b, w, w],
      [b, b, w, w],
      [r, r, g, g],
      [r, r, g, g],
    ];
    expect(Array.from(out)).toEqual(rows.flat(2));
  });
});

describe("outsidePainter", () => {
  afterEach(() => vi.restoreAllMocks());

  it("paints every picture into the same buffers, after the last one was uploaded", () => {
    // Mutation caught: a layer or a mip level allocated for every picture,
    // or a buffer written while what was uploaded from it is still read.
    let value = 0;
    const { ctx } = recordingContext();
    const canvas = new Proxy(ctx, {
      get: (target, name): unknown =>
        name === "getImageData"
          ? () => ({
              data: new Uint8ClampedArray(OUTSIDE_SIZE ** 2 * 4).fill(value),
            })
          : Reflect.get(target, name),
    });
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(canvas);
    // As WebGL does, the stand-in copies the pixels when they are uploaded.
    const uploads: { data: Uint8Array; then: Uint8Array }[] = [];
    const known: Record<string, unknown> = {
      getExtension: () => null,
      texSubImage3D: (...args: unknown[]) => {
        const data = args.at(-1) as Uint8Array;
        uploads.push({ data, then: data.slice() });
      },
    };
    const gl = new Proxy(known, {
      get: (_, name): unknown =>
        known[String(name)] ??
        (/^[A-Z0-9_]+$/.test(String(name)) ? name : () => ({})),
    }) as unknown as WebGL2RenderingContext;
    const array = createTextureArray(gl, 2 * OUTSIDE_SIZE, 1);
    const paint = outsidePainter();
    value = 40;
    array.replaceLayer(0, paint("garden", 0, []));
    const first = uploads.splice(0);
    value = 200;
    array.replaceLayer(0, paint("garden", 1, []));
    expect(first).toHaveLength(9);
    uploads.forEach((u, level) => {
      // A boolean: a diff of two whole pictures takes minutes.
      expect(u.data.buffer === first[level]!.data.buffer).toBe(true);
      expect(new Set(u.then)).toEqual(new Set([200]));
      expect(new Set(first[level]!.then)).toEqual(new Set([40]));
    });
  });
});

describe("screenPainter", () => {
  afterEach(() => vi.restoreAllMocks());

  it("makes one canvas and one array, on the first picture, and turns the rows for GL", () => {
    // Mutation caught: a canvas made with the renderer (a room without a
    // screen would pay for it), one for every screen or every picture, a
    // picture that stands on its head.
    const row = LAYER_SIZE * 4;
    const data = new Uint8ClampedArray(row * LAYER_SIZE);
    const { ctx } = recordingContext();
    const read: number[][] = [];
    const canvas = new Proxy(ctx, {
      get: (target, name): unknown =>
        name === "getImageData"
          ? (_x: number, _y: number, w: number, h: number) => {
              // A copy, as a canvas answers: a picture may read and change
              // a part of itself before the painter reads the whole.
              read.push([w, h]);
              return { data: data.slice(0, 4 * w * h) };
            }
          : Reflect.get(target, name),
    });
    const made = vi
      .spyOn(HTMLCanvasElement.prototype, "getContext")
      .mockReturnValue(canvas);
    const paint = screenPainter();
    expect(made).not.toHaveBeenCalled();
    data.fill(40).fill(90, 0, row);
    const first = paint("defrag", 0, NO_SCREEN_STATE);
    expect(first).toHaveLength(row * LAYER_SIZE);
    expect([first[0], first.at(-1)]).toEqual([40, 90]);
    data.fill(200);
    const second = paint("snow", 1, { line: true });
    expect(second === first).toBe(true);
    expect(new Set(second)).toEqual(new Set([200]));
    expect(read.at(-1)).toEqual([LAYER_SIZE, LAYER_SIZE]);
    expect(made).toHaveBeenCalledTimes(1);
  });
});

describe("PICTOGRAM", () => {
  const entries = Object.entries(PICTOGRAM);

  it("keeps every rect inside [0, 1] and square", () => {
    for (const [key, rect] of entries) {
      expect(rect.uw, key).toBeCloseTo(rect.vh, 10);
      expect(rect.u0).toBeGreaterThanOrEqual(0);
      expect(rect.v0).toBeGreaterThanOrEqual(0);
      expect(rect.u0 + rect.uw).toBeLessThanOrEqual(1);
      expect(rect.v0 + rect.vh).toBeLessThanOrEqual(1);
    }
  });

  it("lands every edge on a whole texel at LAYER_SIZE", () => {
    for (const [key, rect] of entries) {
      for (const edge of [
        rect.u0,
        rect.v0,
        rect.u0 + rect.uw,
        rect.v0 + rect.vh,
      ]) {
        expect(Number.isInteger(edge * LAYER_SIZE), key).toBe(true);
      }
    }
  });

  it("never overlaps two rects", () => {
    for (let i = 0; i < entries.length; i++) {
      for (let j = i + 1; j < entries.length; j++) {
        const [aKey, a] = entries[i] ?? [];
        const [bKey, b] = entries[j] ?? [];
        if (!a || !b) continue;
        const apart =
          a.u0 + a.uw <= b.u0 ||
          b.u0 + b.uw <= a.u0 ||
          a.v0 + a.vh <= b.v0 ||
          b.v0 + b.vh <= a.v0;
        expect(apart, `${String(aKey)} vs ${String(bKey)}`).toBe(true);
      }
    }
  });
});

describe("the key pictogram (M3 C20, C24)", () => {
  it("takes the free tile next to caution", () => {
    // Mutation caught: the key tile missing, or moved onto another tile.
    expect(PICTOGRAM.key).toEqual({ u0: 0.25, v0: 0.25, uw: 0.25, vh: 0.25 });
  });
});

describe("colours", () => {
  it("answers a lift panel's colours, ink apart from background", () => {
    // Mutation caught: the `panel` case missing from the switch, which has
    // no default, so it answers undefined.
    const { background, ink } = colours("panel", LOOK);
    expect(background).toHaveLength(3);
    expect(ink).toHaveLength(3);
    expect(ink).not.toEqual(background);
  });
});

describe("the station screen's text (M3 C20, C24)", () => {
  it("shares the terminal screen's colours, so the glass matches the text", () => {
    // Mutation caught: the `station` case given colours of its own, so the
    // screen's glass (drawn in the screen background) drifts from its text.
    expect(colours("station", LOOK)).toEqual(colours("screen", LOOK));
  });
});

describe("ROWS", () => {
  it("draws every line a lift panel and a station screen are given", () => {
    // Mutation caught: the panel cut to 9 rows (the overflow line and the
    // note lost from every lift panel), the station screen to the
    // terminal's 9 (the airlock directory's last lines lost).
    expect(ROWS.panel).toBe(LIFT_LINES + 2);
    expect(ROWS.station).toBe(SCREEN_LINES);
  });
});

describe("SIGN_PICTOGRAMS", () => {
  it("names six distinct keys of PICTOGRAM, apart from service, portal and door", () => {
    expect(SIGN_PICTOGRAMS.length).toBe(6);
    expect(new Set(SIGN_PICTOGRAMS).size).toBe(6);
    for (const key of SIGN_PICTOGRAMS) {
      expect(Object.keys(PICTOGRAM)).toContain(key);
      expect(["service", "portal", "door"]).not.toContain(key);
    }
  });

  it("has one entry per sign-plate variant", () => {
    expect(SIGN_PICTOGRAMS.length).toBe(PROP_CATALOGUE["sign-plate"].variants);
  });
});
