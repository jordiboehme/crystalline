/**
 * The readable-text guard (C12, 2.6d C16, 2.6f C13-C15): the hero, curio
 * and prop recipes draw text as block-pixel geometry, and the homage
 * rule allows only the station's own titles and the approved exceptions
 * (2.6a to 2.6c), and the 2.6d and 2.6f marks of `marks.ts`. Every
 * double-quoted literal of letters, digits, spaces, periods and the
 * marks `<`, `=`, `>`, `&`, `?`, `!`, `,`, `:` and `-` in a recipe file or in `marks.ts` that
 * holds a digit or one of those marks, or capitals and no lower case,
 * must be on the list, and so must every backtick literal of the same
 * shape in code (comments, which name constants in backticks, are
 * stripped first). The 2.6d and 2.6f strings may be spelled in
 * `marks.ts` alone, and no recipe hands `textRows` a literal with lower
 * case in it, so the font's lower case is set from `marks.ts` alone. No
 * recipe reads `PIXEL_FONT` itself either, so every glyph goes through
 * `textRows`, whose calls `textCalls.test.ts` records while every recipe
 * builds and holds to this same list. A picture (rows of `.` and `#` or
 * lower-case colour keys, drawn with `pixelPanel`, `pixelBoxes`,
 * `runsOf`, `pixelRuns` or `blinkPicture`) never reaches `textRows`, so
 * neither this scan nor that one sees it; `APPROVED_PICTURES` below
 * names every top-level one instead, so a new picture is a conscious
 * change and reviewed by eye rather than caught by a letter. Mutation caught: any new readable string in a recipe (add
 * `"FOO"`, `"42"` or a backtick `FOO` to a recipe and this fails).
 */

import { describe, expect, it } from "vitest";

import { INTERIOR_CATALOGUE } from "../world/consoleRoom";
import { CURIO_KINDS } from "../world/curios";
import { OUTSIDE_IDS } from "../world/escape";
import { MACHINE_KINDS } from "../world/generate";
import { HERO_KINDS } from "../world/heroes";
import { PROP_KINDS } from "../world/props";

/**
 * The registered kind names (hero, curio, prop, machine and interior
 * kinds, and the views behind the escape hatch): the recipes key their
 * tables by them, and since the hyphen is a
 * mark a name like "red-bike" or "disk-525" would pass for readable text.
 * The scan skips exactly these names, nothing else.
 */
const KIND_NAMES: ReadonlySet<string> = new Set<string>([
  ...HERO_KINDS,
  ...CURIO_KINDS,
  ...PROP_KINDS,
  ...MACHINE_KINDS,
  ...Object.keys(INTERIOR_CATALOGUE),
  ...OUTSIDE_IDS,
]);

/**
 * Every hero, curio and prop recipe file, `marks.ts`, the decal recipe
 * (`decals.ts`, whose stencils set deck and bay numbers and the airlock's
 * `CYCLE`), the tool mark (`toolMark.ts`) and the airlock's fittings
 * (`interior/airlock.ts`, whose outer hatch sets its stencil, M3 C24), raw,
 * by path:
 * gathered by glob, so a batch file a later task adds is scanned without
 * anyone listing it. `pixels.ts` is left out (its glyph keys are the font,
 * not text drawn), and so are the tests and their `outside/recorder.ts`.
 */
const SOURCES = Object.fromEntries(
  Object.entries(
    import.meta.glob<string>(
      [
        "./models/{heroes,curios,props}/*.ts",
        "./models/marks.ts",
        "./models/decals.ts",
        "./models/toolMark.ts",
        "./models/interior/airlock.ts",
        "./models/machines.ts",
        "./models/escape.ts",
        "./layers.ts",
        "./handles.ts",
        "./outside/*.ts",
        "./screens/*.ts",
      ],
      {
        query: "?raw",
        import: "default",
        eager: true,
      },
    ),
  ).filter(
    ([path]) =>
      !path.endsWith(".test.ts") &&
      !path.endsWith("/pixels.ts") &&
      !path.endsWith("/recorder.ts"),
  ),
);

