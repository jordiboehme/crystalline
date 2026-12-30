/**
 * The effects: the patch of every one-shot the station plays (M4 C23).
 *
 * Each function answers a `Patch` (`audio/patch.ts`), data the director
 * (`audio/director.ts`) plays on the effects bus and the dev sound board
 * lists by name. Nothing here touches WebAudio. The recipes follow the
 * plan's; where they go further, the doc of the function says so:
 *
 * - **Steps**: a short noise tick through a lowpass that falls as it
 *   plays (the heel), over a low sine thump whose pitch is picked from the
 *   step's number (`seedFor("step", n)`), foot 1 a semitone below foot 0,
 *   louder and brighter when running.
 * - **Doors**: a sliding hiss (a bandpass sweep of noise, falling to open,
 *   rising to close), a bulkhead's square clunk with the hiss (the clunk
 *   first on opening, last on closing: the latch), a blast door's heavy
 *   low saw with a long hiss (the same order), a police box's creak, and a
 *   room's exit as a sliding door. A closing sliding door lands with a
 *   soft thud on the frame.
 * - **The hatch**: a pop and a puff of air, the `travel` cue's.
 * - **The portal**: a whoosh over a 50 Hz arpeggio.
 * - **The terminal**: a short pulse blip.
 * - **Faults**: a door's grind and slam, a hatch's rattle, a portal's
 *   collapsing zap; each run a semitone apart from the one before (F15).
 * - **The lift ride**: `depart` a hum rising over the ride and then held
 *   (a looping patch, stopped by the director on `arrive`, F16), `arrive`
 *   a two-note chime.
 * - **The hoverboard**: a soft swell up onto it and down off it, and
 *   between them its hum, two low sines that beat slowly (a looping patch,
 *   stopped by the director).
 * - **The escape hatch**: a latch and a rush of air falling away as it opens,
 *   a heavy thud as it shuts, and while it is open a soft klaxon (a looping
 *   patch, stopped by the director): two tones that take turns, the second
 *   above the first.
 * - **The props**: a blade's hum with a short edge of noise, rising as it
 *   comes out and falling as it goes in, a foam can's dull twist and the
 *   soft metal click it stops with, the flying cloud's whoosh, the big
 *   gun's shot, and three start-ups: the pack's fall into a rumble, the
 *   tower's beeps around its count and the handheld's two notes. The snow
 *   screen breathes its hiss once as its line comes up, and the thud that
 *   ripples the cup's water is the hatch lid's, lower and far away.
 *
 * Every patch's name is fixed per recipe (not per step or run), for the
 * sound board's list; the noise is seeded per bus by whoever plays it.
 */

import { seedFor } from "../core/seed";
import { CAN_S, CAN_TWIST_S, LIFT_RIDE_MS } from "../timing";
import type { DoorSound, PropSound } from "./cues";
import { arpeggio, midiHz, type Patch, type Step, type Voice } from "./patch";

/** The ride's length in seconds: the depart hum's rise. */
const RIDE_S = LIFT_RIDE_MS / 1000;

/** A semitone as a pitch ratio. */
const SEMITONE = 2 ** (1 / 12);

/** A voice from its wave, gain, gate and envelope, the rest as given. */
function voice(
  wave: Voice["wave"],
  gain: number,
  length: number,
  env: Voice["env"],
  over: Partial<Voice> = {},
): Voice {
  return { wave, pitch: [], env, length, at: 0, gain, ...over };
}

/** A two-step move from `from` to `to`, ramped exponentially over [t0, t1]. */
function sweep(from: number, to: number, t0: number, t1: number): Step[] {
  return [
    { at: t0, value: from },
    { at: t1, value: to, ramp: "exp" },
  ];
}

/**
 * One footstep (M4 C23, F15): a 25 ms noise tick through a lowpass at 900
 * Hz walking or 1400 Hz running, falling to a third of that over the tick
 * (a heel rather than a hiss), and a 60 ms sine thump at 70 to 90 Hz
 * picked by `seedFor("step", n) % 21`, gliding down a little. Foot 1 is a
 * semitone below foot 0. Gain 0.25 walking, 0.4 running.
 */
