import fs from "node:fs";
import path from "node:path";
import { Window } from "happy-dom";
import { describe, expect, it } from "vitest";
import { ONBOARDING_WIZARD_STYLES } from "../components/onboarding/OnboardingWizardLayout";

const STYLES_DIR = import.meta.dirname;
const MAIN_CSS = fs.readFileSync(path.join(STYLES_DIR, "main.css"), "utf8");
const BRIDGE_CSS = fs.readFileSync(
  path.join(STYLES_DIR, "agentdesk-ui-kit-bridge.css"),
  "utf8",
);
const TWEAKS_PANEL_TSX = fs.readFileSync(
  path.join(STYLES_DIR, "../app/AppTweaksPanel.tsx"),
  "utf8",
);

const THEMES = ["dark", "light"] as const;
const ACCENTS = ["indigo", "violet", "amber", "rose", "cyan", "lime"] as const;

type Theme = (typeof THEMES)[number];
type Accent = (typeof ACCENTS)[number];
type Vec3 = [number, number, number];

interface RuleBlock {
  selectors: string[];
  vars: Record<string, string>;
}

/**
 * Strip CSS comments and extract top-level selector blocks containing custom property declarations.
 * Only handles the flat token blocks in main.css (skips @-rule wrappers).
 */
function parseTopLevelVarBlocks(css: string): RuleBlock[] {
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, "");
  const blocks: RuleBlock[] = [];
  let i = 0;

  while (i < stripped.length) {
    const braceIdx = stripped.indexOf("{", i);
    if (braceIdx === -1) break;
    const header = stripped.slice(i, braceIdx).trim();

    // Find matching closing brace accounting for nested braces (@theme, @layer, @media)
    let depth = 1;
    let j = braceIdx + 1;
    while (j < stripped.length && depth > 0) {
      if (stripped[j] === "{") depth++;
      else if (stripped[j] === "}") depth--;
      j++;
    }

    const body = stripped.slice(braceIdx + 1, j - 1);
    i = j;

    if (header.startsWith("@")) continue;

    const vars: Record<string, string> = {};
    for (const match of body.matchAll(/(--[a-zA-Z0-9_-]+)\s*:\s*([^;]+);/g)) {
      vars[match[1]] = match[2].trim();
    }
    if (Object.keys(vars).length > 0) {
      const selectors = header
        .split(",")
        .map((s) => s.trim().replace(/\s+/g, " "))
        .filter(Boolean);
      blocks.push({ selectors, vars });
    }
  }

  return blocks;
}

function selectorMatches(selector: string, theme: Theme, accent: Accent): boolean {
  if (selector === ":root") return true;
  if (selector === `[data-theme="${theme}"]`) return true;
  if (selector === `[data-accent="${accent}"]`) return true;
  if (selector === `[data-theme="${theme}"][data-accent="${accent}"]`) return true;
  return false;
}

function selectorSpecificity(selector: string): number {
  // Attribute selectors and :root each carry (0,1,0) specificity in CSS.
  const attrMatches = selector.match(/\[[^\]]+\]/g)?.length ?? 0;
  const rootMatch = selector === ":root" ? 1 : 0;
  return attrMatches + rootMatch;
}

function collectTokens(blocks: RuleBlock[], theme: Theme, accent: Accent): Record<string, string> {
  const matched: Array<{ specificity: number; order: number; vars: Record<string, string> }> = [];
  blocks.forEach((block, order) => {
    const specs = block.selectors
      .filter((sel) => selectorMatches(sel, theme, accent))
      .map(selectorSpecificity);
    if (specs.length > 0) {
      matched.push({ specificity: Math.max(...specs), order, vars: block.vars });
    }
  });
  matched.sort((a, b) => a.specificity - b.specificity || a.order - b.order);

  const tokens: Record<string, string> = {};
  for (const entry of matched) {
    Object.assign(tokens, entry.vars);
  }
  return tokens;
}

function clamp01(x: number): number {
  return Math.min(1, Math.max(0, x));
}

