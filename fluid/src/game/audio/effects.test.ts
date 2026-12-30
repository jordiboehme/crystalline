import { describe, expect, it } from "vitest";

import { LIFT_RIDE_MS } from "../timing";
import type { DoorSound, PropSound } from "./cues";
import {
  doorPatch,
  escapePatch,
  faultPatch,
  gravityPatch,
  hatchPatch,
  hoverPatch,
  hoverStartPatch,
  klaxonPatch,
  portalPatch,
  propPatch,
  ridePatch,
  stepPatch,
  terminalPatch,
} from "./effects";
import { FLASH_RISE_S } from "../render/flash";
import { CAN_S, CAN_TWIST_S } from "../timing";
import { midiHz, patchLength, valueAt, type Patch, type Voice } from "./patch";
import { FIVE_TONES } from "./signature";

const DOORS: readonly DoorSound[] = [
  "sliding",
  "bulkhead",
  "blast",
  "exit",
  "box",
];
const PROPS = Object.keys({
  cloud: true,
  "blade-out": true,
  "blade-in": true,
  "can-open": true,
  "can-close": true,
  gun: true,
  pack: true,
  tower: true,
  handheld: true,
  snow: true,
  thud: true,
} satisfies Record<PropSound, true>) as PropSound[];
const WAYS = ["door", "hatch", "portal"] as const;

/** Every one-shot and the ride's two phases, as the director plays them. */
function everyEffect(): Patch[] {
  return [
    stepPatch(0, false, 0),
    stepPatch(1, false, 1),
    stepPatch(7, true, 0),
    stepPatch(8, true, 1),
    ...DOORS.flatMap((s) => [doorPatch(s, true), doorPatch(s, false)]),
    hatchPatch(),
    gravityPatch(true),
    gravityPatch(false),
    hoverPatch(),
    hoverStartPatch(true),
    hoverStartPatch(false),
    ...PROPS.map(propPatch),
    portalPatch(),
    terminalPatch(),
    ...WAYS.flatMap((w) => [1, 2, 3].map((run) => faultPatch(w, run))),
    ridePatch("depart"),
    ridePatch("arrive"),
    escapePatch(true),
    escapePatch(false),
    klaxonPatch(),
  ];
}

/** The thump of a footstep: its only sine voice. */
function thump(patch: Patch): Voice {
  const v = patch.voices.find((voice) => voice.wave === "sine");
  if (v === undefined) throw new Error(`${patch.name} has no thump`);
  return v;
}

