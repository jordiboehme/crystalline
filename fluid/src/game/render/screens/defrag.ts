/**
 * The block map on the monitor beside the designer tower: a disk being put in
 * order, block by block, for as long as somebody looks.
 *
 * The screen is a text screen of `COLS` by `ROWS` cells: a white menu bar, the
 * map on blue, two framed boxes and a white line that names the action. Used
 * blocks are white with a dot, unused ones a pale pattern, and the ones in
 * order yellow. One `r` stands where a block is read, far down the map, and
 * one `W` where it goes, right behind the yellow run.
 *
 * What the map shows is a function of the time alone (`defragCells`). A pass
 * takes `DEFRAG_PASS` seconds: the run (`DEFRAG_RUN`), a short rest with every
 * block in order, and then the disk is read again with another layout, two
 * blocks a picture, up to the start of the next pass. So no more than three
 * cells ever change between two pictures, and nothing flashes when a pass
 * starts again.
 */

import { createRng, seedFor } from "../../core/seed";
import { LAYER_SIZE } from "../layers";
import { BLOCK_MAP_LETTERS, BLOCK_MAP_WORDS } from "../models/marks";

/** The states of a block. */
export const BLOCK = {
  unused: 0,
  used: 1,
  done: 2,
  reading: 3,
  writing: 4,
  bad: 5,
  unmovable: 6,
} as const;

/** The map's size in blocks. */
export const MAP_COLS = 38;
export const MAP_ROWS = 9;
const CELLS = MAP_COLS * MAP_ROWS;

/** Pictures a second the map moves in: as many as are shown (`SCREEN_FPS`), which the test holds. */
export const MAP_FPS = 4;

/** The blocks that stay where they are in every pass. */
const FIXED: ReadonlyMap<number, number> = new Map([
  [51, BLOCK.unmovable],
  [52, BLOCK.unmovable],
  [133, BLOCK.unmovable],
  [207, BLOCK.bad],
  [290, BLOCK.unmovable],
]);

/** How many blocks from the first on are in order when a pass starts: a row. */
const HEAD = MAP_COLS;

/** How many blocks a pass puts in order after them. */
const STEPS = 195;

/** The pictures one block takes: found, read, written. */
const STEP_FRAMES = 3;

/** The pictures of the run, of the rest after it and of reading the disk again. */
const RUN_FRAMES = STEPS * STEP_FRAMES;
const REST_FRAMES = 8;
const READ_FRAMES = Math.ceil((CELLS - HEAD - FIXED.size) / 2) + 3;
const PASS_FRAMES = RUN_FRAMES + REST_FRAMES + READ_FRAMES;

/** How long the run of a pass and the whole pass take, in seconds. */
export const DEFRAG_RUN = RUN_FRAMES / MAP_FPS;
export const DEFRAG_PASS = PASS_FRAMES / MAP_FPS;

/** The blocks after the head that can move, in order. */
const MOVABLE: readonly number[] = Array.from(
  { length: CELLS - HEAD },
  (_, i) => HEAD + i,
).filter((i) => !FIXED.has(i));

/** Where the write mark stands at step `k`: the block right behind the run. */
const frontAt = (k: number): number => MOVABLE[k] ?? CELLS - 1;

/**
 * The layout pass `pass` starts from: the head in order, then used blocks with
 * gaps, more of them further down, `STEPS` used blocks in all.
 */
function layoutOf(pass: number): Uint8Array {
  const rng = createRng(seedFor("block map", pass));
  const cells = new Uint8Array(CELLS).fill(BLOCK.used);
  cells.fill(BLOCK.done, 0, HEAD);
  for (const [i, state] of FIXED) cells[i] = state;
  let gaps = MOVABLE.length - STEPS;
  while (gaps > 0) {
    const from = HEAD + Math.floor(Math.sqrt(rng.next()) * (CELLS - HEAD));
    const until = Math.min(CELLS, from + rng.int(1, 9));
    for (let i = from; i < until && gaps > 0; i++)
      if (cells[i] === BLOCK.used) {
        cells[i] = BLOCK.unused;
        gaps--;
      }
  }
  return cells;
}

/**
 * Where the read mark stands when nothing is left to read: the last block of
 * the map, which is unused by then.
 */
const PARKED = CELLS - 1;

/**
 * Puts one block in order: what is read at `source` goes to `front`, and a
 * used block in the way there goes where the read one came from. From
 * `PARKED` nothing is read, since the block at the front is the last one and
 * in its place.
 */
function move(cells: Uint8Array, front: number, source: number): void {
  if (cells[source] === BLOCK.used) cells[source] = cells[front]!;
  cells[front] = BLOCK.done;
}

