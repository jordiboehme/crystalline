import { describe, expect, it } from "vitest";

import { LAMP_ON, REST_FRAME, type FaultFrame } from "../world/malfunction";
import { BLINK_LOW } from "./blink";
import { DISC_SEALED_GAIN, LAMP_IDLE } from "./models";
import {
  moverDraw,
  REST_POSE,
  restDraw,
  ROTOR_PERIOD,
  swungPoint,
  type MoverInfo,
} from "./parts";
import { SCENE_FS, SCENE_VS } from "./shaders";

const SLIDE: [number, number, number] = [0.5, 0, 0];
const T = 12.5;

const info = (
  part: MoverInfo["part"],
  rest = 1,
  pivot: MoverInfo["pivot"] = null,
): MoverInfo => ({ part, slide: SLIDE, pivot, rest, swing: 0 });

const frame = (p: Partial<FaultFrame>): FaultFrame => ({ ...REST_FRAME, ...p });

describe("moverDraw", () => {
  describe("a leaf", () => {
    it("slides by the door's fraction with no frame, at gain 1", () => {
      expect(moverDraw(info("leaf"), 0.5, undefined, T)).toEqual({
        offset: [0.25, 0, 0],
        pivot: [0, 0, 0],
        scale: 1,
        stretch: 1,
        gain: 1,
        yaw: 0,
        time: T,
      });
    });

    it("takes the frame's fraction over the door's", () => {
      const d = moverDraw(info("leaf"), 1, frame({ open: 0.4 }), T);
      expect(d?.offset[0]).toBeCloseTo(0.2, 12);
      expect(d?.offset.slice(1)).toEqual([0, 0]);
    });

    it("clamps the fraction to 1", () => {
      expect(moverDraw(info("leaf"), 1.3, undefined, T)?.offset).toEqual(SLIDE);
    });
  });

  describe("a spark cluster", () => {
    it("is not drawn with no frame or a dark one", () => {
      expect(moverDraw(info("spark", 0), 0, undefined, T)).toBeNull();
      expect(moverDraw(info("spark", 0), 0, frame({ spark: 0 }), T)).toBeNull();
    });

    it("glows at the frame's spark gain, in place", () => {
      const d = moverDraw(info("spark", 0), 1, frame({ spark: 2.5 }), T);
      expect(d?.offset).toEqual([0, 0, 0]);
      expect(d?.gain).toBe(2.5);
    });
  });

  describe("a lamp", () => {
    it("glows at its rest gain with no frame or an unlit one", () => {
      const lamp = info("lamp", LAMP_IDLE);
      expect(LAMP_IDLE).toBe(0.3);
      expect(moverDraw(lamp, 0, undefined, T)?.gain).toBe(0.3);
      expect(moverDraw(lamp, 0, frame({ lamp: 0 }), T)?.gain).toBe(0.3);
    });

    it("blinks to LAMP_ON while lit", () => {
      const d = moverDraw(
        info("lamp", LAMP_IDLE),
        0,
        frame({ lamp: LAMP_ON }),
        T,
      );
      expect(d?.gain).toBe(LAMP_ON);
    });
  });

  describe("a lid", () => {
    it("slides the full way at open 1 and stays shut with no frame", () => {
      expect(moverDraw(info("lid"), 0, frame({ open: 1 }), T)?.offset).toEqual(
        SLIDE,
      );
      expect(moverDraw(info("lid"), 1, undefined, T)?.offset).toEqual([
        0, 0, 0,
      ]);
    });
  });

  describe("a disc", () => {
    const pivot: [number, number, number] = [3, 1.35, 4.15];

    it("draws at its rest gain with no frame", () => {
      for (const rest of [1, DISC_SEALED_GAIN]) {
        const d = moverDraw(info("disc", rest, pivot), 0, undefined, T);
        expect(d).toEqual({
          offset: [0, 0, 0],
          pivot,
          scale: 1,
          stretch: 1,
          gain: rest,
          yaw: 0,
          time: T,
        });
      }
      expect(DISC_SEALED_GAIN).toBe(0.5);
    });

    it("scales, flickers and shifts its swirl with the frame", () => {
      const f = frame({ scale: 0.5, gain: 1.6, shift: 0.2 });
      const d = moverDraw(info("disc", 1, pivot), 0, f, T);
      expect(d?.pivot).toEqual(pivot);
      expect(d?.scale).toBe(0.5);
      expect(d?.gain).toBe(1.6);
      expect(d?.time).toBeCloseTo(T + 0.2, 12);
    });

    it("scales a sealed disc's run gains by its rest gain, with no jump", () => {
      const sealed = info("disc", DISC_SEALED_GAIN, pivot);
      const flicker = moverDraw(sealed, 0, frame({ gain: 1.6 }), T);
      expect(flicker?.gain).toBeCloseTo(1.6 * DISC_SEALED_GAIN, 12);
      // A run's calm frame (gain 1) draws the disc at its rest glow, so a
      // run starts and ends where the rest leaves off.
      const calm = moverDraw(sealed, 0, frame({ gain: 1 }), T);
      expect(calm?.gain).toBe(moverDraw(sealed, 0, undefined, T)?.gain);
    });

    it("is not drawn at scale 0", () => {
      const d = moverDraw(info("disc", 1, pivot), 0, frame({ scale: 0 }), T);
      expect(d).toBeNull();
    });
  });

  it("gives every part but a disc pivot 0 and scale 1", () => {
    const f = frame({ open: 0.5, spark: 2, lamp: LAMP_ON, scale: 0.3 });
    for (const part of ["leaf", "spark", "lamp", "lid"] as const) {
      const d = moverDraw(info(part, 1, [9, 9, 9]), 0.5, f, T);
      expect(d?.pivot).toEqual([0, 0, 0]);
      expect(d?.scale).toBe(1);
    }
  });
});