/**
 * The station's own titles, then the approved exceptions (2.6a, 2.6b,
 * 2.6c), then the 2.6d and 2.6f marks of `marks.ts` (C16).
 */
const READABLE = new Set([
  "TILEFALL",
  "ROCK RAIN",
  "MAZE HUNT",
  "VOID WING",
  "BLOK",
  "<=>",
  "W.O.P.R.",
  "POLICE",
  "PUBLIC",
  "CALL",
  "BOX",
  // The saucer poster's caption.
  "I WANT TO",
  "BELIEVE",
  // The capsule maker's word: capsule case, marked crate, gravity console.
  "CAPSULE CORP.",
  // The five capsules' numbers.
  "1",
  "2",
  "3",
  "4",
  "5",
  // The ooze canisters' letters.
  "TCRI",
  // The designer tower's badge and its clock-speed display.
  "HIGHSCREEN",
  "40",
  // The gravity console's readout, on and at rest.
  "300G",
  "1G",
  // Both desk computers' badge.
  "commodore 64",
  // The reactor case's plaque.
  "PROOF THAT TONY STARK HAS A HEART",
  // The eye panel's badge.
  "HAL",
  "9000",
  // The photo console's wordmark plate.
  "esper",
  // The tube bench's embossed labels.
  "SHIELD EYES FROM LIGHT",
  "DISCONNECT CAPACITOR DRIVE",
  "BEFORE OPENING",
  // The recruitment cabinet's marquee.
  "STARFIGHTER",
  // The red bike's fairing stickers.
  "CANON",
  "CITIZEN",
  "ARAI",
  "SHOEI",
  // The red bike's big sticker ("1" is above), 0.25.1.
  "BIG",
  // The hoverboard's deck wordmark.
  "HOVER",
  "BOARD",
  // The police box's door notice, nine lines ("PUBLIC" is already above,
  // shared with the roof sign band).
  "POLICE TELEPHONE",
  "FREE",
  "FOR USE OF",
  "ADVICE & ASSISTANCE",
  "OBTAINABLE IMMEDIATELY",
  "OFFICER & CARS",
  "RESPOND TO ALL CALLS",
  "PULL TO OPEN",
  // The pocket console's bezel badge.
  "Nintendo",
  "GAME BOY",
  // The tape drive's badge.
  "commodore",
  // The tape player's lid badge.
  "SONY",
  "WALKMAN",
  // The fuel case's three hazard labels.
  "RADIOACTIVE III",
  "CAUTION RADIOACTIVE MATERIAL",
  "PLUTONIUM HANDLE WITH CARE",
  // The deck and bay stencils (2.7 C19): the two words, the numerals ("1"
  // to "5" are above, the capsules' numbers) and the overflow bays'
  // letters, each set on its own.
  "DECK",
  "BAY",
  "0",
  "6",
  "7",
  "8",
  "9",
  "A",
  "B",
  "C",
  "D",
  // The airlock's words (M3 C24): its outer hatch's stencil and the
  // floor stencils inside its hazard ring.
  "AIRLOCK",
  "CYCLE",
  // The tool maker's mark.
  "BINFORD",
  // The big gun's badge (0.25.1).
  "BFG",
  // The terminals' handle lines.
  "LOGIN: ZERO COOL",
  "LOGIN: CRASH OVERRIDE",
  "LOGIN: ACID BURN",
  "MESS WITH THE BEST, DIE LIKE THE REST.",
  // The floppy's label, the pizza box's lid print and the lottery
  // ticket's numbers ("4" and "8" are above), each number set on its own
  // (0.25.1).
  "HACK THE PLANET!",
  "PIZZA POWER",
  // The report sheets' cover heading and date word, and the radio set's
  // note (0.25.1).
  "TPS REPORT",
  "DATE",
  "Melmac?",
  "142050",
  "15",
  "16",
  "23",
  "42",
  // The floppy's second label, its version line, and the 5.25 inch
  // disk's label (0.25.1).
  "NORTON COMMANDER",
  "VERSION 4.0",
  "GEOS",
  // The turntable's and the camera's maker's names (0.25.1).
  "Technics",
  "FUJIFILM",
  // The camera's model name (0.25.1).
  "X-Pro2",
  // The laser desk terminal's two screen lines and its mark (0.25.1).
  "REQUEST",
  "ACCESS CODE 6",
  "ENCOM",
  // The spray tag on a rough room's wall (0.25.1).
  "COWABUNGA!",
  // The escape hatch's lid, outside and inside.
  "DO NOT OPEN",
  "QUARANTINE",
  // The card in the void behind a hatch.
  "THE END?",
  // The gold chest's crate's stencil (0.43.0).
  "TOP SECRET",
  "ARMY INTEL",
  "9906753",
  "DO NOT OPEN!",
  // The block map screen's words and its two capital letters ("B" is
  // above); its small "r" is a lone lower-case letter (0.43.0).
  "Optimize",
  "F1=Help",
  "Status",
  "Legend",
  "Cluster",
  "Elapsed:",
  "Full Optimization",
  "Used",
  "Unused",
  "Read",
  "Write",
  "Bad",
  "Unmovable",
  "Drive C:",
  "Reading...",
  "Writing...",
  "Microsoft Defrag",
  "W",
  "X",
  "r",
  // The snow screen's line.
  "THEY'RE HERE.",
  // The flask's stand's maker's name (0.43.0).
  "CYBERDYNE SYSTEMS",
  // The one letter that name draws in a shape of its own.
  "M",
  // The foam can's wordmark (0.43.0).
  "Barbasol",
]);

