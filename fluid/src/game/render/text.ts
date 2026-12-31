/**
 * Text and pictograms, drawn on a 2D canvas and uploaded as texture layers.
 *
 * Only the browser has a 2D canvas (jsdom does not), so everything here but
 * `flipRows` runs in the game and is checked by eye. Canvases are created on
 * call, never at import, so a test can import the module safely.
 *
 * WebGL2 refuses `UNPACK_FLIP_Y_WEBGL` for 3D texture uploads from a byte
 * array, and a canvas's first row is its top while a texture's first row is
 * its bottom, so every layer is flipped here, once, on the CPU.
 *
 * A text layer is square but its quad is not: the text is drawn stretched
 * vertically by the quad's aspect and the quad squeezes it back. Labels
 * share a layer six to a layer, each drawn into its own row with the same
 * squeeze per row, as `layerPlan` in `layers.ts` lays them out. Terminals
 * are green phosphor on dark glass.
 *
 * A line that starts with `KEY_MARK` (M3 C20, C24) is drawn with the key
 * pictogram (`SIGNS.key`) in front of it, one glyph wide and as tall as the
 * line, in the line's own colour; the mark itself is never drawn. A lift's
 * call panel (`panel`) lists up to `LIFT_LINES` stops and two more lines
 * in amber on black, with no heading. A station wall screen (`station`)
 * is drawn in the terminal's style, `SCREEN_LINES` rows on a wide quad.
 *
 * A terminal's screen, the placard and a poster wrap: the text keeps the
 * kind's glyph size, its first line is the heading row and the rest fills the
 * body rows, each line reduced to its text (a link shows its words) and
 * wrapped at word boundaries to the columns that fit (`fitRows`); a row cut
 * for want of room ends with `CUT_MARK`. A terminal that shows a handle
 * (`footer`) gives its last row to it, in reverse video, and the body wraps
 * into one row fewer. A lift's panel and a station screen
 * keep one row per line.
 *
 * The view behind the escape hatch is no text, but its pixels go the same
 * way (`outsidePainter`): `drawTextLayers` leaves its layer alone, and the
 * renderer fills it while the hatch is open. The live screens go that way too
 * (`screenPainter`), as long as their room is shown.
 */

import type { OutsideId } from "../world/escape";
import { LIFT_LINES, SCREEN_LINES } from "../world/lifts";
import {
  ASPECT,
  KEY_MARK,
  LAYER_SIZE,
  ROW_HEIGHT,
  isPicture,
  type LayerPlan,
  type TextKind,
  type TextRequest,
} from "./layers";
import { fitRows } from "../textFlow";
import type { Look, Rgb } from "./looks";
import { OUTSIDE_SIZE, drawOutside } from "./outside";
import { drawScreen, type ScreenId, type ScreenState } from "./screens";

/** The kinds that are words: every one but the pictures (`isPicture`). */
type WordKind = Exclude<TextKind, "outside" | "live">;

/** A request for words. */
type WordRequest = TextRequest & { kind: WordKind };

/** RGBA rows in reverse order, written into `out`, which is answered. */
export function flipRows(
  data: Uint8ClampedArray | Uint8Array,
  width: number,
  height: number,
  out: Uint8Array = new Uint8Array(width * height * 4),
): Uint8Array {
  const row = width * 4;
  for (let y = 0; y < height; y++) {
    out.set(data.subarray(y * row, (y + 1) * row), (height - 1 - y) * row);
  }
  return out;
}

function css([r, g, b]: Rgb): string {
  return `rgb(${Math.round(r * 255)} ${Math.round(g * 255)} ${Math.round(b * 255)})`;
}

function canvas2d(size: number, settings?: CanvasRenderingContext2DSettings) {
  const canvas = document.createElement("canvas");
  canvas.width = size;
  canvas.height = size;
  const ctx = canvas.getContext("2d", settings);
  if (ctx === null) throw new Error("no 2D canvas");
  return ctx;
}

function pixels(ctx: CanvasRenderingContext2D, size: number): Uint8Array {
  return flipRows(ctx.getImageData(0, 0, size, size).data, size, size);
}