export function stepPatch(n: number, run: boolean, foot: 0 | 1): Patch {
  const gain = run ? 0.4 : 0.25;
  const cutoff = run ? 1400 : 900;
  const hz = (70 + (seedFor("step", n) % 21)) / SEMITONE ** foot;
  return {
    name: run ? "step run" : "step walk",
    voices: [
      voice(
        "noise",
        gain,
        0.025,
        { a: 0.001, d: 0.015, s: 0.4, r: 0.02 },
        {
          filter: {
            type: "lowpass",
            cutoff: sweep(cutoff, cutoff / 3, 0, 0.025),
            q: 1,
          },
        },
      ),
      voice(
        "sine",
        gain,
        0.06,
        { a: 0.002, d: 0.04, s: 0.3, r: 0.04 },
        { pitch: sweep(hz, hz * 0.75, 0, 0.08) },
      ),
    ],
  };
}

/**
 * The sliding hiss from `at`: noise through a bandpass swept 2500 to 900
 * Hz over 0.45 s (opening) or 900 to 2500 Hz (closing), gain `gain`: 0.5
 * for a sliding door, where the plan had 0.35, since a render measured
 * the hiss through the band far quieter than the other doors.
 */
function hiss(open: boolean, at: number, gain: number, span = 0.45): Voice {
  const [from, to] = open ? [2500, 900] : [900, 2500];
  return voice(
    "noise",
    gain,
    span,
    { a: 0.04, d: 0.1, s: 0.75, r: 0.12 },
    {
      at,
      filter: {
        type: "bandpass",
        cutoff: sweep(from, to, at, at + span),
        q: 2,
      },
    },
  );
}

/** A soft low thud at `at`: a door meeting its frame. */
function thud(at: number, gain: number, hz = 65): Voice {
  return voice(
    "sine",
    gain,
    0.07,
    { a: 0.002, d: 0.05, s: 0.3, r: 0.08 },
    { at, pitch: sweep(hz, hz * 0.6, at, at + 0.12) },
  );
}

/** A bulkhead's clunk at `at`: a 90 ms square at 110 Hz through a lowpass. */
function clunk(at: number, gain: number, hz = 110): Voice {
  return voice(
    "pulse",
    gain,
    0.09,
    { a: 0.002, d: 0.05, s: 0.35, r: 0.06 },
    {
      at,
      pitch: [{ at, value: hz }],
      width: [{ at, value: 0.5 }],
      filter: { type: "lowpass", cutoff: sweep(900, 250, at, at + 0.09), q: 2 },
    },
  );
}

/**
 * A door-like thing turning to open (`open`) or to shut (M4 C23): see the
 * module doc. The exit sounds as a sliding door.
 */
export function doorPatch(sound: DoorSound, open: boolean): Patch {
  const name = `door ${sound} ${open ? "open" : "close"}`;
  switch (sound) {
    case "sliding":
    case "exit":
      return {
        name,
        voices: open
          ? [hiss(true, 0, 0.5)]
          : [hiss(false, 0, 0.5), thud(0.42, 0.35)],
      };
    case "bulkhead":
      return {
        name,
        voices: open
          ? [clunk(0, 0.45), hiss(true, 0.08, 0.4)]
          : [hiss(false, 0, 0.4), clunk(0.42, 0.45)],
      };
    case "blast": {
      // A 0.25 s low saw at 45 Hz, its lowpass falling 400 to 120 Hz.
      const slam = (at: number): Voice =>
        voice(
          "saw",
          0.6,
          0.25,
          { a: 0.004, d: 0.15, s: 0.45, r: 0.2 },
          {
            at,
            pitch: [{ at, value: 45 }],
            filter: {
              type: "lowpass",
              cutoff: sweep(400, 120, at, at + 0.25),
              q: 1.5,
            },
          },
        );
      return {
        name,
        voices: open
          ? [slam(0), hiss(true, 0.15, 0.4, 1.2)]
          : [hiss(false, 0, 0.4, 1.2), slam(1.1)],
      };
    }
    case "box": {
      // A creak: a saw through a narrow bandpass at about its third
      // harmonic (higher, the band left almost nothing of it), a stutter
      // of tremolo on it for the grain of old hinges; closing ends in a
      // latch's click.
      const [from, to] = open ? [180, 140] : [140, 180];
      const creak = voice(
        "saw",
        0.6,
        0.5,
        { a: 0.03, d: 0.1, s: 0.8, r: 0.1 },
        {
          pitch: sweep(from, to, 0, 0.5),
          filter: { type: "bandpass", cutoff: [{ at: 0, value: 560 }], q: 6 },
          tremolo: { rate: 11, depth: 0.5 },
        },
      );
      return {
        name,
        voices: open ? [creak] : [creak, pop(0.5, 0.25, 520, 260)],
      };
    }
  }
}

