import { describe, expect, it } from "vitest";
import { ApiRequestError } from "../../api/httpClient";
import { auditAgents, auditProviders, auditState, defaultAuditProvider, isAuditTestAgent } from "./auditModel";

const agent = (id: string, cli_provider: string | undefined, channels: Record<string, string> = {}) => ({ id, cli_provider, ...channels }) as Parameters<typeof auditProviders>[0];
const configError = (status: number) => new ApiRequestError("agent binding unavailable", { status, serverCode: "config" });

describe("audit bindings", () => {
  it("reads providers from the cc, cdx/alt and legacy channel columns", () => {
    expect(auditProviders(agent("a", "claude", { discord_channel_cc: "1", discord_channel_cdx: "2" }))).toEqual(["claude", "codex"]);
    expect(auditProviders(agent("b", "codex", { discord_channel_alt: "2" }))).toEqual(["codex"]);
    expect(auditProviders(agent("c", "codex", { discord_channel_id: "3" }))).toEqual(["codex"]);
    expect(auditProviders(agent("d", "claude", { discord_channel_id: "4" }))).toEqual(["claude"]);
    expect(auditProviders(agent("ag", "antigravity", { discord_channel_id: "5", discord_channel_cc: "1" }))).toEqual(["claude", "antigravity"]);
    expect(defaultAuditProvider(agent("ag", "antigravity", { discord_channel_id: "5", discord_channel_cc: "1" }))).toBe("antigravity");
    expect(auditProviders(agent("ag", "antigravity", { discord_channel_id: "1", discord_channel_cc: "1" }))).toEqual(["claude"]);
    expect(auditProviders(agent("e", "claude", { discord_channel_cc: "  " }))).toEqual([]);
  });

  it("defaults to the agent's own provider, else the first bound one", () => {
    expect(defaultAuditProvider(agent("a", "codex", { discord_channel_cc: "1", discord_channel_cdx: "2" }))).toBe("codex");
    expect(defaultAuditProvider(agent("b", "antigravity", { discord_channel_cc: "1", discord_channel_cdx: "2" }))).toBe("claude");
  });

  it("drops unbound agents and puts test agents last", () => {
    const list = [
      agent("relay-e2e", "claude", { discord_channel_cc: "9" }),
      { ...agent("named-harness", "claude", { discord_channel_cc: "8" }), name: "E2E Harness" },
      agent("none", "claude"),
      agent("real", "claude", { discord_channel_cc: "1" }),
    ];
    expect(auditAgents(list).map((item) => item.id)).toEqual(["real", "relay-e2e", "named-harness"]);
    expect(isAuditTestAgent({ id: "named-harness", name: "E2E Harness" })).toBe(true);
  });
});

describe("audit read state", () => {
  it("tells a missing binding, a failure, an empty copy and data apart", () => {
    expect(auditState(configError(404), undefined)).toBe("unbound");
    expect(auditState(configError(409), "current_session")).toBe("unbound");
    expect(auditState(configError(503), undefined)).toBe("error");
    expect(auditState(new ApiRequestError("expired", { status: 401, serverCode: "config" }), undefined)).toBe("error");
    expect(auditState(new TypeError("Failed to fetch"), undefined)).toBe("error");
    expect(auditState(null, "unavailable")).toBe("unavailable");
    expect(auditState(null, "latest_saved")).toBe("ready");
    expect(auditState(null, undefined)).toBe("loading");
  });
});
