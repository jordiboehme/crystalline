/**
 * Test support for the views outside and the live screens: a canvas context
 * that writes down what is called on it, one that really paints, since jsdom
 * has none, and the checks that find a picture that flashes.
 *
 * `paintingContext` knows the calls the views use (`brush.ts`): filled
 * rectangles and filled paths of lines and ellipses, moves, turns, scales
 * and see-through paint. A pixel is one sample in its middle, with no
 * smoothing, and `fillText` paints the box its letters stand in, which is
 * more than the letters, so a limit held here is held on the screen too. It
 * reads the font's size, the alignment and the baseline, and throws at one it
 * does not know. Both contexts know a picture handed over as pixels
 * (`putImageData`) and pixels read back.
 */

import { SIDE, type Ctx } from "./brush";

/** What was called on a context, in order, with what it was set to. */
export type Calls = unknown[][];

/** Empty pixels, as a canvas makes them; jsdom has no `ImageData`. */
const blankImage = (width: number, height: number) =>
  ({
    width,
    height,
    data: new Uint8ClampedArray(4 * width * height),
  }) as ImageData;

/** A number that stands for a picture's pixels in a list of calls. */
const digest = (data: Uint8ClampedArray) =>
  data.reduce((h, v) => Math.imul(h ^ v, 0x01000193), 0x811c9dc5);

/**
 * A context that only keeps a list of its calls and its settings. A picture
 * put on it is written down as the digest of its pixels, and making an empty
 * one is not, since that draws nothing. Pixels read back are empty.
 */
export function recordingContext(): { ctx: Ctx; calls: Calls } {
  const calls: Calls = [];
  const image: Partial<Record<string | symbol, unknown>> = {
    createImageData: blankImage,
    getImageData: (x: number, y: number, w: number, h: number) => {
      calls.push(["getImageData", x, y, w, h]);
      return blankImage(w, h);
    },
    putImageData: ({ data }: ImageData, x: number, y: number) => {
      calls.push(["putImageData", digest(data), x, y]);
    },
  };
  const ctx = new Proxy(
    {},
    {
      get: (_, name) =>
        image[name] ??
        ((...args: unknown[]) => {
          calls.push([name, ...args]);
        }),
      set: (_, name, value) => {
        calls.push(["set", name, value]);
        return true;
      },
    },
  ) as Ctx;
  return { ctx, calls };
}

/** Red, green and blue of `#rgb` or `#rrggbb`. */
function rgb(colour: string): [number, number, number] {
  const hex = colour.slice(1);
  const wide = hex.length === 3 ? [...hex].map((c) => c + c).join("") : hex;
  if (!/^[0-9a-f]{6}$/.test(wide)) throw new Error(`no colour: ${colour}`);
  return [0, 2, 4].map((i) => parseInt(wide.slice(i, i + 2), 16)) as [
    number,
    number,
    number,
  ];
}

/** A letter's box, wide and tall, as a share of its font's size. */
const LETTER_BOX = 0.75;

/** Which part of a text's width is left of the point it is drawn at. */
const LEFT_OF: Partial<Record<string, number>> = {
  left: 0,
  start: 0,
  center: 0.5,
  right: 1,
  end: 1,
};

/** The size in a font such as `bold 12px Arial`, in pixels. */
function fontSize(font: string): number {
  const size = /(?:^|\s)(\d+(?:\.\d+)?)px\s/.exec(font)?.[1];
  if (size === undefined) throw new Error(`no font size in: ${font}`);
  return Number(size);
}

/**
 * A context that paints on a canvas of `side` pixels, one sample every `step`
 * pixels each way.
 */