/**
 * Where each step of a pass reads from. Blocks of one file lie side by side,
 * so the next one is often the neighbour; else the head jumps to somewhere in
 * the last part of the disk.
 */
function sourcesOf(pass: number, layout: Uint8Array): number[] {
  const rng = createRng(seedFor("block map reads", pass));
  const cells = layout.slice();
  const sources: number[] = [];
  for (let k = 0; k < STEPS; k++) {
    const last = sources[k - 1];
    const far = MOVABLE.slice(k + 1).filter((i) => cells[i] === BLOCK.used);
    let source = PARKED;
    if (far.length > 0)
      source =
        last !== undefined && far.includes(last + 1) && rng.chance(0.6)
          ? last + 1
          : far[far.length - 1 - rng.int(0, Math.min(59, far.length - 1))]!;
    sources.push(source);
    move(cells, frontAt(k), source);
  }
  return sources;
}

/** A pass, worked out once: the layout it starts from and where each step reads. */
interface Pass {
  layout: Uint8Array;
  sources: readonly number[];
}

/** The passes last asked for: a picture needs its own and the next one. */
const known = new Map<number, Pass>();

function passOf(pass: number): Pass {
  let found = known.get(pass);
  if (found === undefined) {
    const layout = layoutOf(pass);
    found = { layout, sources: sourcesOf(pass, layout) };
    if (known.size >= 3) known.clear();
    known.set(pass, found);
  }
  return found;
}

/** What the screen shows at a time: the map, and what the words need. */
interface Moment {
  cells: Uint8Array;
  /** Blocks put in order in this pass, `STEPS` once the run is over. */
  done: number;
  /** True while a block is read, false while one is written. */
  reading: boolean;
  /** Seconds since the pass began, still from the end of the run on, 0 while the disk is read again. */
  seconds: number;
}

/**
 * How many blocks picture `frame` of a pass shows as written. A block is
 * written in the last picture of its step, and the write mark moves on to the
 * next one. If that is the block the read mark still stands on, the write mark
 * waits one picture, until the read mark has gone on, so both are always seen.
 */
function writtenBy({ sources }: Pass, frame: number): number {
  if (frame >= RUN_FRAMES) return STEPS;
  const step = Math.floor(frame / STEP_FRAMES);
  const writes = frame % STEP_FRAMES === STEP_FRAMES - 1;
  return writes && sources[step] !== frontAt(step + 1) ? step + 1 : step;
}

/** The map of a pass with `written` blocks put in order, without its two marks. */
function ran({ layout, sources }: Pass, written: number): Uint8Array {
  const cells = layout.slice();
  for (let k = 0; k < written; k++) move(cells, frontAt(k), sources[k]!);
  return cells;
}

function momentAt(t: number): Moment {
  const at = Math.floor(t * MAP_FPS + 1e-6);
  const pass = Math.floor(at / PASS_FRAMES);
  const frame = at - pass * PASS_FRAMES;
  const now = passOf(pass);
  const again = frame - RUN_FRAMES - REST_FRAMES;
  if (again < 0) {
    const written = writtenBy(now, frame);
    const cells = ran(now, written);
    // In the rest nothing is read any more.
    cells[now.sources[Math.floor(frame / STEP_FRAMES)] ?? PARKED] =
      BLOCK.reading;
    cells[frontAt(written)] = BLOCK.writing;
    return {
      cells,
      done: written,
      reading: frame < RUN_FRAMES && frame % STEP_FRAMES === 0,
      seconds: Math.floor(Math.min(frame, RUN_FRAMES) / MAP_FPS),
    };
  }
  // The disk is read again: the write mark goes home first, then the read
  // mark goes down the map and leaves the next pass's layout behind it.
  const next = passOf(pass + 1);
  const cells = ran(now, STEPS);
  const old = MOVABLE.filter((i) => cells[i] !== next.layout[i]);
  const shown = Math.max(0, 2 * (again - 1));
  for (const i of old.slice(0, shown)) cells[i] = next.layout[i]!;
  // The front cell belongs to the write mark from the first picture on.
  const home = frontAt(0);
  const ahead = old.slice(shown).find((i) => i !== home);
  cells[again === 0 ? PARKED : (ahead ?? next.sources[0]!)] = BLOCK.reading;
  cells[home] = BLOCK.writing;
  return { cells, done: 0, reading: true, seconds: 0 };
}

/** The map at `t` seconds: `MAP_ROWS` rows of `MAP_COLS` states of `BLOCK`. */
export function defragCells(t: number): Uint8Array {
  return momentAt(t).cells;
}

// ---------------------------------------------------------------------------
// The picture.

/** The text screen's size in cells. */
const COLS = 40;
const ROWS = 16;

