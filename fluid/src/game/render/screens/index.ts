/**
 * The live screens: pictures that go on while a room is shown, each on a
 * texture layer of its own (`layerPlan`) and on the glass of the prop or
 * hero that carries it (`place.ts`).
 *
 * A picture is a function of the seconds on the station's clock and of what
 * the session tells it, so the same time gives the same picture. The renderer
 * draws it `SCREEN_FPS` times a second (`screenPainter` in `render/text.ts`),
 * and with reduced motion once, at `screenStillAt`.
 *
 * No picture flashes: `index.test.ts` holds every one of them to at most
 * three changes a second of more than a quarter of its blocks, and to a small
 * step in the brightness of the whole picture.
 */

import { defrag } from "./defrag";
import { snow } from "./snow";

export const SCREEN_IDS = ["defrag", "snow"] as const;
export type ScreenId = (typeof SCREEN_IDS)[number];

/** Pictures a second. */
export const SCREEN_FPS: Record<ScreenId, number> = { defrag: 4, snow: 12 };

/** What the session tells a screen. `line` is true while the snow reads its line. */
export interface ScreenState {
  line: boolean;
}

/** Nothing to tell: no line. */
export const NO_SCREEN_STATE: ScreenState = { line: false };

const PICTURES: Record<
  ScreenId,
  (ctx: CanvasRenderingContext2D, t: number, state: ScreenState) => void
> = { defrag, snow };

const STILL_AT: Record<ScreenId, number> = { defrag: 62.5, snow: 0 };

/** The time a screen is drawn at when it must hold still. */
export function screenStillAt(id: ScreenId): number {
  return STILL_AT[id];
}

/**
 * Draws screen `id` at `t` seconds on a canvas of `LAYER_SIZE`, over whatever
 * was on it.
 */
export function drawScreen(
  ctx: CanvasRenderingContext2D,
  id: ScreenId,
  t: number,
  state: ScreenState,
): void {
  PICTURES[id](ctx, t, state);
}