/**
 * The colours of a kind of text in a look: its background and its ink. A
 * model that frames a text quad in glass of its own (the station screen)
 * reads the background here, so the glass and the text layer agree.
 */
export function colours(
  kind: WordKind,
  look: Look,
): { background: Rgb; ink: Rgb } {
  switch (kind) {
    case "screen":
    case "station":
      return {
        background: look.palette.screen,
        ink: look.palette.screenText,
      };
    case "placard":
    case "poster":
      return { background: [0.12, 0.12, 0.12], ink: [0.95, 0.95, 0.9] };
    case "hatch":
      // Stencil amber on black, like the hazard stripes around a hatch.
      return { background: [0.05, 0.05, 0.06], ink: [1, 0.78, 0.2] };
    case "label":
      return { background: [0.05, 0.05, 0.06], ink: [1, 1, 1] };
    case "panel":
      // A lift's call panel: amber stop names on black, like a lit floor
      // indicator.
      return { background: [0.03, 0.03, 0.035], ink: [1, 0.72, 0.28] };
  }
}

/**
 * How many lines a whole-layer kind shows: the rows it is cut into. A
 * lift's panel shows every stop it lists, the overflow line and the note;
 * a station screen every one of its `SCREEN_LINES`.
 */
export const ROWS: Record<Exclude<WordKind, "label" | "hatch">, number> = {
  screen: 9,
  placard: 5,
  poster: 5,
  panel: LIFT_LINES + 2,
  station: SCREEN_LINES,
};

/**
 * True for the kinds drawn in a terminal's style: a reverse-video heading
 * and scanlines (a terminal's screen and a station screen).
 */
function crt(kind: WordKind): boolean {
  return kind === "screen" || kind === "station";
}

/**
 * Draws one line of a multi-line request at `(x, y)` in the logical space,
 * its glyphs `px` tall, at most `width` wide, in `colour`. A line starting
 * with `KEY_MARK` gets the key pictogram first, a `px` square in the same
 * colour, and the rest of the line starts one glyph width in.
 */
function drawLine(
  ctx: CanvasRenderingContext2D,
  line: string,
  x: number,
  y: number,
  px: number,
  width: number,
  colour: string,
) {
  ctx.fillStyle = colour;
  if (!line.startsWith(KEY_MARK)) {
    ctx.fillText(line, x, y, width);
    return;
  }
  ctx.save();
  ctx.translate(x, y);
  ctx.scale(px / 16, px / 16);
  ctx.strokeStyle = colour;
  SIGNS.key(ctx);
  ctx.restore();
  ctx.fillText(line.slice(KEY_MARK.length), x + px, y, width - px);
}

/**
 * Draws one request into the band `top` to `top + height` of a square
 * canvas of side `size`: a whole layer is the full height, a label its row.
 * The band is filled with the request's background and clipped, so a tall
 * glyph never spills into the next row. Inside the band the text is laid
 * out in a logical space `size` wide and `size / aspect` tall, stretched
 * vertically to fill the band, which the quad of that aspect squeezes back.
 */
