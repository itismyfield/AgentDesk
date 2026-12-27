#!/usr/bin/env node
import { spawn, spawnSync } from "node:child_process";
import { dirname, join, resolve } from "node:path";
import { mkdtempSync, promises, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const self = fileURLToPath(import.meta.url);
const agents = [
  ["claude-agent-acp", "@agentclientprotocol/claude-agent-acp"],
  ["codex-acp", "@agentclientprotocol/codex-acp"],
];

function answerAsCodex() {
  createInterface({ input: process.stdin }).on("line", (line) => {
    const { id } = JSON.parse(line);
    if (id !== undefined) console.log(JSON.stringify({ id, result: { userAgent: "verify" } }));
  });
}

function initialize(directory, entry, name, scratch) {
  return new Promise((resolve, reject) => {
    const env = scratch ? {
      SystemRoot: process.env.SystemRoot, WINDIR: process.env.SystemRoot,
      ComSpec: join(process.env.SystemRoot, "System32/cmd.exe"),
      PATH: [dirname(process.execPath), join(process.env.SystemRoot, "System32")].join(";"),
      HOME: scratch, USERPROFILE: scratch, APPDATA: scratch, LOCALAPPDATA: scratch,
      TEMP: scratch, TMP: scratch, ADK_VERIFY_NODE: process.execPath, ADK_VERIFY_SCRIPT: self,
      CLAUDE_CODE_EXECUTABLE: process.execPath, CODEX_PATH: join(scratch, "verify.cmd"),
    } : { ...process.env, CLAUDE_CODE_EXECUTABLE: self, CODEX_PATH: self };
    const stdio = ["pipe", "pipe", scratch ? "ignore" : "inherit"];
    const agent = scratch
      ? spawn(process.execPath, [join(directory, "node_modules", name, "dist/index.js")], { env, stdio, cwd: scratch })
      : spawn(join(directory, "node_modules/.bin", entry), [], { env, stdio });
    const stopTree = (settle) => {
      agent.removeAllListeners("exit");
      agent.once("close", settle);
      spawnSync(join(process.env.SystemRoot, "System32/taskkill.exe"), ["/PID", String(agent.pid), "/T", "/F"], { stdio: "ignore" });
      agent.kill("SIGKILL");
    };
    const timedOut = () => scratch ? stopTree(() => reject(new Error(`${entry} initialize timed out`))) : agent.kill("SIGKILL");
    const timer = setTimeout(timedOut, scratch ? 15_000 : 30_000);
    agent.on("error", (error) => { clearTimeout(timer); reject(error); });
    agent.on("exit", (code, signal) => { clearTimeout(timer); reject(new Error(`${entry} ended: ${code ?? signal}`)); });
    createInterface({ input: agent.stdout }).on("line", (line) => {
      const reply = JSON.parse(line);
      if (reply.id !== 1) return;
      clearTimeout(timer);
      if (scratch) return stopTree(() => resolve(reply));
      agent.kill();
      resolve(reply);
    });
    const params = { protocolVersion: 1, clientCapabilities: {} };
    agent.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params })}\n`);
  });
}

if (process.argv[2] === "app-server") {
  answerAsCodex();
} else {
  const directory = resolve(process.argv[2]);
  const windows = process.platform === "win32";
  const scratch = windows ? mkdtempSync(join(tmpdir(), "adk-acp-init-")) : undefined;
  try {
    if (scratch) writeFileSync(join(scratch, "verify.cmd"), '@setlocal DisableDelayedExpansion\r\n@"%ADK_VERIFY_NODE%" "%ADK_VERIFY_SCRIPT%" app-server\r\n');
    const pins = windows ? JSON.parse(readFileSync(new URL("package.json", import.meta.url), "utf8")).dependencies : null;
    for (const [entry, name] of agents) {
      if (pins && JSON.parse(readFileSync(join(directory, "node_modules", name, "package.json"), "utf8")).version !== pins[name]) {
        throw new Error(`${entry} is not the pinned version`);
      }
      const reply = await initialize(directory, entry, name, scratch);
      const { agentInfo, agentCapabilities } = reply.result ?? {};
      if (agentInfo?.name !== name || !agentCapabilities?.sessionCapabilities?.resume || (pins && agentInfo.version !== pins[name])) {
        throw new Error(windows ? `${entry} initialize failed` : `${entry} answered as another agent: ${JSON.stringify(reply)}`);
      }
      console.log(`${name} ${agentInfo.version}`);
    }
  } finally {
    if (scratch) await promises.rm(scratch, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
}
