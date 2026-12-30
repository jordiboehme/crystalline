/**
 * A mover's per-draw uniforms: the pure half of the renderer's mover loop,
 * so what a door, lamp, hatch lid, portal disc, police box door or rotor
 * is drawn with is tested without a GL context.
 *
 * Every way's moving parts come back from its model as movers (`Mover` in
 * `models/common.ts`): leaves keyed `door:<i>`, and `spark:<i>`,
 * `lamp:<i>`, `lid:<i>` and `disc:<i>`. Each one is drawn with its slide
 * (`axis * travel`) times an open fraction, a scale about its pivot, a turn
 * about its pivot's vertical (`yaw`), a gain and a swirl time. Leaves take the
 * door's fraction from `DoorState` unless a fault frame names their fixture.
 * A lid takes only the frame's.
 * Sparks are drawn only while a frame lights them. The lamp glows at its
 * rest gain and blinks brighter while a frame lights it. A disc scales,
 * flickers and shifts its swirl with the frame, and is skipped at scale 0.
 * A disc's frame gain is scaled by its rest gain, so a sealed disc's run
 * flickers about its dim rest glow and starts and ends with no jump.
 * A wing (a police box's door leaf) turns about its hinge by its swing
 * times its door's fraction, clamped to 0..1; no fault frame names it. So
 * does the escape hatch's lid, and its beacon reads the same fraction: it
 * is drawn only while the hatch is open, and flashes. The
 * rotor slides by its slide times `rotorPhase`, a cosine ease over
 * `ROTOR_PERIOD` seconds that starts and ends at rest, whatever the doors
 * and frames say. Every part but a wing is drawn at yaw 0, and
 * `swungPoint` is the shader's turn on the CPU, so the tests can follow a
 * wing's points to where the GPU draws them.
 * A prop (a hero, a curio or a part of one that can move) follows the
 * `MoverPose` the session gives it by its key: moved, turned about its
 * pivot's vertical, scaled and stretched in height about the pivot. With no
 * pose it is drawn as it was built, so an untouched room looks as if the
 * prop were instanced with the others, unless its rest gain is 0 (what is
 * inside a shut foam can): then only a pose brings it out. No other part
 * reads a pose.
 * A null result means the part is not drawn this frame.
 *
 * `restDraw` is the identity every other draw uses: the static room and
 * the prop and hero instances are drawn with it, so the scene shader's
 * pivot, scale, gain and offset change nothing for them. A hero's lights
 * blink through its blink channel (`uBlink`, H11), never through `uGain`,
 * which stays 1 for every instance.
 *
 * Only the fault frame's type is read from `world/malfunction.ts`: the
 * renderer takes the frames the session hands it and never runs the clock.
 */

import type { FaultFrame } from "../world/malfunction";
import { BLINK_LOW } from "./blink";
import type { V3 } from "./geometry";
import type { MoverPart } from "./models/common";

/**
 * What `moverDraw` reads of a mover: its part, its slide (`axis * travel`,
 * the offset when fully open, or at the rotor's top), its pivot (a disc's
 * centre, a wing's hinge or the point a prop's pose works about, in world
 * metres, null for every other part), its rest gain and its swing (the
 * radians a wing turns when fully open, 0 for every other part).
 */
export interface MoverInfo {
  part: MoverPart;
  slide: V3;
  pivot: V3 | null;
  rest: number;
  swing: number;
}

/**
 * One draw's uniforms: `uModelOffset`, `uModelPivot`, `uModelScale`,
 * `uModelStretch`, `uGain`, `uModelYaw` and `uTime`, in that order of the
 * fields. `stretch` scales the height over the pivot alone, before `scale`,
 * and is 1 for every part but a posed prop. `yaw` is the turn in radians
 * about the vertical through `pivot`, uploaded as its cosine and sine.
 */
export interface MoverDraw {
  offset: V3;
  pivot: V3;
  scale: number;
  stretch: number;
  gain: number;
  yaw: number;
  time: number;
}

/**
 * Where a prop that can move is drawn, against how it was built: `offset`
 * in metres, `yaw` in radians about the vertical through its pivot, `scale`
 * about the pivot, and `stretch` of its height alone about the pivot. At
 * scale or stretch 0 it is not drawn.
 */
export interface MoverPose {
  offset: V3;
  yaw: number;
  scale: number;
  stretch: number;
}

/** The pose that leaves a prop as it was built. */
export const REST_POSE: MoverPose = {
  offset: [0, 0, 0],
  yaw: 0,
  scale: 1,
  stretch: 1,
};

/**
 * The props' poses by their mover's key (`poseKey` in `models/common.ts`):
 * no entry is a prop at rest (not drawn when its rest gain is 0), null one
 * that is not drawn.
 */
export type Poses = ReadonlyMap<string, MoverPose | null>;

/**
 * How long, in seconds, the console room's rotor takes to rise to its top
 * and fall back to rest.
 */
export const ROTOR_PERIOD = 4;