describe("the identity draw", () => {
  it("draws the room and the props with offset 0, pivot 0, scale 1, gain 1", () => {
    expect(restDraw(T)).toEqual({
      offset: [0, 0, 0],
      pivot: [0, 0, 0],
      scale: 1,
      stretch: 1,
      gain: 1,
      yaw: 0,
      time: T,
    });
  });

  it("places a vertex exactly where it was under the rest uniforms", () => {
    // The vertex shader's placement, in single precision as the GPU does
    // it: the offset from the pivot turned by (cos, sin) of the yaw in the
    // xz plane, then pivot + turned * scale + offset. At the rest values
    // every step is exact, so today's image is unchanged bit for bit.
    const f = Math.fround;
    const d = restDraw(T);
    const c = f(Math.cos(d.yaw));
    const s = f(Math.sin(d.yaw));
    const place = (p: [number, number, number]) => {
      const l = [0, 1, 2].map((k) => f((p[k] ?? 0) - d.pivot[k as 0]));
      const lx = l[0] ?? 0;
      const ly = l[1] ?? 0;
      const lz = l[2] ?? 0;
      const turned = [
        f(f(c * lx) + f(s * lz)),
        f(ly * d.stretch),
        f(f(-s * lx) + f(c * lz)),
      ];
      return [0, 1, 2].map((k) =>
        f(
          f(d.pivot[k as 0] + f((turned[k] ?? 0) * d.scale)) + d.offset[k as 0],
        ),
      );
    };
    const values = [0, 1e-7, -3.14159, 12.345678, 199.99, -0.1].map(f);
    for (const x of values) {
      for (const z of values) {
        const at = place([x, f(1.5), z]);
        expect(Object.is(at[0], x) || (x === 0 && at[0] === 0)).toBe(true);
        expect(Object.is(at[1], f(1.5))).toBe(true);
        expect(Object.is(at[2], z) || (z === 0 && at[2] === 0)).toBe(true);
      }
    }
    for (const c of [0, 0.02, 0.7, 1.4, 3.5]) {
      expect(f(f(c) * d.gain)).toBe(f(c));
    }
  });

  it("is the formula the vertex shader places with", () => {
    expect(SCENE_VS).toContain("uniform vec3 uModelPivot;");
    expect(SCENE_VS).toContain("uniform float uModelScale;");
    expect(SCENE_VS).toContain("uniform float uModelStretch;");
    expect(SCENE_VS).toContain(
      "vec3 placed = vec3(xz.x, aPosition.y, xz.y) + aInstanceOffset;",
    );
    expect(SCENE_VS).toContain("uniform vec2 uModelYaw;");
    expect(SCENE_VS).toContain("vec3 local = placed - uModelPivot;");
    expect(SCENE_VS).toContain("vec2 turned = yaw * local.xz;");
    expect(SCENE_VS).toContain(
      "vec3 world = uModelPivot + vec3(turned.x, local.y * uModelStretch, turned.y) * uModelScale + uModelOffset;",
    );
  });

  it("scales every exit of the fragment shader by uGain", () => {
    expect(SCENE_FS).toContain("uniform float uGain;");
    const exits = SCENE_FS.split("\n").filter((l) =>
      l.includes("outColour = "),
    );
    // Emissive, lamp, signal, blink, portal and the lit path.
    expect(exits).toHaveLength(6);
    for (const line of exits) expect(line).toContain("uGain");
  });

  it("reads the derivatives and the swirl before any exit", () => {
    const main = SCENE_FS.slice(SCENE_FS.indexOf("void main()"));
    const firstExit = main.indexOf("outColour = ");
    for (const read of ["dFdx(vUv)", "dFdy(vUv)", "float swirl = "]) {
      const at = main.indexOf(read);
      expect(at).toBeGreaterThan(0);
      expect(at).toBeLessThan(firstExit);
    }
  });
});