/** A cell in pixels. A column is no whole number of them, so edges are rounded. */
const CELL_W = LAYER_SIZE / COLS;
const CELL_H = LAYER_SIZE / ROWS;
const colX = (col: number): number => Math.round(col * CELL_W);

/**
 * Text mode's colours, as far as the map uses them. They are painted darker
 * than text mode has them (its bright blue is `#5555ff`): a pane shines, and
 * the bloom and the tone map lift dark levels and wash full ones out, so these
 * come out on the tube as text mode's do.
 */
const BLUE = "#2828d4";
const WHITE = "#dcdcdc";
const YELLOW = "#dcd21e";
const RED = "#820000";
const BLACK = "#000000";

/** The ground of an unused block, and the pale dots of its pattern. */
const UNUSED = "#5454d4";
const UNUSED_DOT = "#8c8cd8";

/** The letters' size in pixels, and how far under a row's top their baseline is. */
const LETTER = 13;
const BASELINE = 12;

/** How many clusters of the disk a block stands for. */
const CLUSTERS = 21;

type Ctx = CanvasRenderingContext2D;

/** Writes `text` from column `col` of row `row` on, one letter a column. */
function write(
  ctx: Ctx,
  text: string,
  col: number,
  row: number,
  colour: string,
): void {
  ctx.fillStyle = colour;
  [...text].forEach((letter, i) => {
    if (letter !== " ")
      ctx.fillText(
        letter,
        (col + i + 0.5) * CELL_W,
        row * CELL_H + BASELINE,
        CELL_W,
      );
  });
}

/** Draws one block of the map at a column and a row of the screen. */
function block(ctx: Ctx, state: number, col: number, row: number): void {
  const [x, y] = [colX(col), row * CELL_H];
  const w = colX(col + 1) - x - 1;
  const h = CELL_H - 1;
  switch (state) {
    case BLOCK.used:
    case BLOCK.done:
      ctx.fillStyle = state === BLOCK.done ? YELLOW : WHITE;
      ctx.fillRect(x, y, w, h);
      ctx.fillStyle = BLUE;
      ctx.fillRect(x + w / 2 - 1, y + 6, 2, 3);
      return;
    case BLOCK.unused:
      ctx.fillStyle = UNUSED;
      ctx.fillRect(x, y, w + 1, h + 1);
      ctx.fillStyle = UNUSED_DOT;
      for (let i = 0; i < 4; i++)
        ctx.fillRect(x + (i % 2 === 0 ? 0 : 3), y + 1 + 4 * i, 2, 2);
      return;
    case BLOCK.reading:
      return write(ctx, BLOCK_MAP_LETTERS.read, col, row, WHITE);
    case BLOCK.writing:
      return write(ctx, BLOCK_MAP_LETTERS.write, col, row, WHITE);
    case BLOCK.bad:
      return write(ctx, BLOCK_MAP_LETTERS.bad, col, row, WHITE);
    default:
      return write(ctx, BLOCK_MAP_LETTERS.unmovable, col, row, WHITE);
  }
}

/**
 * A thin white frame over the columns `col` to `col + wide` and the rows 10 to
 * 14, its heading in yellow in a gap of its top line.
 */
function frame(ctx: Ctx, heading: string, col: number, wide: number): void {
  const [x0, x1] = [colX(col) + 2, colX(col + wide) - 3];
  const [y0, y1] = [10 * CELL_H + 7, 15 * CELL_H - 2];
  ctx.fillStyle = WHITE;
  ctx.fillRect(x0, y0, x1 - x0, 1);
  ctx.fillRect(x0, y1, x1 - x0, 1);
  ctx.fillRect(x0, y0, 1, y1 - y0);
  ctx.fillRect(x1, y0, 1, y1 - y0 + 1);
  const at = col + (wide - heading.length) / 2;
  ctx.fillStyle = BLUE;
  ctx.fillRect(
    colX(at - 0.6),
    y0,
    colX(at + heading.length + 0.6) - colX(at - 0.6),
    1,
  );
  write(ctx, heading, at, 10, YELLOW);
}

/** Two digits. */
const two = (n: number): string => String(n).padStart(2, "0");

/**
 * How far the glass cuts into the picture at the ends of its level sides and
 * of its upright ones, and the radius of its corners, in pixels: a tube's
 * picture is no rectangle but bows out on all four sides.
 */
const BOW_LEVEL = 3;
const BOW_UPRIGHT = 5;
const CORNER = 14;

