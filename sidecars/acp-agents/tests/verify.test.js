const { test } = require("node:test");
const assert = require("node:assert/strict");
const { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { spawnSync } = require("node:child_process");
const { pathToFileURL } = require("node:url");

const verifier = join(__dirname, "../verify.mjs");
const pins = JSON.parse(readFileSync(join(__dirname, "../package.json"), "utf8")).dependencies;

test("Windows direct adapter entries initialize without a provider or inherited private environment", (t) => {
  const root = mkdtempSync(join(tmpdir(), "adk ACP 확인 "));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const fake = (name, version, answer = name) => {
    const pkg = join(root, "node_modules", name);
    mkdirSync(join(pkg, "dist"), { recursive: true });
    writeFileSync(join(pkg, "package.json"), JSON.stringify({ name, version, type: "module" }));
    writeFileSync(join(pkg, "dist/index.js"), `
import assert from "node:assert/strict";
import { createInterface } from "node:readline";
assert.equal(process.env.ADK_VERIFY_TEST_SENTINEL, undefined);
assert.equal(process.env.CLAUDE_CODE_EXECUTABLE, process.execPath);
assert.match(process.env.CODEX_PATH, /verify\\.cmd$/);
createInterface({ input: process.stdin }).on("line", line => {
  const request = JSON.parse(line);
  assert.equal(request.method, "initialize");
  console.log(JSON.stringify({ id: request.id, result: {
    agentInfo: { name: ${JSON.stringify(answer)}, version: ${JSON.stringify(version)} },
    agentCapabilities: { sessionCapabilities: { resume: {} } }
  } }));
});
`);
  };
  function run() {
    const command = `Object.defineProperty(process, "platform", { value: "win32" });
process.argv[2] = ${JSON.stringify(root)};
await import(${JSON.stringify(pathToFileURL(verifier).href)});`;
    return spawnSync(process.execPath, ["--input-type=module", "--eval", command], {
      encoding: "utf8", timeout: 45000,
      env: { SystemRoot: process.env.SystemRoot || "C:\\Windows", TEMP: tmpdir(), TMP: tmpdir(), ADK_VERIFY_TEST_SENTINEL: "fixture" },
    });
  }
  const [claude, codex] = Object.keys(pins);
  fake(claude, pins[claude]);
  fake(codex, pins[codex]);
  let result = run();
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /claude-agent-acp/);
  assert.match(result.stdout, /codex-acp/);
  fake(codex, "0.0.0");
  result = run();
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /not the pinned version/);
  fake(codex, pins[codex], "wrong-agent");
  result = run();
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /initialize failed/);
  rmSync(join(root, "node_modules", codex, "dist/index.js"));
  result = run();
  assert.notEqual(result.status, 0);
});