describe("wing and rotor parts (2.6e C16)", () => {
  const wing: MoverInfo = {
    part: "wing",
    slide: [0, 0, 0],
    pivot: [2, 0, 3],
    rest: 1,
    swing: Math.PI / 3,
  };

  it("turns a wing by its swing times the open fraction, clamped", () => {
    // Mutation caught: the yaw not scaled by the fraction, or not clamped.
    expect(moverDraw(wing, 0, undefined, 1)?.yaw).toBe(0);
    expect(moverDraw(wing, 0.5, undefined, 1)?.yaw).toBeCloseTo(Math.PI / 6);
    expect(moverDraw(wing, 2, undefined, 1)?.yaw).toBeCloseTo(Math.PI / 3);
    expect(moverDraw(wing, 0.5, undefined, 1)?.pivot).toEqual([2, 0, 3]);
    expect(moverDraw(wing, 0.5, undefined, 1)?.offset).toEqual([0, 0, 0]);
  });

  it("leaves every other part and the rest draw at yaw 0", () => {
    // Mutation caught: restDraw or a door leaf picking up a yaw.
    expect(restDraw(3).yaw).toBe(0);
    const leaf: MoverInfo = {
      part: "leaf",
      slide: [1, 0, 0],
      pivot: null,
      rest: 1,
      swing: 0,
    };
    expect(moverDraw(leaf, 1, undefined, 3)?.yaw).toBe(0);
  });

  it("slides the rotor up and back over its period", () => {
    // Mutation caught: a sine (not at rest at 0), or the period ignored.
    const rotor: MoverInfo = {
      part: "rotor",
      slide: [0, 0.3, 0],
      pivot: null,
      rest: 1,
      swing: 0,
    };
    expect(moverDraw(rotor, 0, undefined, 0)?.offset[1]).toBeCloseTo(0);
    expect(
      moverDraw(rotor, 0, undefined, ROTOR_PERIOD / 2)?.offset[1],
    ).toBeCloseTo(0.3);
    expect(moverDraw(rotor, 0, undefined, ROTOR_PERIOD)?.offset[1]).toBeCloseTo(
      0,
    );
    for (let s = 0; s < 2 * ROTOR_PERIOD; s += 0.05) {
      const y = moverDraw(rotor, 0, undefined, s)?.offset[1] ?? -1;
      expect(y).toBeGreaterThanOrEqual(-1e-9);
      expect(y).toBeLessThanOrEqual(0.3 + 1e-9);
    }
  });

  it("turns a point about the pivot's vertical, as the shader does", () => {
    // Mutation caught: the sign of the sine flipped between the two sides.
    const p = swungPoint([3, 1, 3], [2, 0, 3], Math.PI / 2);
    expect(p[0]).toBeCloseTo(2);
    expect(p[1]).toBe(1);
    expect(p[2]).toBeCloseTo(2); // east of the pivot turns to north of it
    expect(swungPoint([3, 1, 3], [2, 0, 3], 0)).toEqual([3, 1, 3]);
  });
});

