/**
 * The app's design tokens read back out of `index.css` - the source
 * Tailwind's `@theme` block and the syntax-highlighting rules both draw
 * from - so a later edit to the stylesheet is checked against the same
 * bars a reader would check it against by eye.
 *
 * Node-context code (`node:fs`/`node:path`/`__dirname`), not browser code,
 * so it typechecks under `tsconfig.node-test.json` rather than the app's own
 * `tsconfig.app.json` (see that file's exclude comment).
 */

import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

import { describe, expect, it, test } from "vitest";

const CSS_PATH = join(__dirname, "..", "index.css");
const css = readFileSync(CSS_PATH, "utf8");
const EDITOR_SETUP_PATH = join(__dirname, "..", "editor", "setup.ts");
const editorSetup = readFileSync(EDITOR_SETUP_PATH, "utf8");

describe("design tokens", () => {
  test("the five-step scale exists and floors at 12px", () => {
    for (const step of ["display", "title", "section", "body", "caption"]) {
      expect(css).toContain(`--text-${step}:`);
    }
    const caption = /--text-caption:\s*([\d.]+)rem/.exec(css);
    expect(caption).not.toBeNull();
    expect(Number(caption?.[1])).toBeGreaterThanOrEqual(0.75);
  });

  test("the accent ramp exists", () => {
    for (const stop of ["400", "600", "700"]) {
      expect(css).toContain(`--color-accent-${stop}:`);
    }
  });

  test("the measure helper caps prose and exempts breakouts", () => {
    expect(css).toContain(".measured > :not(.breakout, [data-keep])");
    // A heading kept with its next block keeps the measure inside.
    expect(css).toContain(".measured > [data-keep] > :not(.breakout)");
  });
});

/**
 * The accent scale, WCAG contrast and the two-tone syntax-highlighting
 * palette that shares it.
 *
 * The accent scale is a design token, not a place a "tidy" pass should be
 * free to nudge: this reads the eleven `--color-accent-*` custom properties
 * and holds them to two bars.
 *
 * WCAG contrast, so text and icons drawn in the scale stay legible: the
 * pairs below are the ones the app actually asks the scale to carry (the
 * light-mode workhorse tones on white, the dark-mode workhorse tones on the
 * app's own slate-950, and the mid stop wherever it is used for icons,
 * borders or large text rather than body copy).
 *
 * And the four values the Crystalline Handbook itself uses - 200, 500, 800
 * and 950 - present verbatim, so a later retune cannot drift Fluid's accent
 * away from the book's without this test noticing.
 */

