import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { verifyBootBundle } from "../scripts/check-boot-bundle.mjs";

const dashboardDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const distDir = path.join(dashboardDir, "dist");

function withTempDist(files: Record<string, string>, fn: (dir: string) => void) {
  const dir = mkdtempSync(path.join(tmpdir(), "adk-boot-bundle-"));
  try {
    for (const [relPath, content] of Object.entries(files)) {
      const fullPath = path.join(dir, relPath);
      mkdirSync(path.dirname(fullPath), { recursive: true });
      writeFileSync(fullPath, content, "utf8");
    }
    fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

describe("verifyBootBundle", () => {
  it("passes when index.html and react/entry chunks exclude flow and charts", () => {
    withTempDist(
      {
        "index.html": `<!DOCTYPE html><html><head>
          <script type="module" crossorigin src="/assets/index-AAA.js"></script>
          <link rel="modulepreload" crossorigin href="/assets/react-BBB.js">
          <link rel="stylesheet" crossorigin href="/assets/index-CCC.css">
        </head></html>`,
        "assets/index-AAA.js": `import { a } from "./react-BBB.js"; export const lazy = () => import("./flow-DDD.js");`,
        "assets/react-BBB.js": `export const a = 1;`,
        "assets/flow-DDD.js": `import { a } from "./react-BBB.js"; export const flow = a;`,
      },
      (dir) => {
        const result = verifyBootBundle(dir);
        expect(result.errors).toEqual([]);
        expect(result.reactChunks).toEqual(["react-BBB.js"]);
      },
    );
  });

  it("fails when index.html preloads flow/charts scripts or flow stylesheets", () => {
    withTempDist(
      {
        "index.html": `<!DOCTYPE html><html><head>
          <script type="module" crossorigin src="/assets/index-AAA.js"></script>
          <link rel="modulepreload" crossorigin href="/assets/charts-111.js">
          <link rel="modulepreload" crossorigin href="/assets/flow-222.js">
          <link rel="stylesheet" crossorigin href="/assets/flow-333.css">
        </head></html>`,
        "assets/index-AAA.js": `export const ok = true;`,
        "assets/react-BBB.js": `export const ok = true;`,
      },
      (dir) => {
        const result = verifyBootBundle(dir);
        expect(result.errors).toHaveLength(1);
        expect(result.errors[0]).toContain("charts-111.js");
        expect(result.errors[0]).toContain("flow-222.js");
        expect(result.errors[0]).toContain("flow-333.css");
      },
    );
  });

  it("fails when react-*.js statically imports flow-*.js (including minified Rolldown syntax)", () => {
    withTempDist(
      {
        "index.html": `<!DOCTYPE html><html><head>
          <script type="module" crossorigin src="/assets/index-AAA.js"></script>
          <link rel="modulepreload" crossorigin href="/assets/react-BBB.js">
        </head></html>`,
        "assets/index-AAA.js": `import"./react-BBB.js";`,
        "assets/react-BBB.js": `import{r as e,t}from"./flow-222.js";export const y=e;`,
      },
      (dir) => {
        const result = verifyBootBundle(dir);
        expect(result.errors).toHaveLength(1);
        expect(result.errors[0]).toContain("react-BBB.js");
        expect(result.errors[0]).toContain("flow-222.js");
      },
    );
  });
});

describe("dashboard/dist boot bundle", () => {
  it("does not eagerly preload flow or charts assets and keeps react independent of flow", () => {
    if (!existsSync(path.join(distDir, "index.html"))) {
      execFileSync(process.platform === "win32" ? "npx.cmd" : "npx", ["vite", "build"], {
        cwd: dashboardDir,
        stdio: "pipe",
      });
    }

    const result = verifyBootBundle(distDir);
    expect(result.errors).toEqual([]);
    expect(result.reactChunks.length).toBeGreaterThan(0);
    expect(result.entryChunks.length).toBeGreaterThan(0);
  });
});
