/**
 * What goes into which layer of the one texture array.
 *
 * The station draws everything with one shader and one `TEXTURE_2D_ARRAY`,
 * after the demoscene habit: a handful of procedural layers made once at
 * start (panels, floor plates, ceiling, metal, hazard stripes, the portal's
 * swirl, grime, pictograms, the ribbed and plated wall patterns and the
 * decal atlas, 2.7 C11 and C12), followed by the room's text. A terminal
 * screen, a poster and the placard each get a whole layer; the one-line
 * labels of doors, portals, hatches, machine tags and exits are packed six
 * to a layer, one label per row, so a hub with forty tags and twenty doors
 * does not ask the GPU for sixty layers. A lift's call panel and a
 * station screen each get a whole layer too (M3 C7, C24). `layerPlan` is
 * the one place that decides where each piece of text goes: the geometry
 * asks it for a key's layer and v range, and the text renderer draws each
 * request into the row the plan gave it, so a label always lands on the
 * quad it was drawn for.
 *
 * A room with an escape hatch has one layer more, after all words: the view
 * behind the hatch (`outside`), which holds a picture and no text. The
 * renderer fills it while the hatch is open (`render/outside/`). A room with
 * live screens has one more for each, the last ones (`live`), which the
 * renderer fills all the time (`render/screens/`).
 *
 * Every layer is square; a quad is not. A whole layer is drawn stretched
 * vertically by its quad's aspect and the quad squeezes it back. A label
 * row is a 256 by 42 band, already close to a label's six to one, and the
 * same squeeze is applied per row. `ASPECT` is that shared fact.
 */

import { LIFT_LINES, moreLine } from "../world/lifts";
import type { Fixture, RoomSpec } from "../world/types";
import { handleOf } from "./handles";
import { screenCarriers } from "./screens/carriers";

/**
 * The procedural layers, made once at start and shared by every room. Their
 * indices are fixed so the geometry can name a surface's texture without
 * asking the texture code, and the text layers start right after them at
 * `TEXT_BASE`. `ribbed` and `plated` are the shell's two alternative wall
 * patterns (2.7 C11), read only by the geometry's wall, lintel and stripe
 * quads; every model keeps `panel`. `decal` is the decal atlas (2.7 C12,
 * C20, `decalLayer` in `textures.ts`), its shapes in their alpha.
 */
export const LAYER = {
  panel: 0,
  floor: 1,
  ceiling: 2,
  metal: 3,
  hazard: 4,
  portal: 5,
  grime: 6,
  pictogram: 7,
  ribbed: 8,
  plated: 9,
  decal: 10,
} as const;

/**
 * The first text layer: the whole layers (placard, screens, posters) start
 * here in `textRequests` order, and the label layers follow them.
 */
export const TEXT_BASE = 11;

/**
 * The side of every layer in texels. One size for all layers is what a
 * texture array demands; 256 keeps a room's worth of text layers small, and
 * a room with more text counts more layers instead of growing them.
 */
export const LAYER_SIZE = 256;

/** How many one-line labels share one text layer, one per row. */
export const LABEL_ROWS = 6;

/**
 * The height of one label row in texels: the layer split into
 * `LABEL_ROWS` whole-texel bands (42 of 256), with the few texels left over
 * at the bottom of the layer unused, so no row straddles a texel.
 */
export const ROW_HEIGHT = Math.floor(LAYER_SIZE / LABEL_ROWS);

/**
 * How far a label's v range stays inside its row, in texels: half a texel
 * at each edge, so linear filtering and the coarser mip levels sample the
 * label's own row and not the edge of its neighbour.
 */
export const ROW_INSET = 0.5;

/**
 * Width over height of each kind of text quad. The text renderer stretches
 * its lines vertically by this factor (inside the square layer, or inside
 * its row for a label) and the quad of that aspect squeezes them back, so
 * letters keep their shape. A hatch label is a label; a poster is shaped
 * like the placard. A `panel` is a lift's call panel screen (M3 C7),
 * taller than wide: its quad in `models/lift.ts` takes its height from
 * this aspect and its width, so the two cannot drift apart. A `station` is
 * a station wall screen (M3 C20, C24): a terminal's style on a quad about
 * four fifths as wide as its glass (wider still and the glyphs no
 * longer read letter by letter at 2 m), and `SCREEN_LINES` rows
 * instead of a terminal's nine; its quad in `models/lift.ts` takes its
 * width from this aspect. `outside` is the view behind the escape hatch,
 * which is no text: its request has no lines and its layer is square on a
 * square pane. `live` is a live screen, no text either, on the glass of a
 * tube, four to three (`ScreenPane` in `screens/place.ts`).
 */
