/**
 * Frames from a room: the scene pass, the bloom and the final composite.
 *
 * `setRoom` does the expensive work once per room - it builds the
 * static room mesh and one small mesh per moving part of a way, fills the
 * texture array (the procedural layers up to `LAYER.decal` - panels, floor,
 * ceiling, metal, hazard, the portal swirl, grime, the ribbed and plated
 * wall patterns and the decal atlas, 2.7 C11 and C12 - the pictogram set,
 * and the text layers of `layerPlan`: one per screen, poster and placard,
 * one per six labels),
 * makes the room's light grid texture, uploads the set dressing and keeps
 * the look's numbers - and `draw` is then a handful of uniform uploads
 * (the room's accent among them, `uAccent` from `accentFor`, 2.7 C8), one
 * small light upload, the blink gains (`uBlink`, the blink banks of
 * `blink.ts`, H11), the room and its moving parts (each mover drawn with
 * the uniforms `moverDraw` in `parts.ts` gives it), one instanced draw per
 * prop, hero, curio or fitting kind and variant, and six full-screen passes.
 * The scene is rendered at the canvas size handed to `resize`, the bloom at
 * half of that and below. The static room is drawn at `restDraw`, the
 * movers at their own uniforms, and the uniforms go back to `restDraw`
 * before the instance groups and once more after them, so `uGain` is 1
 * for every prop, hero, curio and fitting and no later draw inherits a mover's
 * gain or turn (`uModelYaw`, a swinging leaf's cosine and sine).
 *
 * The view behind an escape hatch is a layer too, one that changes: `draw`
 * paints it (`outsidePainter`) while the lid is open, at most `OUTSIDE_FPS`
 * times a second, and never while it is shut. So are the live screens: `draw`
 * paints each of the room's (`screenPainter`) `SCREEN_FPS` times a second
 * while its glass is in view, and nothing in a room without one.
 *
 * The set dressing, the heroes, the curios and the console room's
 * fittings are drawn instanced (see
 * `instances.ts`). Heroes are instanced like props, in their own key space
 * (`hero:<kind>:<variant>`), their slot their kind's blink bank. Curios
 * are the third family, in a key space of their own
 * (`curio:<kind>:<variant>`), each instance at the height of the surface
 * it stands on and its slot its kind's blink bank. The hand-built rooms'
 * fittings are the fourth (`interior:<kind>:<variant>`), placed at floor
 * level, their slot their kind's blink bank. The group's family picks the
 * builder (`buildGroupMesh`). Each kind and variant the room
 * needs is built once as its own mesh in `LOOK`'s colours and kept in a
 * cache keyed by the group's key; the cache grows lazily, bounded by the
 * prop, hero, curio and fitting catalogues. The condition does not enter
 * the key: it changes only grime and light scale, never the palette a mesh
 * is coloured from (a look test pins that). The room's instance buffers
 * depend only on the room, so a `setRoom` with the very same room object
 * keeps them and only rebuilds the small vertex arrays that bind them to
 * the cached meshes.
 *
 * Every GPU object is owned here and released in `dispose`, which the demo
 * calls on unmount. After a lost context the demo does not call it: the
 * context took every GPU object with it, so the demo drops the renderer and
 * builds a fresh one when the context is restored.
 */

