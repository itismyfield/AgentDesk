#!/usr/bin/env node
import { spawn } from "node:child_process";
import { join } from "node:path";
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

function initialize(directory, entry) {
  return new Promise((resolve, reject) => {
    const env = { ...process.env, CLAUDE_CODE_EXECUTABLE: self, CODEX_PATH: self };
    const stdio = ["pipe", "pipe", "inherit"];
    const agent = spawn(join(directory, "node_modules/.bin", entry), [], { env, stdio });
    const timer = setTimeout(() => agent.kill("SIGKILL"), 30_000);
    agent.on("error", reject);
    agent.on("exit", (code, signal) => reject(new Error(`${entry} ended: ${code ?? signal}`)));
    createInterface({ input: agent.stdout }).on("line", (line) => {
      const reply = JSON.parse(line);
      if (reply.id !== 1) return;
      clearTimeout(timer);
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
  for (const [entry, name] of agents) {
    const reply = await initialize(process.argv[2], entry);
    const { agentInfo, agentCapabilities } = reply.result ?? {};
    if (agentInfo?.name !== name || !agentCapabilities?.sessionCapabilities?.resume) {
      throw new Error(`${entry} answered as another agent: ${JSON.stringify(reply)}`);
    }
    console.log(`${name} ${agentInfo.version}`);
  }
}