/** A short triangle pop from `from` to `to` Hz at `at`. */
function pop(at: number, gain: number, from = 220, to = 90): Voice {
  return voice(
    "triangle",
    gain,
    0.04,
    { a: 0.001, d: 0.03, s: 0.3, r: 0.03 },
    { at, pitch: sweep(from, to, at, at + 0.04) },
  );
}

/**
 * The hatch's pop as it is taken (the `travel` cue `hatch`): a 40 ms
 * triangle 220 to 90 Hz, and a quiet puff of air after it.
 */
export function hatchPatch(): Patch {
  return {
    name: "hatch",
    voices: [
      pop(0, 0.5),
      voice(
        "noise",
        0.15,
        0.08,
        { a: 0.01, d: 0.05, s: 0.4, r: 0.1 },
        {
          at: 0.02,
          filter: {
            type: "lowpass",
            cutoff: sweep(2400, 600, 0.02, 0.2),
            q: 1,
          },
        },
      ),
    ],
  };
}

/** When the lid meets the wall after the press that shuts it: its travel. */
const SHUT_S = 0.22;

/**
 * The escape hatch's lid: opening, the latch and the air rushing out, its
 * band falling from 3500 to 250 Hz; shutting, a heavy thud as the lid meets
 * the wall, a low sine under a dull slap of noise.
 */
export function escapePatch(open: boolean): Patch {
  if (open) {
    return {
      name: "escape open",
      voices: [
        clunk(0, 0.4, 190),
        voice(
          "noise",
          0.5,
          1.2,
          { a: 0.05, d: 0.3, s: 0.55, r: 0.45 },
          {
            at: 0.08,
            filter: {
              type: "bandpass",
              cutoff: sweep(3500, 250, 0.08, 1.28),
              q: 1.4,
            },
          },
        ),
      ],
    };
  }
  return {
    name: "escape close",
    voices: [
      voice(
        "sine",
        0.5,
        0.18,
        { a: 0.003, d: 0.12, s: 0.35, r: 0.3 },
        { at: SHUT_S, pitch: sweep(75, 36, SHUT_S, SHUT_S + 0.3) },
      ),
      voice(
        "noise",
        0.45,
        0.08,
        { a: 0.002, d: 0.05, s: 0.3, r: 0.12 },
        {
          at: SHUT_S,
          filter: {
            type: "lowpass",
            cutoff: sweep(500, 90, SHUT_S, SHUT_S + 0.15),
            q: 1,
          },
        },
      ),
    ],
  };
}

/** How long the klaxon takes to come round. */
const KLAXON_S = 0.6;
/** Its voices' gain: it runs as long as the hatch is open. */
const KLAXON_GAIN = 0.05;

/**
 * The klaxon of an open hatch: G4 and C5 on soft triangles, each swelling and
 * fading once in `KLAXON_S` and the upper one half of that behind, so that
 * they take turns, rising. The swell is the voice's tremolo at its full
 * depth, so no note has an edge, and the loop is the context's own: it
 * stands still in a pause.
 */
export function klaxonPatch(): Patch {
  const tone = (hz: number, at: number): Voice =>
    voice(
      "triangle",
      KLAXON_GAIN,
      KLAXON_S,
      { a: 0.15, d: 0, s: 1, r: 0.1 },
      {
        at,
        pitch: [{ at, value: hz }],
        filter: { type: "lowpass", cutoff: [{ at, value: 1500 }], q: 0.7 },
        tremolo: { rate: 1 / KLAXON_S, depth: 1 },
      },
    );
  return {
    name: "klaxon",
    loop: true,
    voices: [tone(midiHz(67), 0), tone(midiHz(72), KLAXON_S / 2)],
  };
}

/**
 * The gravity console (the `gravity` cue). On: a low thud, a sine falling
 * 70 to 38 Hz over 0.25 s with a short dull noise knock on it. Off: a soft
 * lift, a sine rising 90 to 240 Hz over 0.35 s with a little air above it.
 */
