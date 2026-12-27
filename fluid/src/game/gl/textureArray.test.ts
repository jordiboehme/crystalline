import { describe, expect, it } from "vitest";

import { createTextureArray, halved } from "./textureArray";

describe("halved", () => {
  it("averages each block of four pixels, channel by channel", () => {
    // Mutation caught: blocks taken from the wrong rows, channels mixed up.
    const row = (...px: number[][]) => px.flat();
    const four = Uint8Array.from([
      ...row([0, 4, 8, 255], [4, 4, 8, 255], [100, 0, 0, 255], [100, 0, 0, 1]),
      ...row([8, 4, 8, 255], [4, 4, 8, 255], [100, 0, 0, 255], [100, 0, 0, 1]),
      ...row([1, 1, 1, 1], [2, 2, 2, 2], [9, 9, 9, 9], [9, 9, 9, 9]),
      ...row([3, 3, 3, 3], [4, 4, 4, 4], [9, 9, 9, 9], [9, 9, 9, 9]),
    ]);
    expect([...halved(four, 4)]).toEqual([
      ...[4, 4, 8, 255],
      ...[100, 0, 0, 128],
      ...[3, 3, 3, 3],
      ...[9, 9, 9, 9],
    ]);
  });
});

describe("replaceLayer", () => {
  it("writes every mip level of its own layer, and leaves the others' alone", () => {
    // Mutation caught: `generateMipmap`, which makes the levels of every
    // layer again; a level left out, which shows the old picture from afar.
    const uploads: unknown[][] = [];
    let generated = 0;
    const known: Record<string, unknown> = {
      getExtension: () => null,
      generateMipmap: () => generated++,
      texSubImage3D: (...args: unknown[]) => uploads.push(args),
    };
    const gl = new Proxy(known, {
      get: (_, name): unknown =>
        known[String(name)] ??
        (/^[A-Z0-9_]+$/.test(String(name)) ? name : () => ({})),
    }) as unknown as WebGL2RenderingContext;
    const array = createTextureArray(gl, 8, 3);
    const pixels = new Uint8Array(8 * 8 * 4).fill(40);
    array.replaceLayer(2, pixels);
    expect(generated).toBe(0);
    expect(uploads.map((u) => [u[1], u[4], u[5], u[6]])).toEqual([
      [0, 2, 8, 8],
      [1, 2, 4, 4],
      [2, 2, 2, 2],
      [3, 2, 1, 1],
    ]);
    for (const u of uploads) {
      const data = u.at(-1) as Uint8Array;
      expect(data).toHaveLength((u[5] as number) ** 2 * 4);
      expect(new Set(data)).toEqual(new Set([40]));
    }
  });
});