export function paintingContext(
  step = 1,
  side = SIDE,
): { ctx: Ctx; pixels: Uint8Array } {
  const n = Math.floor(side / step);
  const pixels = new Uint8Array(n * n * 3);
  type Matrix = [number, number, number, number, number, number];
  let m: Matrix = [1, 0, 0, 1, 0, 0];
  let path: [number, number][] = [];
  const times = ([a, b, c, d, e, f]: Matrix) => {
    const [A, B, C, D, E, F] = m;
    m = [
      A * a + C * b,
      B * a + D * b,
      A * c + C * d,
      B * c + D * d,
      A * e + C * f + E,
      B * e + D * f + F,
    ];
  };
  const to = (x: number, y: number): [number, number] => [
    m[0] * x + m[2] * y + m[4],
    m[1] * x + m[3] * y + m[5],
  ];
  // What a canvas starts with.
  const state = {
    fillStyle: "#000",
    globalAlpha: 1,
    font: "10px sans-serif",
    textAlign: "start",
    textBaseline: "alphabetic",
  };
  const stack: { m: Matrix; state: typeof state }[] = [];
  /** Fills a closed outline in canvas pixels, by the winding rule. */
  const paint = (outline: readonly (readonly [number, number])[]) => {
    const colour = rgb(state.fillStyle);
    const k = state.globalAlpha;
    const ys = outline.map((p) => p[1]);
    const first = Math.max(0, Math.floor(Math.min(...ys) / step));
    const last = Math.min(n - 1, Math.ceil(Math.max(...ys) / step));
    for (let row = first; row <= last; row++) {
      const y = (row + 0.5) * step;
      const hits: [number, number][] = [];
      outline.forEach((p, i) => {
        const q = outline[(i + 1) % outline.length]!;
        if (p[1] <= y === q[1] <= y) return;
        const x = p[0] + ((y - p[1]) / (q[1] - p[1])) * (q[0] - p[0]);
        hits.push([x, q[1] > p[1] ? 1 : -1]);
      });
      hits.sort((a, b) => a[0] - b[0]);
      let wound = 0;
      hits.forEach(([x, dir], i) => {
        wound += dir;
        const next = hits[i + 1];
        if (wound === 0 || next === undefined) return;
        const from = Math.max(0, Math.ceil(x / step - 0.5));
        const until = Math.min(n, Math.ceil(next[0] / step - 0.5));
        for (let col = from; col < until; col++)
          for (let c = 0; c < 3; c++) {
            const at = (row * n + col) * 3 + c;
            pixels[at] = pixels[at]! * (1 - k) + colour[c]! * k;
          }
      });
    }
  };
  const box = (x: number, y: number, w: number, h: number) =>
    paint([to(x, y), to(x + w, y), to(x + w, y + h), to(x, y + h)]);
  const calls = {
    save: () => stack.push({ m, state: { ...state } }),
    restore: () => {
      const s = stack.pop();
      if (s === undefined) throw new Error("restore without a save");
      m = s.m;
      Object.assign(state, s.state);
    },
    translate: (x: number, y: number) => times([1, 0, 0, 1, x, y]),
    scale: (x: number, y: number) => times([x, 0, 0, y, 0, 0]),
    rotate: (a: number) =>
      times([Math.cos(a), Math.sin(a), -Math.sin(a), Math.cos(a), 0, 0]),
    fillRect: box,
    fillText: (text: string, x: number, y: number, width = Infinity) => {
      const letter = LETTER_BOX * fontSize(state.font);
      const left = LEFT_OF[state.textAlign];
      if (left === undefined)
        throw new Error(`no alignment: ${state.textAlign}`);
      if (state.textBaseline !== "alphabetic")
        throw new Error(`no baseline: ${state.textBaseline}`);
      const w = Math.min(width, text.length * letter);
      box(x - left * w, y - letter, w, letter);
    },
    beginPath: () => (path = []),
    closePath: () => undefined,
    lineTo: (x: number, y: number) => path.push(to(x, y)),
    ellipse: (
      x: number,
      y: number,
      rx: number,
      ry: number,
      turn: number,
      from: number,
      until: number,
      back = false,
    ) => {
      if (rx < 0 || ry < 0) throw new Error("an ellipse of a negative radius");
      const full = 2 * Math.PI;
      let way = back ? from - until : until - from;
      way = way >= full ? full : ((way % full) + full) % full;
      const parts = Math.max(4, Math.ceil((way / full) * 48));
      for (let i = 0; i <= parts; i++) {
        const a = from + ((back ? -way : way) * i) / parts;
        const [u, v] = [rx * Math.cos(a), ry * Math.sin(a)];
        path.push(
          to(
            x + u * Math.cos(turn) - v * Math.sin(turn),
            y + u * Math.sin(turn) + v * Math.cos(turn),
          ),
        );
      }
    },
    fill: () => paint(path),
    // Pixels go past the matrix and the alpha, as on a real canvas.
    createImageData: blankImage,
    getImageData: (x: number, y: number, w: number, h: number) => {
      const image = blankImage(w, h);
      for (let i = 0; i < w * h; i++) {
        const col = Math.floor((x + (i % w)) / step);
        const row = Math.floor((y + Math.floor(i / w)) / step);
        const at = 3 * (row * n + col);
        image.data.set(pixels.subarray(at, at + 3), 4 * i);
        image.data[4 * i + 3] = 255;
      }
      return image;
    },
    putImageData: (
      { data, width, height }: ImageData,
      x: number,
      y: number,
    ) => {
      for (let row = 0; row < n; row++)
        for (let col = 0; col < n; col++) {
          const u = Math.floor((col + 0.5) * step) - x;
          const v = Math.floor((row + 0.5) * step) - y;
          if (u < 0 || v < 0 || u >= width || v >= height) continue;
          const from = 4 * (v * width + u);
          if (data[from + 3] !== 255) throw new Error("a see-through pixel");
          pixels.set(data.subarray(from, from + 3), 3 * (row * n + col));
        }
    },
  };
  const ctx = new Proxy(state, {
    get: (s, name) => {
      if (name in s) return s[name as keyof typeof s];
      if (name in calls) return calls[name as keyof typeof calls];
      throw new Error(`the painting context has no ${String(name)}`);
    },
    set: (s, name, value) => {
      Object.assign(s, { [name]: value as unknown });
      return true;
    },
  }) as unknown as Ctx;
  return { ctx, pixels };
}

