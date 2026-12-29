import { describe, expect, it } from "vitest";
import { ApiRequestError } from "../../api/httpClient";
import { auditAgents, auditProviders, auditState, defaultAuditProvider, isAuditTestAgent } from "./auditModel";

const agent = (id: string, cli_provider: string | undefined, channels: Record<string, string> = {}) => ({ id, cli_provider, ...channels }) as Parameters<typeof auditProviders>[0];
const configError = (status: number) => new ApiRequestError("agent binding unavailable", { status, serverCode: "config" });

describe("audit bindings", () => {
  it("offers every provider on the same channel and defaults to the selected one", () => {
    const providers = ["claude", "codex", "antigravity"];
    for (const provider of providers) {
      const bound = agent("a", provider, { discord_channel_id: "1" });
      expect(auditProviders(bound)).toEqual(providers);
      expect(defaultAuditProvider(bound)).toBe(provider);
    }
    expect(auditProviders(agent("e", "claude", { discord_channel_id: "  " }))).toEqual([]);
    expect(defaultAuditProvider(agent("e", "claude"))).toBeNull();
  });

  it("drops unbound agents and puts test agents last", () => {
    const list = [
      agent("relay-e2e", "claude", { discord_channel_id: "9" }),
      { ...agent("named-harness", "claude", { discord_channel_id: "8" }), name: "E2E Harness" },
      agent("none", "claude"),
      agent("real", "claude", { discord_channel_id: "1" }),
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
