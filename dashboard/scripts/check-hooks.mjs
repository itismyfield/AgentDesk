import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { relative, sep } from "node:path";
import { ESLint } from "eslint";

const scopes = ["src/**/*.{ts,tsx}", "tests/**/*.{ts,tsx}", "vite.config.ts", "vitest.config.ts"];

function diagnostics(reports) {
  if (!Array.isArray(reports) || !reports.length) throw new Error("Empty ESLint report");
  const found = [];
  for (const report of reports) {
    const path = relative(process.cwd(), report.filePath).split(sep).join("/");
    const messages = report.messages;
    if (
      !Array.isArray(messages) || report.fatalErrorCount !== 0 || report.suppressedMessages.length ||
      report.errorCount + report.warningCount !== messages.length
    ) {
      throw new Error("Invalid ESLint report: " + path + " " + JSON.stringify(messages));
    }
    const lines = report.source?.split(/\r?\n/);
    for (const { ruleId, message, severity, line } of messages) {
      const inline = ruleId === null && severity === 1 && message.includes("noInlineConfig");
      if (
        !Number.isInteger(line) || line < 1 || !lines?.[line - 1] ||
        typeof message !== "string" || !message ||
        (!inline && (ruleId !== "react-hooks/exhaustive-deps" || severity !== 2))
      ) {
        throw new Error([path, line, ruleId, message].join(": "));
      }
      const source = lines.slice(Math.max(0, line - 3), line).map(text => text.trim()).join("\n");
      const digest = createHash("sha256").update(message + "\n" + source).digest("hex");
      const key = ["dashboard/" + path, ruleId ?? "inline", digest].join(":");
      found.push({ key, reason: [path, line, ruleId ?? "inline", message].join(": ") });
    }
  }
  return found;
}

const reports = await new ESLint().lintFiles(scopes);
const found = diagnostics(reports);
const rows = JSON.parse(readFileSync("eslint-baseline.json", "utf8"));
if (!Array.isArray(rows) || !rows.every(row => typeof row === "string" &&
    /^dashboard\/[^:\n]+:(?:react-hooks\/exhaustive-deps|inline):[a-f0-9]{64}$/.test(row))) {
  throw new Error("Invalid ESLint baseline");
}
const allowed = new Map();
for (const row of rows) allowed.set(row, (allowed.get(row) ?? 0) + 1);
for (const { key, reason } of found) {
  const remaining = allowed.get(key);
  if (!remaining) {
    console.error(reason);
    process.exitCode = 1;
  } else if (remaining === 1) {
    allowed.delete(key);
  } else {
    allowed.set(key, remaining - 1);
  }
}
if (allowed.size) {
  console.error("Remove stale entries from eslint-baseline.json:", allowed);
  process.exitCode = 1;
}
console.log("ESLint:", reports.length, "files,", found.length, "diagnostics");