/**
 * Where the rotor is in its rise and fall at `seconds`: 0 at rest, 1 at
 * the top, `0.5 - 0.5 * cos(2 pi seconds / ROTOR_PERIOD)`. A cosine ease,
 * so it is at rest at 0, slows to a stop at both ends and never leaves
 * 0..1.
 */
export function rotorPhase(seconds: number): number {
  return 0.5 - 0.5 * Math.cos((2 * Math.PI * seconds) / ROTOR_PERIOD);
}

/** How far the hatch must be open for its beacon to be lit. */
const BEACON_FROM = 0.05;

/** How long one flash of a beacon and the pause after it take, in seconds. */
const BEACON_PERIOD = 1;

/**
 * Point `p` turned by `yaw` radians about the vertical through `pivot`:
 * the scene shader's `uModelYaw` turn on the CPU, the same numbers as
 * `mat2(c, -s, s, c) * vec2(dx, dz)` in GLSL's column order. Its height
 * is unchanged. A positive yaw turns a point east of the pivot to its
 * north (`-z`).
 */
export function swungPoint(p: V3, pivot: V3, yaw: number): V3 {
  const dx = p[0] - pivot[0];
  const dz = p[2] - pivot[2];
  const c = Math.cos(yaw);
  const s = Math.sin(yaw);
  return [pivot[0] + c * dx + s * dz, p[1], pivot[2] - s * dx + c * dz];
}

/**
 * The uniforms that leave a draw as it is: no offset, scale 1 about the
 * origin, gain 1, no turn, and the frame's own swirl time. The renderer sets
 * them before the static room, again after the movers, before the props and
 * heroes, and once more after those, so every draw pass ends at the
 * identity.
 */
export function restDraw(seconds: number): MoverDraw {
  return {
    offset: [0, 0, 0],
    pivot: [0, 0, 0],
    scale: 1,
    stretch: 1,
    gain: 1,
    yaw: 0,
    time: seconds,
  };
}

/**
 * How mover `m` is drawn this frame, given its door's open fraction
 * (`doorOpen`, from `DoorState` by the mover's key, 0 when missing), the
 * running fault frame of its fixture (undefined while none runs), the
 * frame's time in seconds (which alone drives a rotor) and the pose the
 * session gives it, `posed` (`Poses`: undefined at rest, null not drawn), which only
 * a prop reads. `still` is reduced motion: a beacon then burns steadily.
 * See the module doc for each part; null means the part is not
 * drawn.
 */
export function moverDraw(
  m: MoverInfo,
  doorOpen: number,
  frame: FaultFrame | undefined,
  seconds: number,
  posed?: MoverPose | null,
  still = false,
): MoverDraw | null {
  const pose = posed === undefined ? REST_POSE : posed;
  const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
  const at = (k: number): V3 => [
    m.slide[0] * k,
    m.slide[1] * k,
    m.slide[2] * k,
  ];
  const plain = (offset: V3, gain: number): MoverDraw => ({
    offset,
    pivot: [0, 0, 0],
    scale: 1,
    stretch: 1,
    gain,
    yaw: 0,
    time: seconds,
  });
  switch (m.part) {
    case "leaf":
      return plain(at(clamp01(frame?.open ?? doorOpen)), 1);
    case "lid":
      return plain(at(clamp01(frame?.open ?? 0)), 1);
    case "spark":
      return frame !== undefined && frame.spark > 0
        ? plain([0, 0, 0], frame.spark)
        : null;
    case "lamp":
      return plain(
        [0, 0, 0],
        frame !== undefined && frame.lamp > 0 ? frame.lamp : m.rest,
      );
    case "disc": {
      // With no frame the disc is at rest: whole, at its rest gain, with
      // the swirl on the frame's clock.
      const f = frame ?? { scale: 1, gain: m.rest, shift: 0 };
      if (f.scale <= 0) return null;
      return {
        offset: [0, 0, 0],
        pivot: m.pivot ?? [0, 0, 0],
        scale: f.scale,
        stretch: 1,
        gain: frame === undefined ? m.rest : f.gain * m.rest,
        yaw: 0,
        time: seconds + f.shift,
      };
    }
    case "wing":
      // A hero's door: no fault frame names it, so `frame` is ignored.
      return {
        offset: [0, 0, 0],
        pivot: m.pivot ?? [0, 0, 0],
        scale: 1,
        stretch: 1,
        gain: 1,
        yaw: m.swing * clamp01(doorOpen),
        time: seconds,
      };
    case "beacon": {
      if (doorOpen < BEACON_FROM) return null;
      const lit = still || seconds % BEACON_PERIOD < BEACON_PERIOD / 2;
      return plain([0, 0, 0], lit ? 1 : BLINK_LOW);
    }
    case "rotor":
      return plain(at(rotorPhase(seconds)), 1);
    case "prop":
      if (pose === null || pose.scale <= 0 || pose.stretch <= 0) return null;
      if (posed === undefined && m.rest === 0) return null;
      return {
        offset: pose.offset,
        pivot: m.pivot ?? [0, 0, 0],
        scale: pose.scale,
        stretch: pose.stretch,
        gain: 1,
        yaw: pose.yaw,
        time: seconds,
      };
  }
}