function oklchToOklab(L: number, C: number, H: number): Vec3 {
  const rad = (H * Math.PI) / 180;
  return [L, C * Math.cos(rad), C * Math.sin(rad)];
}

function oklabToLinearSrgb([L, a, b]: Vec3): Vec3 {
  const l_ = L + 0.3963377774 * a + 0.2158037573 * b;
  const m_ = L - 0.1055613458 * a - 0.0638541728 * b;
  const s_ = L - 0.0894841775 * a - 1.291485548 * b;
  const l = l_ * l_ * l_;
  const m = m_ * m_ * m_;
  const s = s_ * s_ * s_;
  return [
    +4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ];
}

function linearSrgbToOklab([r, g, b]: Vec3): Vec3 {
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

function linearToSrgbChannel(c: number): number {
  const clamped = clamp01(c);
  return clamped <= 0.0031308
    ? 12.92 * clamped
    : 1.055 * Math.pow(clamped, 1 / 2.4) - 0.055;
}

function srgbToLinearChannel(c: number): number {
  return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
}

function oklabToSrgb(lab: Vec3): Vec3 {
  const lin = oklabToLinearSrgb(lab);
  return [
    linearToSrgbChannel(lin[0]),
    linearToSrgbChannel(lin[1]),
    linearToSrgbChannel(lin[2]),
  ];
}

function hexToSrgb(hex: string): Vec3 {
  const clean = hex.slice(1);
  return [
    parseInt(clean.slice(0, 2), 16) / 255,
    parseInt(clean.slice(2, 4), 16) / 255,
    parseInt(clean.slice(4, 6), 16) / 255,
  ];
}

function splitTopLevelCommas(input: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === "(") depth++;
    else if (ch === ")") depth--;
    else if (ch === "," && depth === 0) {
      parts.push(input.slice(start, i).trim());
      start = i + 1;
    }
  }
  parts.push(input.slice(start).trim());
  return parts;
}

function parseColorPart(part: string): { expr: string; pct: number | null } {
  const pctMatch = part.match(/\s+([0-9.]+)%$/);
  if (pctMatch) {
    return {
      expr: part.slice(0, pctMatch.index).trim(),
      pct: parseFloat(pctMatch[1]) / 100,
    };
  }
  return { expr: part.trim(), pct: null };
}

function resolveColorToOklab(
  expr: string,
  tokens: Record<string, string>,
  depth = 0,
): Vec3 {
  if (depth > 20) {
    throw new Error(`Exceeded CSS var resolution depth for: ${expr}`);
  }
  const trimmed = expr.trim();

  if (trimmed.startsWith("var(") && trimmed.endsWith(")")) {
    const inner = trimmed.slice(4, -1);
    const [varName, ...fallbackParts] = splitTopLevelCommas(inner);
    const value = tokens[varName.trim()] ?? fallbackParts.join(",").trim();
    if (!value) {
      throw new Error(`Unresolved CSS variable: ${trimmed}`);
    }
    return resolveColorToOklab(value, tokens, depth + 1);
  }

  const oklchMatch = trimmed.match(
    /^oklch\(\s*([0-9.]+)\s+([0-9.]+)\s+([0-9.]+)\s*\)$/i,
  );
  if (oklchMatch) {
    return oklchToOklab(
      parseFloat(oklchMatch[1]),
      parseFloat(oklchMatch[2]),
      parseFloat(oklchMatch[3]),
    );
  }

  if (/^#[0-9a-f]{6}$/i.test(trimmed)) {
    const srgb = hexToSrgb(trimmed);
    const lin: Vec3 = [
      srgbToLinearChannel(srgb[0]),
      srgbToLinearChannel(srgb[1]),
      srgbToLinearChannel(srgb[2]),
    ];
    return linearSrgbToOklab(lin);
  }

  if (trimmed.startsWith("color-mix(") && trimmed.endsWith(")")) {
    const inner = trimmed.slice("color-mix(".length, -1);
    const [space, rawA, rawB] = splitTopLevelCommas(inner);
    if (space.trim() !== "in oklab") {
      throw new Error(`Unsupported color-mix space in contrast check: ${space}`);
    }
    const a = parseColorPart(rawA);
    const b = parseColorPart(rawB);
    let p1 = a.pct;
    let p2 = b.pct;
    if (p1 === null && p2 === null) {
      p1 = 0.5;
      p2 = 0.5;
    } else if (p1 === null && p2 !== null) {
      p1 = 1 - p2;
    } else if (p1 !== null && p2 === null) {
      p2 = 1 - p1;
    }
    const sum = (p1 ?? 0) + (p2 ?? 0);
    const w1 = (p1 ?? 0) / sum;
    const w2 = (p2 ?? 0) / sum;
    const labA = resolveColorToOklab(a.expr, tokens, depth + 1);
    const labB = resolveColorToOklab(b.expr, tokens, depth + 1);
    return [
      labA[0] * w1 + labB[0] * w2,
      labA[1] * w1 + labB[1] * w2,
      labA[2] * w1 + labB[2] * w2,
    ];
  }

  throw new Error(`Unsupported CSS color expression: ${trimmed}`);
}