export function gravityPatch(on: boolean): Patch {
  if (on) {
    return {
      name: "gravity on",
      voices: [
        voice(
          "sine",
          0.7,
          0.25,
          { a: 0.004, d: 0.12, s: 0.3, r: 0.12 },
          { pitch: sweep(70, 38, 0, 0.25) },
        ),
        voice(
          "noise",
          0.2,
          0.06,
          { a: 0.002, d: 0.04, s: 0.2, r: 0.05 },
          {
            filter: { type: "lowpass", cutoff: sweep(500, 140, 0, 0.1), q: 1 },
          },
        ),
      ],
    };
  }
  return {
    name: "gravity off",
    voices: [
      voice(
        "sine",
        0.3,
        0.35,
        { a: 0.06, d: 0.15, s: 0.4, r: 0.2 },
        { pitch: sweep(90, 240, 0, 0.35) },
      ),
      voice(
        "noise",
        0.06,
        0.3,
        { a: 0.08, d: 0.1, s: 0.4, r: 0.15 },
        {
          filter: { type: "lowpass", cutoff: sweep(400, 1800, 0, 0.3), q: 1 },
        },
      ),
    ],
  };
}

/** The pitch of the board's hum, Hz: an octave over the clean room's drone. */
const HOVER_HZ = 110;

/**
 * The hoverboard's hum: two low sines 0.35 Hz apart, so the sound swells
 * and sinks about every three seconds. The second is quieter, so the beat
 * never falls silent, and its pitch drifts a little, so no two swells are
 * the same length and the hum does not tire. It has no noise and no late
 * step: the oscillators run on and there is no seam to hear. It comes in
 * over the rise onto the board.
 */
export function hoverPatch(): Patch {
  const env = { a: 0.5, d: 0.3, s: 0.9, r: 0.4 } as const;
  return {
    name: "hover hum",
    loop: true,
    voices: [
      voice("sine", 0.115, 1, env, { pitch: [{ at: 0, value: HOVER_HZ }] }),
      voice("sine", 0.045, 1, env, {
        pitch: [{ at: 0, value: HOVER_HZ + 0.35 }],
        drift: { rate: 0.09, cents: 2 },
      }),
    ],
  };
}

/**
 * Getting on the hoverboard (`on`) or off it: a sine gliding 73 Hz up to
 * the hum's pitch over 0.5 s, or down again, under a little soft air.
 */
export function hoverStartPatch(on: boolean): Patch {
  const low = HOVER_HZ / 1.5;
  const [from, to] = on ? [low, HOVER_HZ] : [HOVER_HZ, low];
  const [dull, open] = on ? [250, 900] : [900, 250];
  return {
    name: on ? "hover on" : "hover off",
    voices: [
      voice(
        "sine",
        0.2,
        0.5,
        { a: 0.18, d: 0.2, s: 0.7, r: 0.35 },
        { pitch: sweep(from, to, 0, 0.5) },
      ),
      voice(
        "noise",
        0.05,
        0.4,
        { a: 0.2, d: 0.15, s: 0.5, r: 0.3 },
        {
          filter: { type: "lowpass", cutoff: sweep(dull, open, 0, 0.5), q: 1 },
        },
      ),
    ],
  };
}

/**
 * A blade coming out (`out`) or going in: two detuned low waves that glide
 * up over the 0.35 s it takes and die away on their note, or down over 0.45
 * s and out with it, under a short edge of noise that opens or closes.
 */
function bladePatch(out: boolean): Patch {
  const move = out ? 0.35 : 0.45;
  const hum = (ratio: number, wave: "saw" | "triangle", gain: number) =>
    voice(
      wave,
      gain,
      move,
      out
        ? { a: 0.03, d: 0.2, s: 0.75, r: 0.55 }
        : { a: 0.02, d: 0.3, s: 0.6, r: 0.15 },
      {
        pitch: out
          ? sweep(62 * ratio, 124 * ratio, 0, move)
          : sweep(124 * ratio, 48 * ratio, 0, move + 0.1),
        filter: {
          type: "lowpass",
          cutoff: out ? sweep(300, 900, 0, move) : sweep(900, 220, 0, move),
          q: 1.5,
        },
      },
    );
  return {
    name: out ? "blade out" : "blade in",
    voices: [
      hum(1, "saw", 0.2),
      hum(1.006, "triangle", 0.26),
      voice(
        "noise",
        0.16,
        out ? 0.12 : 0.18,
        { a: 0.01, d: 0.06, s: 0.35, r: 0.14 },
        {
          filter: {
            type: "bandpass",
            cutoff: out ? sweep(900, 3200, 0, 0.2) : sweep(2600, 600, 0, 0.3),
            q: 1.2,
          },
        },
      ),
    ],
  };
}