import type { GlCaps } from "../gl/context";
import { mat4, multiply, perspective, fpsView, type Vec3 } from "../gl/math";
import {
  createFullscreen,
  createInstanceBuffer,
  createInstancedMesh,
  createMesh,
  createVertexBuffer,
  type InstanceBuffer,
  type InstancedMesh,
  type Mesh,
  type VertexBuffer,
} from "../gl/mesh";
import { createProgram, type Program } from "../gl/program";
import { createTarget, type Target } from "../gl/target";
import { createTextureArray, type TextureArray } from "../gl/textureArray";
import { ESCAPE_KEY, OUTSIDE_IDS } from "../world/escape";
import type { FaultFrame } from "../world/malfunction";
import type {
  CurioKind,
  HeroKind,
  InteriorKind,
  PropKind,
  RoomSpec,
} from "../world/types";
import { FLASH_TINT } from "./flash";
import { buildRoomMesh, type MeshData, type V3 } from "./geometry";
import { instanceGroups } from "./instances";
import { LAYER, LAYER_SIZE, layerPlan } from "./layers";
import { fillLightTexels, lightGrid, type LightGrid } from "./lightgrid";
import { accentFor, applyCondition, LOOK, propLook, type Look } from "./looks";
import type { MoverPart } from "./models";
import { buildCurioMesh } from "./models/curios";
import { buildHeroMesh } from "./models/heroes";
import { buildInteriorMesh } from "./models/interior";
import { buildPropMesh } from "./models/props";
import { OUTSIDE_FPS, stillAt } from "./outside";
import { moverDraw, restDraw, type MoverDraw, type Poses } from "./parts";
import {
  SCREEN_FPS,
  screenStillAt,
  type ScreenId,
  type ScreenState,
} from "./screens";
import { glassOf, inView, roomScreens, type Glass } from "./screens/place";
import { SHADOW_TEXELS, contactShadows } from "./shadows";
import {
  BRIGHT_FS,
  COMPOSITE_FS,
  DOWN_FS,
  FULLSCREEN_VS,
  INSTANCE_OFFSET_LOCATION,
  INSTANCE_TURN_LOCATION,
  SCENE_FS,
  SCENE_VS,
  UP_FS,
} from "./shaders";
import {
  drawPictogramLayer,
  drawTextLayers,
  outsidePainter,
  screenPainter,
} from "./text";
import { baseLayers } from "./textures";

/**
 * Where the player looks from: the eye in world metres (y up, head bob
 * already added), yaw in radians around the vertical axis and pitch in
 * radians, which the movement code keeps within +-30 degrees.
 */
export interface Camera {
  eye: Vec3;
  yaw: number;
  pitch: number;
}

/**
 * What a frame adds to the room itself: `poses`, where the props that can
 * move are drawn (`Poses` in `parts.ts`, by `poseKey`; empty for a room
 * nobody touched), `flash`, 0 to 1, the strength of a soft full-picture
 * flash in `FLASH_TINT` (`flash.ts`), drawn by the last pass, `still`,
 * true with reduced motion, when a beacon burns instead of flashing, and
 * `screen`, what the live screens are told (`ScreenState`).
 */
export interface FrameExtras {
  poses: Poses;
  flash: number;
  still: boolean;
  screen: ScreenState;
}

/**
 * The station's renderer.
 *
 * - `setRoom` builds the meshes, the texture array and the light grid for a
 *   room in `LOOK`; call it again when the room changes. It throws when the
 *   room needs more texture layers than the GPU holds (`caps.maxLayers`,
 *   at least 256 in WebGL2), a limit error like a failed shader: a shorter
 *   array would make the shader clamp the missing layers to the last one
 *   and show readable, wrong labels. That throw, and one from building the
 *   meshes (the room's and any prop model the cache lacks), come before
 *   the old room is released, so the old room stays drawn; only a failure
 *   on the GPU itself leaves nothing to draw. Called again with the same
 *   room object, it keeps the room's prop instance buffers. Every hero is
 *   in its place again afterwards, whatever `setGone` said before.
 * - `setGone` paints the room's contact shadow again without the heroes at
 *   these indices of `room.heroes` (a board being ridden, a cloud that flew
 *   off); an empty set brings every patch back. It moves and hides nothing
 *   else: a hero is taken away by its pose. Without a room it does nothing.
 * - `setOutside` hands over the words of the crawl behind the escape hatch
 *   (`crawlLines` in `data/crawl.ts`); none until it is called. They stay
 *   through `setRoom`, so whoever changes the room takes them back. A crawl
 *   that is on view shows the new ones on the next frame.
 * - `resize` rebuilds the offscreen targets for a new canvas size in device
 *   pixels.
 * - `draw` renders one frame: `levels` holds the zones' current light
 *   levels (the 0 to 255 light scale, in `room.lights` order), `seconds` the
 *   time for the portal's swirl, `doors` each door's open fraction by its
 *   leaves' mover key (`door:<fixtureIndex>`, a police box's `boxKey`, the
 *   escape hatch's `ESCAPE_KEY`), 0 closed to 1 open (a key
 *   that is missing is a closed door, and a fraction outside 0..1 is
 *   clamped), and `faults` the frames of running malfunctions by fixture
 *   index (from `faultFrames` in `world/malfunction.ts`). A fixture with
 *   no entry draws its parts at rest: leaves by `doors`, the lamp at its
 *   idle glow, no sparks, a shut lid and a whole disc. A frame drives the
 *   leaves in place of `doors`; `doors` itself never sees it. `blink` is
 *   the blink banks' gains (`BlinkState.gains`, `BLINK_CHANNELS` floats),
 *   uploaded as `uBlink` for the heroes' and curios' blinking lights.
 *   `extras` is the frame's `FrameExtras`. While the lid's fraction is over 0
 *   the view behind it is painted, from its beginning each time the lid
 *   leaves 0; with `extras.still` it is painted once, at `stillAt`. A
 *   `setRoom` in between paints it again on the new textures and goes on in
 *   time; a fresh renderer after a lost context begins again. The room's live
 *   screens are painted at `seconds`, or once with `extras.still`, at
 *   `screenStillAt`, and again when `extras.screen` changes, each only while
 *   the camera has its glass in view (`inView`).
 * - `dispose` frees every GPU object and may be called more than once.
 *
 * `draw` before `setRoom` or after `dispose` draws nothing.
 */
