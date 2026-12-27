/**
 * The view that tells what the domain is for: its name and its routing
 * bullets in yellow capitals, running away over a field of stars.
 *
 * The words come from `data/crawl.ts` and are the domain's own; nothing
 * else is written here. The text lies on a plane that reaches from under
 * the eye to the vanishing line at `VANISH`. A row at distance `z` stands
 * at `VANISH + NEAR_Y / z` and is `1 / z` wide and `1 / z` squared tall,
 * which is what a flat text does when it is seen from its foot.
 */

import { cutRow, fitRows } from "../../textFlow";
import { MID, starfield, type Ctx } from "./brush";

/** How long the text takes to run through, before it starts again. */
export const CRAWL_PERIOD_S = 40;

/** The line the text runs to, in pixels from the top. */
export const VANISH = 24;
/** How far under that line a row at distance 1 stands. */
const NEAR_Y = 100;
/** Where the first row starts: just under the foot of the round view. */
const START_Z = 0.92;
/** Where a row is too small to be drawn. */
const END_Z = 5.5;
/** How far one row is behind the next. */
const ROW_GAP = 0.17;
/** Nearer than this the plane is behind the eye; a row waits under it. */
const MIN_Z = 0.5;

/** A row's letters, and how many rows of them are shown at most. */
const COLUMNS = 15;
const ROWS = 40;
/** A letter's height at distance 1, and the width a row may take there. */
const LETTER = 12;
const WIDTH = 112;

/**
 * Where each of `lineCount` rows is after `t` seconds: `y` is its baseline
 * and `scale` its size against a row at distance 1. All rows start under
 * the view and only rise and shrink; the last one is gone when the
 * `CRAWL_PERIOD_S` are over, and then it starts again.
 */
export function crawlRows(
  lineCount: number,
  t: number,
): { line: number; y: number; scale: number }[] {
  const gone = (t % CRAWL_PERIOD_S) / CRAWL_PERIOD_S;
  const way = END_Z - START_Z + Math.max(0, lineCount - 1) * ROW_GAP;
  return Array.from({ length: lineCount }, (_, line) => {
    const z = START_Z - line * ROW_GAP + gone * way;
    // Before the plane begins, a row only comes up towards it.
    const wait = Math.max(0, MIN_Z - z);
    const near = Math.max(MIN_Z, z);
    return {
      line,
      y: VANISH + NEAR_Y / near + wait * 100,
      scale: 1 / near + wait,
    };
  });
}

/**
 * The rows a crawl of `lines` is set in: the name, then every bullet with a
 * blank row before it. A crawl cut at `ROWS` rows ends with `CUT_MARK`.
 */
export function crawlText(lines: readonly string[]): string[] {
  const [name, ...rest] = lines;
  if (name === undefined) return [];
  const head = fitRows([name], COLUMNS, 3);
  const body = rest.flatMap((l) => ["", ...fitRows([l], COLUMNS, 12)]);
  const all = [...head, ...body];
  if (all.length <= ROWS) return all;
  const kept = all.slice(0, ROWS);
  // A blank row would carry the mark far from the words that were cut.
  if (kept.at(-1) === "") kept.pop();
  kept.push(cutRow(kept.pop() ?? "", COLUMNS));
  return kept;
}

/** Stars, and the domain's words running away over them. */
export function crawl(ctx: Ctx, t: number, lines: readonly string[]): void {
  starfield(ctx, "crawl");
  const text = crawlText(lines);
  ctx.fillStyle = "#ffd21c";
  ctx.font = `bold ${String(LETTER)}px Arial, Helvetica, sans-serif`;
  ctx.textAlign = "center";
  ctx.textBaseline = "alphabetic";
  for (const { line, y, scale } of crawlRows(text.length, t)) {
    const row = text[line] ?? "";
    if (row === "" || y > 150 || scale < 1 / END_Z) continue;
    ctx.save();
    ctx.translate(MID, y);
    ctx.scale(scale, scale * scale);
    ctx.fillText(row, 0, 0, WIDTH);
    ctx.restore();
  }
}