function drawRequest(
  ctx: CanvasRenderingContext2D,
  request: WordRequest,
  look: Look,
  size: number,
  top: number,
  height: number,
) {
  const aspect = ASPECT[request.kind];
  const logicalHeight = size / aspect;
  const lines = request.lines;
  const { background, ink } = colours(request.kind, look);

  ctx.save();
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.beginPath();
  ctx.rect(0, top, size, height);
  ctx.clip();
  ctx.fillStyle = css(background);
  ctx.fillRect(0, top, size, height);
  ctx.setTransform(1, 0, 0, height / logicalHeight, 0, top);
  ctx.fillStyle = css(ink);
  ctx.textBaseline = "top";

  if (request.kind === "label" || request.kind === "hatch") {
    const text = (lines[0] ?? "").toUpperCase();
    let px = logicalHeight * 0.7;
    ctx.font = `bold ${px}px ui-monospace, Menlo, Consolas, monospace`;
    while (ctx.measureText(text).width > size * 0.92 && px > 6) {
      px -= 1;
      ctx.font = `bold ${px}px ui-monospace, Menlo, Consolas, monospace`;
    }
    ctx.textAlign = "center";
    ctx.fillText(text, size / 2, (logicalHeight - px) / 2);
  } else {
    const rows = ROWS[request.kind];
    const px = logicalHeight / (rows + 1);
    const glyph = px * 0.85;
    const wraps =
      request.kind === "screen" ||
      request.kind === "placard" ||
      request.kind === "poster";
    let shown: string[];
    if (wraps) {
      ctx.font = `${glyph}px ui-monospace, Menlo, Consolas, monospace`;
      const columns = Math.max(
        1,
        Math.floor((size - px) / ctx.measureText("M").width),
      );
      shown = [
        ...fitRows([lines[0] ?? ""], columns, 1),
        ...fitRows(
          lines.slice(1),
          columns,
          request.footer === undefined ? rows - 1 : rows - 2,
        ),
      ];
    } else {
      shown = lines.slice(0, rows);
    }
    shown.forEach((line, i) => {
      const heading = i === 0 && request.kind !== "panel";
      ctx.font = `${heading ? "bold " : ""}${glyph}px ui-monospace, Menlo, Consolas, monospace`;
      if (heading && crt(request.kind)) {
        // Headings in reverse video, as the CRT reader will draw them.
        ctx.fillStyle = css(ink);
        ctx.fillRect(px * 0.3, px * 0.4, size - px * 0.6, px);
        drawLine(
          ctx,
          line,
          px * 0.5,
          px * 0.5,
          glyph,
          size - px,
          css(background),
        );
      } else {
        drawLine(
          ctx,
          line,
          px * 0.5,
          px * (0.5 + i * 1.05),
          glyph,
          size - px,
          css(ink),
        );
      }
    });
    if (request.footer !== undefined && crt(request.kind)) {
      // A handle line: the screen's last row, in reverse video.
      const y = px * (0.5 + (rows - 1) * 1.05);
      ctx.fillStyle = css(ink);
      ctx.fillRect(px * 0.3, y - px * 0.1, size - px * 0.6, px);
      drawLine(
        ctx,
        request.footer,
        px * 0.5,
        y,
        glyph,
        size - px,
        css(background),
      );
    }
    if (crt(request.kind)) {
      // Scanlines.
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.fillStyle = "rgb(0 0 0 / 0.25)";
      for (let y = top; y < top + height; y += 3) ctx.fillRect(0, y, size, 1);
    }
  }
  ctx.restore();
}

/**
 * One text layer's pixels: which layer of the texture array it fills and
 * its RGBA bytes, flipped for upload.
 */
export interface TextLayer {
  layer: number;
  pixels: Uint8Array;
}

/**
 * Every text layer of a plan drawn for a look, one canvas per layer: a
 * terminal screen, a poster, the placard, a lift's call panel or a
 * station screen each fill their own layer alone, and the labels that
 * share a layer (a door, a portal, a machine tag, an exit or a hatch) are
 * drawn each into its row (`ROW_HEIGHT` texels at `row * ROW_HEIGHT` from
 * the top), the rows below the last label left dark. Layers come back in
 * ascending order, each once. The view behind an escape hatch and the live
 * screens are not among them.
 */
export function drawTextLayers(
  plan: LayerPlan,
  look: Look,
  size: number,
): TextLayer[] {
  const byLayer = new Map<number, WordRequest[]>();
  const isWords = (r: TextRequest): r is WordRequest => !isPicture(r.kind);
  for (const request of plan.text.filter(isWords)) {
    const layer = plan.lookup(request.key).layer;
    const list = byLayer.get(layer) ?? [];
    list.push(request);
    byLayer.set(layer, list);
  }
  return [...byLayer.entries()]
    .sort(([a], [b]) => a - b)
    .map(([layer, requests]) => {
      const ctx = canvas2d(size);
      ctx.fillStyle = "#000";
      ctx.fillRect(0, 0, size, size);
      for (const request of requests) {
        if (request.row === null) {
          drawRequest(ctx, request, look, size, 0, size);
        } else {
          const rowHeight = (ROW_HEIGHT * size) / LAYER_SIZE;
          drawRequest(
            ctx,
            request,
            look,
            size,
            request.row * rowHeight,
            rowHeight,
          );
        }
      }
      return { layer, pixels: pixels(ctx, size) };
    });
}