export interface Renderer {
  setRoom(room: RoomSpec): void;
  setGone(heroes: ReadonlySet<number>): void;
  setOutside(lines: readonly string[]): void;
  resize(width: number, height: number): void;
  draw(
    camera: Camera,
    levels: Float32Array,
    seconds: number,
    doors: ReadonlyMap<string, number>,
    faults: ReadonlyMap<number, FaultFrame>,
    blink: Float32Array,
    extras: FrameExtras,
  ): void;
  dispose(): void;
}

/**
 * A moving part on the GPU: its key, part and fixture index, its mesh,
 * its slide (`axis * travel`), its pivot, its rest gain, its swing
 * (the radians a wing turns when fully open, 0 for every other part) and
 * its blink bank's slot.
 */
interface GpuMover {
  key: string;
  part: MoverPart;
  fixture: number;
  mesh: Mesh;
  slide: V3;
  pivot: V3 | null;
  rest: number;
  swing: number;
  bank: number;
}

/**
 * Which mesh an instance group draws: its key, its family and, per family,
 * its kind, and its variant. The family picks the builder.
 */
export type GroupMesh =
  | { key: string; family: "prop"; kind: PropKind; variant: number }
  | { key: string; family: "hero"; kind: HeroKind; variant: number }
  | { key: string; family: "curio"; kind: CurioKind; variant: number }
  | { key: string; family: "interior"; kind: InteriorKind; variant: number };

/**
 * A group's mesh in `look`'s colours, from its family's builder: a prop's
 * `buildPropMesh`, a hero's `buildHeroMesh`, a curio's `buildCurioMesh` or
 * a console room fitting's `buildInteriorMesh`. The switch is exhaustive,
 * so a fifth family fails the typecheck here until it is given its
 * builder. Only a prop is built in `propLook`, the set dressing's colours;
 * a hero, a curio and a fitting keep the plain look.
 */
export function buildGroupMesh(g: GroupMesh, look: Look): MeshData {
  switch (g.family) {
    case "prop":
      return buildPropMesh(g.kind, g.variant, propLook(look));
    case "hero":
      return buildHeroMesh(g.kind, g.variant, look);
    case "curio":
      return buildCurioMesh(g.kind, g.variant, look);
    case "interior":
      return buildInteriorMesh(g.kind, g.variant, look);
    default: {
      const never: never = g;
      throw new Error(`renderer: no builder for ${JSON.stringify(never)}`);
    }
  }
}

/**
 * One prop, hero, curio or fitting kind and variant of the room on the GPU:
 * which mesh it draws (`id`), its instance buffer, kept while the room stays
 * the same, and the vertex array that binds it to the cached mesh, remade
 * on every `setRoom`.
 */
interface GpuGroup {
  id: GroupMesh;
  instances: InstanceBuffer;
  mesh: InstancedMesh | null;
}

/**
 * The room's light on the GPU: an R8 texture of one texel per grid cell,
 * the grid that maps cells to zones, and the byte array refilled from the
 * zones' levels before every upload.
 */
interface GpuLight {
  texture: WebGLTexture;
  grid: LightGrid;
  texels: Uint8Array;
}

/**
 * A live screen on the GPU: its glass, its texture layer, and what is on it:
 * the count of the picture (-1 for the still one, null for none) and whether
 * it shows the line.
 */
interface GpuScreen {
  id: ScreenId;
  glass: Glass;
  layer: number;
  shown: number | null;
  line: boolean;
}