/**
 * A foam can opening (`open`) or shutting: the dull rub of its twist, first
 * as it opens and last as it shuts, and at the end of its travel a soft
 * click of metal, two short high tones over a tick of noise, lower as it
 * comes home. It holds nothing under 200 Hz, so a small speaker plays it all.
 * `travel` is how long the can still moves, in seconds: the click comes then,
 * the twist has no longer than that, and a can that changed at once clicks
 * alone.
 */
function canPatch(open: boolean, travel: number): Patch {
  const twist = Math.min(CAN_TWIST_S, travel);
  const twistAt = open ? 0 : travel - twist;
  const ring = open ? 1 : 0.8;
  const tone = (hz: number, gain: number, r: number) =>
    voice(
      "sine",
      gain,
      0.01,
      { a: 0.001, d: 0.03, s: 0.3, r },
      { at: travel, pitch: [{ at: 0, value: hz * ring }] },
    );
  const rub = voice(
    "noise",
    0.3,
    Math.max(0, twist - 0.08),
    { a: 0.04, d: 0.1, s: 0.6, r: 0.08 },
    {
      at: twistAt,
      filter: {
        type: "bandpass",
        cutoff: open
          ? sweep(420, 760, twistAt, twistAt + twist)
          : sweep(760, 420, twistAt, twistAt + twist),
        q: 1.4,
      },
    },
  );
  return {
    name: open ? "can open" : "can close",
    voices: [
      ...(travel > 0 ? [rub] : []),
      tone(1850, 0.12, 0.12),
      tone(2990, 0.06, 0.07),
      voice(
        "noise",
        0.26,
        0.012,
        { a: 0.001, d: 0.015, s: 0.2, r: 0.03 },
        {
          at: travel,
          filter: {
            type: "bandpass",
            cutoff: [{ at: 0, value: 2400 * ring }],
            q: 1.1,
          },
        },
      ),
    ],
  };
}

/**
 * The flying cloud as it leaves: a soft whoosh that opens over the first
 * second, while the cloud rises, then goes dull and fades as it moves off,
 * with a slow swing in it for the rounds it flies. A second, thinner layer
 * of air above it goes sooner.
 */
function cloudPatch(): Patch {
  return {
    name: "cloud",
    voices: [
      voice(
        "noise",
        0.85,
        1.2,
        { a: 0.5, d: 0.6, s: 0.6, r: 3.2 },
        {
          filter: {
            type: "bandpass",
            cutoff: [
              { at: 0, value: 260 },
              { at: 0.9, value: 900, ramp: "exp" },
              { at: 4.4, value: 240, ramp: "exp" },
            ],
            q: 1.4,
          },
          tremolo: { rate: 0.7, depth: 0.35 },
        },
      ),
      voice(
        "noise",
        0.13,
        0.7,
        { a: 0.35, d: 0.4, s: 0.5, r: 1.6 },
        {
          filter: {
            type: "bandpass",
            cutoff: [
              { at: 0, value: 1200 },
              { at: 0.8, value: 2600, ramp: "exp" },
              { at: 2.4, value: 900, ramp: "exp" },
            ],
            q: 1,
          },
        },
      ),
    ],
  };
}

/**
 * The big gun: a short low charge that climbs, a thud as the flash is at
 * its peak, and a tail that falls away from it.
 */