/** Covers what lies outside the tube's round picture in black. */
function tube(ctx: Ctx): void {
  const n = 16;
  ctx.fillStyle = BLACK;
  for (let side = 0; side < 4; side++) {
    const bow = side % 2 === 0 ? BOW_LEVEL : BOW_UPRIGHT;
    // A point `along` the side and `in` from it, on each side in turn.
    const point = (along: number, inward: number): [number, number] =>
      side === 0
        ? [along, inward]
        : side === 1
          ? [LAYER_SIZE - inward, along]
          : side === 2
            ? [LAYER_SIZE - along, LAYER_SIZE - inward]
            : [inward, LAYER_SIZE - along];
    ctx.beginPath();
    ctx.lineTo(...point(0, 0));
    for (let i = 0; i <= n; i++) {
      const along = (i / n) * LAYER_SIZE;
      ctx.lineTo(...point(along, bow * ((2 * i) / n - 1) ** 2));
    }
    ctx.lineTo(...point(LAYER_SIZE, 0));
    ctx.fill();
    // The corner at the side's start: what a quarter circle leaves of it.
    const r = CORNER;
    ctx.beginPath();
    ctx.lineTo(...point(0, 0));
    for (let i = 0; i <= 8; i++) {
      const a = (i / 8) * (Math.PI / 2);
      ctx.lineTo(...point(r - r * Math.sin(a), r - r * Math.cos(a)));
    }
    ctx.fill();
  }
}

/** Draws the block map's screen at `t` seconds. */
export function defrag(ctx: Ctx, t: number): void {
  const words = BLOCK_MAP_WORDS;
  const { cells, done, reading, seconds } = momentAt(t);
  ctx.font = `bold ${String(LETTER)}px Menlo, Consolas, monospace`;
  ctx.textAlign = "center";
  ctx.textBaseline = "alphabetic";
  ctx.fillStyle = BLUE;
  ctx.fillRect(0, 0, LAYER_SIZE, LAYER_SIZE);
  ctx.fillStyle = WHITE;
  ctx.fillRect(0, 0, LAYER_SIZE, CELL_H);
  ctx.fillRect(0, 15 * CELL_H, LAYER_SIZE, CELL_H);

  write(ctx, words.menu, 2, 0, BLACK);
  write(ctx, words.help, COLS - 2 - words.help.length, 0, BLACK);

  cells.forEach((state, i) => {
    block(ctx, state, 1 + (i % MAP_COLS), 1 + Math.floor(i / MAP_COLS));
  });

  // The left box: how far it is. Its first row is as wide as the box allows,
  // so that a space stays between the longest number and the full share.
  frame(ctx, words.status, 0, 20);
  const cluster =
    CLUSTERS * cells.indexOf(reading ? BLOCK.reading : BLOCK.writing);
  write(
    ctx,
    `${words.cluster} ${cluster.toLocaleString("en-US")}`,
    1,
    11,
    WHITE,
  );
  const share = `${String(Math.floor((100 * done) / STEPS))}%`;
  write(ctx, share, 19 - share.length, 11, WHITE);
  const [x0, x1] = [colX(1), colX(19)];
  const x = Math.round(x0 + ((x1 - x0) * done) / STEPS);
  ctx.fillStyle = UNUSED;
  ctx.fillRect(x, 12 * CELL_H + 1, x1 - x, CELL_H - 3);
  ctx.fillStyle = WHITE;
  ctx.fillRect(x0, 12 * CELL_H + 1, x - x0, CELL_H - 3);
  const clock = `00:${two(Math.floor(seconds / 60))}:${two(seconds % 60)}`;
  write(ctx, `${words.elapsed} ${clock}`, 1.5, 13, WHITE);
  write(ctx, words.task, 1.5, 14, WHITE);

  // The right box: what the blocks mean.
  frame(ctx, words.legend, 20, 20);
  const { read, write: written, bad, unmovable } = BLOCK_MAP_LETTERS;
  block(ctx, BLOCK.used, 21, 11);
  write(ctx, words.used, 23, 11, WHITE);
  block(ctx, BLOCK.unused, 28, 11);
  write(ctx, words.unused, 30, 11, WHITE);
  write(ctx, `${read} ${words.read}`, 21, 12, WHITE);
  write(ctx, `${written} ${words.write}`, 28, 12, WHITE);
  write(ctx, `${bad} ${words.bad}`, 21, 13, WHITE);
  write(ctx, `${unmovable} ${words.unmovable}`, 28, 13, WHITE);
  write(ctx, words.drive, 21, 14, WHITE);

  // The last line: what it does, and room for the program's own words.
  write(ctx, reading ? words.reading : words.writing, 1, 15, RED);
  ctx.fillStyle = BLACK;
  ctx.fillRect(colX(22.5), 15 * CELL_H, 1, CELL_H);
  write(ctx, words.corner, 39 - words.corner.length, 15, RED);
  tube(ctx);
}
