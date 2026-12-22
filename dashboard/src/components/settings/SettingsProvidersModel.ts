import { providerDisplayName } from "./SettingsCopy";

export interface ProviderAuthUsageBucket {
  name?: string;
  label?: string;
  limit?: number;
  used?: number;
  remaining?: number;
  reset?: number;
  utilization?: number | null;
}

export interface ProviderAuthUsage {
  buckets?: ProviderAuthUsageBucket[];
  stale?: boolean;
  unsupported?: boolean;
  reason?: string | null;
}

export interface ProviderAuthAccount {
  id: string;
  home: string;
  bound_agents?: string[];
  bound_channels?: string[];
  usage?: ProviderAuthUsage | null;
}

export interface ProviderAuthProvider {
  id: string;
  default_home: string;
  primary_profile_id?: string;
  accounts?: ProviderAuthAccount[];
}

export interface ProviderAuthProfilesResponse {
  providers?: ProviderAuthProvider[];
  agent_profile_overrides?: Array<{
    agent_id: string;
    provider: string;
    profile_id: string | null;
  }>;
}

export interface ProviderLoginStartResponse {
  profile_id: string;
  home: string;
  tmux_session: string;
  attach?: string;
}

export interface PendingProviderLogin {
  providerId: string;
  profileId: string;
  home: string;
  tmuxSession: string;
  attach: string;
}

export function loginAttachInstruction(session: string): string {
  return `tmux attach -t ${session}`;
}

export function payloadContainsSecrets(value: unknown): boolean {
  const encoded = JSON.stringify(value ?? {}).toLowerCase();
  return (
    encoded.includes("access_token")
    || encoded.includes("api_key")
    || encoded.includes("\"token\"")
    || encoded.includes("sk-")
  );
}

export function usageBarPercent(bucket: ProviderAuthUsageBucket): number | null {
  if (typeof bucket.utilization === "number" && Number.isFinite(bucket.utilization)) {
    return Math.max(0, Math.min(100, Math.round(bucket.utilization)));
  }
  if (typeof bucket.limit === "number" && bucket.limit > 0 && typeof bucket.used === "number") {
    return Math.max(0, Math.min(100, Math.round((bucket.used / bucket.limit) * 100)));
  }
  return null;
}

export function accountIsDefault(account: ProviderAuthAccount): boolean {
  return account.id === "default";
}

export type ProviderHealth = "operational" | "degraded" | "outage" | "unknown";

export interface ProviderSummary {
  id: string;
  name: string;
  status: ProviderHealth;
  meta: string;
  value: string;
  reason?: string;
}

function maxUsagePercent(account: ProviderAuthAccount | undefined): number | null {
  const percents = (account?.usage?.buckets ?? []).map(usageBarPercent).filter((value): value is number => value !== null);
  return percents.length > 0 ? Math.max(...percents) : null;
}

export function summarizeProviders(providers: ProviderAuthProvider[], warningPct: number, dangerPct: number, tr: (ko: string, en: string) => string): ProviderSummary[] {
  return providers.map((provider) => {
    const accounts = provider.accounts ?? [];
    const primaryId = provider.primary_profile_id ?? "default";
    const primary = accounts.find((account) => account.id === primaryId) ?? accounts[0];
    const primaryLabel = primaryId === "default" ? tr("기본 로그인", "default sign-in") : primaryId;
    const peak = maxUsagePercent(primary);
    const agents = new Set(accounts.flatMap((account) => account.bound_agents ?? [])).size;
    const used = tr(`${peak}% 사용`, `${peak}% used`);
    const summary = {
      id: provider.id,
      name: providerDisplayName(provider.id),
      meta: accounts.length === 0 ? tr("연결된 계정 없음", "No accounts") : [
        tr(`계정 ${accounts.length}개`, `${accounts.length} ${accounts.length === 1 ? "account" : "accounts"}`),
        accounts.length > 1 ? tr(`${primaryLabel} 사용 중`, `using ${primaryLabel}`) : null,
        agents > 0 ? tr(`에이전트 ${agents}개`, `${agents} ${agents === 1 ? "agent" : "agents"}`) : null,
      ].filter(Boolean).join(" · "),
    };
    if (accounts.length === 0) return {
      ...summary, status: "outage", value: tr("로그인 필요", "Sign-in needed"),
      reason: tr("터미널에서 CLI에 로그인한 뒤 다시 불러오거나 계정을 추가해 주세요.", "Sign in with the CLI in a terminal, then reload or add an account."),
    };
    if (accounts.every((account) => (maxUsagePercent(account) ?? 0) >= 100)) return {
      ...summary, status: "outage", value: tr("한도 소진", "Limit reached"),
      reason: tr("모든 계정이 한도를 다 썼어요. 초기화를 기다리거나 계정을 추가해 주세요.", "Every account has used its limit. Wait for the reset or add another account."),
    };
    if (peak !== null && peak >= dangerPct) return {
      ...summary, status: "degraded", value: used,
      reason: tr(`위험 기준 ${dangerPct}%를 넘었어요. 다른 계정으로 바꾸는 게 좋아요.`, `Above the ${dangerPct}% danger threshold. Switch to another account if you can.`),
    };
    if (peak !== null && peak >= warningPct) return {
      ...summary, status: "degraded", value: used,
      reason: tr(`주의 기준 ${warningPct}%를 넘었어요.`, `Above the ${warningPct}% warning threshold.`),
    };
    if (primary?.usage?.stale) return {
      ...summary, status: "degraded", value: peak === null ? tr("사용량 갱신 중", "Refreshing usage") : used,
      reason: tr("사용량 정보가 오래됐어요. 곧 다시 받아요.", "Usage data is out of date and will refresh soon."),
    };
    if (peak === null) return {
      ...summary, status: "unknown", value: tr("사용량 확인 불가", "Usage unknown"),
      reason: primary?.usage?.unsupported
        ? tr("이 서비스는 사용량을 알려 주지 않아서 남은 한도를 알 수 없어요.", "This service does not report usage, so the remaining limit is unknown.")
        : tr("사용량을 아직 읽지 못해서 남은 한도를 알 수 없어요.", "Usage has not been read yet, so the remaining limit is unknown."),
    };
    return { ...summary, status: "operational", value: used };
  });
}