/** The offscreen targets: the scene, three bloom steps down and two up. */
interface Targets {
  scene: Target;
  d0: Target;
  d1: Target;
  d2: Target;
  u0: Target;
  u1: Target;
}

/**
 * Vertical field of view: 70 degrees, a little wider than a classic
 * corridor shooter's feel on a tall screen.
 */
const FOV_Y = (70 * Math.PI) / 180;

/**
 * The near clip plane in metres. Flush door and portal parts stand up to
 * 0.3 m out from their wall and the eye stops 0.35 m from it, so the plane
 * must sit well inside 0.05 m or a face-to-the-wall view clips them.
 */
const NEAR = 0.02;

/** The far clip plane in metres, past the far end of the largest hub. */
const FAR = 200;

/**
 * Compiles the five programs and makes the procedural layers once, then
 * returns a renderer bound to `gl`. The offscreen targets use `caps.color`,
 * falling back to RGBA8 per target when the driver refuses a half-float
 * framebuffer. Throws when a shader does not compile, which is a
 * programming error, or when not even an RGBA8 target can be made.
 */
export function createRenderer(
  gl: WebGL2RenderingContext,
  caps: GlCaps,
): Renderer {
  const scene: Program = createProgram(gl, SCENE_VS, SCENE_FS);
  const bright = createProgram(gl, FULLSCREEN_VS, BRIGHT_FS);
  const down = createProgram(gl, FULLSCREEN_VS, DOWN_FS);
  const up = createProgram(gl, FULLSCREEN_VS, UP_FS);
  const composite = createProgram(gl, FULLSCREEN_VS, COMPOSITE_FS);
  const fullscreen = createFullscreen(gl);
  const base = baseLayers(LAYER_SIZE, 0x5eed);
  const pictogram = drawPictogramLayer(LAYER_SIZE);

  let disposed = false;
  let mesh: Mesh | null = null;
  let movers: GpuMover[] = [];
  let textures: TextureArray | null = null;
  let light: GpuLight | null = null;
  // The room's contact shadow texture and its size in metres.
  let shadow: { texture: WebGLTexture; w: number; d: number } | null = null;
  // The look's accents as `uAccents` takes them, built once per room load.
  let accents = new Float32Array(0);
  let room: RoomSpec | null = null;
  let look: Look | null = null;
  const groupMeshes = new Map<string, VertexBuffer>();
  let groups: GpuGroup[] = [];
  let targets: Targets | null = null;
  let size = { width: 1, height: 1 };
  // The view behind the escape hatch: its layer, the crawl's words, when
  // the lid left 0 (null while it is shut) and which picture is on the layer
  // (the count of twelfths, -1 for the still one, null for none).
  const paintOutside = outsidePainter();
  let outsideLayer: number | null = null;
  let outsideLines: readonly string[] = [];
  let opened: number | null = null;
  let onPane: number | null = null;
  const paintScreen = screenPainter();
  let screens: GpuScreen[] = [];
  const projection = mat4();
  const view = mat4();
  const viewProjection = mat4();
  // The static room and the movers leave the instance attributes
  // disabled, so they read these generic values: offset 0, turn 0 and slot
  // 0. A mover whose lights blink sets the slot for its own draw.
  gl.vertexAttrib3f(INSTANCE_OFFSET_LOCATION, 0, 0, 0);
  gl.vertexAttrib2f(INSTANCE_TURN_LOCATION, 0, 0);

  const releaseTargets = () => {
    if (targets === null) return;
    const { scene: s, d0, d1, d2, u0, u1 } = targets;
    for (const t of [s, d0, d1, d2, u0, u1]) t.dispose();
    targets = null;
  };

  const releaseRoom = () => {
    mesh?.dispose();
    mesh = null;
    for (const m of movers) m.mesh.dispose();
    movers = [];
    textures?.dispose();
    textures = null;
    if (light !== null) gl.deleteTexture(light.texture);
    light = null;
    outsideLayer = null;
    onPane = null;
    screens = [];
    if (shadow !== null) gl.deleteTexture(shadow.texture);
    shadow = null;
    room = null;
    look = null;
  };

  /** Deletes every group's vertex array; the instance buffers stay. */
  const releaseGroupMeshes = () => {
    for (const g of groups) {
      g.mesh?.dispose();
      g.mesh = null;
    }
  };

  /** Deletes every group's vertex array and instance buffer. */
  const releaseGroups = () => {
    releaseGroupMeshes();
    for (const g of groups) g.instances.dispose();
    groups = [];
  };

  /** Deletes every cached prop, hero, curio and fitting mesh. */
  const releaseGroupCache = () => {
    for (const v of groupMeshes.values()) v.dispose();
    groupMeshes.clear();
  };

  /**
   * Brings the view behind the escape hatch up to date for a frame at
   * `seconds` with the lid `open` this far. Does nothing while it is shut
   * or while the picture that is due is already on the layer.
   */
  const updateOutside = (open: number, seconds: number, still: boolean) => {
    if (open <= 0) {
      opened = null;
      onPane = null;
      return;
    }
    const id = OUTSIDE_IDS[room?.escape?.outside ?? -1];
    if (textures === null || outsideLayer === null || id === undefined) return;
    opened ??= seconds;
    // A hair is added, so that a twelfth of a second never falls short.
    const due = still
      ? -1
      : Math.max(0, Math.floor((seconds - opened) * OUTSIDE_FPS + 1e-6));
    if (due === onPane) return;
    onPane = due;
    const t = still ? stillAt(id) : due / OUTSIDE_FPS;
    textures.replaceLayer(outsideLayer, paintOutside(id, t, outsideLines));
  };

  /**
   * Brings the room's live screens up to date for a frame at `seconds`:
   * uploads a picture only where the one that is due, or the line, is not
   * what the layer shows. A screen out of view is left as it is, so the frame
   * that has it in view again finds it out of date and paints it first.
   */
  const updateScreens = (
    eye: Vec3,
    seconds: number,
    still: boolean,
    state: ScreenState,
  ) => {
    for (const s of screens) {
      const fps = SCREEN_FPS[s.id];
      // A hair is added, as in `updateOutside`.
      const due = still ? -1 : Math.floor(seconds * fps + 1e-6);
      if (due === s.shown && state.line === s.line) continue;
      if (!inView(s.glass, eye, viewProjection)) continue;
      s.shown = due;
      s.line = state.line;
      const t = still ? screenStillAt(s.id) : due / fps;
      textures?.replaceLayer(s.layer, paintScreen(s.id, t, state));
    }
  };

  const makeTarget = (w: number, h: number, depth: boolean): Target => {
    const t =
      createTarget(gl, w, h, caps.color, depth) ??
      createTarget(gl, w, h, "rgba8", depth);
    if (t === null) throw new Error("no render target could be created");
    return t;
  };

  const buildTargets = () => {
    releaseTargets();
    const { width, height } = size;
    targets = {
      scene: makeTarget(width, height, true),
      d0: makeTarget(width / 2, height / 2, false),
      d1: makeTarget(width / 4, height / 4, false),
      d2: makeTarget(width / 8, height / 8, false),
      u0: makeTarget(width / 2, height / 2, false),
      u1: makeTarget(width / 4, height / 4, false),
    };
  };

  /**
   * The room's light grid texture: immutable R8 storage of one texel per
   * cell, NEAREST so a cell never blends into its neighbour, clamped so a
   * point nudged past the grid's edge reads the edge cell.
   */
  const makeLight = (nextRoom: RoomSpec): GpuLight => {
    const grid = lightGrid(nextRoom);
    const texture = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texStorage2D(gl.TEXTURE_2D, 1, gl.R8, grid.width, grid.depth);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.bindTexture(gl.TEXTURE_2D, null);
    return { texture, grid, texels: new Uint8Array(grid.width * grid.depth) };
  };

  /**
   * The room's contact shadow texture from its texels (`contactShadows`,
   * painted before the old room is let go): immutable R8 storage, LINEAR
   * so the patches stay soft between texels, clamped at the grid's edge.
   */
  const makeShadow = (
    cs: ReturnType<typeof contactShadows>,
  ): { texture: WebGLTexture; w: number; d: number } => {
    const texture = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texStorage2D(gl.TEXTURE_2D, 1, gl.R8, cs.width, cs.depth);
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
    gl.texSubImage2D(
      gl.TEXTURE_2D,
      0,
      0,
      0,
      cs.width,
      cs.depth,
      gl.RED,
      gl.UNSIGNED_BYTE,
      cs.texels,
    );
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.bindTexture(gl.TEXTURE_2D, null);
    return {
      texture,
      w: cs.width / SHADOW_TEXELS,
      d: cs.depth / SHADOW_TEXELS,
    };
  };

  const pass = (
    program: Program,
    target: Target | null,
    source: WebGLTexture,
  ) => {
    gl.bindFramebuffer(gl.FRAMEBUFFER, target?.framebuffer ?? null);
    gl.viewport(
      0,
      0,
      target?.width ?? gl.drawingBufferWidth,
      target?.height ?? gl.drawingBufferHeight,
    );
    gl.useProgram(program.program);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, source);
    gl.uniform1i(program.uniform("uSource"), 0);
    if (target !== null) {
      gl.uniform2f(
        program.uniform("uHalfPixel"),
        0.5 / target.width,
        0.5 / target.height,
      );
    }
    fullscreen.draw();
  };

  return {
    setRoom(nextRoom) {
      if (disposed) return;
      const plan = layerPlan(nextRoom);
      if (plan.count > caps.maxLayers) {
        throw new Error(
          `room needs ${plan.count} texture layers, the GPU holds ${caps.maxLayers}`,
        );
      }
      // The meshes are built before the old room is let go, so a room that
      // cannot be built leaves the old one on the GPU and drawn.
      const nextLookApplied = applyCondition(LOOK, nextRoom.condition);
      const built = buildRoomMesh(nextRoom, nextLookApplied);
      // The same room object handed back (`enter` showing the same place
      // again): its instance buffers stay. This is read before anything
      // is released.
      const sameRoom = nextRoom === room;
      const nextGroups = sameRoom ? null : instanceGroups(nextRoom);
      const needed: readonly GroupMesh[] =
        nextGroups ?? groups.map((g) => g.id);
      // The prop, hero, curio and fitting meshes this room lacks
      // are built on the CPU before the old room is let go, like the room mesh,
      // so one that cannot be built leaves the old room drawn too.
      const fresh = new Map<string, MeshData>();
      for (const g of needed) {
        if (groupMeshes.has(g.key)) continue;
        fresh.set(g.key, buildGroupMesh(g, LOOK));
      }
      // The contact shadow is painted on the CPU before the release too.
      const nextShadow = contactShadows(nextRoom);
      releaseRoom();
      releaseGroupMeshes();
      if (nextGroups !== null) {
        releaseGroups();
        // An instance group is a `GroupMesh` as it stands (its count and
        // data ride along, a few floats each), so one map serves all four
        // families.
        groups = nextGroups.map((g) => ({
          id: g,
          instances: createInstanceBuffer(gl, g.data),
          mesh: null,
        }));
      }
      for (const g of groups) {
        const { key, family } = g.id;
        let vertices = groupMeshes.get(key);
        if (vertices === undefined) {
          // Every mesh the cache lacks was built above, before the release;
          // building one here would break the old-room guarantee.
          const data = fresh.get(key);
          if (data === undefined) {
            throw new Error(
              `renderer: ${family} mesh ${key} was not built before the release`,
            );
          }
          vertices = createVertexBuffer(gl, data);
          groupMeshes.set(key, vertices);
        }
        g.mesh = createInstancedMesh(gl, vertices, g.instances);
      }
      mesh = createMesh(gl, built.static);
      movers = built.movers.map((m) => ({
        key: m.key,
        part: m.part,
        fixture: m.fixture,
        mesh: createMesh(gl, m.mesh),
        slide: [
          m.axis[0] * m.travel,
          m.axis[1] * m.travel,
          m.axis[2] * m.travel,
        ],
        pivot: m.pivot,
        rest: m.rest,
        swing: m.swing,
        bank: m.bank,
      }));
      const array = createTextureArray(gl, LAYER_SIZE, plan.count);
      textures = array;
      base.forEach((pixels, i) => {
        if (i !== LAYER.pictogram) array.setLayer(i, pixels);
      });
      array.setLayer(LAYER.pictogram, pictogram);
      for (const { layer, pixels } of drawTextLayers(plan, LOOK, LAYER_SIZE)) {
        array.setLayer(layer, pixels);
      }
      array.finish();
      outsideLayer =
        nextRoom.escape === undefined ? null : plan.lookup("outside").layer;
      screens = roomScreens(nextRoom).map((screen) => ({
        id: screen.id,
        glass: glassOf(screen),
        layer: plan.lookup(screen.key).layer,
        shown: null,
        line: false,
      }));
      light = makeLight(nextRoom);
      shadow = makeShadow(nextShadow);
      accents = new Float32Array(
        nextLookApplied.accents.flatMap((c) => [...c]),
      );
      room = nextRoom;
      look = nextLookApplied;
    },

    setGone(heroes) {
      if (disposed || room === null || shadow === null) return;
      const next = makeShadow(contactShadows(room, heroes));
      gl.deleteTexture(shadow.texture);
      shadow = next;
    },

    setOutside(lines) {
      outsideLines = lines;
      onPane = null;
    },

    resize(width, height) {
      if (disposed) return;
      size = {
        width: Math.max(1, Math.floor(width)),
        height: Math.max(1, Math.floor(height)),
      };
      buildTargets();
    },

    draw(camera, levels, seconds, doors, faults, blink, extras) {
      if (
        disposed ||
        mesh === null ||
        textures === null ||
        light === null ||
        room === null ||
        look === null
      )
        return;
      perspective(projection, FOV_Y, size.width / size.height, NEAR, FAR);
      fpsView(view, camera.eye, camera.yaw, camera.pitch);
      multiply(viewProjection, projection, view);

      updateOutside(doors.get(ESCAPE_KEY) ?? 0, seconds, extras.still);
      updateScreens(camera.eye, seconds, extras.still, extras.screen);
      if (targets === null) buildTargets();
      const t = targets;
      if (t === null) return;

      // The light grid, refilled and uploaded on unit 1. Rows of an R8
      // texture are one byte a texel, so the unpack alignment must be 1
      // for a grid whose width is not a multiple of four.
      fillLightTexels(light.grid, levels, light.texels);
      gl.activeTexture(gl.TEXTURE1);
      gl.bindTexture(gl.TEXTURE_2D, light.texture);
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
      gl.texSubImage2D(
        gl.TEXTURE_2D,
        0,
        0,
        0,
        light.grid.width,
        light.grid.depth,
        gl.RED,
        gl.UNSIGNED_BYTE,
        light.texels,
      );
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
      // The contact shadow on unit 2.
      gl.activeTexture(gl.TEXTURE2);
      gl.bindTexture(gl.TEXTURE_2D, shadow?.texture ?? null);
      // The texture array on unit 0.
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D_ARRAY, textures.texture);

      // Scene.
      gl.bindFramebuffer(gl.FRAMEBUFFER, t.scene.framebuffer);
      gl.viewport(0, 0, t.scene.width, t.scene.height);
      const fog = look.palette.fog;
      gl.clearColor(fog[0], fog[1], fog[2], 1);
      gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
      gl.enable(gl.DEPTH_TEST);
      gl.enable(gl.CULL_FACE);
      gl.useProgram(scene.program);
      gl.uniformMatrix4fv(
        scene.uniform("uViewProjection"),
        false,
        viewProjection,
      );
      gl.uniform3f(
        scene.uniform("uEye"),
        camera.eye[0],
        camera.eye[1],
        camera.eye[2],
      );
      gl.uniform1i(scene.uniform("uTextures"), 0);
      gl.uniform1i(scene.uniform("uLightGrid"), 1);
      gl.uniform2f(
        scene.uniform("uGridSize"),
        light.grid.width,
        light.grid.depth,
      );
      gl.uniform3f(scene.uniform("uAccent"), ...accentFor(room, look));
      gl.uniform3fv(scene.uniform("uAccents"), accents);
      gl.uniform1f(scene.uniform("uLightScale"), look.lightScale);
      gl.uniform1f(scene.uniform("uFalloff"), look.falloff);
      gl.uniform1f(scene.uniform("uMinLight"), look.minLight);
      gl.uniform1f(scene.uniform("uBands"), look.bands);
      gl.uniform1f(scene.uniform("uGrime"), look.grime);
      gl.uniform1f(scene.uniform("uGrimeLayer"), LAYER.grime);
      gl.uniform1i(scene.uniform("uShadow"), 2);
      gl.uniform2f(
        scene.uniform("uShadowSize"),
        shadow?.w ?? 1,
        shadow?.d ?? 1,
      );
      gl.uniform1f(scene.uniform("uContactShadow"), look.contactShadow ?? 0);
      gl.uniform3f(scene.uniform("uEdgeColour"), ...look.edge.colour);
      gl.uniform1f(scene.uniform("uEdgeStrength"), look.edge.strength);
      gl.uniform1f(scene.uniform("uEdgeWidth"), look.edge.width);
      gl.uniform1i(
        scene.uniform("uEdgeEverywhere"),
        look.edge.everywhere ? 1 : 0,
      );
      gl.uniform2f(
        scene.uniform("uEdgeFade"),
        look.edge.fade?.from ?? 0,
        look.edge.fade?.to ?? 0,
      );
      gl.uniform1f(scene.uniform("uLdr"), caps.color === "rgba8" ? 1 : 0);
      // The blink banks' gains; `uBlink` names the whole array.
      gl.uniform1fv(scene.uniform("uBlink"), blink);
      const offset = scene.uniform("uModelOffset");
      const pivot = scene.uniform("uModelPivot");
      const scaleU = scene.uniform("uModelScale");
      const stretchU = scene.uniform("uModelStretch");
      const gain = scene.uniform("uGain");
      const time = scene.uniform("uTime");
      const yawU = scene.uniform("uModelYaw");
      const set = (d: MoverDraw) => {
        gl.uniform3f(offset, ...d.offset);
        gl.uniform3f(pivot, ...d.pivot);
        gl.uniform1f(scaleU, d.scale);
        gl.uniform1f(stretchU, d.stretch);
        gl.uniform1f(gain, d.gain);
        gl.uniform2f(yawU, Math.cos(d.yaw), Math.sin(d.yaw));
        gl.uniform1f(time, d.time);
      };
      // The static room at the identity: offset 0, pivot 0, scale 1, gain 1,
      // no turn.
      set(restDraw(seconds));
      mesh.draw();
      for (const m of movers) {
        const d = moverDraw(
          m,
          doors.get(m.key) ?? 0,
          faults.get(m.fixture),
          seconds,
          extras.poses.get(m.key),
          extras.still,
        );
        if (d === null) continue;
        set(d);
        gl.vertexAttrib2f(INSTANCE_TURN_LOCATION, 0, m.bank);
        m.mesh.draw();
      }
      gl.vertexAttrib2f(INSTANCE_TURN_LOCATION, 0, 0);
      // Back to the identity before the props, heroes and curios, so their
      // uGain is 1 and only their blink channels move their lights.
      set(restDraw(seconds));
      for (const g of groups) g.mesh?.draw();
      // And back to it once more, so nothing drawn after the instance
      // groups inherits anything but the identity.
      set(restDraw(seconds));
      gl.disable(gl.DEPTH_TEST);
      gl.disable(gl.CULL_FACE);

      // Bloom: bright pass, two Kawase steps down, two up.
      gl.useProgram(bright.program);
      gl.uniform1f(
        bright.uniform("uThreshold"),
        caps.color === "rgba8" ? 0.75 : look.bloom.threshold,
      );
      pass(bright, t.d0, t.scene.texture);
      pass(down, t.d1, t.d0.texture);
      pass(down, t.d2, t.d1.texture);
      pass(up, t.u1, t.d2.texture);
      pass(up, t.u0, t.u1.texture);

      // Composite to the canvas.
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.viewport(0, 0, gl.drawingBufferWidth, gl.drawingBufferHeight);
      gl.useProgram(composite.program);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, t.scene.texture);
      gl.uniform1i(composite.uniform("uScene"), 0);
      gl.activeTexture(gl.TEXTURE1);
      gl.bindTexture(gl.TEXTURE_2D, t.u0.texture);
      gl.uniform1i(composite.uniform("uBloom"), 1);
      gl.uniform1f(composite.uniform("uBloomStrength"), look.bloom.strength);
      gl.uniform1i(
        composite.uniform("uToneMap"),
        caps.color === "rgba16f" ? 1 : 0,
      );
      gl.uniform3f(composite.uniform("uFlashTint"), ...FLASH_TINT);
      gl.uniform1f(composite.uniform("uFlash"), extras.flash);
      fullscreen.draw();
      // Unbind the bloom from unit 1 and the scene from unit 0: the next
      // frame renders into both.
      gl.bindTexture(gl.TEXTURE_2D, null);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, null);
    },

    dispose() {
      if (disposed) return;
      disposed = true;
      releaseTargets();
      releaseRoom();
      releaseGroups();
      releaseGroupCache();
      for (const p of [scene, bright, down, up, composite]) p.dispose();
      fullscreen.dispose();
    },
  };
}
