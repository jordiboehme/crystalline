import { describe, expect, it } from "vitest";

import { OUTSIDE_IDS, type OutsideId } from "../../world/escape";
import { SIDE } from "./brush";
import { OUTSIDE_FPS, OUTSIDE_SIZE, drawOutside, stillAt } from "./index";
import { paintingContext, recordingContext } from "./recorder";

const LINES = [
  "ENG",
  "ROUTE HERE FOR BUILDS",
  "ALSO FOR CI AND THE RELEASES OF EVERY SERVICE WE RUN",
];

/** What view `id` calls on a context at `t`. */
function callsOf(id: OutsideId, t: number) {
  const { ctx, calls } = recordingContext();
  drawOutside(ctx, id, t, LINES);
  return calls;
}

/** View `id` painted at `t`, one sample every `step` pixels. */
function painted(id: OutsideId, t: number, step = 1): Uint8Array {
  const { ctx, pixels } = paintingContext(step);
  drawOutside(ctx, id, t, LINES);
  return pixels;
}

/** A sample counts as changed from a tenth of the full range, in any colour. */
const SEEN = 26;

/**
 * The share of the round view that differs between two pictures. The corners
 * of the square are outside the bore, so nobody sees them.
 */
function changed(a: Uint8Array, b: Uint8Array): number {
  const side = Math.round(Math.sqrt(a.length / 3));
  let n = 0;
  let seen = 0;
  for (let i = 0; i < a.length; i += 3) {
    const x = ((i / 3) % side) + 0.5 - side / 2;
    const y = Math.floor(i / 3 / side) + 0.5 - side / 2;
    if (x * x + y * y > (side / 2) ** 2) continue;
    seen++;
    if (
      Math.abs(a[i]! - b[i]!) >= SEEN ||
      Math.abs(a[i + 1]! - b[i + 1]!) >= SEEN ||
      Math.abs(a[i + 2]! - b[i + 2]!) >= SEEN
    )
      n++;
  }
  return n / seen;
}

/** The most jumps of more than a quarter of the pane within one second. */
function jumpsPerSecond(frame: (i: number) => Uint8Array, frames: number) {
  const jumps: number[] = [];
  let before = frame(0);
  for (let i = 1; i < frames; i++) {
    const next = frame(i);
    if (changed(before, next) > 0.25) jumps.push(i);
    before = next;
  }
  return Math.max(
    0,
    ...jumps.map((i) => jumps.filter((j) => j >= i && j < i + 12).length),
  );
}

describe("the views outside", () => {
  it("fill a canvas that goes twice into a layer", () => {
    expect(OUTSIDE_SIZE).toBe(SIDE);
    expect(256 % OUTSIDE_SIZE).toBe(0);
    expect(OUTSIDE_FPS).toBe(12);
  });

  it.each(OUTSIDE_IDS)(
    "%s draws something at any time, always the same",
    (id) => {
      // Mutation caught: a picture left out, one drawn with a random number or
      // the clock, a radius that goes negative on the way.
      for (const t of [0, 0.5, 3, 7.9, 15, 29.9, 40, 61, 300]) {
        const calls = callsOf(id, t);
        expect(calls.length).toBeGreaterThanOrEqual(10);
        expect(callsOf(id, t)).toEqual(calls);
        for (const args of calls)
          for (const a of args)
            if (typeof a === "number") expect(Number.isFinite(a)).toBe(true);
        expect(() => painted(id, t, 4)).not.toThrow();
      }
    },
  );

  it.each(OUTSIDE_IDS)("%s covers what was there before it", (id) => {
    // Mutation caught: a view without a background, which would show the
    // view before it.
    const { ctx, calls } = recordingContext();
    drawOutside(ctx, id, 1, LINES);
    const first = calls.find(([name]) => name !== "set");
    const wall = ["mirror", "painted-sky", "garden"].includes(id);
    if (!wall) expect(first).toEqual(["fillRect", 0, 0, SIDE, SIDE]);
    const { ctx: onPink, pixels } = paintingContext();
    onPink.fillStyle = "#ff00ff";
    onPink.fillRect(0, 0, SIDE, SIDE);
    drawOutside(onPink, id, 1, LINES);
    let pink = 0;
    for (let i = 0; i < pixels.length; i += 3)
      if (pixels[i] === 255 && pixels[i + 1] === 0 && pixels[i + 2] === 255)
        pink++;
    expect(pink).toBe(0);
  });

  it("are all different", () => {
    const shown = OUTSIDE_IDS.map((id) => painted(id, stillAt(id), 2));
    shown.forEach((a, i) =>
      shown.slice(i + 1).forEach((b) => {
        expect(changed(a, b)).toBeGreaterThan(0.05);
      }),
    );
  });

  it("counts only what is inside the round view", () => {
    // Mutation caught: the corners, which nobody sees, counted into the
    // pane, so that a quarter of what a person sees passes the limit.
    const n = 32;
    const dark = new Uint8Array(3 * n * n);
    const lit = (inside: (x: number, y: number) => boolean) => {
      const out = dark.slice();
      for (let y = 0; y < n; y++)
        for (let x = 0; x < n; x++)
          if (inside(x, y)) out.fill(255, 3 * (y * n + x), 3 * (y * n + x) + 3);
      return out;
    };
    const round = (x: number, y: number) =>
      Math.hypot(x + 0.5 - n / 2, y + 0.5 - n / 2) <= n / 2;
    expect(
      changed(
        dark,
        lit((x, y) => !round(x, y)),
      ),
    ).toBe(0);
    expect(changed(dark, lit(round))).toBe(1);
    // 9 of the 32 rows: 28 in 100 of the square, more of the circle's rows.
    expect(
      changed(
        dark,
        lit((_, y) => y >= 12 && y < 20),
      ),
    ).toBeGreaterThan(0.3);
  });

  it("finds a picture that flashes", () => {
    // The check below, on a pane that goes black and white 6 times a second
    // and on one that does so once a second.
    const plain = (v: number) => new Uint8Array(3 * 64).fill(v);
    expect(jumpsPerSecond((i) => plain(i % 2 === 0 ? 0 : 255), 60)).toBe(12);
    expect(
      jumpsPerSecond((i) => plain(Math.floor(i / 12) % 2 === 0 ? 0 : 255), 60),
    ).toBe(1);
  });

  it.each(OUTSIDE_IDS)(
    "%s never changes a quarter of the pane more than three times a second",
    (id) => {
      // Binding, for people whom flashing light makes ill. Mutation caught:
      // a dome whose whole sky lights up with a lamp, a blink every frame.
      const frames = 62 * OUTSIDE_FPS;
      expect(
        jumpsPerSecond((i) => painted(id, i / OUTSIDE_FPS, 4), frames),
      ).toBeLessThanOrEqual(3);
    },
    30_000,
  );

  it("holds still at a time when there is something to see", () => {
    // Mutation caught: the passing and the falling ones held at 0 seconds,
    // when they are not there yet.
    for (const id of ["saucer-ship", "wedge-ship", "falling-whale"] as const) {
      expect(changed(painted(id, 0), painted(id, stillAt(id)))).toBeGreaterThan(
        0.08,
      );
    }
  });
});