describe("effects", () => {
  // Mutation caught: a 60 s patch, a patch with no voice, a gain above 1
  // (clipping on the effects bus) or at 0 (a voice nobody hears).
  it("keeps every patch short, voiced and in gain", () => {
    for (const patch of everyEffect()) {
      expect(patchLength(patch), patch.name).toBeLessThanOrEqual(6);
      expect(patch.voices.length, patch.name).toBeGreaterThan(0);
      for (const v of patch.voices) {
        expect(v.gain, patch.name).toBeGreaterThan(0);
        expect(v.gain, patch.name).toBeLessThanOrEqual(1);
      }
    }
  });

  // Mutation caught: one patch for both directions of a door.
  it("sounds a door's opening and its closing differently", () => {
    for (const sound of DOORS) {
      // The voices, not the names, which always differ.
      expect(doorPatch(sound, true).voices, sound).not.toEqual(
        doorPatch(sound, false).voices,
      );
    }
  });

  // Mutation caught: a constant step, a random pitch (the same arguments
  // giving two patches), the foot ignored, or running as loud as walking.
  it("varies a step's pitch by its number, a semitone lower on foot 1", () => {
    const pitches = new Set<number>();
    for (let n = 0; n < 50; n++) {
      const a = stepPatch(n, false, 0);
      expect(stepPatch(n, false, 0)).toEqual(a);
      const hz = thump(a).pitch[0]!.value;
      pitches.add(hz);
      const lower = thump(stepPatch(n, false, 1)).pitch[0]!.value;
      expect(lower / hz).toBeCloseTo(2 ** (-1 / 12), 9);
    }
    expect(pitches.size).toBeGreaterThan(1);
    const walk = Math.max(...stepPatch(3, false, 0).voices.map((v) => v.gain));
    const run = Math.max(...stepPatch(3, true, 0).voices.map((v) => v.gain));
    expect(run).toBeGreaterThan(walk);
  });

  // Mutation caught: the fault's run ignored (every run the same sound,
  // F15).
  it("sounds a fault's runs differently", () => {
    for (const way of WAYS) {
      const voices = (run: number) => faultPatch(way, run).voices;
      expect(voices(1), way).not.toEqual(voices(2));
      expect(voices(2), way).not.toEqual(voices(3));
      expect(faultPatch(way, 4), way).toEqual(faultPatch(way, 4));
    }
  });

  // Mutation caught: a ride hum that ends before the ride (no loop), or
  // one that reaches its top before the ride has lasted `LIFT_RIDE_MS`.
  it("holds the ride's hum, risen over the ride, until it is stopped (F16)", () => {
    const depart = ridePatch("depart");
    expect(depart.loop).toBe(true);
    const ride = LIFT_RIDE_MS / 1000;
    for (const v of depart.voices) {
      const top = valueAt(v.pitch, ride);
      expect(valueAt(v.pitch, ride / 2)).toBeLessThan(top);
      expect(valueAt(v.pitch, ride * 10)).toBeCloseTo(top, 9);
      expect(valueAt(v.pitch, 0)).toBeLessThan(top);
    }
    expect(ridePatch("arrive").loop).not.toBe(true);
  });

  // Mutation caught: one sound for both directions, a thud that rises or a
  // lift that falls.
  it("sounds gravity on as a low falling thud and off as a rising lift", () => {
    const on = gravityPatch(true);
    const off = gravityPatch(false);
    expect(on.voices).not.toEqual(off.voices);
    const down = thump(on);
    const up = thump(off);
    expect(valueAt(down.pitch, 0.25)).toBeLessThan(valueAt(down.pitch, 0));
    expect(valueAt(down.pitch, 0)).toBeLessThan(100);
    expect(valueAt(up.pitch, 0.35)).toBeGreaterThan(valueAt(up.pitch, 0));
    expect(down.gain).toBeGreaterThan(up.gain);
  });

  // Mutation caught: one sound for both ways of a blade, a hum that does not
  // follow the blade, a loop left running, an edge as long as the hum.
  it("hums up as a blade comes out and down as it goes in, with a short edge of noise", () => {
    const [out, back] = [propPatch("blade-out"), propPatch("blade-in")];
    for (const [patch, rises] of [
      [out, true],
      [back, false],
    ] as const) {
      expect(patch.loop).not.toBe(true);
      expect(patchLength(patch)).toBeLessThanOrEqual(1.5);
      const hums = patch.voices.filter((v) => v.wave !== "noise");
      expect(hums.length).toBeGreaterThan(0);
      for (const v of hums) {
        const [from, to] = [valueAt(v.pitch, 0), valueAt(v.pitch, 0.6)];
        expect(to > from).toBe(rises);
        expect(Math.max(from, to)).toBeLessThan(260);
      }
      const edge = patch.voices.filter((v) => v.wave === "noise");
      expect(edge).toHaveLength(1);
      expect(edge[0]!.length + edge[0]!.env.r).toBeLessThan(0.4);
    }
  });

  // Mutations caught: one sound for both ways, a click before the can has
  // stopped, a sound a laptop's speakers cannot play, or one as loud as the
  // escape hatch's lid.
  it("twists dully and ends in a soft metal click as the can stops", () => {
    const [open, close] = [propPatch("can-open"), propPatch("can-close")];
    expect(open.voices).not.toEqual(close.voices);
    const loudest = (p: Patch) => Math.max(...p.voices.map((v) => v.gain));
    for (const patch of [open, close]) {
      expect(patch.loop).not.toBe(true);
      expect(patchLength(patch)).toBeLessThan(CAN_S + 0.4);
      expect(loudest(patch)).toBeLessThan(loudest(escapePatch(false)) * 0.75);
      for (const v of patch.voices) {
        const steps = v.wave === "noise" ? v.filter!.cutoff : v.pitch;
        for (const step of steps) expect(step.value).toBeGreaterThan(200);
      }
      const click = patch.voices.filter((v) => v.at >= CAN_S - 0.02);
      const twist = patch.voices.filter((v) => v.at < CAN_S - 0.02);
      expect(click.length).toBeGreaterThan(1);
      expect(twist.length).toBeGreaterThan(0);
      for (const v of click) expect(v.env.a).toBeLessThanOrEqual(0.003);
      expect(
        Math.max(
          ...click
            .filter((v) => v.wave !== "noise")
            .map((v) => valueAt(v.pitch, v.at)),
        ),
      ).toBeGreaterThan(1000);
      for (const v of twist) {
        expect(v.wave).toBe("noise");
        expect(Math.max(...v.filter!.cutoff.map((x) => x.value))).toBeLessThan(
          1200,
        );
      }
    }
    // The twist goes first as it opens and last as it shuts.
    const first = (p: Patch) => Math.min(...p.voices.map((v) => v.at));
    expect(first(open)).toBe(0);
    expect(first(close)).toBeGreaterThan(0.5);
  });

  // Mutations caught: a click for the whole way after a press midway, a rub
  // that outlasts the way, or any rub at a can that changed at once.
  it("clicks when a can that starts midway or at once stops", () => {
    for (const sound of ["can-open", "can-close"] as const) {
      const whole = propPatch(sound, CAN_S).voices;
      expect(propPatch(sound).voices).toEqual(whole);
      const clicks = whole.filter((v) => v.at === CAN_S);
      for (const travel of [0.6, 0.1]) {
        const { voices } = propPatch(sound, travel);
        const [rub, ...others] = voices.filter((v) => v.at < travel);
        expect(others).toEqual([]);
        const twist = Math.min(CAN_TWIST_S, travel);
        expect(rub!.at).toBeCloseTo(sound === "can-open" ? 0 : travel - twist);
        expect(rub!.at + rub!.length).toBeLessThanOrEqual(travel);
        expect(voices.filter((v) => v !== rub)).toEqual(
          clicks.map((v) => ({ ...v, at: travel })),
        );
      }
      expect(propPatch(sound, 0).voices).toEqual(
        clicks.map((v) => ({ ...v, at: 0 })),
      );
    }
  });

  // Mutation caught: a whoosh that starts with a click, stays as bright as it
  // began (it does not move off) or is over long before the cloud is.
  it("lets the cloud's whoosh swell softly, then dull and fade as it moves off", () => {
    const cloud = propPatch("cloud");
    expect(cloud.loop).not.toBe(true);
    expect(patchLength(cloud)).toBeGreaterThan(3);
    expect(patchLength(cloud)).toBeLessThanOrEqual(5);
    for (const v of cloud.voices) {
      expect(v.wave).toBe("noise");
      expect(v.env.a).toBeGreaterThanOrEqual(0.2);
      expect(v.env.r).toBeGreaterThan(1);
      const cutoff = v.filter!.cutoff;
      const top = Math.max(...cutoff.map((s) => s.value));
      expect(valueAt(cutoff, 0)).toBeLessThan(top);
      expect(valueAt(cutoff, 5)).toBeLessThan(top / 2);
    }
  });

  // Mutations caught: a shot with no charge before it or no tail after it,
  // the thud late against the flash, a sound that drags on or loops.
  it("charges low, thuds with the flash and falls away, in under 2 s", () => {
    const gun = propPatch("gun");
    expect(gun.loop).not.toBe(true);
    expect(patchLength(gun)).toBeGreaterThan(1);
    expect(patchLength(gun)).toBeLessThan(2);
    const hz = (v: Voice, t: number) => valueAt(v.pitch, t);
    const pitched = gun.voices.filter((v) => v.wave !== "noise");
    const charge = pitched.filter((v) => v.at === 0);
    const after = pitched.filter((v) => v.at > 0);
    expect(charge.length).toBeGreaterThan(0);
    for (const v of charge) {
      expect(hz(v, v.length)).toBeGreaterThan(hz(v, 0));
      expect(Math.max(hz(v, 0), hz(v, v.length))).toBeLessThan(300);
    }
    // The thud: low, sharp and on the flash's peak.
    const thud = after.find((v) => v.env.a <= 0.01 && hz(v, v.at) < 200);
    expect(thud?.at).toBe(FLASH_RISE_S);
    // The tail: starts no earlier than the thud, falls and outlasts it.
    const tail = after.find((v) => v.length > 0.5);
    expect(tail?.at).toBeGreaterThanOrEqual(thud!.at);
    expect(hz(tail!, tail!.at + tail!.length)).toBeLessThan(
      hz(tail!, tail!.at) / 2,
    );
  });

  // Mutations caught: a power-on that starts low, or never gets down to the
  // rumble, or has a high voice left at its end.
  it("powers the pack on from high up down to a rumble", () => {
    const pack = propPatch("pack");
    expect(pack.loop).not.toBe(true);
    const steps = (v: Voice) =>
      v.wave === "noise" ? v.filter!.cutoff : v.pitch;
    const first = pack.voices.filter((v) => v.at === 0);
    expect(Math.max(...first.map((v) => valueAt(steps(v), 0)))).toBeGreaterThan(
      1000,
    );
    for (const v of pack.voices)
      expect(valueAt(steps(v), patchLength(pack))).toBeLessThan(60);
    // The fall is heard from the start, and the rumble lasts.
    expect(patchLength(pack)).toBeGreaterThan(2);
  });

  // Mutations caught: a count with no beep before or after it, uneven ticks,
  // too few of them, or a tick as long as a beep.
  it("beeps the tower once, counts its memory in even ticks and beeps again", () => {
    const voices = [...propPatch("tower").voices].sort((a, b) => a.at - b.at);
    const [beep, last] = [voices[0]!, voices.at(-1)!];
    const ticks = voices.slice(1, -1);
    expect(ticks.length).toBeGreaterThanOrEqual(12);
    const gap = ticks[1]!.at - ticks[0]!.at;
    expect(gap).toBeGreaterThan(0.04);
    for (const [i, tick] of ticks.entries()) {
      expect(tick.at).toBeCloseTo(ticks[0]!.at + i * gap, 9);
      expect({ ...tick, at: 0 }).toEqual({ ...ticks[0]!, at: 0 });
      expect(tick.length).toBeLessThan(gap);
    }
    for (const v of [beep, last]) {
      expect(v.wave).not.toBe("noise");
      expect(v.length).toBeGreaterThan(ticks[0]!.length * 3);
    }
    expect(ticks[0]!.at).toBeGreaterThan(beep.at + beep.length);
    expect(last.at).toBeGreaterThan(ticks.at(-1)!.at + gap / 2);
  });

  // Mutations caught: a third note, the two at once, or notes borrowed from
  // the five tones.
  it("starts the handheld with two notes of its own", () => {
    const patch = propPatch("handheld");
    const starts = [...new Set(patch.voices.map((v) => v.at))];
    expect(starts).toHaveLength(2);
    const notes = starts.map((at) => {
      const voices = patch.voices.filter((v) => v.at === at);
      const hz = new Set(voices.map((v) => Math.round(valueAt(v.pitch, at))));
      expect(hz.size).toBe(1);
      return [...hz][0]!;
    });
    const tones = FIVE_TONES.map((n) => Math.round(midiHz(n)));
    for (const hz of notes) {
      expect(tones).not.toContain(hz);
      for (const v of patch.voices) expect(v.pitch).toHaveLength(1);
    }
    expect(notes[0]).not.toBe(notes[1]);
    // Not the octave leap, and not a fourth, that start-up chimes are known by.
    const semitones = 12 * Math.log2(notes[1]! / notes[0]!);
    for (const known of [12, 5])
      expect(Math.abs(Math.abs(semitones) - known)).toBeGreaterThan(0.5);
    expect(patchLength(patch)).toBeLessThanOrEqual(1.5);
  });

  // Mutations caught: a pitched voice or a voice-like thin whistle, a start
  // or an end that clicks, a sweep of the filter that is heard as a melody,
  // or a sound as loud as the tower's beep.
  it("breathes the snow's noise once, with a slow swell and a slow fall", () => {
    const snow = propPatch("snow");
    expect(snow.loop).not.toBe(true);
    expect(patchLength(snow)).toBeCloseTo(1.2, 9);
    for (const v of snow.voices) {
      expect(v.wave).toBe("noise");
      expect(v.pitch).toEqual([]);
      expect(v.at).toBe(0);
      expect(v.env.a).toBeGreaterThanOrEqual(0.3);
      expect(v.env.r).toBeGreaterThanOrEqual(0.4);
      expect(v.filter?.type).toBe("bandpass");
      expect(v.filter!.q).toBeLessThanOrEqual(1);
      expect(v.tremolo).toBeUndefined();
    }
    const beep = propPatch("tower").voices[0]!.gain;
    const all = snow.voices.reduce((sum, v) => sum + v.gain, 0);
    expect(all).toBeLessThan(0.6 * beep);
  });

  // Mutations caught: a thud that small speakers cannot play, overtones out
  // of tune or louder than what they stand on, a click at the start, a hiss,
  // or one as loud as the hatch lid's.
  it("thuds from far away: a low falling sine, its overtones and dull noise", () => {
    const thud = propPatch("thud");
    expect(thud.loop).not.toBe(true);
    const sines = thud.voices.filter((v) => v.wave === "sine");
    const [dull] = thud.voices.filter((v) => v.wave === "noise") as [Voice];
    expect(thud.voices).toHaveLength(sines.length + 1);
    const [low] = sines as [Voice];
    expect(valueAt(low.pitch, 0)).toBe(48);
    expect(valueAt(low.pitch, 0.35)).toBeCloseTo(34, 6);
    sines.forEach((v, i) => {
      for (const t of [0, 0.1, 0.35])
        expect(valueAt(v.pitch, t)).toBeCloseTo(
          (i + 1) * valueAt(low.pitch, t),
          3,
        );
      if (i > 0) expect(v.gain).toBeLessThan(sines[i - 1]!.gain);
    });
    // A small speaker plays from about 120 Hz up: a sine and the noise reach
    // over that for the whole of the hit, at half the low sine's gain and more.
    const heard = sines.filter((v) => valueAt(v.pitch, 0.1) > 120);
    expect(heard.length).toBeGreaterThan(0);
    // The noise is the most of that, so it may not fade away unseen.
    expect(dull.gain).toBeGreaterThan(0.25);
    // From 0.055 on it is louder than the lid there (measured).
    for (const v of heard) expect(v.gain).toBeLessThan(0.055);
    expect(valueAt(dull.filter!.cutoff, 0.1)).toBeGreaterThan(180);
    expect(heard.reduce((sum, v) => sum + v.gain, dull.gain)).toBeGreaterThan(
      low.gain / 2,
    );
    for (const v of thud.voices) {
      expect(v.at).toBe(0);
      expect(v.env.a).toBe(0.015);
      expect(v.env.r).toBeGreaterThanOrEqual(0.15);
    }
    expect(dull.filter?.type).toBe("lowpass");
    for (const step of dull.filter!.cutoff)
      expect(step.value).toBeLessThanOrEqual(400);
    expect(patchLength(thud)).toBeLessThan(0.8);
    const loud = (p: Patch) => p.voices.reduce((sum, v) => sum + v.gain, 0);
    expect(loud(thud)).toBeLessThan(0.8 * loud(escapePatch(false)));
  });

  // Mutation caught: a hum that ends, one voice alone or two in tune (a
  // flat tone that tires), a beat fast enough to hear as a wobble, or a
  // seam: noise from the looping buffer, a step that comes late.
  it("holds the board's hum as two low sines that beat slowly, with no seam", () => {
    const hum = hoverPatch();
    expect(hum.loop).toBe(true);
    expect(hum.voices.map((v) => v.wave)).toEqual(["sine", "sine"]);
    const hz = hum.voices.map((v) => {
      expect(v.pitch).toHaveLength(1);
      expect(v.at).toBe(0);
      return v.pitch[0]!.value;
    });
    for (const f of hz) {
      expect(f).toBeGreaterThan(80);
      expect(f).toBeLessThan(130);
    }
    const beat = Math.abs(hz[0]! - hz[1]!);
    expect(beat).toBeGreaterThan(0.2);
    expect(beat).toBeLessThan(0.6);
    // Unequal, so the beat swells and never falls silent; and softer than
    // a footstep even where the two add up.
    const [a, b] = hum.voices.map((v) => v.gain);
    expect(a!).toBeGreaterThan(b! * 1.4);
    expect(a! + b!).toBeLessThan(stepPatch(0, false, 0).voices[0]!.gain);
  });

  // Mutation caught: one swell for both ways, or a sound longer than the
  // rise it goes with.
  it("swells up onto the board and down off it, in a short soft sound", () => {
    const up = hoverStartPatch(true);
    const down = hoverStartPatch(false);
    for (const p of [up, down]) {
      expect(p.loop).not.toBe(true);
      expect(patchLength(p)).toBeLessThanOrEqual(1);
      // Soft: no voice starts at once.
      for (const v of p.voices) expect(v.env.a).toBeGreaterThanOrEqual(0.08);
    }
    const end = 0.5;
    const [rise, fall] = [thump(up).pitch, thump(down).pitch];
    expect(valueAt(rise, end)).toBeGreaterThan(valueAt(rise, 0));
    expect(valueAt(fall, end)).toBeLessThan(valueAt(fall, 0));
    // The rise ends on the hum's pitch and the fall starts from it.
    const hz = hoverPatch().voices[0]!.pitch[0]!.value;
    expect(valueAt(rise, end)).toBeCloseTo(hz, 6);
    expect(valueAt(fall, 0)).toBeCloseTo(hz, 6);
  });
});