/**
 * An RGBA picture `side` pixels wide and high as one of twice that side,
 * each pixel four times and none blended with its neighbour, its rows
 * turned over for upload (`flipRows`). It is written into `into`, which is
 * answered.
 */
export function doubled(
  data: Uint8ClampedArray,
  side: number,
  into: Uint8Array = new Uint8Array(16 * side * side),
): Uint8Array {
  const from = new Uint32Array(data.buffer, data.byteOffset, side * side);
  const out = new Uint32Array(into.buffer, into.byteOffset, 4 * side * side);
  const wide = 2 * side;
  for (let y = 0; y < side; y++) {
    const row = 2 * (side - 1 - y) * wide;
    for (let x = 0; x < side; x++) {
      const pixel = from[y * side + x] ?? 0;
      out[row + 2 * x] = pixel;
      out[row + 2 * x + 1] = pixel;
    }
    out.copyWithin(row + wide, row, row + wide);
  }
  return into;
}

/**
 * A function that answers the layer's pixels for a view outside at a time,
 * with the words of the crawl (`drawOutside`). It keeps its one canvas and
 * its one array of pixels, both made on the first call, so a room whose hatch
 * stays shut costs nothing. Every call answers that same array, so it must be
 * uploaded before the next one.
 */
export function outsidePainter(): (
  id: OutsideId,
  t: number,
  lines: readonly string[],
) => Uint8Array {
  let ctx: CanvasRenderingContext2D | null = null;
  let layer: Uint8Array | undefined;
  return (id, t, lines) => {
    ctx ??= canvas2d(OUTSIDE_SIZE, { willReadFrequently: true });
    drawOutside(ctx, id, t, lines);
    layer ??= new Uint8Array(16 * OUTSIDE_SIZE * OUTSIDE_SIZE);
    return doubled(
      ctx.getImageData(0, 0, OUTSIDE_SIZE, OUTSIDE_SIZE).data,
      OUTSIDE_SIZE,
      layer,
    );
  };
}

/**
 * A function that answers the layer's pixels for a live screen at a time
 * (`drawScreen`). Like `outsidePainter` it keeps one canvas and one array of
 * pixels, for every screen, both made on the first call, so a room without a
 * screen costs nothing, and what it answers must be uploaded before the next
 * call.
 */
export function screenPainter(): (
  id: ScreenId,
  t: number,
  state: ScreenState,
) => Uint8Array {
  let ctx: CanvasRenderingContext2D | null = null;
  let layer: Uint8Array | undefined;
  return (id, t, state) => {
    ctx ??= canvas2d(LAYER_SIZE, { willReadFrequently: true });
    drawScreen(ctx, id, t, state);
    layer ??= new Uint8Array(4 * LAYER_SIZE * LAYER_SIZE);
    return flipRows(
      ctx.getImageData(0, 0, LAYER_SIZE, LAYER_SIZE).data,
      LAYER_SIZE,
      LAYER_SIZE,
      layer,
    );
  };
}

/**
 * A pictogram's place in the pictogram layer (`LAYER.pictogram`), as the uv
 * rectangle `kit.panel` takes: `(u0, v0)` its bottom-left corner in texture
 * space (v 0 at the bottom, as `flipRows` uploads it) and `uw` by `vh` its
 * size.
 */
export interface PictogramRect {
  u0: number;
  v0: number;
  uw: number;
  vh: number;
}

/**
 * The pictogram set, a 4 by 4 sheet of square tiles in the one pictogram
 * layer, so a square plate shows its sign undistorted: `service`, `portal`
 * and `door` keep their milestone 1 tiles across the top two rows, the six
 * sign-plate pictograms (`SIGN_PICTOGRAMS`) fill the row after them, the
 * `key` of a private domain (M3 C20, C24) sits beside `caution`, and six
 * tiles stay dark for later signs. This is the single source of the
 * layout: `drawPictogramLayer` draws each sign into the tile named here, and
 * a model maps its plate to the same rectangle (`SERVICE_PICTOGRAM` in
 * `models/hatch.ts` is `PICTOGRAM.service`, a sign plate's is
 * `PICTOGRAM[SIGN_PICTOGRAMS[variant]]`), so the two cannot drift.
 */
