/**
 * The curio models' shared checks (2.6b), modelled on the hero test: every
 * kind and variant is built once at the origin, placed at every turn at an
 * instance height of 0.9 m the way the GPU places it, and measured. It
 * stays inside its turned catalogue size and between its surface and its
 * top, reaches that top, sits on its surface (a hovering curio's lowest
 * vertex is its lift over it, `curioLift`), winds every triangle with
 * its normal, stays under the triangle budget, glows only on its body, has
 * no part floating clear of its base or another part (held from its
 * lift), and carries blink
 * parts exactly when its kind's bank (`CURIO_BANK`) blinks. The whole
 * curio is checked, its moving parts in place. What only a
 * kind's own recipe carries is the per-batch tests' job.
 */

import { describe, expect, it } from "vitest";

import {
  CURIO_CATALOGUE,
  CURIO_KINDS,
  curioBox,
  curioLift,
} from "../world/curios";
import type { Curio, CurioKind } from "../world/types";
import { CELL } from "../world/units";
import { FLAG, createBuilder, type MeshData, type V3 } from "./geometry";
import { bankSlot } from "./blink";
import { createKit, frameAt, type Frame } from "./kit";
import { LOOK } from "./looks";
import {
  floatingGlow,
  inBox,
  looseParts,
  placeMesh,
  placeParts,
  positions,
  sameTriangles,
  recordingKitAt,
  worstWinding,
  type Part,
} from "./modelChecks";
import { poseKey, surfaces } from "./models/common";
import { buildCurio, buildCurioMesh, buildCurioMovers } from "./models/curios";
import { CURIO_BANK, curioHalf } from "./models/curios/common";
import { HILT, SWORD } from "./models/curios/gear";
import { canPoses, canShell, insideKey } from "./models/curios/vault";
import { moverDraw, swungPoint, type MoverPose } from "./parts";

const EPS = 1e-4;
/** The instance height every curio is placed at: a surface 0.9 m up. */
const H = 0.9;
/** Where every curio is placed, in cell units. */
const AT = { x: 4.5, y: 3 } as const;
/** The triangle cap a curio must stay under. */
const BUDGET = 1500;

/** A curio built once at the origin, with every kit call recorded. */
function buildRecorded(
  kind: CurioKind,
  variant: number,
): { mesh: MeshData; parts: Part[] } {
  const builder = createBuilder();
  const parts: Part[] = [];
  buildCurio(recordingKitAt(builder, parts), kind, variant, LOOK);
  return { mesh: builder.build(), parts };
}

/** Triangles per kind and variant at turn 0, for the table at the end. */
const triangles: string[] = [];