function gunPatch(): Patch {
  /** When the thud comes, in seconds: the flash's rise is as long. */
  const shot = 0.12;
  return {
    name: "gun",
    voices: [
      voice(
        "saw",
        0.15,
        0.11,
        { a: 0.02, d: 0.03, s: 0.8, r: 0.05 },
        {
          pitch: sweep(48, 190, 0, 0.11),
          filter: { type: "lowpass", cutoff: sweep(250, 1400, 0, 0.11), q: 3 },
        },
      ),
      voice(
        "sine",
        0.38,
        0.12,
        { a: 0.004, d: 0.12, s: 0.35, r: 0.3 },
        { at: shot, pitch: sweep(150, 42, shot, shot + 0.2) },
      ),
      voice(
        "noise",
        0.28,
        0.08,
        { a: 0.003, d: 0.08, s: 0.2, r: 0.2 },
        {
          at: shot,
          filter: {
            type: "lowpass",
            cutoff: sweep(2200, 200, shot, shot + 0.25),
            q: 0.8,
          },
        },
      ),
      voice(
        "triangle",
        0.14,
        0.95,
        { a: 0.02, d: 0.4, s: 0.45, r: 0.6 },
        { at: shot, pitch: sweep(520, 70, shot, shot + 1.3) },
      ),
    ],
  };
}

/**
 * The field pack powering on: a rush of noise and a whine that both fall
 * from high up, over two seconds, into a low rumble that shakes and dies
 * away. The rumble is a saw, so its overtones are still heard where a
 * speaker cannot give its pitch.
 */
function packPatch(): Patch {
  /** How long the fall takes, in seconds. */
  const fall = 1.8;
  return {
    name: "pack",
    voices: [
      voice(
        "noise",
        0.3,
        1.9,
        { a: 0.01, d: 0.4, s: 0.7, r: 0.7 },
        {
          filter: {
            type: "lowpass",
            cutoff: sweep(6000, 55, 0, fall),
            q: 2,
          },
        },
      ),
      voice(
        "saw",
        0.09,
        1.7,
        { a: 0.02, d: 0.5, s: 0.6, r: 0.4 },
        {
          pitch: sweep(1700, 45, 0, fall),
          filter: { type: "lowpass", cutoff: sweep(3400, 300, 0, fall), q: 3 },
        },
      ),
      voice(
        "saw",
        0.3,
        2.1,
        { a: 0.5, d: 0.5, s: 0.8, r: 0.8 },
        {
          pitch: sweep(220, 41, 0, fall),
          filter: { type: "lowpass", cutoff: sweep(900, 180, 0, fall), q: 2 },
          tremolo: { rate: 13, depth: 0.45 },
        },
      ),
    ],
  };
}

/** The memory count of the tower's start-up: how many ticks, and how far apart. */
const TICKS = 15;
const TICK_GAP_S = 0.085;

/**
 * The computer tower starting: one square beep, its memory counted in even
 * ticks, and a higher beep when the count is through.
 */
function towerPatch(): Patch {
  const beep = (at: number, note: number, length: number): Voice =>
    voice(
      "pulse",
      0.27,
      length,
      { a: 0.003, d: 0.02, s: 0.8, r: 0.05 },
      {
        at,
        pitch: [{ at: 0, value: midiHz(note) }],
        width: [{ at: 0, value: 0.5 }],
      },
    );
  /** When the count starts, in seconds. */
  const from = 0.45;
  const tick = (i: number): Voice =>
    voice(
      "pulse",
      0.34,
      0.012,
      { a: 0.001, d: 0.008, s: 0.3, r: 0.012 },
      {
        at: from + i * TICK_GAP_S,
        pitch: [{ at: 0, value: 1500 }],
        width: [{ at: 0, value: 0.12 }],
      },
    );
  return {
    name: "tower",
    voices: [
      beep(0, 81, 0.16),
      ...Array.from({ length: TICKS }, (_, i) => tick(i)),
      beep(from + TICKS * TICK_GAP_S + 0.15, 86, 0.11),
    ],
  };
}

/**
 * The handheld console starting: two soft notes, D5 and then the A sharp a
 * minor sixth above it, the second left to ring. The leap is no octave and
 * no fourth, which start-up chimes of small games are known by, and neither
 * note is one of the five tones.
 */
function handheldPatch(): Patch {
  const note = (at: number, midi: number, length: number, r: number) =>
    (
      [
        ["triangle", 0.22],
        ["pulse", 0.05],
      ] as const
    ).map(([wave, gain]) =>
      voice(
        wave,
        gain,
        length,
        { a: 0.005, d: 0.08, s: 0.6, r },
        {
          at,
          pitch: [{ at: 0, value: midiHz(midi) }],
          ...(wave === "pulse" ? { width: [{ at: 0, value: 0.3 }] } : {}),
        },
      ),
    );
  return {
    name: "handheld",
    voices: [...note(0, 74, 0.12, 0.08), ...note(0.15, 82, 0.35, 0.55)],
  };
}

