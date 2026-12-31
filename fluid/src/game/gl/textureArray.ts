/**
 * The one `TEXTURE_2D_ARRAY` every surface samples from.
 *
 * Storage is allocated once for all layers with `texStorage3D`, each layer
 * is filled with `texSubImage3D`, and `finish` builds the mipmaps, so
 * distant panels do not shimmer. A single layer can be replaced later
 * (`replaceLayer`, the view behind the escape hatch or a live screen): it
 * uploads its own mip levels, since `finish` makes those of every layer
 * again, which costs more the more layers a room has.
 */

/**
 * The texture array and its upload calls. `setLayer` writes one layer's
 * RGBA8 pixels (`size * size * 4` bytes) at mip level 0; `finish`
 * regenerates the mip chain and must follow the last `setLayer` of a batch.
 * `replaceLayer` writes one layer at every level and needs no `finish`.
 * `dispose` deletes the texture.
 */
export interface TextureArray {
  texture: WebGLTexture;
  setLayer(index: number, pixels: Uint8Array): void;
  replaceLayer(index: number, pixels: Uint8Array): void;
  finish(): void;
  dispose(): void;
}

/**
 * The next mip level of an RGBA picture `side` wide: each block of four
 * pixels averaged, written into `out`, which is answered.
 */
export function halved(
  pixels: Uint8Array,
  side: number,
  out: Uint8Array = new Uint8Array(side * side),
): Uint8Array {
  const half = side / 2;
  const row = side * 4;
  let to = 0;
  for (let y = 0; y < half; y++)
    for (let x = 0; x < half; x++)
      for (let c = 0; c < 4; c++) {
        const at = 2 * y * row + 8 * x + c;
        const sum =
          pixels[at]! +
          pixels[at + 4]! +
          pixels[at + row]! +
          pixels[at + row + 4]!;
        out[to++] = (sum + 2) >> 2;
      }
  return out;
}

/**
 * Allocates immutable storage for `layers` square RGBA8 layers of `size`
 * pixels with the full mip chain, trilinear filtering, repeating edges and
 * 4x anisotropy where the extension exists. Layers start undefined until
 * `setLayer` fills them. Leaves no texture array bound.
 */
export function createTextureArray(
  gl: WebGL2RenderingContext,
  size: number,
  layers: number,
): TextureArray {
  const texture = gl.createTexture();
  const levels = Math.floor(Math.log2(size)) + 1;
  gl.bindTexture(gl.TEXTURE_2D_ARRAY, texture);
  gl.texStorage3D(gl.TEXTURE_2D_ARRAY, levels, gl.RGBA8, size, size, layers);
  gl.texParameteri(
    gl.TEXTURE_2D_ARRAY,
    gl.TEXTURE_MIN_FILTER,
    gl.LINEAR_MIPMAP_LINEAR,
  );
  gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_WRAP_S, gl.REPEAT);
  gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_WRAP_T, gl.REPEAT);
  const aniso = gl.getExtension("EXT_texture_filter_anisotropic");
  if (aniso !== null) {
    gl.texParameterf(gl.TEXTURE_2D_ARRAY, aniso.TEXTURE_MAX_ANISOTROPY_EXT, 4);
  }
  gl.bindTexture(gl.TEXTURE_2D_ARRAY, null);
  /** Writes one layer's pixels at a level `side` texels wide. */
  const write = (
    level: number,
    index: number,
    side: number,
    pixels: Uint8Array,
  ) => {
    gl.bindTexture(gl.TEXTURE_2D_ARRAY, texture);
    gl.texSubImage3D(
      gl.TEXTURE_2D_ARRAY,
      level,
      0,
      0,
      index,
      side,
      side,
      1,
      gl.RGBA,
      gl.UNSIGNED_BYTE,
      pixels,
    );
    gl.bindTexture(gl.TEXTURE_2D_ARRAY, null);
  };
  /**
   * The buffers of the levels `replaceLayer` makes, kept for the next call:
   * the view behind the hatch is replaced 12 times a second, and an upload
   * copies the pixels at once.
   */
  const mips: Uint8Array[] = [];
  return {
    texture,
    setLayer: (index, pixels) => write(0, index, size, pixels),
    replaceLayer(index, pixels) {
      let level = pixels;
      for (let n = 0; n < levels; n++) {
        if (n > 0)
          level = halved(
            level,
            size >> (n - 1),
            (mips[n - 1] ??= new Uint8Array((size >> n) ** 2 * 4)),
          );
        write(n, index, size >> n, level);
      }
    },
    finish() {
      gl.bindTexture(gl.TEXTURE_2D_ARRAY, texture);
      gl.generateMipmap(gl.TEXTURE_2D_ARRAY);
      gl.bindTexture(gl.TEXTURE_2D_ARRAY, null);
    },
    dispose: () => gl.deleteTexture(texture),
  };
}
