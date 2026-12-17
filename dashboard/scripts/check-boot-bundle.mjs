import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const FORBIDDEN_BOOT_TAG_RE =
  /<(?:script|link)\b[^>]*(?:src|href)=["'][^"']*\/(?:flow|charts)-[^"']+\.(?:js|css)["'][^>]*>/gi;

const STATIC_FORBIDDEN_IMPORT_RE =
  /\b(?:import(?:\s+|\s*(?=[{*]))[^;()]*?\bfrom|import)\s*["'](?:\.\/)?(?:flow|charts)-[^"']+\.js["']/g;

/**
 * Verifies that the production build in `distDir` keeps lazy-only `flow-*` and
 * `charts-*` assets out of the initial boot HTML and out of `react-*.js` / entry
 * static imports.
 *
 * @param {string} distDir
 * @returns {{ errors: string[], reactChunks: string[], entryChunks: string[] }}
 */
export function verifyBootBundle(distDir) {
  const errors = [];
  const indexHtmlPath = path.join(distDir, "index.html");
  const assetsDir = path.join(distDir, "assets");

  if (!existsSync(indexHtmlPath)) {
    return {
      errors: [`Missing build output: ${indexHtmlPath}. Run "npm run build" first.`],
      reactChunks: [],
      entryChunks: [],
    };
  }

  if (!existsSync(assetsDir)) {
    return {
      errors: [`Missing build assets directory: ${assetsDir}. Run "npm run build" first.`],
      reactChunks: [],
      entryChunks: [],
    };
  }

  const indexHtml = readFileSync(indexHtmlPath, "utf8");
  const forbiddenTags = [...indexHtml.matchAll(FORBIDDEN_BOOT_TAG_RE)].map((m) => m[0]);
  if (forbiddenTags.length > 0) {
    errors.push(
      `dist/index.html must not include flow-* or charts-* script/modulepreload/stylesheet tags, found:\n  ${forbiddenTags.join("\n  ")}`,
    );
  }

  const assetFiles = readdirSync(assetsDir);
  const reactChunks = assetFiles.filter((file) => /^react-[^/\\]+\.js$/.test(file));
  const entryChunks = assetFiles.filter((file) => /^index-[^/\\]+\.js$/.test(file));

  if (reactChunks.length === 0) {
    errors.push(`Expected at least one react-*.js chunk in ${assetsDir}`);
  }

  for (const chunk of reactChunks) {
    const content = readFileSync(path.join(assetsDir, chunk), "utf8");
    const matches = [...content.matchAll(STATIC_FORBIDDEN_IMPORT_RE)].map((m) => m[0]);
    if (matches.length > 0) {
      errors.push(
        `${chunk} must not statically import flow-*.js or charts-*.js, found: ${matches.join(", ")}`,
      );
    }
  }

  for (const chunk of entryChunks) {
    const content = readFileSync(path.join(assetsDir, chunk), "utf8");
    const matches = [...content.matchAll(STATIC_FORBIDDEN_IMPORT_RE)].map((m) => m[0]);
    if (matches.length > 0) {
      errors.push(
        `${chunk} must not statically import flow-*.js or charts-*.js, found: ${matches.join(", ")}`,
      );
    }
  }

  return { errors, reactChunks, entryChunks };
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const dashboardDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  const distDir = process.argv[2] ? path.resolve(process.argv[2]) : path.join(dashboardDir, "dist");
  const { errors } = verifyBootBundle(distDir);
  if (errors.length > 0) {
    for (const err of errors) {
      console.error(`Boot bundle check failed: ${err}`);
    }
    process.exit(1);
  }
}