/**
 * The snow screen as its line comes up: one breath of its own hiss, 1.2 s of
 * noise in a wide band that swells for 0.45 s and falls away for as long. The
 * band opens a little with the swell. No pitch, no edge.
 */
function snowPatch(): Patch {
  return {
    name: "snow",
    voices: [
      voice(
        "noise",
        0.14,
        0.7,
        { a: 0.45, d: 0.25, s: 0.75, r: 0.5 },
        {
          filter: {
            type: "bandpass",
            cutoff: [
              { at: 0, value: 1400 },
              { at: 0.45, value: 2400, ramp: "exp" },
              { at: 1.2, value: 1100, ramp: "exp" },
            ],
            q: 0.7,
          },
        },
      ),
    ],
  };
}

/** How long the far thud's pitch takes to fall, in seconds. */
const THUD_FALL_S = 0.35;

/**
 * The far thud that ripples the water in the cup: something heavy sets its
 * foot down a long way off. The low sine of the hatch lid's thud, lower and a
 * third as loud, with its next two overtones and dull noise. A small speaker
 * plays nothing of the low sine: there the upper overtone and the noise are
 * the thud. Measured over 120 Hz it lies between the room's drone and the
 * lid, so a louder upper overtone would beat the lid there. The attack is
 * soft, with no click.
 */
function thudPatch(): Patch {
  const env = { a: 0.015, d: 0.12, s: 0.5, r: 0.3 };
  return {
    name: "thud",
    voices: [
      voice("sine", 0.5 / 3, 0.2, env, {
        pitch: sweep(48, 34, 0, THUD_FALL_S),
      }),
      voice("sine", 0.12, 0.2, env, {
        pitch: sweep(96, 68, 0, THUD_FALL_S),
      }),
      voice("sine", 0.05, 0.2, env, {
        pitch: sweep(144, 102, 0, THUD_FALL_S),
      }),
      voice(
        "noise",
        0.35,
        0.1,
        { ...env, r: 0.2 },
        {
          filter: {
            type: "lowpass",
            cutoff: sweep(320, 110, 0, THUD_FALL_S),
            q: 0.7,
          },
        },
      ),
    ],
  };
}

/**
 * What a prop sounds as when it is used (the `prop` cue): a one-shot. Only a
 * foam can reads `travel`, how long it still moves in seconds.
 */
export function propPatch(sound: PropSound, travel = CAN_S): Patch {
  switch (sound) {
    case "cloud":
      return cloudPatch();
    case "blade-out":
      return bladePatch(true);
    case "blade-in":
      return bladePatch(false);
    case "can-open":
      return canPatch(true, travel);
    case "can-close":
      return canPatch(false, travel);
    case "gun":
      return gunPatch();
    case "pack":
      return packPatch();
    case "tower":
      return towerPatch();
    case "handheld":
      return handheldPatch();
    case "snow":
      return snowPatch();
    case "thud":
      return thudPatch();
  }
}

/**
 * The portal's whoosh on travel: noise through a bandpass swept 300 to
 * 3000 Hz and back over 0.6 s, a pulse under it cycling midi 60, 67 and
 * 72 at 50 Hz, its width opening as it goes.
 */
export function portalPatch(): Patch {
  return {
    name: "portal",
    voices: [
      voice(
        "noise",
        0.4,
        0.6,
        { a: 0.08, d: 0.2, s: 0.7, r: 0.2 },
        {
          filter: {
            type: "bandpass",
            cutoff: [
              { at: 0, value: 300 },
              { at: 0.3, value: 3000, ramp: "exp" },
              { at: 0.6, value: 300, ramp: "exp" },
            ],
            q: 3,
          },
        },
      ),
      voice(
        "pulse",
        0.18,
        0.6,
        { a: 0.01, d: 0.1, s: 0.7, r: 0.15 },
        {
          pitch: arpeggio([60, 67, 72], 0.6),
          width: [
            { at: 0, value: 0.2 },
            { at: 0.6, value: 0.5, ramp: "linear" },
          ],
        },
      ),
    ],
  };
}