function resolveColorToSrgb(expr: string, tokens: Record<string, string>): Vec3 {
  const trimmed = expr.trim();
  if (/^#[0-9a-f]{6}$/i.test(trimmed)) {
    return hexToSrgb(trimmed);
  }
  return oklabToSrgb(resolveColorToOklab(trimmed, tokens));
}

function compositeOver(fg: Vec3, alpha: number, bg: Vec3): Vec3 {
  return [
    fg[0] * alpha + bg[0] * (1 - alpha),
    fg[1] * alpha + bg[1] * (1 - alpha),
    fg[2] * alpha + bg[2] * (1 - alpha),
  ];
}

function relativeLuminance([r, g, b]: Vec3): number {
  return (
    0.2126 * srgbToLinearChannel(r) +
    0.7152 * srgbToLinearChannel(g) +
    0.0722 * srgbToLinearChannel(b)
  );
}

function contrastRatio(a: Vec3, b: Vec3): number {
  const l1 = relativeLuminance(a);
  const l2 = relativeLuminance(b);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

const MAIN_BLOCKS = parseTopLevelVarBlocks(MAIN_CSS);

const THEME_ACCENT_MATRIX: Array<{ theme: Theme; accent: Accent }> = THEMES.flatMap(
  (theme) => ACCENTS.map((accent) => ({ theme, accent })),
);

describe("WCAG 2.2 theme token contrast", () => {
  it("keeps the Next button focus ring visible even when it matches the accent fill", () => {
    const window = new Window();
    const { document } = window;
    const style = document.head.appendChild(document.createElement("style"));
    style.textContent = MAIN_CSS;
    const button = document.createElement("button");
    button.className = ONBOARDING_WIZARD_STYLES.btnPrimary;
    document.body.append(button);
    button.focus();
    for (const { theme, accent } of THEME_ACCENT_MATRIX) {
      Object.assign(document.documentElement.dataset, { theme, accent });
      const tokens = collectTokens(MAIN_BLOCKS, theme, accent);
      const ring = resolveColorToSrgb("var(--th-focus-ring)", tokens);
      const fill = resolveColorToSrgb("var(--accent)", tokens);
      if (contrastRatio(ring, fill) < 3) {
        expect(parseFloat(window.getComputedStyle(button).outlineOffset), `${theme}/${accent}`).toBeGreaterThan(0);
      }
    }
  });

  it.each(THEME_ACCENT_MATRIX)(
    "$theme / $accent meets WCAG 2.2 AA contrast for buttons, pills, metadata, and focus rings",
    ({ theme, accent }) => {
      const tokens = collectTokens(MAIN_BLOCKS, theme, accent);

      const bg1 = resolveColorToSrgb("var(--bg-1)", tokens);
      const bg2 = resolveColorToSrgb("var(--bg-2)", tokens);
      const edge = resolveColorToSrgb("var(--th-input-border)", tokens);
      for (const surface of [bg1, bg2, resolveColorToSrgb("var(--bg-3)", tokens)]) {
        expect(contrastRatio(edge, surface)).toBeGreaterThanOrEqual(3);
      }
      const accentColor = resolveColorToSrgb("var(--accent)", tokens);
      const accentInk = resolveColorToSrgb("var(--accent-ink)", tokens);
      const accentSoft = resolveColorToSrgb("var(--accent-soft)", tokens);
      const accentFg = resolveColorToSrgb("var(--accent-fg)", tokens);
      const fgFaint = resolveColorToSrgb("var(--fg-faint)", tokens);
      const focusRing = resolveColorToSrgb("var(--th-focus-ring)", tokens);

      // SC 1.4.3 / G18: Primary buttons (--accent-ink on --accent) >= 4.5:1
      expect(
        contrastRatio(accentInk, accentColor),
        `${theme}/${accent} primary button (--accent-ink on --accent)`,
      ).toBeGreaterThanOrEqual(4.5);

      // SC 1.4.3 / G18: Active theme buttons (--accent-fg on --accent-soft) >= 4.5:1
      expect(
        contrastRatio(accentFg, accentSoft),
        `${theme}/${accent} soft-tint button (--accent-fg on --accent-soft)`,
      ).toBeGreaterThanOrEqual(4.5);

      // SC 1.4.3 / G18: .aui-agent-monitor-pill[data-status="running"] (--accent-fg on run-bg over --bg-1) >= 4.5:1
      const runBg =
        theme === "dark"
          ? compositeOver([79 / 255, 176 / 255, 254 / 255], 0.14, bg1)
          : compositeOver([1 / 255, 144 / 255, 254 / 255], 0.08, bg1);
      expect(
        contrastRatio(accentFg, runBg),
        `${theme}/${accent} running status pill (--accent-fg on --aui-agent-monitor-run-bg)`,
      ).toBeGreaterThanOrEqual(4.5);

      // SC 1.4.3 / G18: Faint metadata (--fg-faint on --bg-1 and --bg-2) >= 4.5:1
      expect(
        contrastRatio(fgFaint, bg1),
        `${theme}/${accent} --fg-faint on --bg-1`,
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        contrastRatio(fgFaint, bg2),
        `${theme}/${accent} --fg-faint on --bg-2`,
      ).toBeGreaterThanOrEqual(4.5);

      // SC 1.4.11 / G195: Focus ring (--th-focus-ring on --bg-1 and --bg-2) >= 3.0:1
      expect(
        contrastRatio(focusRing, bg1),
        `${theme}/${accent} --th-focus-ring on --bg-1`,
      ).toBeGreaterThanOrEqual(3.0);
      expect(
        contrastRatio(focusRing, bg2),
        `${theme}/${accent} --th-focus-ring on --bg-2`,
      ).toBeGreaterThanOrEqual(3.0);
    },
  );

  it("bridges --aui-th-focus and --aui-agent-monitor-run-fg in agentdesk-ui-kit-bridge.css", () => {
    const focusMatches = BRIDGE_CSS.match(/--aui-th-focus:\s*var\(--th-focus-ring,/g) ?? [];
    expect(focusMatches).toHaveLength(2);

    const runFgMatches = BRIDGE_CSS.match(/--aui-agent-monitor-run-fg:\s*var\(--accent-fg,/g) ?? [];
    expect(runFgMatches).toHaveLength(2);
  });

  it("uses --th-focus-ring for accent swatch and global :focus-visible rules", () => {
    expect(MAIN_CSS).toMatch(
      /\.dash-accent-swatch:focus-visible\s*\{[^}]*var\(--th-focus-ring/,
    );
    expect(MAIN_CSS).toMatch(
      /:focus-visible\s*\{[^}]*outline:\s*2px solid var\(--th-focus-ring/,
    );
  });

  it("uses --accent-fg for active theme buttons in AppTweaksPanel.tsx", () => {
    expect(TWEAKS_PANEL_TSX).toContain('background: "var(--th-accent-primary-soft)"');
    expect(TWEAKS_PANEL_TSX).toContain('color: "var(--accent-fg)"');
    expect(TWEAKS_PANEL_TSX).not.toContain('color: "var(--th-accent-primary)"');
  });
});
