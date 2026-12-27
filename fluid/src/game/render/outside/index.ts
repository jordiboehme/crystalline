/**
 * What is behind the escape hatch: one picture for every view of
 * `OUTSIDE_IDS`, drawn on a canvas of `OUTSIDE_SIZE` pixels a side.
 *
 * A picture is a function of the seconds since the hatch was opened, so
 * the same time gives the same picture. The renderer draws it at most
 * `OUTSIDE_FPS` times a second, only while the hatch is open, and puts it
 * twice as large, pixel by pixel, on the pane at the back of the bore
 * (`outsidePainter` in `render/text.ts`). With reduced motion it is drawn
 * once, at `STILL_AT`, when what it shows can be seen.
 *
 * No picture flashes: `index.test.ts` holds every one of them to at most
 * three changes a second of more than a quarter of the pane.
 */

import type { OutsideId } from "../../world/escape";
import { SIDE } from "./brush";
import { crawl } from "./crawl";
import { brickWall, garden, mirror, paintedSky, theEnd } from "./gags";
import {
  blackHole,
  cubeShip,
  fallingWhale,
  lightDome,
  ringWorld,
  saucerShip,
  slabGiant,
  wedgeShip,
  wheelStation,
} from "./space";
import { circuitLand, giantEye, marble, snowGlobe } from "./tiny";

/** The pictures' side in pixels: half a texture layer's. */
export const OUTSIDE_SIZE = SIDE;

/** How often a picture is drawn again while the hatch is open, at most. */
export const OUTSIDE_FPS = 12;

const PICTURES: Record<
  OutsideId,
  (ctx: CanvasRenderingContext2D, t: number, lines: readonly string[]) => void
> = {
  "cube-ship": cubeShip,
  "saucer-ship": saucerShip,
  "black-hole": blackHole,
  "wedge-ship": wedgeShip,
  "slab-giant": slabGiant,
  "wheel-station": wheelStation,
  "ring-world": ringWorld,
  "light-dome": lightDome,
  "falling-whale": fallingWhale,
  "giant-eye": giantEye,
  marble,
  "snow-globe": snowGlobe,
  "circuit-land": circuitLand,
  crawl,
  "brick-wall": brickWall,
  mirror,
  "painted-sky": paintedSky,
  garden,
  "the-end": theEnd,
};

/** The time a view is shown at when it must hold still; 0 for the others. */
const STILL_AT: Partial<Record<OutsideId, number>> = {
  "cube-ship": 60,
  "saucer-ship": 9,
  "wedge-ship": 17,
  "falling-whale": 6.5,
  crawl: 12,
};

/** The time view `id` is drawn at with reduced motion, in seconds. */
export function stillAt(id: OutsideId): number {
  return STILL_AT[id] ?? 0;
}

/**
 * Draws view `id` as it is `t` seconds after the hatch was opened, over
 * whatever was on the canvas. `lines` are the words of the crawl
 * (`crawlLines` in `data/crawl.ts`); every other view leaves them alone.
 */
export function drawOutside(
  ctx: CanvasRenderingContext2D,
  id: OutsideId,
  t: number,
  lines: readonly string[],
): void {
  PICTURES[id](ctx, t, lines);
}