describe("a beacon", () => {
  const beacon = info("beacon");
  const gainAt = (open: number, seconds: number, still = false) =>
    moverDraw(beacon, open, undefined, seconds, undefined, still)?.gain;

  it("is dark while the hatch is shut and flashes once a second while it is open", () => {
    // Mutation caught: a light that burns over a shut hatch, two flashes a
    // second, or one that goes fully out between them.
    expect(moverDraw(beacon, 0, undefined, 0)).toBeNull();
    expect(moverDraw(beacon, 0.049, undefined, 0)).toBeNull();
    for (const open of [0.05, 0.5, 1]) {
      expect(gainAt(open, 0)).toBe(1);
      expect(gainAt(open, 0.49)).toBe(1);
      expect(gainAt(open, 0.5)).toBe(BLINK_LOW);
      expect(gainAt(open, 0.99)).toBe(BLINK_LOW);
      expect(gainAt(open, 1)).toBe(1);
    }
    let edges = 0;
    for (let tick = 1; tick <= 350; tick++)
      if (gainAt(1, tick / 35) !== gainAt(1, (tick - 1) / 35)) edges++;
    expect(edges).toBe(20);
  });

  it("burns steadily with reduced motion, and is still dark when shut", () => {
    for (const s of [0, 0.3, 0.5, 0.8, 7.6]) expect(gainAt(1, s, true)).toBe(1);
    expect(gainAt(0, 0.3, true)).toBeUndefined();
  });

  it("stays where it is, whatever the door does", () => {
    expect(moverDraw(beacon, 1, undefined, T, undefined, true)).toEqual(
      restDraw(T),
    );
  });
});

describe("a prop part", () => {
  const prop: MoverInfo = {
    part: "prop",
    slide: [0, 0, 0],
    pivot: [4, 0.9, 7],
    rest: 1,
    swing: 0,
  };

  it("stays away with no pose when its rest gain is 0, and is whole with one", () => {
    // Mutation caught: a shut can that shows what is in it, or an inside
    // that is drawn black.
    const hidden = { ...prop, rest: 0 };
    expect(moverDraw(hidden, 0, undefined, T)).toBeNull();
    expect(moverDraw(hidden, 0, undefined, T, null)).toBeNull();
    expect(moverDraw(hidden, 0, undefined, T, REST_POSE)).toEqual(
      moverDraw(prop, 0, undefined, T, REST_POSE),
    );
  });

  it("is drawn as built, about its pivot, with no pose and at the rest pose", () => {
    // Mutation caught: a prop without a pose skipped (it would just be
    // missing from an untouched room), or a rest pose that moves it.
    const rest = { ...restDraw(T), pivot: [4, 0.9, 7] };
    expect(moverDraw(prop, 0, undefined, T)).toEqual(rest);
    expect(moverDraw(prop, 0, undefined, T, REST_POSE)).toEqual(rest);
    // Neither a door nor a fault frame moves it.
    expect(moverDraw(prop, 1, frame({ open: 1, gain: 2 }), T)).toEqual(rest);
  });

  it("takes its offset, turn, scale and stretch from the pose", () => {
    // Mutation caught: a field of the pose dropped, or two swapped.
    const pose = {
      offset: [1, 2, 3] as [number, number, number],
      yaw: 0.4,
      scale: 0.5,
      stretch: 0.25,
    };
    expect(moverDraw(prop, 0, undefined, T, pose)).toEqual({
      ...pose,
      pivot: [4, 0.9, 7],
      gain: 1,
      time: T,
    });
  });

  it("is not drawn at a null pose, at stretch 0 or at scale 0", () => {
    const gone = (p: Partial<typeof REST_POSE>) =>
      moverDraw(prop, 0, undefined, T, { ...REST_POSE, ...p });
    expect(moverDraw(prop, 0, undefined, T, null)).toBeNull();
    expect(gone({ stretch: 0 })).toBeNull();
    expect(gone({ scale: 0 })).toBeNull();
    expect(gone({})).not.toBeNull();
  });

  it("is the only part that follows a pose", () => {
    // Mutation caught: a null pose that hides a door leaf, or a pose read
    // before the part is looked at.
    const pose = {
      ...REST_POSE,
      offset: [9, 9, 9] as [number, number, number],
    };
    const f = frame({ open: 0.5, spark: 2, lamp: LAMP_ON, scale: 0.3 });
    for (const part of [
      "leaf",
      "spark",
      "lamp",
      "lid",
      "disc",
      "wing",
      "beacon",
      "rotor",
    ] as const) {
      const m = info(part, 1, [3, 0, 4]);
      const plain = moverDraw(m, 0.5, f, T);
      expect(plain, part).not.toBeNull();
      expect(plain?.stretch, part).toBe(1);
      expect(moverDraw(m, 0.5, f, T, pose), part).toEqual(plain);
      expect(moverDraw(m, 0.5, f, T, null), part).toEqual(plain);
    }
  });
});
