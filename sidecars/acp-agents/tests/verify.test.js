const { test } = require("node:test");
const assert = require("node:assert/strict");
const { existsSync, mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { spawnSync } = require("node:child_process");
const { pathToFileURL } = require("node:url");

const verifier = join(__dirname, "../verify.mjs");
const pins = JSON.parse(readFileSync(join(__dirname, "../package.json"), "utf8")).dependencies;

function running(pid) {
  try {
    return process.kill(pid, 0);
  } catch {
    return false;
  }
}

function windowsFixture(t) {
  const root = mkdtempSync(join(tmpdir(), "adk ACP 확인 "));
  const temp = join(root, "temp");
  const started = join(root, "started");
  mkdirSync(temp);
  let systemRoot = process.env.SystemRoot;
  if (process.platform !== "win32") {
    systemRoot = join(root, "Windows");
    mkdirSync(join(systemRoot, "System32"), { recursive: true });
    writeFileSync(join(systemRoot, "System32/taskkill.exe"), '#!/bin/sh\npkill -KILL -P "$2"\nkill -KILL "$2"\n', { mode: 0o755 });
  }
  const cliPids = () => existsSync(started) ? readFileSync(started, "utf8").trim().split("\n").map(Number) : [];
  t.after(() => {
    for (const pid of cliPids().filter(running)) process.kill(pid, "SIGKILL");
    rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  });
  const fake = (name, version, answer = name) => {
    const pkg = join(root, "node_modules", name);
    mkdirSync(join(pkg, "dist"), { recursive: true });
    writeFileSync(join(pkg, "package.json"), JSON.stringify({ name, version, type: "module" }));
    writeFileSync(join(pkg, "dist/index.js"), `
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { appendFileSync } from "node:fs";
import { createInterface } from "node:readline";
const cli = spawn(process.execPath, ["--eval", "setTimeout(() => {}, 60000)"], { stdio: "ignore" });
appendFileSync(${JSON.stringify(started)}, cli.pid + "\\n");
assert.equal(process.env.ADK_VERIFY_TEST_SENTINEL, undefined);
assert.equal(process.env.CLAUDE_CODE_EXECUTABLE, process.execPath);
assert.match(process.env.CODEX_PATH, /verify\\.cmd$/);
createInterface({ input: process.stdin }).on("line", line => {
  const request = JSON.parse(line);
  assert.equal(request.method, "initialize");
  if (${JSON.stringify(answer)} === null) return;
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
      env: { SystemRoot: systemRoot, TEMP: temp, TMP: temp, TMPDIR: temp, ADK_VERIFY_TEST_SENTINEL: "fixture" },
    });
  }
  return { root, temp, cliPids, fake, run };
}

test("Windows direct adapter entries initialize without a provider or inherited private environment", (t) => {
  const { root, fake, run } = windowsFixture(t);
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

for (const [outcome, answers, status, stderr] of [
  ["an answer", true, 0, /^$/],
  ["a timeout", false, 1, /codex-acp initialize timed out/],
]) {
  test(`Windows verification leaves no adapter CLI or scratch folder after ${outcome}`, async (t) => {
    const { temp, cliPids, fake, run } = windowsFixture(t);
    const [claude, codex] = Object.keys(pins);
    fake(claude, pins[claude]);
    fake(codex, pins[codex], answers ? codex : null);
    const result = run();
    assert.equal(result.status, status, result.stderr);
    assert.match(result.stderr, stderr);
    assert.equal(cliPids().length, 2);
    const deadline = Date.now() + 5000;
    while (cliPids().some(running) && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 20));
    assert.deepEqual(cliPids().filter(running), []);
    assert.deepEqual(readdirSync(temp), []);
  });
}
