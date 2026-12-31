import { afterEach, describe, expect, it } from "vitest";

import { CROSSFADE_S } from "./ambience";
import type { Cue } from "./cues";
import {
  DIAL_FADE_S,
  HOVER_FADE_S,
  RIDE_FADE_S,
  VOICE_CAP,
  createDirector,
  type Director,
} from "./director";
import { createMixer, type Mixer } from "./mixer";
import { hoverPatch, klaxonPatch } from "./effects";
import { DIAL_BURST_QUIET_MS, DTMF } from "./modem";
import { midiHz } from "./patch";
import {
  FakeAudioContext,
  type FakeGain,
  type FakeNode,
  type FakePanner,
} from "./testContext";

/** A running context and a mixer borrowing it. */
function setup(state: AudioContextState = "running") {
  const ctx = new FakeAudioContext();
  ctx.state = state;
  const mixer = createMixer({ borrow: () => ctx });
  const director = createDirector(mixer);
  return { ctx, mixer, director };
}

/** The bus gain of `name`, as the fake made it. */
function bus(mixer: Mixer, name: Parameters<Mixer["bus"]>[0]): FakeNode {
  const node = mixer.bus(name);
  if (node === null) throw new Error(`no ${name} bus`);
  return node as FakeNode;
}

/** The patch levels feeding `node` directly: one per patch played into it. */
function levelsInto(ctx: FakeAudioContext, node: FakeNode): FakeGain[] {
  return ctx.ofKind("gain").filter((g) => g.connections.includes(node));
}

/** Whether a patch level was stopped (its stop cancels and ramps it). */
const stopped = (level: FakeGain) =>
  level.gain.events.some(([m]) => m === "cancelScheduledValues");

/** The ramp to silence a stop scheduled on a level, as [value, time]. */
function fadeOf(level: FakeGain): [number, number] | undefined {
  const ramp = level.gain.events.find(
    ([m, v]) => m === "linearRampToValueAtTime" && v === 0,
  );
  return ramp === undefined ? undefined : [ramp[1], ramp[2]];
}

/** Every oscillator frequency the context was told to start at. */
const pitches = (ctx: FakeAudioContext) =>
  ctx.ofKind("oscillator").map((o) => o.frequency.events[0]?.[1]);

/** Lets queued microtasks run. */
const microtasks = () => new Promise<void>((r) => queueMicrotask(r));

let disposers: (() => void)[] = [];
afterEach(() => {
  for (const d of disposers) d();
  disposers = [];
  window.localStorage.clear();
});

describe("createDirector's dial on a settling context (F29)", () => {
  // Mutation caught: a dial that waits for the context to run played all
  // the same after it was hung up, or after a later dial replaced it.
  it("plays when the resume settles, and not once hung up or replaced", async () => {
    const { ctx, director } = setup("suspended");
    disposers.push(() => director.dispose());
    ctx.deferred = true;
    director.resume();
    const tones = () => pitches(ctx).filter((p) => p === DTMF["5"]![0]);
    director.dial("555-0142");
    expect(tones()).toHaveLength(0);
    ctx.settle();
    await microtasks();
    expect(tones().length).toBeGreaterThan(0);
    const played = tones().length;

    ctx.state = "suspended";
    const hangUp = director.dial("555-0142");
    hangUp();
    ctx.settle();
    ctx.state = "running";
    await microtasks();
    expect(tones()).toHaveLength(played);

    ctx.state = "suspended";
    director.dial("555-0142");
    ctx.state = "running";
    director.dial("777-0000");
    await microtasks();
    ctx.settle();
    await microtasks();
    expect(tones()).toHaveLength(played);
  });
});