export const ASPECT = {
  screen: 1.25,
  label: 6,
  hatch: 6,
  placard: 1.4,
  poster: 1.4,
  panel: 0.8,
  station: 1.6,
  outside: 1,
  live: 4 / 3,
} as const;

/** The kinds of request, which set its aspect and its drawing style. */
export type TextKind = keyof typeof ASPECT;

/**
 * The key mark (M3 C20, C24): a line of a text request that starts with it
 * is drawn with the key pictogram in front (a private domain), the mark
 * itself never drawn. Only a line's first character counts, so a lift's
 * current stop that is private reads `KEY_MARK + "> " + label`: the mark
 * first, then the current stop's `> `.
 */
export const KEY_MARK = "\u0001";

/**
 * One piece of text to draw: a stable key naming the quad it belongs to
 * (`placard`, `terminal:<i>`, `door:<i>`, `portal:<i>`, `hatch:<i>`,
 * `tag:<i>`, `poster:<i>`, `lift:<i>`, `screen:<i>`, `exit:<i>` with `i`
 * the fixture's index in `room.fixtures`, `outside`, and a live screen's
 * `screen:defrag` and `screen:snow`), the kind of
 * quad, which sets its aspect and style, the lines to draw, and for a label
 * (`label` or `hatch`) its row within its layer; a whole-layer request
 * (`screen`, `placard`, `poster`, `panel`, `station`, `outside`, `live`)
 * has `row` null.
 */
export interface TextRequest {
  key: string;
  kind: TextKind;
  lines: string[];
  /** A terminal's handle line, drawn as the screen's last row; absent when it shows none. */
  footer?: string;
  row: number | null;
}

/**
 * Where every piece of a room's text goes. `count` is the number of layers
 * the texture array needs (procedural, whole and label layers), `text` every
 * request in drawing order, and `lookup` a key's layer and the part of its
 * height the key's quad shows, `v0` to `v1` in texture v (0 at the bottom of
 * the layer, as `flipRows` uploads it). A whole layer shows 0 to 1; a
 * label row is inset by `ROW_INSET` at both edges, so it shows its row
 * less one texel. `lookup`
 * throws on a key the room has no text for: a quad asking for text that was
 * never drawn is a bug, and a silent fallback would hide it.
 */
export interface LayerPlan {
  count: number;
  text: TextRequest[];
  lookup(key: string): { layer: number; v0: number; v1: number };
}

/** True for the kinds packed into label rows. */
function isLabel(kind: TextKind): boolean {
  return kind === "label" || kind === "hatch";
}

/**
 * True for the kinds that are a picture and no words: the renderer paints
 * them itself, and their layers come after all the words'.
 */
export function isPicture(kind: TextKind): kind is "outside" | "live" {
  return kind === "outside" || kind === "live";
}

/**
 * The text a room needs, in plan order: the placard first, then the
 * fixtures in `room.fixtures` order - a terminal gives a screen with its
 * heading on the first line (and its handle line, when it shows one, as
 * `footer`), a poster a placard-shaped sheet with its
 * category on the first line, a door, a portal, a machine and an exit a
 * one-line label (a sealed door or portal says why it is sealed instead),
 * and a hatch a one-line hatch label. A lift gives a `panel` (`liftLines`)
 * and a station screen a `station` of its lines, the key mark in front of
 * each line `keys` names. Labels and hatch labels are numbered in this
 * order, the `n`th taking row `n % LABEL_ROWS`; whole-layer requests have
 * no row. The view behind an escape hatch comes after them, and the live
 * screens (`screenCarriers`) come last.
 */
