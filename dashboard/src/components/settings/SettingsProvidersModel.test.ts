import { describe, expect, it } from "vitest";
import {
  accountIsDefault,
  loginAttachInstruction,
  payloadContainsSecrets,
  summarizeProviders,
  usageBarPercent,
  type ProviderAuthAccount,
  type ProviderAuthProvider,
  type ProviderAuthUsage,
} from "./SettingsProvidersModel";

const ko = (text: string) => text;
type AccountFields = Partial<Omit<ProviderAuthAccount, "usage">> & { usage?: Partial<ProviderAuthUsage> | null };
const provider = (id: string, accounts: AccountFields[], primary = "default"): ProviderAuthProvider => ({
  id,
  default_home: `~/.${id}`,
  primary_profile_id: primary,
  accounts: accounts.map(({ usage, ...account }, index) => ({
    id: index === 0 ? "default" : `extra-${index}`,
    home: `~/.${id}`,
    bound_agents: [],
    bound_channels: [],
    ...account,
    usage: usage ? { buckets: [], stale: false, unsupported: false, reason: null, ...usage } : null,
  })),
});
const used = (utilization: number | null) => ({ usage: { buckets: [{ name: "5h", utilization }] } });

describe("Settings Providers extra-account helpers", () => {
  it("tells the default sign-in apart from extra accounts", () => {
    const [codex] = [provider("codex", [{ bound_agents: ["coder"] }, { id: "work" }])];
    expect(codex.accounts?.map(accountIsDefault)).toEqual([true, false]);
  });

  it("summarizes each provider by the account it uses first", () => {
    const summaries = summarizeProviders([
      provider("claude", [{ ...used(35), bound_agents: ["builder"] }]),
      provider("codex", [used(20), { id: "work", ...used(82), bound_agents: ["reviewer"] }], "work"),
      provider("codex", [used(93)]),
      provider("codex", [used(100), { id: "work", ...used(100) }]),
      provider("claude", []),
    ], 75, 90, ko);
    expect(summaries.map(({ name, status, meta, value }) => [name, status, meta, value])).toEqual([
      ["Claude", "operational", "계정 1개 · 에이전트 1개", "35% 사용"],
      ["Codex", "degraded", "계정 2개 · work 사용 중 · 에이전트 1개", "82% 사용"],
      ["Codex", "degraded", "계정 1개", "93% 사용"],
      ["Codex", "outage", "계정 2개 · 기본 로그인 사용 중", "한도 소진"],
      ["Claude", "outage", "연결된 계정 없음", "로그인 필요"],
    ]);
    expect(summaries[1].reason).toContain("주의 기준 75%");
    expect(summaries[2].reason).toContain("위험 기준 90%");
    expect(payloadContainsSecrets(summaries)).toBe(false);
  });

  it("never reports unreadable usage as healthy", () => {
    const summaries = summarizeProviders([
      provider("claude", [{ usage: { buckets: [], unsupported: true } }]),
      provider("codex", [{ usage: null }]),
      provider("codex", [used(null)]),
      provider("claude", [{ usage: { buckets: [], stale: true } }]),
    ], 75, 90, ko);
    expect(summaries.map((item) => item.status)).toEqual(["unknown", "unknown", "unknown", "degraded"]);
    expect(summaries[0].value).toBe("사용량 확인 불가");
  });

  it("builds tmux attach instructions without secrets", () => {
    const attach = loginAttachInstruction("adk-login-codex-work");
    expect(attach).toBe("tmux attach -t adk-login-codex-work");
    expect(
      payloadContainsSecrets({
        profile_id: "work",
        home: "~/.adk/profiles/codex/work",
        tmux_session: "adk-login-codex-work",
        attach,
      }),
    ).toBe(false);
    expect(payloadContainsSecrets({ access_token: "secret" })).toBe(true);
  });

  it("maps usage buckets to bar percents for default and extra accounts", () => {
    expect(usageBarPercent({ name: "5h", limit: 100, used: 25, remaining: 75 })).toBe(25);
    expect(usageBarPercent({ name: "5h", utilization: 80 })).toBe(80);
    expect(usageBarPercent({ name: "5h" })).toBeNull();
  });
});