describe("createDirector", () => {
  // Mutation caught: the pan dropped (no panner, or one left at 0), a door
  // played on the wrong bus, or the distance gain ignored.
  it("plays a door on the effects bus through a panner at its pan", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({
      kind: "door",
      sound: "sliding",
      open: true,
      pan: -0.6,
      gain: 0.5,
    });
    const panners = ctx.ofKind("panner") as FakePanner[];
    expect(panners).toHaveLength(1);
    const panner = panners[0]!;
    expect(panner.pan.value).toBeCloseTo(-0.6, 9);
    expect(panner.connections).toEqual([bus(mixer, "effects")]);
    expect(levelsInto(ctx, panner)).toHaveLength(1);
    // The hiss's envelope peaks at its gain (0.5) times the cue's (0.5).
    const peaks = ctx
      .ofKind("gain")
      .flatMap((g) =>
        g.gain.events
          .filter(([m]) => m === "linearRampToValueAtTime")
          .map(([, v]) => v),
      );
    expect(Math.max(...peaks)).toBeCloseTo(0.25, 9);
  });

  // Mutation caught: a signature sound played on the effects bus, or not
  // at all.
  it("plays the box, the jump and the answer on the signature bus (M4 C24)", () => {
    for (const c of [
      { kind: "box", phase: "takeoff" },
      { kind: "box", phase: "landing" },
      { kind: "jump" },
    ] as const) {
      const { ctx, mixer, director } = setup();
      disposers.push(() => director.dispose());
      director.cue(c);
      expect(levelsInto(ctx, bus(mixer, "signature")), c.kind).toHaveLength(1);
      expect(levelsInto(ctx, bus(mixer, "effects")), c.kind).toHaveLength(0);
    }
    // The answer is placed: through a panner into the signature bus.
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "answer", pan: 0.4, gain: 0.8 });
    const panners = ctx.ofKind("panner") as FakePanner[];
    expect(panners).toHaveLength(1);
    expect(panners[0]!.pan.value).toBeCloseTo(0.4, 9);
    expect(panners[0]!.connections).toEqual([bus(mixer, "signature")]);
    expect(levelsInto(ctx, panners[0]!)).toHaveLength(1);
  });

  // Mutation caught: take-off and landing swapped, the jump or the
  // answer playing a wheeze.
  it("plays the take-off, the landing and the tones for their cues (M4 C24)", () => {
    const heard = (c: Cue) => {
      const { ctx, director } = setup();
      disposers.push(() => director.dispose());
      director.cue(c);
      return pitches(ctx);
    };
    const saw = 148.5;
    const takeoff = heard({ kind: "box", phase: "takeoff" });
    expect(takeoff).toContain(saw);
    expect(takeoff).not.toContain(90);
    const landing = heard({ kind: "box", phase: "landing" });
    expect(landing).toContain(saw);
    expect(landing).toContain(90);
    for (const c of [
      { kind: "jump" },
      { kind: "answer", pan: 0, gain: 1 },
    ] as const) {
      const tones = heard(c);
      expect(tones, c.kind).toContain(midiHz(67));
      expect(tones, c.kind).toContain(midiHz(53 - 12));
      expect(tones, c.kind).not.toContain(saw);
    }
  });

  // Mutation caught: an answer played over tones still sounding (a
  // console left and come straight back to, two consoles in one room), or
  // the tones never forgotten once they end.
  it("never plays an answer over tones still sounding (M4 C25)", () => {
    const { ctx, director } = setup();
    disposers.push(() => director.dispose());
    const answer = (pan: number) => {
      director.cue({ kind: "answer", pan, gain: 1 });
    };
    const tonesPlayed = () => ctx.ofKind("panner").length;
    answer(0.2);
    expect(tonesPlayed()).toBe(1);
    // Left through a door and straight back: the same console again.
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue({ kind: "room", ambience: "dim", seed: 2 });
    answer(0.2);
    expect(tonesPlayed()).toBe(1);
    // A second console in the same room.
    answer(-0.7);
    expect(tonesPlayed()).toBe(1);
    // Once the tones have ended, the next answer plays.
    for (const node of ctx.nodes) {
      (node as unknown as { end?: () => void }).end?.();
    }
    answer(-0.7);
    expect(tonesPlayed()).toBe(2);
  });

  // Mutation caught: the modem on another bus than its own, the dial's
  // stop cutting the handshake without its fade, or a stop that does
  // nothing.
  it("dials on the modem bus and fades the handshake out on its stop (M4 C26)", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    const stop = director.dial("555-0142");
    const modem = levelsInto(ctx, bus(mixer, "modem"));
    expect(modem).toHaveLength(1);
    expect(levelsInto(ctx, bus(mixer, "effects"))).toHaveLength(0);
    // The first key dialled: 5, its row and its column.
    expect(pitches(ctx).slice(0, 2)).toEqual([...DTMF["5"]!]);
    ctx.currentTime = 1.5;
    stop();
    expect(fadeOf(modem[0]!)).toEqual([0, 1.5 + DIAL_FADE_S]);
    expect(DIAL_FADE_S).toBe(0.04);
  });

  // Mutation caught: the hang-up and the reconnect swapped, or either on
  // another bus than the modem's.
  it("hangs up on a carrier down and shakes hands again on an up (M4 C27)", () => {
    const heard = (up: boolean) => {
      const { ctx, mixer, director } = setup();
      disposers.push(() => director.dispose());
      director.carrier(up);
      expect(levelsInto(ctx, bus(mixer, "modem")), String(up)).toHaveLength(1);
      expect(levelsInto(ctx, bus(mixer, "effects"))).toHaveLength(0);
      return pitches(ctx);
    };
    expect(heard(true)).toContain(2100);
    const down = heard(false);
    expect(down).not.toContain(2100);
    expect(down).toContain(90);
  });

  it("cuts an answer's tones short for the jump's", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "answer", pan: 0, gain: 1 });
    const [first] = levelsInto(ctx, ctx.ofKind("panner")[0]!);
    expect(first).toBeDefined();
    expect(stopped(first!)).toBe(false);
    director.cue({ kind: "jump" });
    expect(stopped(first!)).toBe(true);
    const jump = levelsInto(ctx, bus(mixer, "signature"));
    expect(jump).toHaveLength(1);
    expect(stopped(jump[0]!)).toBe(false);
    // And an answer while the jump's tones play is dropped.
    director.cue({ kind: "answer", pan: 0, gain: 1 });
    expect(ctx.ofKind("panner")).toHaveLength(1);
  });

  // Mutation caught: a placed one-shot's panner left on the bus after the
  // shot ended (disconnected only when a later one-shot prunes it).
  it("disconnects a door's panner once the door has sounded", () => {
    const { ctx, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({
      kind: "door",
      sound: "bulkhead",
      open: false,
      pan: 0.3,
      gain: 1,
    });
    const panner = ctx.ofKind("panner")[0]!;
    expect(panner.connections).toHaveLength(1);
    for (const node of ctx.nodes) {
      (node as unknown as { end?: () => void }).end?.();
    }
    expect(panner.connections).toHaveLength(0);
    expect(panner.disconnects).toBe(1);
  });

  // Mutation caught: a shot's end, arriving after `dispose` took its
  // panner down, running its callback all the same (a second disconnect,
  // an end callback on a disposed director).
  it("does nothing on a shot's end that arrives after dispose", () => {
    const { ctx, director } = setup();
    director.cue({
      kind: "door",
      sound: "bulkhead",
      open: false,
      pan: 0.3,
      gain: 1,
    });
    const panner = ctx.ofKind("panner")[0]!;
    director.dispose();
    expect(panner.disconnects).toBe(1);
    for (const node of ctx.nodes) {
      (node as unknown as { end?: () => void }).end?.();
    }
    expect(panner.disconnects).toBe(1);
  });

  // Mutation caught: a noise buffer filled per patch name (fifteen two
  // second buffers kept for the context's life, where two do).
  it("fills one noise buffer per bus, whatever the patches", () => {
    const { ctx, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "step", foot: 0, run: true, n: 1 });
    director.cue({ kind: "step", foot: 0, run: false, n: 2 });
    for (const sound of ["sliding", "exit", "blast"] as const) {
      director.cue({ kind: "door", sound, open: true, pan: 0, gain: 1 });
    }
    director.cue({ kind: "travel", via: "portal" });
    director.cue({ kind: "room", ambience: "airlock", seed: 1 });
    director.cue({ kind: "room", ambience: "derelict", seed: 1 });
    expect(ctx.buffers).toHaveLength(2);
  });

  // Mutation caught: the drone restarted on every room of the same kind.
  it("keeps one drone through rooms of the same ambience", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue({ kind: "room", ambience: "clean", seed: 2 });
    const drones = levelsInto(ctx, bus(mixer, "ambience"));
    expect(drones).toHaveLength(1);
    expect(stopped(drones[0]!)).toBe(false);
  });

  // Mutation caught: no cross-fade (the old drone cut in a click), or the
  // new drone never started.
  it("cross-fades to another ambience over CROSSFADE_S", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    ctx.currentTime = 5;
    director.cue({ kind: "room", ambience: "hangar", seed: 1 });
    const [old, fresh] = levelsInto(ctx, bus(mixer, "ambience"));
    expect(fadeOf(old!)).toEqual([0, 5 + CROSSFADE_S]);
    expect(fresh).toBeDefined();
    expect(stopped(fresh!)).toBe(false);
    // The new drone's voices fade in over the same time.
    expect(pitches(ctx)).toContain(33);
  });

  // Mutation caught: the cap not enforced, the drone or a door evicted
  // before the steps.
  it("holds at most VOICE_CAP live patches, dropping steps first", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue({
      kind: "door",
      sound: "bulkhead",
      open: true,
      pan: 0,
      gain: 1,
    });
    for (let n = 0; n < 30; n++) {
      director.cue({ kind: "step", foot: (n % 2) as 0 | 1, run: false, n });
    }
    const drone = levelsInto(ctx, bus(mixer, "ambience"));
    const door = levelsInto(ctx, ctx.ofKind("panner")[0]!);
    const steps = levelsInto(ctx, bus(mixer, "effects"));
    expect(steps).toHaveLength(30);
    const live = [...drone, ...door, ...steps].filter((l) => !stopped(l));
    expect(live.length).toBeLessThanOrEqual(VOICE_CAP);
    expect(stopped(drone[0]!)).toBe(false);
    expect(stopped(door[0]!)).toBe(false);
    // The oldest steps went, the newest play on.
    expect(stopped(steps[0]!)).toBe(true);
    expect(stopped(steps.at(-1)!)).toBe(false);

    // The ride's hum and a new room's drone make room too: the count
    // stays at the cap with both of them live.
    const liveNow = () =>
      [
        ...levelsInto(ctx, bus(mixer, "ambience")),
        ...door,
        ...levelsInto(ctx, bus(mixer, "effects")),
      ].filter((l) => !stopped(l)).length;
    director.cue({ kind: "ride", phase: "depart" });
    expect(liveNow()).toBeLessThanOrEqual(VOICE_CAP);
    director.cue({ kind: "room", ambience: "hangar", seed: 1 });
    const drones = levelsInto(ctx, bus(mixer, "ambience"));
    const effects = levelsInto(ctx, bus(mixer, "effects"));
    const hum = effects.at(-1)!;
    const all = [...drones, ...door, ...effects].filter((l) => !stopped(l));
    expect(all.length).toBeLessThanOrEqual(VOICE_CAP);
    expect(stopped(hum)).toBe(false);
    expect(stopped(drones.at(-1)!)).toBe(false);
  });

  // Mutation caught: a drone started over a full cap (a room entered while
  // 24 one-shots play, or the first click on a reload) going past it.
  it("makes room for a drone that starts over a full cap", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    for (let n = 0; n < 30; n++) {
      director.cue({ kind: "step", foot: 0, run: false, n });
    }
    director.cue({ kind: "room", ambience: "dim", seed: 1 });
    const live = [
      ...levelsInto(ctx, bus(mixer, "ambience")),
      ...levelsInto(ctx, bus(mixer, "effects")),
    ].filter((l) => !stopped(l));
    expect(live.length).toBeLessThanOrEqual(VOICE_CAP);
    expect(stopped(levelsInto(ctx, bus(mixer, "ambience"))[0]!)).toBe(false);
  });

  // Mutation caught: the ride's hum never stopped, or stopped with a
  // click, or the chime missing on a landing.
  it("holds the ride's hum until it arrives, then chimes as the room lands", async () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "ride", phase: "depart" });
    const effects = bus(mixer, "effects");
    const before = levelsInto(ctx, effects);
    // The doors' hiss and the hum.
    expect(before).toHaveLength(2);
    const hum = before[1]!;
    expect(stopped(hum)).toBe(false);
    ctx.currentTime = 2;
    director.cue({ kind: "ride", phase: "arrive" });
    expect(fadeOf(hum)).toEqual([0, 2 + RIDE_FADE_S]);
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    expect(pitches(ctx)).toContain(midiHz(84));
    await microtasks();
  });

  // Mutation caught: a chime on a ride that ended without a room (a
  // failed stop, a load error), or a hum left humming after it.
  it("stops the hum without a chime when no room follows the ride", async () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "ride", phase: "depart" });
    director.cue({ kind: "ride", phase: "arrive" });
    await microtasks();
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    expect(pitches(ctx)).not.toContain(midiHz(84));
    const hum = levelsInto(ctx, bus(mixer, "effects"))[1]!;
    expect(stopped(hum)).toBe(true);
  });

  // Mutation caught: no unlock on a gesture while the context is not
  // running (Safari's refused resume after a hidden tab, F29), or one on
  // every gesture.
  it("unlocks again on a click or key while the context is not running", () => {
    const { ctx, director } = setup("suspended");
    disposers.push(() => director.dispose());
    window.dispatchEvent(new MouseEvent("click"));
    expect(ctx.calls).toEqual(["resume"]);
    expect(ctx.state).toBe("running");
    window.dispatchEvent(new KeyboardEvent("keydown", { code: "KeyW" }));
    expect(ctx.calls).toEqual(["resume"]);
    ctx.state = "interrupted";
    window.dispatchEvent(new KeyboardEvent("keydown", { code: "KeyW" }));
    expect(ctx.calls).toEqual(["resume", "resume"]);
  });

  // Mutation caught: a room entered before the context existed left
  // silent after the first click made one.
  it("starts the room's drone once a click makes the context", () => {
    const ctx = new FakeAudioContext();
    const mixer = createMixer({ make: () => ctx });
    const director = createDirector(mixer);
    disposers.push(() => director.dispose());
    director.cue({ kind: "room", ambience: "dim", seed: 4 });
    director.cue({ kind: "step", foot: 0, run: false, n: 0 });
    expect(ctx.nodes).toHaveLength(0);
    window.dispatchEvent(new MouseEvent("click"));
    expect(levelsInto(ctx, bus(mixer, "ambience"))).toHaveLength(1);
    expect(pitches(ctx)).toContain(46);
  });

  // Mutation caught: one-shots queued on a frozen clock while the context
  // is suspended (they would all fire at once on the resume).
  it("drops one-shots while the context is not running, not the drone", () => {
    const { ctx, mixer, director } = setup("suspended");
    disposers.push(() => director.dispose());
    director.cue({ kind: "step", foot: 0, run: false, n: 0 });
    director.cue({ kind: "terminal" });
    expect(levelsInto(ctx, bus(mixer, "effects"))).toHaveLength(0);
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    expect(levelsInto(ctx, bus(mixer, "ambience"))).toHaveLength(1);
  });

  // Mutation caught: the gravity cues sent to another bus, silent, or
  // dropped by mute (mute is the master's, so they play into it).
  it("plays the gravity cues on the effects bus, under mute too", () => {
    for (const on of [true, false]) {
      const { ctx, mixer, director } = setup();
      disposers.push(() => director.dispose());
      director.cue({ kind: "gravity", on });
      expect(levelsInto(ctx, bus(mixer, "effects")), String(on)).toHaveLength(
        1,
      );
      expect(levelsInto(ctx, bus(mixer, "signature"))).toHaveLength(0);
      expect(director.toggleMute()).toBe(true);
      director.cue({ kind: "gravity", on });
      expect(mixer.muted).toBe(true);
      expect(levelsInto(ctx, bus(mixer, "effects"))).toHaveLength(2);
      // Mute is remembered between directors: leave it as it was found.
      expect(director.toggleMute()).toBe(false);
    }
  });

  // Mutation caught: a prop's sound on another bus, in the middle whatever
  // its place, or not dropped like the other one-shots.
  it("plays a prop's sound once on the effects bus, placed", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    for (const sound of ["cloud", "blade-out", "blade-in"] as const)
      director.cue({ kind: "prop", sound, pan: -0.5, gain: 0.8 });
    const panners = ctx.ofKind("panner");
    expect(panners).toHaveLength(3);
    for (const p of panners) {
      expect((p as FakePanner).pan.value).toBe(-0.5);
      expect(p.connections).toContain(bus(mixer, "effects"));
      expect(levelsInto(ctx, p)).toHaveLength(1);
    }
    const asleep = setup("suspended");
    disposers.push(() => asleep.director.dispose());
    asleep.director.cue({ kind: "prop", sound: "cloud", pan: 0, gain: 1 });
    expect(asleep.ctx.ofKind("panner")).toHaveLength(0);
  });

  // Mutations caught: the click of a can that has turned round, or that is
  // no longer there, or that of a can dropped by a text change's room cue.
  it("drops a can's sound on its next press and when the can is gone", () => {
    const { ctx, director } = setup();
    disposers.push(() => director.dispose());
    const press = (sound: "can-open" | "can-close", travel: number) => {
      director.cue({ kind: "prop", sound, travel, pan: 0, gain: 1 });
      return levelsInto(ctx, ctx.ofKind("panner").at(-1)!)[0]!;
    };
    const opening = press("can-open", 0.9);
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue({ kind: "prop", sound: "gun", pan: 0, gain: 1 });
    expect(stopped(opening)).toBe(false);
    ctx.currentTime = 0.4;
    const closing = press("can-close", 0.4);
    expect(stopped(opening)).toBe(true);
    // Silent before its click was due.
    expect(fadeOf(opening)![1]).toBeLessThan(0.9);
    expect(stopped(closing)).toBe(false);
    ctx.currentTime = 0.5;
    director.cue({ kind: "can-gone" });
    expect(stopped(closing)).toBe(true);
    expect(fadeOf(closing)![1]).toBeLessThan(0.8);
  });

  // Mutation caught: mute silencing the cues rather than the master (the
  // drone missing when sound comes back mid-room).
  it("mutes the master only, the cues play on into it", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    expect(director.toggleMute()).toBe(true);
    expect(mixer.muted).toBe(true);
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue({ kind: "terminal" });
    expect(levelsInto(ctx, bus(mixer, "ambience"))).toHaveLength(1);
    expect(levelsInto(ctx, bus(mixer, "effects"))).toHaveLength(1);
    expect(director.toggleMute()).toBe(false);
  });

  // Mutation caught: the director's toggleAmbience not reaching the mixer,
  // or silencing the effects bus with it.
  it("switches the ambience bus only, through the mixer", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    expect(director.toggleAmbience()).toBe(true);
    expect(mixer.ambienceOff).toBe(true);
    expect(mixer.muted).toBe(false);
    expect((bus(mixer, "ambience") as FakeGain).gain.events.at(-1)?.[1]).toBe(
      0,
    );
    director.cue({ kind: "terminal" });
    expect(levelsInto(ctx, bus(mixer, "effects"))).toHaveLength(1);
    expect(director.toggleAmbience()).toBe(false);
    expect(mixer.ambienceOff).toBe(false);
  });

  // Mutation caught: a drone or a hum left playing after the route went,
  // the mixer left open, or cues still played after.
  it("stops everything and closes the mixer on dispose", () => {
    const { ctx, mixer, director } = setup();
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue({ kind: "ride", phase: "depart" });
    director.cue({ kind: "step", foot: 0, run: false, n: 0 });
    const levels = [
      ...levelsInto(ctx, bus(mixer, "ambience")),
      ...levelsInto(ctx, bus(mixer, "effects")),
    ];
    expect(levels).toHaveLength(4);
    director.dispose();
    for (const level of levels) expect(stopped(level)).toBe(true);
    expect(mixer.ctx).toBeNull();
    expect(ctx.calls).toContain("suspend");
    const made = ctx.nodes.length;
    director.cue({ kind: "terminal" });
    window.dispatchEvent(new MouseEvent("click"));
    expect(ctx.nodes).toHaveLength(made);
    expect(ctx.calls).not.toContain("resume");
  });

  // Mutation caught: a click on the pause screen (or while the tab is
  // hidden) unlocking a context the host suspended on purpose.
  it("leaves a suspended context quiet through gestures until resumed", () => {
    const { ctx, director } = setup();
    disposers.push(() => director.dispose());
    director.suspend();
    window.dispatchEvent(new MouseEvent("click"));
    window.dispatchEvent(new KeyboardEvent("keydown", { code: "Enter" }));
    expect(ctx.calls).toEqual(["suspend"]);
    director.resume();
    expect(ctx.calls).toEqual(["suspend", "resume"]);
    // A resume the browser refused: the next gesture unlocks.
    ctx.state = "suspended";
    window.dispatchEvent(new MouseEvent("click"));
    expect(ctx.calls).toEqual(["suspend", "resume", "resume"]);
  });

  // Mutation caught: suspend and resume not passed to the mixer.
  it("suspends and resumes the context", () => {
    const { ctx, director } = setup();
    disposers.push(() => director.dispose());
    director.suspend();
    expect(ctx.state).toBe("suspended");
    director.resume();
    expect(ctx.state).toBe("running");
  });
});