export const PICTOGRAM = {
  service: { u0: 0, v0: 0.75, uw: 0.25, vh: 0.25 },
  portal: { u0: 0.25, v0: 0.75, uw: 0.25, vh: 0.25 },
  door: { u0: 0.5, v0: 0.75, uw: 0.25, vh: 0.25 },
  exit: { u0: 0.75, v0: 0.75, uw: 0.25, vh: 0.25 },
  fire: { u0: 0, v0: 0.5, uw: 0.25, vh: 0.25 },
  medic: { u0: 0.25, v0: 0.5, uw: 0.25, vh: 0.25 },
  voltage: { u0: 0.5, v0: 0.5, uw: 0.25, vh: 0.25 },
  air: { u0: 0.75, v0: 0.5, uw: 0.25, vh: 0.25 },
  caution: { u0: 0, v0: 0.25, uw: 0.25, vh: 0.25 },
  key: { u0: 0.25, v0: 0.25, uw: 0.25, vh: 0.25 },
} as const satisfies Record<string, PictogramRect>;

/**
 * The six generic signs a sign-plate prop may show, one per variant
 * (`PROP_CATALOGUE["sign-plate"].variants` in `world/props.ts`), in variant
 * order: variant `v` shows `PICTOGRAM[SIGN_PICTOGRAMS[v]]`. Every name here
 * is also a key of `PICTOGRAM`, apart from `service`, `portal`, `door` and
 * `key`, which stay reserved for the hatch, the milestone 1 signs and the
 * private domains.
 */
export const SIGN_PICTOGRAMS = [
  "exit",
  "fire",
  "medic",
  "voltage",
  "air",
  "caution",
] as const;

/** The pictograms of the set, each drawn into a unit tile (0 to 16). */
const SIGNS: Record<
  keyof typeof PICTOGRAM,
  (ctx: CanvasRenderingContext2D) => void
