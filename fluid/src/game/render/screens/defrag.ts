/** The block map on the monitor beside the designer tower: for now its plain blue ground. */

import { LAYER_SIZE } from "../layers";

/** The blue of a text screen. */
const GROUND = "#0000a8";

export function defrag(ctx: CanvasRenderingContext2D): void {
  ctx.fillStyle = GROUND;
  ctx.fillRect(0, 0, LAYER_SIZE, LAYER_SIZE);
}
