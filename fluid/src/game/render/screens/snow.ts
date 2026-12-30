/** The snow on the snow screen's tube: for now a plain mid grey. */

import { LAYER_SIZE } from "../layers";

const GREY = "#808080";

export function snow(ctx: CanvasRenderingContext2D): void {
  ctx.fillStyle = GREY;
  ctx.fillRect(0, 0, LAYER_SIZE, LAYER_SIZE);
}