/** A sample counts as changed from a tenth of the full range, in any colour. */
const SEEN = 26;

/**
 * The share of the samples that differ between two square pictures. With
 * `round` only those inside the circle count: the corners of the square are
 * outside the hatch's bore, so nobody sees them.
 */
export function changed(a: Uint8Array, b: Uint8Array, round = false): number {
  const side = Math.round(Math.sqrt(a.length / 3));
  let n = 0;
  let seen = 0;
  for (let i = 0; i < a.length; i += 3) {
    const x = ((i / 3) % side) + 0.5 - side / 2;
    const y = Math.floor(i / 3 / side) + 0.5 - side / 2;
    if (round && x * x + y * y > (side / 2) ** 2) continue;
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

/**
 * The most jumps of more than a quarter of the picture within one second, over
 * `frames` pictures of which `fps` are shown a second.
 */
export function jumpsPerSecond(
  frame: (i: number) => Uint8Array,
  frames: number,
  fps: number,
  round = false,
): number {
  const jumps: number[] = [];
  let before = frame(0);
  for (let i = 1; i < frames; i++) {
    const next = frame(i);
    if (changed(before, next, round) > 0.25) jumps.push(i);
    before = next;
  }
  return Math.max(
    0,
    ...jumps.map((i) => jumps.filter((j) => j >= i && j < i + fps).length),
  );
}

/**
 * The furthest the mean of a whole picture goes from one of `frames` pictures
 * to the next, of 255: that of its red, its green or its blue, whichever goes
 * furthest.
 */
export function brightnessStep(
  frame: (i: number) => Uint8Array,
  frames: number,
): number {
  const means = (i: number) => {
    const picture = frame(i);
    const sums = [0, 0, 0];
    picture.forEach((v, at) => (sums[at % 3]! += v));
    return sums.map((sum) => (3 * sum) / picture.length);
  };
  let furthest = 0;
  let before = means(0);
  for (let i = 1; i < frames; i++) {
    const next = means(i);
    next.forEach((mean, c) => {
      furthest = Math.max(furthest, Math.abs(mean - before[c]!));
    });
    before = next;
  }
  return furthest;
}

/**
 * The mean colour of every block of `block` by `block` pixels of a picture
 * `side` pixels wide, row by row.
 */
export function blockMeans(
  pixels: Uint8Array,
  side: number,
  block: number,
): Uint8Array {
  const wide = side / block;
  const sums = new Float64Array(wide * wide * 3);
  for (let y = 0; y < side; y++)
    for (let x = 0; x < side; x++) {
      const to = Math.floor(y / block) * wide + Math.floor(x / block);
      for (let c = 0; c < 3; c++)
        sums[3 * to + c]! += pixels[3 * (y * side + x) + c]!;
    }
  return Uint8Array.from(sums, (sum) => Math.round(sum / block ** 2));
}