/**
 * The 2.6d and 2.6f strings, which only `marks.ts` may spell (C16).
 * "PUBLIC" is left out on purpose: the police box's own roof sign
 * (`street.ts`) already spells it outside `marks.ts`, and the door
 * notice's own "PUBLIC" line is the same string.
 */
const MARKS_ONLY = [
  "I WANT TO",
  "BELIEVE",
  "CAPSULE CORP.",
  "1",
  "2",
  "3",
  "4",
  "5",
  "TCRI",
  "HIGHSCREEN",
  "40",
  "300G",
  "1G",
  "commodore 64",
  "PROOF THAT TONY STARK HAS A HEART",
  "HAL",
  "9000",
  "esper",
  "SHIELD EYES FROM LIGHT",
  "DISCONNECT CAPACITOR DRIVE",
  "BEFORE OPENING",
  "STARFIGHTER",
  "CANON",
  "CITIZEN",
  "ARAI",
  "SHOEI",
  "BIG",
  "HOVER",
  "BOARD",
  "POLICE TELEPHONE",
  "FREE",
  "FOR USE OF",
  "ADVICE & ASSISTANCE",
  "OBTAINABLE IMMEDIATELY",
  "OFFICER & CARS",
  "RESPOND TO ALL CALLS",
  "PULL TO OPEN",
  "Nintendo",
  "GAME BOY",
  "commodore",
  "SONY",
  "WALKMAN",
  "RADIOACTIVE III",
  "CAUTION RADIOACTIVE MATERIAL",
  "PLUTONIUM HANDLE WITH CARE",
  "AIRLOCK",
  "CYCLE",
  "BINFORD",
  "BFG",
  "LOGIN: ZERO COOL",
  "LOGIN: CRASH OVERRIDE",
  "LOGIN: ACID BURN",
  "MESS WITH THE BEST, DIE LIKE THE REST.",
  "HACK THE PLANET!",
  "PIZZA POWER",
  "TPS REPORT",
  "DATE",
  "Melmac?",
  "142050",
  "15",
  "16",
  "23",
  "42",
  "NORTON COMMANDER",
  "VERSION 4.0",
  "GEOS",
  "Technics",
  "FUJIFILM",
  "X-Pro2",
  "REQUEST",
  "ACCESS CODE 6",
  "ENCOM",
  "COWABUNGA!",
  "DO NOT OPEN",
  "QUARANTINE",
  "THE END?",
  "TOP SECRET",
  "ARMY INTEL",
  "9906753",
  "DO NOT OPEN!",
  "Optimize",
  "F1=Help",
  "Status",
  "Legend",
  "Cluster",
  "Elapsed:",
  "Full Optimization",
  "Used",
  "Unused",
  "Read",
  "Write",
  "Bad",
  "Unmovable",
  "Drive C:",
  "Reading...",
  "Writing...",
  "Microsoft Defrag",
  "THEY'RE HERE.",
  "CYBERDYNE SYSTEMS",
  "Barbasol",
];