/** The eleven accent stops, read out of the `@theme` block by name. */
function readAccentScale(): Record<string, string> {
  const scale: Record<string, string> = {};
  const pattern = /--color-accent-(\d+):\s*(#[0-9a-fA-F]{6})\s*;/g;
  for (const match of css.matchAll(pattern)) {
    const [, step, hex] = match;
    if (step && hex) {
      scale[step] = hex.toLowerCase();
    }
  }
  return scale;
}

/**
 * The value a custom property resolves to under one `data-theme` block.
 *
 * `[data-theme="light"]`/`[data-theme="dark"]` each appear exactly once in
 * `index.css` as a bare selector (immediately followed by `{`, no descendant
 * class) - the `color-scheme` block in `@layer base` - which is what makes
 * this safe to find by that anchor rather than by document order.
 */
function themeBlock(theme: "light" | "dark"): string {
  const pattern = new RegExp(`\\[data-theme="${theme}"\\]\\s*{([^}]*)}`);
  const match = pattern.exec(css);
  if (!match?.[1]) {
    throw new Error(`no [data-theme="${theme}"] { ... } block in index.css`);
  }
  return match[1];
}

function cssVar(block: string, name: string): string {
  const pattern = new RegExp(`${name}:\\s*(#[0-9a-fA-F]{6})`);
  const match = pattern.exec(block);
  if (!match?.[1]) {
    throw new Error(`${name} not found`);
  }
  return match[1].toLowerCase();
}

/** The first `color:` declaration after the given anchor text. */
function colorAfter(anchor: string): string {
  const at = css.indexOf(anchor);
  if (at === -1) {
    throw new Error(`anchor not found: ${anchor}`);
  }
  const match = /color:\s*(#[0-9a-fA-F]{6})/.exec(css.slice(at));
  if (!match?.[1]) {
    throw new Error(`no color found after: ${anchor}`);
  }
  return match[1].toLowerCase();
}

/** sRGB hex to relative luminance, WCAG 2.x. */
function relativeLuminance(hex: string): number {
  const value = hex.replace("#", "");
  const channels = [0, 2, 4].map((offset) => {
    const raw = parseInt(value.slice(offset, offset + 2), 16) / 255;
    return raw <= 0.03928 ? raw / 12.92 : ((raw + 0.055) / 1.055) ** 2.4;
  });
  const [r, g, b] = channels as [number, number, number];
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** Contrast ratio between two colors, WCAG 2.x: (L1 + 0.05) / (L2 + 0.05). */
function contrastRatio(a: string, b: string): number {
  const la = relativeLuminance(a);
  const lb = relativeLuminance(b);
  const lighter = Math.max(la, lb);
  const darker = Math.min(la, lb);
  return (lighter + 0.05) / (darker + 0.05);
}

/** sRGB hex to CIE L*a*b*, D65 white point. */
function toLab(hex: string): [number, number, number] {
  const value = hex.replace("#", "");
  const srgb = [0, 2, 4].map((offset) => {
    const raw = parseInt(value.slice(offset, offset + 2), 16) / 255;
    return raw <= 0.04045 ? raw / 12.92 : ((raw + 0.055) / 1.055) ** 2.4;
  });
  const [r, g, b] = srgb as [number, number, number];
  const x = r * 0.4124564 + g * 0.3575761 + b * 0.1804375;
  const y = r * 0.2126729 + g * 0.7151522 + b * 0.072175;
  const z = r * 0.0193339 + g * 0.119192 + b * 0.9503041;
  const [xn, yn, zn] = [0.95047, 1.0, 1.08883];
  const f = (t: number) => (t > 0.008856 ? Math.cbrt(t) : 7.787 * t + 16 / 116);
  const [fx, fy, fz] = [f(x / xn), f(y / yn), f(z / zn)];
  return [116 * fy - 16, 500 * (fx - fy), 200 * (fy - fz)];
}

/** CIE76 color difference: perceptual distance, not just a hex diff. */
function deltaE(a: string, b: string): number {
  const [l1, a1, b1] = toLab(a);
  const [l2, a2, b2] = toLab(b);
  return Math.sqrt((l1 - l2) ** 2 + (a1 - a2) ** 2 + (b1 - b2) ** 2);
}

const WHITE = "#ffffff";
const SLATE_950 = "#020617";

describe("the accent scale", () => {
  const scale = readAccentScale();

  it("carries all eleven stops", () => {
    expect(Object.keys(scale).sort()).toEqual(
      [
        "50",
        "100",
        "200",
        "300",
        "400",
        "500",
        "600",
        "700",
        "800",
        "900",
        "950",
      ].sort(),
    );
  });

  it("holds the four values the handbook itself uses, verbatim", () => {
    // 200 and 950 bound the scale's cool ends, 500 is the light C64 blue and
    // 800 the dark one - the four stops a later retune must not drift.
    expect(scale["200"]).toBe("#d9d3f4");
    expect(scale["500"]).toBe("#6c5eb5");
    expect(scale["800"]).toBe("#352879");
    expect(scale["950"]).toBe("#1d1739");
  });

  it.each(["600", "700", "800"])(
    "clears 4.5:1 for accent-%s text on white, the light-mode body pairing",
    (step) => {
      const hex = scale[step];
      expect(hex).toBeDefined();
      expect(contrastRatio(hex as string, WHITE)).toBeGreaterThanOrEqual(4.5);
    },
  );

  it.each(["300", "400"])(
    "clears 4.5:1 for accent-%s text on slate-950, the dark-mode body pairing",
    (step) => {
      const hex = scale[step];
      expect(hex).toBeDefined();
      expect(contrastRatio(hex as string, SLATE_950)).toBeGreaterThanOrEqual(
        4.5,
      );
    },
  );

  it("clears 3:1 for accent-500 against both backgrounds (icons, borders, large text)", () => {
    const hex = scale["500"];
    expect(hex).toBeDefined();
    expect(contrastRatio(hex as string, SLATE_950)).toBeGreaterThanOrEqual(3);
    expect(contrastRatio(hex as string, WHITE)).toBeGreaterThanOrEqual(3);
  });
});

/**
 * The `--color-code-string` custom property CodeMirror's `tags.string` rule
 * reads (`editor/setup.ts`), scheme by scheme - the fix for a review finding
 * that the editor's string color was one static value in both themes, which
 * fell to 2.11:1 on the dark editor's own background. Each scheme's value is
 * pinned to what `.hljs-string` uses for that scheme, which is what "a
 * fenced code block does not change hue between editing and reading" means
 * in practice, and each is held to the same 4.5:1 body-text bar the accent
 * scale itself is held to above.
 */
describe("the editor's code-string color, per scheme", () => {
  it("matches .hljs-string in light mode and clears 4.5:1 on white", () => {
    const light = cssVar(themeBlock("light"), "--color-code-string");
    expect(light).toBe(colorAfter(".hljs-string,"));
    expect(contrastRatio(light, WHITE)).toBeGreaterThanOrEqual(4.5);
  });

  it("matches .hljs-string in dark mode and clears 4.5:1 on slate-950", () => {
    const dark = cssVar(themeBlock("dark"), "--color-code-string");
    expect(dark).toBe(colorAfter('[data-theme="dark"] .hljs-string,'));
    expect(contrastRatio(dark, SLATE_950)).toBeGreaterThanOrEqual(4.5);
  });

  // Both tests above pin a property nothing here reads. What makes them worth
  // anything is that the editor still asks for it: a `tags.string` rule
  // rewritten back to a literal color would leave two green tests and a
  // regression, since the per-scheme values would simply stop being consulted.
  it("is what the editor's string rule actually reads", () => {
    expect(editorSetup).toMatch(
      /tag:\s*tags\.string\s*,\s*color:\s*"var\(--color-code-string\)"/,
    );
  });
});

/**
 * The dark reading-view syntax palette needs enough separation between
 * tokens to read as different colors, not contrast against the page: a
 * review found the dark `.hljs-title`/`.hljs-type`/`.hljs-built_in` rule at
 * `#d8b4fe` sat only 14.0 CIE76 units from `.hljs-string`'s `#b9afe6` -
 * indistinguishable in 13px mono - while light mode was never at risk (32-46
 * units apart). The floor below is 18, comfortably under the fixed palette's
 * actual minimum (18.6, string vs number) and comfortably over the
 * regression's 14.0, so a color nudged back toward the accent trips it.
 */
describe("the dark syntax-highlighting palette keeps its tokens apart", () => {
  const MIN_SEPARATION = 18;

  it("holds every pair of {string, title, number, comment} at or above the floor", () => {
    const swatches: Record<string, string> = {
      comment: cssVar(themeBlock("dark"), "--color-code-comment"),
      string: colorAfter('[data-theme="dark"] .hljs-string,'),
      number: cssVar(themeBlock("dark"), "--color-code-number"),
      title: colorAfter('[data-theme="dark"] .hljs-title,'),
    };
    const names = Object.keys(swatches);
    for (let i = 0; i < names.length; i += 1) {
      for (let j = i + 1; j < names.length; j += 1) {
        const [nameA, nameB] = [names[i] as string, names[j] as string];
        const [hexA, hexB] = [
          swatches[nameA] as string,
          swatches[nameB] as string,
        ];
        expect(
          deltaE(hexA, hexB),
          `${nameA} (${hexA}) vs ${nameB} (${hexB})`,
        ).toBeGreaterThanOrEqual(MIN_SEPARATION);
      }
    }
  });
});

/**
 * The blocks that enclose a rule, outermost first, read the way the browser
 * reads the file: comments skipped, one entry per `{` still open at `at`.
 */
function enclosingBlocks(source: string, at: number): string[] {
  const stack: string[] = [];
  let i = 0;
  while (i < at) {
    const ch = source[i];
    if (ch === "/" && source[i + 1] === "*") {
      i = source.indexOf("*/", i + 2) + 2;
      continue;
    }
    if (ch === "{") {
      const head = source.slice(source.lastIndexOf("}", i) + 1, i).trim();
      const last = head.lastIndexOf(";");
      stack.push((last >= 0 ? head.slice(last + 1) : head).trim());
    } else if (ch === "}") {
      stack.pop();
    }
    i += 1;
  }
  return stack;
}

describe("the large-text rules sit outside every cascade layer", () => {
  // Tailwind orders its layers theme, base, components, utilities, and a
  // layered rule loses to a utility on the same element whatever its
  // specificity. The document sizes its prose with a utility, so a rule
  // inside `@layer components` changed nothing on screen (0.18.3 candidate).
  it.each([
    'main[data-text="large"] .measured',
    'main[data-text="large"] .cm-editor',
  ])("%s is unlayered and on screens only", (selector) => {
    const at = css.indexOf(selector);
    expect(at).toBeGreaterThan(-1);
    const blocks = enclosingBlocks(css, at);
    expect(blocks.some((block) => block.startsWith("@layer"))).toBe(false);
    expect(blocks).toEqual(["@media screen"]);
  });
});

/**
 * Every text is readable in both themes. The numbers are computed from the
 * values in `index.css`, so a variable that changes later is measured again.
 */
const SRC = join(__dirname, "..");
const THEMES = ["light", "dark"] as const;
const FLOOR = 4.5;

function source(path: string): string {
  return readFileSync(join(SRC, path), "utf8");
}

/** Tailwind's own ramps, for the steps `index.css` does not set. */
const tailwind = readFileSync(
  join(__dirname, "..", "..", "node_modules", "tailwindcss", "theme.css"),
  "utf8",
);

/** Tailwind writes its ramps in oklch; the contrast is computed from sRGB. */
function oklchToHex(lightness: number, chroma: number, hue: number): string {
  const a = chroma * Math.cos((hue * Math.PI) / 180);
  const b = chroma * Math.sin((hue * Math.PI) / 180);
  const l = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (lightness - 0.0894841775 * a - 1.291485548 * b) ** 3;
  const channels = [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ].map((linear) => {
    const x = Math.min(1, Math.max(0, linear));
    const encoded = x <= 0.0031308 ? 12.92 * x : 1.055 * x ** (1 / 2.4) - 0.055;
    return Math.round(encoded * 255)
      .toString(16)
      .padStart(2, "0");
  });
  return `#${channels.join("")}`;
}

/** What a color value ends up as in one theme: every `var()` followed. */
function resolved(value: string, theme: "light" | "dark"): string {
  if (/^#[0-9a-f]{6}$/i.test(value)) {
    return value.toLowerCase();
  }
  const oklch = /^oklch\(([\d.]+)% ([\d.]+) ([\d.]+)\)$/.exec(value);
  if (oklch) {
    const [lightness, chroma, hue] = oklch.slice(1).map(Number) as [
      number,
      number,
      number,
    ];
    return oklchToHex(lightness / 100, chroma, hue);
  }
  const name = /^var\((--[\w-]+)\)$/.exec(value)?.[1];
  if (name === undefined) {
    throw new Error(`cannot resolve ${value}`);
  }
  // The theme's own block, then the light one it builds on, then `@theme`,
  // then Tailwind. The dark block is cut out of the file for the third step,
  // or the light theme would get the dark slate ramp.
  const shared = css.replace(themeBlock("dark"), "");
  for (const block of [
    themeBlock(theme),
    themeBlock("light"),
    shared,
    tailwind,
  ]) {
    const next = new RegExp(`${name}:\\s*([^;]+);`).exec(block)?.[1];
    if (next !== undefined) {
      return resolved(next.trim(), theme);
    }
  }
  throw new Error(`${name} is not in index.css`);
}

/** One declaration of one rule of a CodeMirror theme, as it is written. */
function declared(path: string, selector: string, property: string): string {
  const text = source(path);
  const at = text.indexOf(`"${selector}": {`);
  const rule = at === -1 ? "" : text.slice(at, text.indexOf("}", at));
  const value = new RegExp(`\\b${property}: "([^"]+)"`).exec(rule)?.[1];
  if (value === undefined) {
    throw new Error(`${path}: no ${property} in ${selector}`);
  }
  return value;
}

/** The color the highlight style gives a tag. */
function highlighted(tag: string): string {
  const pattern = new RegExp(`tag: tags\\.${tag}, color: "([^"]+)"`);
  const value = pattern.exec(editorSetup)?.[1];
  if (value === undefined) {
    throw new Error(`no color for tags.${tag}`);
  }
  return value;
}

/** The color of the first rule that names `selector`. */
function ruleColor(selector: string): string {
  const at = css.indexOf(selector);
  const value = /[{;\s]color:\s*([^;]+);/.exec(css.slice(at))?.[1];
  if (at === -1 || value === undefined) {
    throw new Error(`no color for ${selector} in index.css`);
  }
  return value.trim();
}

const LINES = "editor/crystallineLines.ts";
const BLOCKS = "editor/marks/blocks.ts";

describe("text in the editor", () => {
  // The dark theme redefines the slate ramp and leaves amber alone, so a
  // step that reads well in one theme does not in the other.
  it.each([
    "editor/setup.ts",
    LINES,
    BLOCKS,
    "editor/grid/gridWidget.ts",
    "editor/preview.ts",
    "editor/footnotes.ts",
  ])("the editor names no slate or amber step for text: %s", (path) => {
    expect(
      source(path).match(/\bcolor: "[^"]*--color-(?:slate|amber)-[^"]*"/g),
    ).toBeNull();
  });

  describe.each(THEMES)(
    "editor text has 4.5:1 in both schemes: %s",
    (theme) => {
      it.each([
        ".cm-obs-category",
        ".cm-category-chip",
        ".cm-relation-chip",
        ".cm-tag-chip",
      ])("%s on its own ground", (selector) => {
        const text = resolved(declared(LINES, selector, "color"), theme);
        const ground = declared(LINES, selector, "backgroundColor");
        expect(
          contrastRatio(text, resolved(ground, theme)),
        ).toBeGreaterThanOrEqual(FLOOR);
      });

      it.each([
        ["a tag", () => declared(LINES, ".cm-line-tag", "color")],
        ["a bullet", () => declared(BLOCKS, ".cm-list-bullet", "color")],
        ["a list number", () => declared(BLOCKS, ".cm-list-number", "color")],
        ["a hard break", () => declared(BLOCKS, ".cm-hard-break", "color")],
        [
          "a quote",
          () => declared(BLOCKS, ".cm-quote-line:not(.callout)", "color"),
        ],
        [
          "the frontmatter",
          () => declared("editor/preview.ts", ".cm-frontmatter", "color"),
        ],
        [
          "a footnote's label",
          () => declared("editor/footnotes.ts", ".cm-footnote-label", "color"),
        ],
        ["a comment", () => highlighted("comment")],
        ["a number", () => highlighted("number")],
        ["a mark", () => highlighted("processingInstruction")],
        ["a fence's info", () => highlighted("meta")],
      ])("%s on the page", (_name, value) => {
        expect(
          contrastRatio(
            resolved(value(), theme),
            resolved("var(--canvas)", theme),
          ),
        ).toBeGreaterThanOrEqual(FLOOR);
      });
    },
  );

  it("the reader and the editor draw a comment and a number alike", () => {
    expect(highlighted("comment")).toBe("var(--color-code-comment)");
    expect(highlighted("number")).toBe("var(--color-code-number)");
    expect(ruleColor(".hljs-comment,")).toBe("var(--color-code-comment)");
    expect(ruleColor(".hljs-number,")).toBe("var(--color-code-number)");
  });

  it.each(THEMES)("the reader's code has 4.5:1 on its box: %s", (theme) => {
    const ground = resolved("var(--sunken)", theme);
    for (const name of ["comment", "number", "string"]) {
      const text = resolved(`var(--color-code-${name})`, theme);
      expect(contrastRatio(text, ground), name).toBeGreaterThanOrEqual(FLOOR);
    }
    const attr = ruleColor(
      theme === "dark" ? '[data-theme="dark"] .hljs-attr,' : ".hljs-attr,",
    );
    expect(contrastRatio(attr, ground), "attr").toBeGreaterThanOrEqual(FLOOR);
  });
});

/**
 * All that may wear `text-faint`: 2.56:1 in light, so nothing a person has to
 * read. One line per file: how often it stands there, and what for.
 */
const FAINT: Record<string, [number, string]> = {
  "components/AvatarMenuBody.tsx": [1, "the icon for a link to a new tab"],
  "components/Breadcrumbs.tsx": [1, "the slash, hidden from screen readers"],
  "components/DomainSwitcher.tsx": [1, "the arrows on the switcher"],
  "components/DomainSwitcherMenu.tsx": [1, "the magnifier in the field"],
  "components/ExploreBlock.tsx": [1, "the icon before a link's words"],
  "components/Layout.tsx": [1, "the magnifier in the search field"],
  "components/primitives.tsx": [1, "`SIDE.icon`, the icons of the sidebar"],
  "screens/ReflectionHome.tsx": [1, "the magnifier in the search field"],
};

/** The app's own modules, tests left out, as paths under `src`. */
function modules(): string[] {
  return readdirSync(SRC, { recursive: true, encoding: "utf8" })
    .map((path) => path.replaceAll("\\", "/"))
    .filter((path) => /\.tsx?$/.test(path) && !/\.test\.tsx?$/.test(path));
}

describe("quiet text in the app", () => {
  it("`text-faint` is only for icons", () => {
    const found = Object.fromEntries(
      modules()
        .map((path) => [path, source(path).split("text-faint").length - 1])
        .filter(([, count]) => count !== 0),
    ) as Record<string, number>;
    expect(found).toEqual(
      Object.fromEntries(
        Object.entries(FAINT).map(([path, [count]]) => [path, count]),
      ),
    );
  });

  it("placeholder text has 4.5:1 on every field's ground", () => {
    for (const theme of THEMES) {
      const text = resolved(ruleColor("::placeholder {"), theme);
      for (const ground of ["--canvas", "--raised", "--sunken"]) {
        expect(
          contrastRatio(text, resolved(`var(${ground})`, theme)),
          `${ground}, ${theme}`,
        ).toBeGreaterThanOrEqual(FLOOR);
      }
    }
  });

  it("no field sets a placeholder color of its own", () => {
    const own = modules().filter((path) =>
      /placeholder:text-/.test(source(path)),
    );
    expect(own).toEqual([]);
  });
});

/** A text color of the light theme and the one that takes its place in dark. */
type Ink = Record<(typeof THEMES)[number], string>;

/** Every `text-x ... dark:text-y` pair of some source text. */
function inkPairs(text: string): Ink[] {
  const pair =
    /(?<![\w:-])text-((?:slate|amber)-\d+|muted)(?![\w-])[^"`]*?(?<![\w-])dark:text-((?:slate|amber)-\d+|muted)(?![\w-])/g;
  return [...text.matchAll(pair)].map(([, light, dark]) => ({
    light: light as string,
    dark: dark as string,
  }));
}

/** The utility color `name` (`sunken`, `slate-800`) in one theme. */
function utility(name: string, theme: "light" | "dark"): string {
  return resolved(`var(--color-${name})`, theme);
}

/** The body of one component. */
function component(path: string, name: string): string {
  const text = source(path);
  const at = text.indexOf(`function ${name}(`);
  if (at === -1) {
    throw new Error(`${path}: no ${name}`);
  }
  return text.slice(at, text.indexOf("\n}\n", at));
}

describe("text on rows and in menus", () => {
  // The page, a panel or a hovered row, and the palette's selected row.
  const GROUNDS: Record<(typeof THEMES)[number], string[]> = {
    light: ["canvas", "raised", "sunken", "slate-100"],
    dark: ["canvas", "raised", "sunken", "slate-800"],
  };

  function expectReadable(inks: Ink[], theme: "light" | "dark") {
    for (const ink of inks) {
      for (const ground of GROUNDS[theme]) {
        expect(
          contrastRatio(utility(ink[theme], theme), utility(ground, theme)),
          `${ink[theme]} on ${ground}, ${theme}`,
        ).toBeGreaterThanOrEqual(FLOOR);
      }
    }
  }

  it.each(THEMES)("a retired row has 4.5:1 on every ground: %s", (theme) => {
    // The row's own ink, then the one it gives a link in it.
    const classes = source("lifecycle.ts").slice(
      source("lifecycle.ts").indexOf("export const RETIRED_CLASS"),
    );
    const own = inkPairs(classes);
    const link = inkPairs(classes.replaceAll("[&_a]:", ""));
    expect(own).toHaveLength(1);
    expect(link).toHaveLength(2);
    expectReadable([...own, ...link], theme);
  });

  it.each([
    "components/AvatarMenuBody.tsx",
    "components/DomainSwitcherMenu.tsx",
    "components/CommandPaletteBody.tsx",
  ])("small text in %s has 4.5:1 on a row, marked or not", (path) => {
    const text = source(path);
    // The palette's headings and notes stand on the panel, never on a row that
    // can be marked, so there only the rows are held to every ground.
    const rows = text.match(/<Command\.Item[\s\S]*?<\/Command\.Item>/g);
    const inks = inkPairs(rows === null ? text : rows.join("\n"));
    expect(inks.length).toBeGreaterThan(0);
    for (const theme of THEMES) {
      expectReadable(inks, theme);
      for (const ink of inkPairs(text)) {
        expect(
          contrastRatio(utility(ink[theme], theme), utility("raised", theme)),
          `${ink[theme]} on the panel, ${theme}`,
        ).toBeGreaterThanOrEqual(FLOOR);
      }
    }
  });

  it("a menu's section label has 4.5:1 on the menu", () => {
    for (const path of ["components/menu.ts", "components/primitives.tsx"]) {
      expect(source(path)).toMatch(
        /_LABEL =\s+"[^"]*(?<![\w:-])text-muted uppercase"/,
      );
    }
    for (const theme of THEMES) {
      expect(
        contrastRatio(utility("muted", theme), utility("raised", theme)),
        theme,
      ).toBeGreaterThanOrEqual(FLOOR);
    }
  });

  describe("an acknowledged row", () => {
    const row = component("screens/Maintenance.tsx", "FindingRow");
    const classes =
      /finding\.acknowledged\s*\?\s*"([^"]+)"/.exec(row)?.[1] ?? "";
    const ground = /^bg-([\w-]+)/.exec(classes)?.[1] ?? "";
    const wash = /:hover\]:bg-([\w-]+)/.exec(classes)?.[1] ?? "";

    it.each(THEMES)("has 4.5:1 for all its text: %s", (theme) => {
      const inks = inkPairs(row);
      expect(inks.length).toBeGreaterThan(3);
      for (const ink of inks) {
        expect(
          contrastRatio(utility(ink[theme], theme), utility(ground, theme)),
          `${ink[theme]}, ${theme}`,
        ).toBeGreaterThanOrEqual(FLOOR);
      }
    });

    it.each(THEMES)("shows the button under the pointer: %s", (theme) => {
      expect(utility(wash, theme)).not.toBe(utility(ground, theme));
      const [ghost] = inkPairs(
        /ghost: `[^`]+`/.exec(source("components/primitives.tsx"))?.[0] ?? "",
      );
      expect(ghost).toBeDefined();
      expect(
        contrastRatio(
          utility((ghost as Ink)[theme], theme),
          utility(wash, theme),
        ),
      ).toBeGreaterThanOrEqual(FLOOR);
    });
  });
});

describe("the focus ring and the boxes", () => {
  it("one base rule draws the ring where a part has none of its own", () => {
    const base = css.slice(css.indexOf("@layer base {"));
    expect(base).toMatch(
      /:focus-visible\s*\{\s*outline: 2px solid var\(--focus-ring\);\s*outline-offset: 2px;/,
    );
  });

  it("forced colors show the focus where a ring is a shadow", () => {
    expect(css).toMatch(
      /@media \(forced-colors: active\)\s*\{\s*:focus-visible\s*\{\s*outline: 2px solid Highlight !important;/,
    );
  });

  it("radios and boxes take the accent in both schemes", () => {
    expect(css).toMatch(
      /input:is\(\[type="checkbox"\], \[type="radio"\]\)\s*\{\s*accent-color: var\(--focus-ring\);/,
    );
  });
});