export function textRequests(room: RoomSpec): TextRequest[] {
  const out: Omit<TextRequest, "row">[] = [];
  const placard = room.fixtures.find((f) => f.kind === "placard");
  if (placard?.kind === "placard") {
    out.push({ key: "placard", kind: "placard", lines: placard.lines });
  }
  room.fixtures.forEach((f, i) => {
    switch (f.kind) {
      case "terminal": {
        const footer = handleOf(f);
        out.push({
          key: `terminal:${i}`,
          kind: "screen",
          lines: [f.heading, ...f.lines],
          ...(footer === null ? {} : { footer }),
        });
        break;
      }
      case "door":
        out.push({
          key: `door:${i}`,
          kind: "label",
          lines: [f.sealedLabel ?? f.label],
        });
        break;
      case "portal":
        out.push({
          key: `portal:${i}`,
          kind: "label",
          lines: [f.sealedLabel ?? f.label],
        });
        break;
      case "hatch":
        out.push({ key: `hatch:${i}`, kind: "hatch", lines: [f.label] });
        break;
      case "poster":
        out.push({
          key: `poster:${i}`,
          kind: "poster",
          lines: [f.category, ...f.lines],
        });
        break;
      case "machine":
        out.push({ key: `tag:${i}`, kind: "label", lines: [f.tag] });
        break;
      case "lift":
        out.push({ key: `lift:${i}`, kind: "panel", lines: liftLines(f) });
        break;
      case "screen":
        out.push({
          key: `screen:${i}`,
          kind: "station",
          lines: f.lines.map((l, n) => (f.keys.includes(n) ? KEY_MARK + l : l)),
        });
        break;
      case "exit":
        out.push({ key: `exit:${i}`, kind: "label", lines: [f.label] });
        break;
      case "placard":
        break;
    }
  });
  if (room.escape !== undefined)
    out.push({ key: "outside", kind: "outside", lines: [] });
  for (const { key } of screenCarriers(room))
    out.push({ key, kind: "live", lines: [] });
  let labels = 0;
  return out.map((r) => ({
    ...r,
    row: isLabel(r.kind) ? labels++ % LABEL_ROWS : null,
  }));
}

/**
 * A lift's call panel, line by line (M3 C7): its first `LIFT_LINES` stops'
 * labels, a private stop's starting with `KEY_MARK` and the current stop's
 * with `> ` after the mark; then `moreLine` for the stops left out, only
 * when some are; then the lift's `note` when it has one.
 */
function liftLines(lift: Extract<Fixture, { kind: "lift" }>): string[] {
  const lines = lift.stops
    .slice(0, LIFT_LINES)
    .map((s) => `${s.key ? KEY_MARK : ""}${s.here ? "> " : ""}${s.label}`);
  if (lift.stops.length > LIFT_LINES)
    lines.push(moreLine(lift.stops.length - LIFT_LINES));
  if (lift.note !== null) lines.push(lift.note);
  return lines;
}

/**
 * The layer plan of a room: the whole-layer requests take one layer each
 * from `TEXT_BASE` in `textRequests` order, and the labels fill the layers
 * after them, six to a layer in the same order. The view behind an escape
 * hatch takes a layer after all of these and each live screen one after
 * that, so neither moves another slot. See `LayerPlan`.
 */
export function layerPlan(room: RoomSpec): LayerPlan {
  const text = textRequests(room);
  const pictures = text.filter((r) => isPicture(r.kind)).length;
  const wholes = text.filter((r) => r.row === null).length - pictures;
  const labels = text.length - wholes - pictures;
  const words = TEXT_BASE + wholes + Math.ceil(labels / LABEL_ROWS);
  const slots = new Map<string, { layer: number; v0: number; v1: number }>();
  let whole = 0;
  let label = 0;
  let picture = 0;
  for (const r of text) {
    if (isPicture(r.kind)) {
      slots.set(r.key, { layer: words + picture++, v0: 0, v1: 1 });
    } else if (r.row === null) {
      slots.set(r.key, { layer: TEXT_BASE + whole++, v0: 0, v1: 1 });
    } else {
      const layer = TEXT_BASE + wholes + Math.floor(label++ / LABEL_ROWS);
      slots.set(r.key, {
        layer,
        v0: 1 - ((r.row + 1) * ROW_HEIGHT - ROW_INSET) / LAYER_SIZE,
        v1: 1 - (r.row * ROW_HEIGHT + ROW_INSET) / LAYER_SIZE,
      });
    }
  }
  return {
    count: words + pictures,
    text,
    lookup(key) {
      const slot = slots.get(key);
      if (slot === undefined) throw new Error(`no text layer for "${key}"`);
      return { ...slot };
    },
  };
}
