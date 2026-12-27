/**
 * The one key a thing of a room goes by outside the room's own lists. It
 * imports nothing, so every side may use it: the renderer for a mover's
 * pose (`poseKey` in `render/models/common.ts`), the session for a use
 * (`propUseKey` in `propUse.ts`).
 */

/** The key of the thing at `index` of the room's `list`: `heroes:3`. */
export function propKey(
  list: "heroes" | "curios" | "props",
  index: number,
): string {
  return `${list}:${String(index)}`;
}