describe("createDirector's hum of the board", () => {
  const on: Cue = { kind: "hover", on: true };
  const off: Cue = { kind: "hover", on: false };
  /** The level of every hum the board has made, by its first voice's pitch. */
  const hums = (ctx: FakeAudioContext, mixer: Mixer) => {
    const hz = hoverPatch().voices[0]!.pitch[0]!.value;
    const voices = ctx
      .ofKind("oscillator")
      .filter(
        (o) =>
          o.frequency.events.length === 1 && o.frequency.events[0]![1] === hz,
      );
    return levelsInto(ctx, bus(mixer, "effects")).filter((level) =>
      voices.some((v) =>
        v.connections.some((env) =>
          (env as FakeNode).connections.includes(level),
        ),
      ),
    );
  };

  // Mutation caught: a second loop on a second `on`, one left over after
  // `off`, or the start sound played again.
  it("runs one loop from on to off, whatever is asked twice", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    const effects = bus(mixer, "effects");
    director.cue(on);
    // The start sound and the loop.
    expect(levelsInto(ctx, effects)).toHaveLength(2);
    director.cue(on);
    expect(levelsInto(ctx, effects)).toHaveLength(2);
    const [hum, ...more] = hums(ctx, mixer);
    expect(more).toHaveLength(0);
    expect(stopped(hum!)).toBe(false);
    ctx.currentTime = 3;
    director.cue(off);
    expect(fadeOf(hum!)).toEqual([0, 3 + HOVER_FADE_S]);
    // The stop sound, once.
    expect(levelsInto(ctx, effects)).toHaveLength(3);
    director.cue(off);
    expect(levelsInto(ctx, effects)).toHaveLength(3);
    // The next ride has a hum of its own.
    director.cue(on);
    expect(hums(ctx, mixer).filter((l) => !stopped(l))).toHaveLength(1);
  });

  // Mutation caught: a room entry (a reshape sends one too) that stops the
  // hum or starts another.
  it("hums on through a room cue", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue(on);
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue({ kind: "room", ambience: "dim", seed: 2 });
    expect(hums(ctx, mixer)).toHaveLength(1);
    expect(stopped(hums(ctx, mixer)[0]!)).toBe(false);
  });

  // Mutation caught: one slot for both hums, so the lift's arrival cuts the
  // board's or the board's `off` the lift's.
  it("keeps apart from the lift's hum", async () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue(on);
    const [hum] = hums(ctx, mixer);
    director.cue({ kind: "ride", phase: "depart" });
    const lift = levelsInto(ctx, bus(mixer, "effects")).at(-1)!;
    expect(stopped(hum!)).toBe(false);
    director.cue({ kind: "ride", phase: "arrive" });
    await microtasks();
    expect(stopped(lift)).toBe(true);
    expect(stopped(hum!)).toBe(false);
    director.cue({ kind: "ride", phase: "depart" });
    const next = levelsInto(ctx, bus(mixer, "effects")).at(-1)!;
    director.cue(off);
    expect(stopped(hum!)).toBe(true);
    expect(stopped(next)).toBe(false);
  });

  // Mutation caught: the hum left playing after the route went.
  it("stops on dispose", () => {
    const { ctx, mixer, director } = setup();
    director.cue(on);
    const [hum] = hums(ctx, mixer);
    director.dispose();
    expect(stopped(hum!)).toBe(true);
  });

  // Mutation caught: mute dropping the cue, so the ride stays silent when
  // sound comes back.
  it("runs on into a silent master under mute", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    expect(director.toggleMute()).toBe(true);
    director.cue(on);
    expect(mixer.muted).toBe(true);
    const [hum] = hums(ctx, mixer);
    expect(stopped(hum!)).toBe(false);
    // Mute is remembered between directors: leave it as it was found.
    expect(director.toggleMute()).toBe(false);
    expect(hums(ctx, mixer)).toHaveLength(1);
    expect(stopped(hum!)).toBe(false);
  });

  // Mutation caught: the hum left out of `held()`, or dropped at the cap
  // like a one-shot.
  it("counts under VOICE_CAP and is never the one dropped", () => {
    const { ctx, mixer, director } = setup();
    disposers.push(() => director.dispose());
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue({ kind: "ride", phase: "depart" });
    director.cue(on);
    for (let n = 0; n < 40; n++)
      director.cue({ kind: "step", foot: 0, run: false, n });
    const live = [
      ...levelsInto(ctx, bus(mixer, "ambience")),
      ...levelsInto(ctx, bus(mixer, "effects")),
    ].filter((l) => !stopped(l));
    expect(live).toHaveLength(VOICE_CAP);
    expect(stopped(hums(ctx, mixer)[0]!)).toBe(false);
  });

  // Mutation caught: a ride that began before the context ran staying
  // without its hum to the end, or one that is over humming after a click.
  it("starts the hum of a ride still on once a click makes the context", () => {
    for (const over of [false, true]) {
      const ctx = new FakeAudioContext();
      const mixer = createMixer({ make: () => ctx });
      const director = createDirector(mixer);
      disposers.push(() => director.dispose());
      director.cue(on);
      if (over) director.cue(off);
      expect(ctx.nodes).toHaveLength(0);
      window.dispatchEvent(new MouseEvent("click"));
      expect(hums(ctx, mixer), String(over)).toHaveLength(over ? 0 : 1);
      director.dispose();
    }
  });
});