describe("curio models", () => {
  for (const kind of CURIO_KINDS) {
    const entry = CURIO_CATALOGUE[kind];
    for (let v = 0; v < entry.variants; v++) {
      const { mesh, parts } = buildRecorded(kind, v);
      const { top } = curioHalf(kind, v);
      triangles.push(`${kind} ${String(v)}: ${String(mesh.count / 3)}`);

      it(`${kind} variant ${String(v)} builds the same floats twice`, () => {
        // Built as the checks build it, moving parts in place.
        const b = createBuilder();
        buildCurio((f) => createKit(b, f), kind, v, LOOK);
        const again = b.build();
        expect(again.count).toBe(mesh.count);
        expect(Array.from(again.vertices)).toEqual(Array.from(mesh.vertices));
      });

      it(`${kind} variant ${String(v)} rests on its base or another part, from its lift`, () => {
        // Mutation caught: the drone's lift ignored here, so its whole
        // shell counts as floating.
        expect(looseParts(parts, null, curioLift(kind))).toEqual([]);
      });

      it(`${kind} variant ${String(v)} blinks exactly when its bank does`, () => {
        const blinks = parts.some((p) => p.flag >= FLAG.blink);
        expect(blinks).toBe(CURIO_BANK[kind] !== "steady");
      });

      for (let t = 0; t < 4; t++) {
        describe(`${kind} variant ${String(v)} turned ${String(t)}`, () => {
          const at: V3 = [AT.x * CELL, H, AT.y * CELL];
          const placed = placeMesh(mesh, t, at);
          const curio: Curio = {
            kind,
            variant: v,
            x: AT.x,
            y: AT.y,
            h: H,
            turn: t,
            seed: 0,
          };

          it("stays inside its turned size and between its surface and its top", () => {
            const box = curioBox(curio);
            const points = positions(placed);
            expect(points.length).toBeGreaterThan(0);
            for (const p of points) {
              expect(inBox(box, p, EPS)).toBe(true);
              expect(p[1]).toBeGreaterThanOrEqual(H - EPS);
              expect(p[1]).toBeLessThanOrEqual(H + top + EPS);
            }
          });

          it("reaches its top, and its lowest vertex is its lift over its surface", () => {
            // Mutation caught: a curio that floats clear of its surface, or
            // a drone part hanging below its lift.
            const ys = positions(placed).map((p) => p[1]);
            expect(Math.max(...ys)).toBeGreaterThanOrEqual(H + top - 1e-3);
            expect(
              Math.abs(Math.min(...ys) - (H + curioLift(kind))),
            ).toBeLessThanOrEqual(EPS);
          });

          it("winds every triangle with its normal", () => {
            expect(placed.count).toBeGreaterThan(0);
            expect(placed.count % 3).toBe(0);
            expect(worstWinding(placed)).toBeGreaterThan(0.999);
          });

          it("stays under the triangle budget", () => {
            expect(placed.count / 3).toBeLessThan(BUDGET);
          });

          it("glows only on or in its body", () => {
            expect(floatingGlow(placeParts(parts, t, at), null)).toEqual([]);
          });
        });
      }
    }
  }

  it("draws a lit sword's blade once, as a mover, at every turn", () => {
    // Mutation caught: a blade drawn twice or not at all, built off its
    // curio's anchor, height or turn, or without the slow pulse's slot.
    for (const variant of [1, 2])
      for (let t = 0; t < 4; t++) {
        const label = `v${String(variant)} t${String(t)}`;
        const { mesh } = buildRecorded("light-sword", variant);
        const body = buildCurioMesh("light-sword", variant, LOOK);
        const at: V3 = [AT.x * CELL, H, AT.y * CELL];
        const curio: Curio = {
          kind: "light-sword",
          variant,
          ...AT,
          h: H,
          turn: t,
          seed: 0,
        };
        const movers = buildCurioMovers(curio, 5, LOOK);
        expect(
          movers.map((m) => m.key),
          label,
        ).toEqual([poseKey("curios", 5)]);
        const [blade] = movers;
        expect(blade, label).toMatchObject({
          part: "prop",
          fixture: -1,
          rest: 1,
          swing: 0,
          bank: bankSlot("breathe"),
        });
        // The pivot is the emitter's top, where the blade starts.
        const foot = H + SWORD.standBase + HILT.length;
        expect(blade?.pivot?.[0], label).toBe(at[0]);
        expect(blade?.pivot?.[1], label).toBeCloseTo(foot, 9);
        expect(blade?.pivot?.[2], label).toBe(at[2]);
        const ys = positions(blade?.mesh ?? mesh).map((p) => p[1]);
        expect(Math.min(...ys), label).toBeCloseTo(foot, 5);
        expect(body.count, label).toBeGreaterThan(0);
        expect(
          sameTriangles(
            [placeMesh(body, t, at), ...movers.map((m) => m.mesh)],
            [placeMesh(mesh, t, at)],
          ),
          label,
        ).toBe(true);
      }
  });

  it("draws the cup's rings once, as a mover, at every turn", () => {
    // Mutation caught: rings drawn twice or not at all, or built off their
    // cup's anchor, height or turn.
    for (let t = 0; t < 4; t++) {
      const at: V3 = [AT.x * CELL, H, AT.y * CELL];
      const curio: Curio = {
        kind: "water-cup",
        variant: 0,
        ...AT,
        h: H,
        turn: t,
        seed: 0,
      };
      const movers = buildCurioMovers(curio, 5, LOOK);
      expect(movers).toHaveLength(1);
      const body = buildCurioMesh("water-cup", 0, LOOK);
      const { mesh } = buildRecorded("water-cup", 0);
      expect(
        sameTriangles(
          [placeMesh(body, t, at), ...movers.map((m) => m.mesh)],
          [placeMesh(mesh, t, at)],
        ),
        `t${String(t)}`,
      ).toBe(true);
    }
  });

  it("draws the foam can whole, shut and open, at every turn", () => {
    // Mutations caught: a part drawn twice or not at all, built off the
    // can's anchor, height or turn, turned the wrong way round, or an
    // inside that is drawn with nobody asking for it.
    const { mesh: open } = buildRecorded("foam-can", 0);
    const body = buildCurioMesh("foam-can", 0, LOOK);
    const shut = createBuilder();
    const shutKit = (f: Frame) => createKit(shut, f);
    buildCurio(shutKit, "foam-can", 0, LOOK, false);
    canShell(shutKit, surfaces(LOOK), frameAt([0, 0, 0], 0));
    const shutMesh = shut.build();
    for (let t = 0; t < 4; t++) {
      const at: V3 = [AT.x * CELL, H, AT.y * CELL];
      const curio: Curio = {
        kind: "foam-can",
        variant: 0,
        ...AT,
        h: H,
        turn: t,
        seed: 0,
      };
      const movers = buildCurioMovers(curio, 5, LOOK);
      expect(movers.map((m) => m.key)).toEqual([
        poseKey("curios", 5),
        insideKey(5),
      ]);
      /** What is drawn of the can with `poses`, as the renderer draws it. */
      const drawn = (poses: readonly (MoverPose | null | undefined)[]) => [
        placeMesh(body, t, at),
        ...movers.flatMap((m, i) => {
          const d = moverDraw(
            { ...m, slide: [0, 0, 0] },
            0,
            undefined,
            0,
            poses[i],
          );
          if (d === null) return [];
          expect(d.gain).toBe(1);
          const vertices = new Float32Array(m.mesh.vertices);
          const size = vertices.length / m.mesh.count;
          for (let v = 0; v < m.mesh.count; v++) {
            const o = v * size;
            const p = swungPoint(
              [vertices[o]!, vertices[o + 1]!, vertices[o + 2]!],
              d.pivot,
              d.yaw,
            );
            const n = swungPoint(
              [vertices[o + 3]!, vertices[o + 4]!, vertices[o + 5]!],
              [0, 0, 0],
              d.yaw,
            );
            vertices.set([p[0], p[1] + d.offset[1], p[2], ...n], o);
          }
          return [{ ...m.mesh, vertices }];
        }),
      ];
      const label = `t${String(t)}`;
      const whole = placeMesh(open, t, at);
      const closed = placeMesh(shutMesh, t, at);
      const opened = canPoses(1);
      const back = canPoses(0);
      expect(sameTriangles(drawn([]), [closed]), label).toBe(true);
      expect(
        sameTriangles(drawn([back.shell, back.inside]), [closed]),
        label,
      ).toBe(true);
      expect(
        sameTriangles(drawn([opened.shell, opened.inside]), [whole]),
        label,
      ).toBe(true);
    }
  });

  it("gives the sword in its cradle and every other curio no mover and its whole mesh", () => {
    // Mutation caught: a mover for the bladeless sword, or another
    // curio's part left out of its instanced mesh.
    for (const kind of CURIO_KINDS)
      for (let v = 0; v < CURIO_CATALOGUE[kind].variants; v++) {
        if (kind === "light-sword" && v > 0) continue;
        if (kind === "water-cup" || kind === "foam-can") continue;
        const curio: Curio = {
          kind,
          variant: v,
          ...AT,
          h: H,
          turn: 1,
          seed: 0,
        };
        const label = `${kind} ${String(v)}`;
        expect(buildCurioMovers(curio, 0, LOOK), label).toEqual([]);
        expect(buildCurioMesh(kind, v, LOOK).count, label).toBe(
          buildRecorded(kind, v).mesh.count,
        );
      }
  });

  it("refuses a variant the catalogue does not have", () => {
    expect(() => buildCurioMesh("green-pistol", 1, LOOK)).toThrow(
      /no variant 1/,
    );
    expect(() => buildCurioMesh("light-sword", -1, LOOK)).toThrow(
      /no variant -1/,
    );
  });

  it("logs every kind and variant's triangle count at turn 0", () => {
    expect(triangles).toHaveLength(
      CURIO_KINDS.reduce((n, k) => n + CURIO_CATALOGUE[k].variants, 0),
    );
    console.info(`curio triangles at turn 0:\n${triangles.join("\n")}`);
  });
});