/** The terminal's blip: a 70 ms pulse at midi 88, width 0.25. */
export function terminalPatch(): Patch {
  return {
    name: "terminal",
    voices: [
      voice(
        "pulse",
        0.3,
        0.07,
        { a: 0.002, d: 0.02, s: 0.6, r: 0.08 },
        {
          pitch: [{ at: 0, value: midiHz(88) }],
          width: [{ at: 0, value: 0.25 }],
        },
      ),
    ],
  };
}

/**
 * A broken way's run (M4 C23, F15), one sound per run, each run a
 * semitone off the one before (runs cycle through 0, +1 and -1): a door's
 * 0.4 s grind (a 60 Hz saw through a bandpass with an 18 Hz tremolo) and
 * then a slam (the bulkhead's clunk, lower), a hatch's three 30 ms rattles
 * 80 ms apart, a portal's zap (a pulse falling 2000 to 80 Hz over 0.35 s).
 */
export function faultPatch(
  way: "door" | "hatch" | "portal",
  run: number,
): Patch {
  const shift = SEMITONE ** ([0, 1, -1][((run % 3) + 3) % 3] as number);
  const name = `fault ${way}`;
  switch (way) {
    case "door":
      return {
        name,
        voices: [
          voice(
            "saw",
            0.45,
            0.4,
            { a: 0.01, d: 0.1, s: 0.8, r: 0.05 },
            {
              pitch: [
                { at: 0, value: 60 * shift },
                { at: 0.4, value: 52 * shift, ramp: "exp" },
              ],
              filter: {
                type: "bandpass",
                cutoff: [{ at: 0, value: 420 * shift }],
                q: 3,
              },
              tremolo: { rate: 18, depth: 0.8 },
            },
          ),
          clunk(0.42, 0.5, 90 * shift),
        ],
      };
    case "hatch":
      return {
        name,
        voices: [0, 0.08, 0.16].map((at, i) =>
          voice(
            "pulse",
            0.6 - i * 0.1,
            0.03,
            { a: 0.001, d: 0.02, s: 0.3, r: 0.02 },
            {
              at,
              pitch: sweep(240 * shift, 160 * shift, at, at + 0.03),
              width: [{ at, value: 0.15 }],
              filter: { type: "bandpass", cutoff: [{ at, value: 1200 }], q: 2 },
            },
          ),
        ),
      };
    case "portal":
      return {
        name,
        voices: [
          voice(
            "pulse",
            0.35,
            0.35,
            { a: 0.002, d: 0.1, s: 0.7, r: 0.08 },
            {
              pitch: sweep(2000 * shift, 80 * shift, 0, 0.35),
              width: [
                { at: 0, value: 0.1 },
                { at: 0.35, value: 0.5, ramp: "linear" },
              ],
            },
          ),
        ],
      };
  }
}

/**
 * The lift ride (F16). `depart`: two saws a few cents apart humming from
 * 55 Hz up to 82 Hz over the ride's length (`LIFT_RIDE_MS`), a lowpass
 * opening with them, then held: the patch loops, since the ride's real
 * length is unknown when it departs, and the director stops it on
 * `arrive`. `arrive`: the chime, sine midi 84 then 79.
 */
export function ridePatch(phase: "depart" | "arrive"): Patch {
  if (phase === "arrive") {
    const bell = (at: number, note: number, length: number): Voice =>
      voice(
        "sine",
        0.3,
        length,
        { a: 0.004, d: 0.15, s: 0.5, r: 0.7 },
        { at, pitch: [{ at, value: midiHz(note) }] },
      );
    return {
      name: "ride arrive",
      voices: [bell(0, 84, 0.2), bell(0.28, 79, 0.3)],
    };
  }
  const hum = (cents: number, gain: number): Voice =>
    voice(
      "saw",
      gain,
      RIDE_S,
      { a: 0.3, d: 0.2, s: 0.85, r: 0.2 },
      {
        pitch: sweep(
          55 * 2 ** (cents / 1200),
          82 * 2 ** (cents / 1200),
          0,
          RIDE_S,
        ),
        filter: { type: "lowpass", cutoff: sweep(160, 700, 0, RIDE_S), q: 3 },
      },
    );
  return {
    name: "ride depart",
    loop: true,
    voices: [hum(0, 0.3), hum(7, 0.22)],
  };
}