> = {
  // A low hatch with an arrow coming out of it: the service way back.
  service(ctx) {
    ctx.fillRect(2.5, 8.5, 6.5, 5.5);
    ctx.beginPath();
    ctx.moveTo(9.5, 8.5);
    ctx.lineTo(12, 8.5);
    ctx.lineTo(12, 6.5);
    ctx.lineTo(14, 9.25);
    ctx.lineTo(12, 12);
    ctx.lineTo(12, 10);
    ctx.lineTo(9.5, 10);
    ctx.closePath();
    ctx.fill();
    ctx.lineWidth = 0.8;
    ctx.beginPath();
    ctx.moveTo(2.5, 5.5);
    ctx.lineTo(9, 5.5);
    ctx.stroke();
  },
  // A ring with a spiral inside: the way to another domain.
  portal(ctx) {
    ctx.lineWidth = 1.2;
    ctx.beginPath();
    ctx.arc(8, 8, 5.2, 0, Math.PI * 2);
    ctx.stroke();
    ctx.lineWidth = 0.9;
    ctx.beginPath();
    for (let t = 0; t <= Math.PI * 4; t += 0.1) {
      const r = 0.4 + t * 0.28;
      const x = 8 + Math.cos(t) * r;
      const y = 8 + Math.sin(t) * r;
      if (t === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.stroke();
  },
  // A doorway with an arrow walking through it: milestone 1's sign.
  door(ctx) {
    ctx.fillRect(9, 4, 3, 8);
    ctx.beginPath();
    ctx.moveTo(3.5, 7);
    ctx.lineTo(7, 7);
    ctx.lineTo(7, 5);
    ctx.lineTo(9, 8);
    ctx.lineTo(7, 11);
    ctx.lineTo(7, 9);
    ctx.lineTo(3.5, 9);
    ctx.closePath();
    ctx.fill();
  },
  // An open doorway with a pair of running chevrons through it: the way out.
  exit(ctx) {
    ctx.lineWidth = 1.2;
    ctx.strokeRect(2.5, 3.5, 4, 10);
    const chevron = (cx: number) => {
      ctx.beginPath();
      ctx.moveTo(cx, 5);
      ctx.lineTo(cx + 3, 8.5);
      ctx.lineTo(cx, 12);
      ctx.lineWidth = 1.4;
      ctx.stroke();
    };
    chevron(8);
    chevron(11);
  },
  // A rising flame.
  fire(ctx) {
    ctx.beginPath();
    ctx.moveTo(8, 2.2);
    ctx.bezierCurveTo(11.5, 6, 7.5, 7.5, 9.5, 10.5);
    ctx.bezierCurveTo(10.5, 9, 11.5, 9.5, 11.5, 11);
    ctx.bezierCurveTo(11.5, 13, 9.5, 14, 8, 14);
    ctx.bezierCurveTo(5, 14, 3.5, 11.5, 4.5, 9);
    ctx.bezierCurveTo(5, 7.5, 6, 7.5, 6, 6);
    ctx.bezierCurveTo(6, 4.5, 7, 3, 8, 2.2);
    ctx.closePath();
    ctx.fill();
  },
  // A plain cross: the way to help.
  medic(ctx) {
    ctx.fillRect(6.5, 2.5, 3, 11);
    ctx.fillRect(2.5, 6.5, 11, 3);
  },
  // A zigzag bolt: live power.
  voltage(ctx) {
    ctx.beginPath();
    ctx.moveTo(9.5, 2.5);
    ctx.lineTo(5, 8.5);
    ctx.lineTo(7.7, 8.5);
    ctx.lineTo(6.5, 13.5);
    ctx.lineTo(11.5, 7);
    ctx.lineTo(8.7, 7);
    ctx.closePath();
    ctx.fill();
  },
  // Three curved lines: moving air.
  air(ctx) {
    ctx.lineWidth = 1.1;
    for (const y of [4.5, 8, 11.5]) {
      ctx.beginPath();
      ctx.moveTo(3, y);
      ctx.quadraticCurveTo(8, y - 2.2, 13, y);
      ctx.stroke();
    }
  },
  // An exclamation mark in a triangle: mind your step.
  caution(ctx) {
    ctx.lineWidth = 1.2;
    ctx.beginPath();
    ctx.moveTo(8, 2.5);
    ctx.lineTo(14, 13);
    ctx.lineTo(2, 13);
    ctx.closePath();
    ctx.stroke();
    ctx.fillRect(7.3, 6, 1.4, 4.2);
    ctx.beginPath();
    ctx.arc(8, 11.3, 0.9, 0, Math.PI * 2);
    ctx.fill();
  },
  // A key lying on its side: a ring bow, a shaft and two teeth.
  key(ctx) {
    ctx.lineWidth = 2;
    ctx.beginPath();
    ctx.arc(5.4, 7, 3.2, 0, Math.PI * 2);
    ctx.stroke();
    ctx.fillRect(8.4, 6, 5.8, 2);
    ctx.fillRect(10.4, 8, 1.6, 3.4);
    ctx.fillRect(12.6, 8, 1.6, 2.4);
  },
};

/**
 * The pictogram layer: the `PICTOGRAM` set of signs, each a square frame
 * around its symbol, drawn as vector paths in white on black so the shader
 * can tint them. Each tile keeps a dark margin on every side, so the coarser
 * mip levels do not bleed one sign into its neighbour.
 */
export function drawPictogramLayer(size: number): Uint8Array {
  const ctx = canvas2d(size);
  ctx.fillStyle = "#000";
  ctx.fillRect(0, 0, size, size);
  for (const key of Object.keys(PICTOGRAM) as (keyof typeof PICTOGRAM)[]) {
    const rect = PICTOGRAM[key];
    const tile = rect.uw * size;
    // The canvas's top is texture v 1: a tile at v0 starts this far down.
    const left = rect.u0 * size;
    const top = (1 - rect.v0 - rect.vh) * size;
    ctx.save();
    ctx.translate(left, top);
    ctx.scale(tile / 16, (rect.vh * size) / 16);
    ctx.strokeStyle = "#fff";
    ctx.fillStyle = "#fff";
    ctx.lineWidth = 1;
    ctx.strokeRect(1.5, 1.5, 13, 13);
    SIGNS[key](ctx);
    ctx.restore();
  }
  return pixels(ctx, size);
}