describe("createDirector's hatch", () => {
  const open = (tones = false): Cue => ({
    kind: "escape",
    open: true,
    tones,
    pan: 0.5,
    gain: 0.8,
  });
  const shut: Cue = {
    kind: "escape",
    open: false,
    tones: false,
    pan: 0.5,
    gain: 0.8,
  };
  const off: Cue = { kind: "klaxon", on: false };
  /** The levels of the patches into `name` that play `patch`'s first pitch. */
  const playing = (
    ctx: FakeAudioContext,
    mixer: Mixer,
    name: Parameters<Mixer["bus"]>[0],
    hz: number,
  ) => {
    const voices = ctx
      .ofKind("oscillator")
      .filter((o) => o.frequency.events[0]?.[1] === hz);
    const feeds = (node: FakeNode, into: FakeNode): boolean =>
      node.connections.some((to) => to === into || feeds(to as FakeNode, into));
    return levelsInto(ctx, bus(mixer, name)).filter((level) =>
      voices.some((v) => feeds(v, level)),
    );
  };
  const klaxons = (ctx: FakeAudioContext, mixer: Mixer) =>
    playing(ctx, mixer, "effects", klaxonPatch().voices[0]!.pitch[0]!.value);
  const sounding = (levels: FakeGain[]) => levels.filter((l) => !stopped(l));
  /** Every patch level into the effects bus. */
  const effects = (ctx: FakeAudioContext, mixer: Mixer) =>
    levelsInto(ctx, bus(mixer, "effects"));

  function hatch() {
    const made = setup();
    disposers.push(() => made.director.dispose());
    return made;
  }

  // Mutation caught: a second klaxon on a second open, or no latch.
  it("starts one klaxon, however often it is opened", () => {
    const { ctx, mixer, director } = hatch();
    director.cue(open());
    // The latch, placed, and the klaxon.
    expect(ctx.ofKind("panner")).toHaveLength(1);
    expect((ctx.ofKind("panner")[0] as FakePanner).pan.value).toBe(0.5);
    expect(klaxons(ctx, mixer)).toHaveLength(1);
    director.cue(open());
    expect(klaxons(ctx, mixer)).toHaveLength(1);
    expect(sounding(klaxons(ctx, mixer))).toHaveLength(1);
  });

  // Mutation caught: a klaxon that outlives the hatch, or a thud when the
  // room was only left.
  it("ends the klaxon with the thud on a close and without it on leaving", () => {
    const { ctx, mixer, director } = hatch();
    director.cue(open());
    const [first] = klaxons(ctx, mixer);
    ctx.currentTime = 2;
    director.cue(shut);
    expect(fadeOf(first!)).toEqual([0, 2 + RIDE_FADE_S]);
    // The thud, placed.
    expect(ctx.ofKind("panner")).toHaveLength(2);
    director.cue(open());
    const [, second] = klaxons(ctx, mixer);
    expect(stopped(second!)).toBe(false);
    const before = ctx.nodes.length;
    director.cue(off);
    expect(fadeOf(second!)).toEqual([0, 2 + RIDE_FADE_S]);
    expect(ctx.nodes).toHaveLength(before);
    director.cue(off);
    expect(ctx.nodes).toHaveLength(before);
  });

  // Mutation caught: the thud, scheduled for when the lid meets the wall,
  // left to sound though the lid was opened again, or its room or the whole
  // route went before that.
  it.each([
    ["opened again", (d: Director) => d.cue(open())],
    ["left", (d: Director) => d.cue(off)],
    ["gone with the route", (d: Director) => d.dispose()],
  ])("drops the thud of a hatch %s", (_, end) => {
    const { ctx, director } = hatch();
    director.cue(open());
    ctx.currentTime = 2;
    director.cue(shut);
    const thud = levelsInto(ctx, ctx.ofKind("panner")[1]!)[0]!;
    expect(stopped(thud)).toBe(false);
    ctx.currentTime = 2.1;
    end(director);
    expect(stopped(thud)).toBe(true);
    // Silent before it was due, 0.22 s after the press.
    expect(fadeOf(thud)![1]).toBeLessThan(2.22);
  });

  // Mutation caught: the klaxon left playing after the route went.
  it("ends the klaxon on dispose", () => {
    const { ctx, mixer, director } = setup();
    director.cue(open());
    const [alarm] = klaxons(ctx, mixer);
    director.dispose();
    expect(stopped(alarm!)).toBe(true);
  });

  // Mutation caught: a text change, which sends a room cue while the hatch
  // stays open, stopping the klaxon or starting a second.
  it("sounds on through a room cue", () => {
    const { ctx, mixer, director } = hatch();
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue(open());
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue({ kind: "room", ambience: "dim", seed: 2 });
    expect(klaxons(ctx, mixer)).toHaveLength(1);
    expect(sounding(klaxons(ctx, mixer))).toHaveLength(1);
  });

  // Mutation caught: mute dropping the cue, or a klaxon that stops when
  // sound comes back.
  it("runs on into a silent master under mute", () => {
    const { ctx, mixer, director } = hatch();
    expect(director.toggleMute()).toBe(true);
    director.cue(open());
    expect(sounding(klaxons(ctx, mixer))).toHaveLength(1);
    expect(director.toggleMute()).toBe(false);
    expect(klaxons(ctx, mixer)).toHaveLength(1);
    expect(sounding(klaxons(ctx, mixer))).toHaveLength(1);
  });

  // Mutation caught: a klaxon owed and never started, or one already over
  // starting on a click.
  it("starts an owed klaxon once a click makes the context", () => {
    for (const over of [false, true]) {
      const ctx = new FakeAudioContext();
      const mixer = createMixer({ make: () => ctx });
      const director = createDirector(mixer);
      disposers.push(() => director.dispose());
      director.cue(open());
      if (over) director.cue(off);
      expect(ctx.nodes).toHaveLength(0);
      window.dispatchEvent(new MouseEvent("click"));
      expect(klaxons(ctx, mixer), String(over)).toHaveLength(over ? 0 : 1);
      director.dispose();
    }
  });

  // Mutation caught: the klaxon left out of `held()`, or dropped at the cap.
  it("counts under VOICE_CAP and is never the one dropped", () => {
    const { ctx, mixer, director } = hatch();
    director.cue({ kind: "room", ambience: "clean", seed: 1 });
    director.cue(open());
    for (let n = 0; n < 40; n++)
      director.cue({ kind: "step", foot: 0, run: false, n });
    // The latch plays through a panner, and is no step: it is still there.
    const [panner] = ctx.ofKind("panner");
    const live = [
      ...levelsInto(ctx, bus(mixer, "ambience")),
      ...effects(ctx, mixer),
      ...levelsInto(ctx, panner!),
    ].filter((l) => !stopped(l));
    expect(live).toHaveLength(VOICE_CAP);
    expect(sounding(klaxons(ctx, mixer))).toHaveLength(1);
  });

  // Mutation caught: tones on the effects bus, tones without being asked, or
  // the old ones left to run so that the lamps go out of step.
  it("plays the five tones only when asked, in the one slot", () => {
    const { ctx, mixer, director } = hatch();
    const tones = () => levelsInto(ctx, bus(mixer, "signature"));
    const placed = () => ctx.ofKind("panner").length;
    director.cue(open(false));
    expect(placed()).toBe(1);
    director.cue(shut);
    director.cue(open(true));
    // The latch, the thud, the latch and the tones, each placed.
    expect(placed()).toBe(4);
    const panner = ctx.ofKind("panner").at(-1)!;
    expect(panner.connections).toContain(bus(mixer, "signature"));
    expect(tones()).toHaveLength(0);
    // A second opening with tones cuts the first short.
    const [first] = levelsInto(ctx, panner);
    director.cue(shut);
    director.cue(open(true));
    expect(stopped(first!)).toBe(true);
    const last = ctx.ofKind("panner").at(-1)!;
    expect(sounding(levelsInto(ctx, last))).toHaveLength(1);
  });

  // Mutation caught: a burst at every terminal, one at none that shows a
  // handle, two within 20 s, or one without the beep.
  it("dials at most once in 20 s, on the modem bus, with the beep", () => {
    const { ctx, mixer, director } = hatch();
    const bursts = () => levelsInto(ctx, bus(mixer, "modem"));
    ctx.currentTime = 5;
    director.cue({ kind: "terminal" });
    expect(bursts()).toHaveLength(0);
    director.cue({ kind: "terminal", dial: true });
    expect(bursts()).toHaveLength(1);
    expect(effects(ctx, mixer)).toHaveLength(2);
    ctx.currentTime = 5 + DIAL_BURST_QUIET_MS / 1000 - 0.1;
    director.cue({ kind: "terminal", dial: true });
    expect(bursts()).toHaveLength(1);
    expect(effects(ctx, mixer)).toHaveLength(3);
    ctx.currentTime = 5 + DIAL_BURST_QUIET_MS / 1000;
    director.cue({ kind: "terminal", dial: true });
    expect(bursts()).toHaveLength(2);
  });
});
