import { describe, expect, it } from "vitest";

import { PROP_CATALOGUE } from "../world/props";
import { LAYER_SIZE } from "./layers";
import { LOOK } from "./looks";
import { LIFT_LINES, SCREEN_LINES } from "../world/lifts";
import {
  colours,
  doubled,
  flipRows,
  PICTOGRAM,
  ROWS,
  SIGN_PICTOGRAMS,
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