describe("the escape hatch", () => {
  // Mutation caught: one patch for both ways, or one that runs on.
  it("opens with a latch and a rush of air that falls, and shuts with a thud", () => {
    const open = escapePatch(true);
    const close = escapePatch(false);
    for (const p of [open, close]) {
      expect(p.loop).toBeUndefined();
      expect(patchLength(p)).toBeLessThanOrEqual(2);
    }
    expect(open.voices).not.toEqual(close.voices);
    const air = open.voices.find(
      (v) => v.wave === "noise" && v.filter?.type === "bandpass",
    )!;
    const band = air.filter!.cutoff;
    expect(band.at(-1)!.value).toBeLessThan(band[0]!.value / 4);
    expect(air.length).toBeGreaterThan(0.5);
    // The thud is low, and lands as the lid meets the wall.
    const thud = close.voices.find((v) => v.wave === "sine")!;
    expect(thud.pitch[0]!.value).toBeLessThan(90);
    // Mutation caught: the thud louder than it was tuned to be.
    expect(thud.gain).toBe(0.5);
    expect(thud.at).toBeGreaterThan(0.15);
    expect(thud.at).toBeLessThan(0.3);
  });

  // Mutation caught: a klaxon that plays once, a sharp attack, or one as
  // loud as the steps.
  it("loops two rising tones every 0.6 s, soft and without a sharp edge", () => {
    const klaxon = klaxonPatch();
    expect(klaxon.loop).toBe(true);
    const [low, high, ...more] = klaxon.voices;
    expect(more).toEqual([]);
    expect(high!.pitch[0]!.value).toBeGreaterThan(low!.pitch[0]!.value);
    expect([low!.at, high!.at]).toEqual([0, 0.3]);
    const step = Math.max(...stepPatch(0, false, 0).voices.map((v) => v.gain));
    for (const v of klaxon.voices) {
      // A swell every 0.6 s: the two take turns.
      expect(v.tremolo).toEqual({ rate: 1 / 0.6, depth: 1 });
      expect(v.env.a).toBeGreaterThanOrEqual(0.1);
      expect(v.gain).toBeLessThan(step / 2);
    }
  });
});