/** A source with its comments stripped: comments name constants in backticks (`CLUSTER`); only code draws. */
const codeOf = (src: string): string =>
  src.replace(/\/\*[\s\S]*?\*\//g, "").replace(/\/\/.*$/gm, "");

/**
 * Every top-level picture and list of pictures, by grep of
 * `const NAME: readonly string[] =`, nested or not (`PICTURE`), across the hero, curio and prop recipes and `marks.ts`
 * (2.6d C16 fix): `RECRUIT_DEMO`, `QUESTION_MARK`, `CONSOLE_TITLE` and
 * `CONSOLE_PLAY` from before 2.6d, 2.6d's own `SAUCER_PICTURE`,
 * `CAPSULE_LOGO`, `SIGNATURE`, `SPACE_BADGE` and `COMPUTER_LOGO`, and
 * 2.6f's own `HAMMER_RUNES`, and the garden gnome behind the escape hatch
 * (`GNOME`), the dots on the hanging figure's drums (`DRUM_DOTS`), and the photo
 * console's photograph and the bars under it (`CONSOLE_PHOTO`,
 * `CONSOLE_READOUT`).
 * `PLAQUE_LINES` (`finds.ts`) is a list of three, built from `textRows`,
 * so its letters are caught by the guards above as well.
 */
const APPROVED_PICTURES = new Set([
  "RECRUIT_DEMO",
  "QUESTION_MARK",
  "CONSOLE_TITLE",
  "CONSOLE_PLAY",
  "CONSOLE_PHOTO",
  "CONSOLE_READOUT",
  // The reactor case's plaque, cut into lines: `MARKS.reactorPlaque` through `textRows`.
  "PLAQUE_LINES",
  "SAUCER_PICTURE",
  "CAPSULE_LOGO",
  "SIGNATURE",
  "SPACE_BADGE",
  "COMPUTER_LOGO",
  "HAMMER_RUNES",
  "GNOME",
  // The wider N of the crate's stencil and the flask's stand, a letter's shape.
  "WIDE_N",
  "DRUM_DOTS",
  // The star on the recruit's fighter's rims.
  "RIM_STAR",
  // The wider K of the disk's label, a letter's shape.
  "WIDE_K",
  // The wider M of the flask's stand, a letter's shape.
  "WIDE_M",
  // The foam can's wordmark in its own heavy letters: `MARKS.canBrand`.
  "CAN_WORDMARK",
]);

/** `pixels.ts`, raw: out of `SOURCES` for its font, but its wide letters are pictures. */
const PIXELS = import.meta.glob<string>("./models/heroes/pixels.ts", {
  query: "?raw",
  import: "default",
  eager: true,
});

/** A top-level constant whose type holds a `readonly string[]` (a function's parameter apart): a picture, or a list or a table of pictures. */
const PICTURE =
  /^(?:export\s+)?const\s+([A-Za-z][A-Za-z0-9_]*)\s*:[^=;]*\breadonly\s+string\[\][^=;]*=(?!>)/gm;

/** The names of the pictures in `code`. */
const picturesIn = (code: string): string[] =>
  [...code.matchAll(PICTURE)].map((m) => m[1] ?? "");

/** Every picture's name, across `SOURCES` and `pixels.ts`, but the font itself. */
const picturesFound = (): Set<string> =>
  new Set(
    [...Object.values(SOURCES), ...Object.values(PIXELS)]
      .flatMap((src) => picturesIn(codeOf(src)))
      .filter((name) => name !== "PIXEL_FONT"),
  );

/**
 * The message of a thrown `new Error(...)` is not drawn, so the scan leaves
 * it out on purpose: a message may carry a colon or capitals and needs no
 * rewording to pass.
 */
function withoutErrorMessages(code: string): string {
  return code.replace(/new Error\(\s*(?:"[^"\n]*"|`[^`\n]*`)/g, "new Error(");
}

/**
 * Every double-quoted or backtick literal of the readable class in `code`
 * that holds a digit or a mark, or capitals and no lower case. Each literal
 * is cut out whole first and then tested against the class, so the code
 * between two literals is never taken for one. The class covers letters,
 * digits, spaces and the marks `.?<=>&!,:'-`; a registered kind name
 * (`KIND_NAMES`) is skipped. A literal of separators only
 * (spaces, commas, colons, periods) is skipped; a literal of marks alone
 * ("?", "<=>") is scanned. A literal inside a `${}` of a template is not
 * scanned on its own; `textCalls.test.ts` covers what is drawn.
 */
function scanLiterals(code: string): string[] {
  return [...withoutErrorMessages(code).matchAll(/"([^"\n]*)"|`([^`\n]*)`/g)]
    .map((m) => m[1] ?? m[2] ?? "")
    .filter(
      (t) =>
        /^[A-Za-z0-9 .?<=>&!,:'-]+$/.test(t) &&
        !/^[ ,:.]+$/.test(t) &&
        !KIND_NAMES.has(t) &&
        (/[0-9?<=>&!,:'-]/.test(t) || (/[A-Z]/.test(t) && !/[a-z]/.test(t))),
    );
}

describe("readable text in the recipes", () => {
  it("catches a literal with ! or , in a recipe (0.25.1)", () => {
    // Mutation caught: the scan class left at [A-Za-z0-9 .?<=>&], which
    // skips "HACK THE PLANET!" and any line with a comma.
    const found = scanLiterals('const a = "FOO BAR!"; const b = "A, B";');
    expect(found).toEqual(["FOO BAR!", "A, B"]);
  });

  it("catches a literal with an apostrophe (0.43.0)", () => {
    // Mutation caught: the scan class left without `'`, which skips the snow
    // screen's line and every other line with an apostrophe.
    expect(
      scanLiterals(`const a = "IT'S ON"; const b = "Here's one.";`),
    ).toEqual(["IT'S ON", "Here's one."]);
  });

  it("catches a literal with a hyphen and skips the registered kind names (0.25.1)", () => {
    // Mutation caught: the scan class left without `-`, which skips a
    // model name like "X-Pro2", or a kind name such as "disk-525" or
    // "red-bike" taken for text.
    expect(
      scanLiterals(
        'const a = "X-Pro2"; const b = "lo-fi"; const c = "disk-525"; const d = "red-bike";',
      ),
    ).toEqual(["X-Pro2", "lo-fi"]);
  });

  it("leaves an Error message out of the scan and nothing else", () => {
    // Mutation caught: the exemption widened to every literal near a throw.
    expect(
      scanLiterals('throw new Error("FOO: BAR 42"); const a = "FOO: BAR 42";'),
    ).toEqual(["FOO: BAR 42"]);
  });

  it("catches a literal of marks alone and ignores separators", () => {
    // Mutation caught: a letter-or-digit requirement that hides "?" or "<=>".
    expect(scanLiterals('const a = "?"; const b = "<=>";')).toEqual([
      "?",
      "<=>",
    ]);
    expect(scanLiterals('const a = ", "; const b = ":";')).toEqual([]);
  });

  it("draws no string but the station's titles and the approved exceptions", () => {
    // The folders hold the files the 2.6c and 2.6d tasks fill, at the least.
    for (const name of [
      "floaters",
      "exhibits",
      "mechs",
      "street",
      "retro",
      "finds",
      "desktop",
      "critters",
      "office",
      "figures",
      "marked",
      "rare",
      "walker",
      "marks",
      "decals",
      "airlock",
      "machines",
      "escape",
      "layers",
      "space",
      "tiny",
      "gags",
      "crawl",
    ])
      expect(
        Object.keys(SOURCES).some((p) => p.endsWith(`/${name}.ts`)),
        name,
      ).toBe(true);
    for (const [name, src] of Object.entries(SOURCES)) {
      const code = codeOf(src);
      const found = scanLiterals(code);
      for (const t of found)
        expect(READABLE.has(t), `${name}: ${t}`).toBe(true);
    }
  });

  it("keeps the 2.6d strings in marks.ts alone (2.6d C16)", () => {
    // Mutation caught: a recipe spelling "TCRI" itself instead of reading
    // MARKS, which the allowlist alone would let through.
    for (const [name, src] of Object.entries(SOURCES)) {
      if (name.endsWith("/marks.ts")) continue;
      const code = codeOf(src);
      for (const t of MARKS_ONLY)
        expect(
          code.includes(`"${t}"`) || code.includes(`\`${t}\``),
          `${name}: ${t}`,
        ).toBe(false);
    }
  });

  it("reaches the font through textRows alone (2.6d C16)", () => {
    // `textCalls.test.ts` records every string `textRows` sets while the
    // recipes build; a recipe reading `PIXEL_FONT` itself would set glyphs
    // around that record. Mutation caught: `PIXEL_FONT[c]` or an import of
    // `PIXEL_FONT` in any recipe.
    for (const [name, src] of Object.entries(SOURCES))
      expect(/\bPIXEL_FONT\b/.test(codeOf(src)), name).toBe(false);
  });

  it("hands textRows no literal of a recipe's own (2.6d C16)", () => {
    // The font sets lower case too, which the filter above does not see
    // (it passes lower-case and mixed-case literals, which name kinds,
    // banks and parameters), so a lower-case word set straight into
    // `textRows` would pass it. Mutation caught: `textRows("word")` or
    // `textRows(`Word`)` in any recipe.
    for (const [name, src] of Object.entries(SOURCES))
      expect(/textRows\(\s*["'`][^"'`]*[a-z]/.test(codeOf(src)), name).toBe(
        false,
      );
  });

  it("finds a picture nested in a list or a table (0.43.0)", () => {
    // Mutation caught: the pattern back at a bare `readonly string[]`, which
    // passed six digits drawn as a list of pictures.
    expect(
      picturesIn(
        [
          'const FLAT: readonly string[] = ["#.#"];',
          'export const LIST: readonly (readonly string[])[] = [["#.#"]];',
          "const TABLE: Readonly<Record<string, readonly string[]>> = {};",
          "const sizes: readonly number[] = [1];",
          "const DRAW: (lines: readonly string[]) => void = f;",
        ].join("\n"),
      ),
    ).toEqual(["FLAT", "LIST", "TABLE"]);
  });

  it("names every top-level picture on the approved list (2.6d C16 fix)", () => {
    // A picture's `.`/`#` cells never pass through textRows, so the two
    // guards above never see one, and a letter it spells would pass both.
    // Mutation caught: an unlisted `export const FOO: readonly string[] =
    // [...]` added to a recipe or to marks.ts.
    expect([...picturesFound()].sort()).toEqual([...APPROVED_PICTURES].sort());
  });
});
