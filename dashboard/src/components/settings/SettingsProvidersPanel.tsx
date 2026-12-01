import { Check, ChevronDown, Plus, RefreshCw, Terminal } from "lucide-react";
import { useId, useMemo, useState, type ReactNode } from "react";
import { ProviderKeys, type ProviderId, type ProviderKey } from "../../kit/pro/provider-keys";
import {
  AnthropicMark,
  GeminiColorMark,
  OpenaiMark,
  ProviderStatus,
  type ProviderHealth,
  type ProviderIncident,
  type ProviderStatusItem,
} from "../../kit/pro/provider-status";
import { ActionMenu } from "../common/ActionMenu";
import { Cap, CardNote, CardSkeleton, Chip, KitCard, MeterBar, Num, Well } from "../common/KitPrimitives";
import { providerDisplayName, usageBucketLabel } from "./SettingsCopy";
import { SettingsAction, SettingsNotice } from "./SettingsPrimitives";
import {
  accountIsDefault,
  extraAccountCount,
  usageBarPercent,
  type ProviderAuthAccount,
  type ProviderAuthProvider,
  type ProviderAuthUsageBucket,
} from "./SettingsProvidersModel";
import type { useProviderAccounts } from "./useSettingsRemoteData";

type Tr = (ko: string, en: string) => string;
type ProviderAccounts = ReturnType<typeof useProviderAccounts>;

interface SettingsProvidersPanelProps {
  accounts: ProviderAccounts;
  warningPct: number;
  dangerPct: number;
  tr: Tr;
}

const KST_OFFSET_MS = 9 * 60 * 60 * 1000;
const todayKstIso = (nowMs = Date.now()) => new Date(nowMs + KST_OFFSET_MS).toISOString().slice(0, 10);

function providerMark(providerId: string): ReactNode {
  const normalized = providerId.toLowerCase();
  if (normalized === "claude") return <AnthropicMark />;
  if (normalized === "codex") return <OpenaiMark />;
  if (normalized === "gemini" || normalized === "antigravity") return <GeminiColorMark />;
  return <span className="text-[11px] font-semibold leading-none">{providerDisplayName(providerId).slice(0, 2).toUpperCase()}</span>;
}

function toProviderKeyId(providerId: string): ProviderId | null {
  const normalized = providerId.toLowerCase();
  if (normalized === "claude") return "anthropic";
  if (normalized === "codex") return "openai";
  if (normalized === "gemini" || normalized === "antigravity") return "google";
  if (normalized === "mistral") return "mistral";
  if (normalized === "xai") return "xai";
  return null;
}

function accountMaxUsagePercent(account: ProviderAuthAccount | undefined): number | null {
  let max: number | null = null;
  for (const bucket of account?.usage?.buckets ?? []) {
    const pct = usageBarPercent(bucket);
    if (pct !== null && (max === null || pct > max)) max = pct;
  }
  return max;
}

function safeProfileSlotBadge(profileId: string): string {
  if (profileId === "default") return "cli";
  return profileId.replace(/[^a-zA-Z0-9]/g, "").slice(0, 4) || "slot";
}

export function buildSettingsProviderStatusItems(
  providers: ProviderAuthProvider[],
  warningPct: number,
  dangerPct: number,
  tr: Tr,
  nowMs?: number,
): ProviderStatusItem[] {
  const dateIso = todayKstIso(nowMs);

  return providers.map((provider) => {
    const name = providerDisplayName(provider.id);
    const list = provider.accounts ?? [];
    const accountCount = list.length;
    const primaryId = provider.primary_profile_id ?? "default";
    const primaryAccount = list.find((item) => item.id === primaryId) ?? list[0];
    const primaryLabel = primaryId === "default" ? tr("기본 로그인", "default") : primaryId;
    const primaryMaxPct = accountMaxUsagePercent(primaryAccount);
    const allExhausted = accountCount > 0 && list.every((acc) => (accountMaxUsagePercent(acc) ?? 0) >= 100);
    const boundAgentsCount = new Set(list.flatMap((acc) => acc.bound_agents ?? [])).size;

    let status: ProviderHealth = "operational";
    let incident: ProviderIncident | undefined;

    if (accountCount === 0) {
      status = "outage";
      incident = {
        id: `settings-provider-empty-${provider.id}`,
        title: tr(`${name} 연결된 계정 없음`, `No connected ${name} accounts`),
        startedAt: provider.default_home,
        updates: [{ stage: "identified", at: tr("조치 필요", "Action needed"), message: tr("터미널에서 CLI 로그인을 마친 뒤 다시 불러오거나 계정을 추가해 주세요.", "Sign in with the CLI in a terminal, then reload or add an account.") }],
      };
    } else if (allExhausted) {
      status = "outage";
      incident = {
        id: `settings-provider-exhausted-${provider.id}`,
        title: tr(`${name} 사용 한도 소진`, `${name} usage limit reached`),
        startedAt: `${primaryLabel} · 100%`,
        updates: [{ stage: "monitoring", at: tr("한도 상태", "Quota status"), message: tr("연결된 모든 계정의 사용량이 100%에 도달했어요. 초기화 시각을 기다리거나 추가 계정을 연결하세요.", "All connected accounts have reached 100% usage. Wait for reset or add another account.") }],
      };
    } else if ((primaryMaxPct !== null && (primaryMaxPct >= dangerPct || primaryMaxPct >= warningPct)) || Boolean(primaryAccount?.usage?.stale)) {
      status = "degraded";
      const isDanger = primaryMaxPct !== null && primaryMaxPct >= dangerPct;
      const reasonText = isDanger
        ? tr(`기본 계정(${primaryLabel}) 사용량 ${primaryMaxPct}% (위험 기준 ${dangerPct}% 이상) — 다른 계정으로 전환을 권장합니다.`, `Primary account (${primaryLabel}) usage is ${primaryMaxPct}% (above ${dangerPct}% danger threshold) — switch primary if possible.`)
        : primaryMaxPct !== null && primaryMaxPct >= warningPct
          ? tr(`기본 계정(${primaryLabel}) 최대 사용량 ${primaryMaxPct}% — 여유 계정 전환을 검토하세요.`, `Primary account (${primaryLabel}) peak usage is ${primaryMaxPct}% — consider switching primary.`)
          : tr("사용량 수집 시각이 오래되어 곧 갱신됩니다.", "Usage telemetry is stale and will refresh shortly.");
      incident = {
        id: `settings-provider-warn-${provider.id}`,
        title: isDanger ? tr(`${name} 한도 위험 구간`, `${name} quota near limit`) : tr(`${name} 한도·상태 주의`, `${name} usage attention`),
        startedAt: primaryLabel,
        updates: [{ stage: "monitoring", at: tr("프로필 점검", "Profile check"), message: reasonText }],
      };
    }

    const detail = [
      tr(`계정 ${accountCount}개`, `${accountCount} ${accountCount === 1 ? "account" : "accounts"}`),
      accountCount > 0 ? `${tr("기본", "primary")}: ${primaryLabel}` : null,
      boundAgentsCount > 0 ? tr(`에이전트 ${boundAgentsCount}개`, `${boundAgentsCount} ${boundAgentsCount === 1 ? "agent" : "agents"}`) : null,
    ].filter(Boolean).join(" · ");

    const readinessPct = accountCount === 0 ? 0 : primaryMaxPct !== null ? Math.max(0, 100 - primaryMaxPct) : 100;

    return {
      id: provider.id,
      name,
      mark: providerMark(provider.id),
      detail,
      status,
      latencyMs: 0,
      days: [{ date: dateIso, uptime: readinessPct, status, note: detail }],
      incident,
    };
  });
}

export function buildSettingsProviderKeysState(
  providers: ProviderAuthProvider[],
  tr: Tr,
): { providerIds: ProviderId[]; keys: ProviderKey[] } {
  const providerIds: ProviderId[] = [];
  const keys: ProviderKey[] = [];

  for (const provider of providers) {
    const keyId = toProviderKeyId(provider.id);
    if (!keyId || providerIds.includes(keyId)) continue;
    providerIds.push(keyId);

    const accountCount = (provider.accounts ?? []).length;
    const primaryId = provider.primary_profile_id ?? "default";
    const primaryDesc = primaryId === "default" ? tr("기본 슬롯", "default slot") : tr(`기본: ${primaryId}`, `primary: ${primaryId}`);

    if (accountCount === 0) {
      keys.push({ provider: keyId, status: "unset" });
      continue;
    }

    // Raw secret `value` is intentionally omitted so reveal/copy remain disabled.
    keys.push({
      provider: keyId,
      status: "connected",
      last4: safeProfileSlotBadge(primaryId),
      lastUsedAt: tr(`프로필 ${accountCount}개 · ${primaryDesc}`, `${accountCount} ${accountCount === 1 ? "profile" : "profiles"} · ${primaryDesc}`),
    });
  }

  return providerIds.length === 0 ? { providerIds: ["anthropic", "openai"], keys: [] } : { providerIds, keys };
}

export function SettingsProvidersPanel({ accounts, warningPct, dangerPct, tr }: SettingsProvidersPanelProps) {
  const { providers, loading, error, pendingLogin } = accounts;
  const extras = extraAccountCount(providers);
  const [summaryOpen, setSummaryOpen] = useState(true);
  const summaryBodyId = useId();

  const statusItems = useMemo(
    () => buildSettingsProviderStatusItems(providers, warningPct, dangerPct, tr),
    [providers, warningPct, dangerPct, tr],
  );
  const keyState = useMemo(() => buildSettingsProviderKeysState(providers, tr), [providers, tr]);

  return (
    <div className="space-y-4" data-testid="settings-providers-panel">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-[14rem] flex-1 space-y-1 text-xs leading-5 break-keep text-[var(--fg-muted)]">
          <p className="m-0">
            {tr(
              `추가 계정 ${extras}개가 연결돼 있어요. 추가 계정 로그인을 지원하는 서비스만 보여요.`,
              `${extras} additional ${extras === 1 ? "account is" : "accounts are"} connected. Only services that support extra sign-ins are listed.`,
            )}
          </p>
          {providers.some((provider) => provider.id === "codex") ? (
            <p className="m-0">
              {tr(
                "같은 Codex 계정을 기본 계정과 추가 계정에 함께 로그인하면 서로 로그인이 풀릴 수 있어요. 추가 계정에는 다른 계정을 쓰세요.",
                "Signing the same Codex account into both the default and an extra slot can sign both out. Use a different account for extras.",
              )}
            </p>
          ) : null}
        </div>
        <SettingsAction
          onClick={accounts.reload}
          disabled={loading}
          icon={<RefreshCw className={loading ? "animate-spin motion-reduce:animate-none" : undefined} />}
        >
          {loading ? tr("불러오는 중…", "Loading…") : tr("다시 불러오기", "Reload")}
        </SettingsAction>
      </div>

      {error ? <SettingsNotice role="alert" tone="warn">{error}</SettingsNotice> : null}

      {pendingLogin ? (
        <KitCard
          pad="md"
          style={{ borderColor: "color-mix(in oklch, var(--accent) 55%, var(--line-soft))", gap: 0 }}
          data-testid="settings-providers-login-pending"
        >
          <div className="flex items-center gap-2 text-[13px] font-medium text-[var(--fg)]">
            <Terminal size={14} aria-hidden className="text-[var(--accent)]" />
            {tr(
              `${providerDisplayName(pendingLogin.providerId)} 추가 계정 로그인 중`,
              `Signing in an additional ${providerDisplayName(pendingLogin.providerId)} account`,
            )}
          </div>
          <p className="m-0 mt-1.5 text-xs leading-5 break-keep text-[var(--fg-muted)]">
            {tr(
              "대시보드에서는 로그인 창을 열 수 없어요. 터미널에서 아래 명령으로 접속해 로그인을 마친 뒤 '로그인 완료 확인'을 눌러 주세요.",
              "Sign-in can't run inside the dashboard. Attach with the command below in a terminal, finish signing in, then press “Check sign-in”.",
            )}
          </p>
          <Well className="mt-2 overflow-x-auto rounded-[var(--r-sm)] px-3 py-2 font-mono text-[11px] leading-5">
            <pre className="m-0 font-inherit">{pendingLogin.attach}</pre>
          </Well>
          <SettingsAction className="mt-3 self-start" onClick={() => void accounts.completeLogin()} data-testid="settings-providers-login-complete">
            {tr("로그인 완료 확인", "Check sign-in")}
          </SettingsAction>
        </KitCard>
      ) : null}

      {providers.length > 0 ? (
        <KitCard as="section" data-testid="settings-providers-summary" aria-label={tr("프로바이더 가용성 및 인증 요약", "Provider availability and auth summary")}>
          <button
            type="button"
            aria-expanded={summaryOpen}
            aria-controls={summaryBodyId}
            onClick={() => setSummaryOpen((open) => !open)}
            data-testid="settings-providers-summary-toggle"
            className="flex min-h-11 w-full cursor-pointer items-center justify-between gap-3 px-4 py-2.5 text-left focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[var(--accent)]"
          >
            <span className="min-w-0">
              <span className="block text-sm leading-5 font-semibold text-[var(--fg)]">
                {tr("프로바이더 가용성 및 인증 준비 요약", "Provider availability & auth readiness")}
              </span>
              <Cap className="mt-0.5 block break-keep">
                {tr(
                  "로컬 CLI 프로필 가용 상태와 마스킹된 인증 슬롯 연결 현황(원문 비밀 키 비노출)",
                  "Local CLI profile availability and masked auth slot readiness (raw keys never exposed)",
                )}
              </Cap>
            </span>
            <ChevronDown size={16} aria-hidden className={`shrink-0 text-[var(--fg-muted)] transition-transform motion-reduce:transition-none ${summaryOpen ? "rotate-180" : ""}`} />
          </button>

          {summaryOpen ? (
            <div id={summaryBodyId} className="grid min-w-0 gap-3 border-t border-[var(--line-soft)] p-3 sm:p-4 xl:grid-cols-2">
              <div className="min-w-0" data-testid="settings-provider-status-kit">
                <ProviderStatus
                  providers={statusItems}
                  loading={loading && providers.length === 0}
                  error={error}
                  refreshInterval={null}
                  onRefresh={async () => { accounts.reload(); }}
                  title={tr("프로바이더 가용 상태", "Provider availability")}
                  footnote={tr(
                    "연결된 CLI 프로필과 현재 사용량 여유율 기준 요약입니다(외부 지연시간·30일 이력 미수집).",
                    "Summarized from connected CLI profiles and remaining quota headroom (external latency and 30-day history are not collected).",
                  )}
                />
              </div>

              <div className="min-w-0" data-testid="settings-provider-keys-kit">
                <ProviderKeys
                  providers={keyState.providerIds}
                  keys={keyState.keys}
                  defaultKeys={[]}
                  loading={loading && providers.length === 0}
                  title={tr("인증 슬롯 연결 현황 (읽기 전용)", "Auth slot readiness (read-only)")}
                  description={tr(
                    "원문 API 키는 대시보드에서 수집·표시하지 않으며 마스킹 프리픽스와 로컬 CLI 프로필 연결 상태만 표시합니다.",
                    "Raw API keys are never collected or displayed here; only masked prefixes and local CLI profile readiness are shown.",
                  )}
                  footer={tr(
                    "인증 토큰은 호스트 프로필 경로에만 격리 보관되며 응답 페이로드에 포함되지 않습니다.",
                    "Credentials stay isolated in host profile folders and are excluded from dashboard payloads.",
                  )}
                  testKey={async (req) => {
                    if (req.key) {
                      return {
                        ok: false,
                        error: tr(
                          "대시보드에서는 원문 API 키 입력을 받지 않습니다. 아래 '계정 추가' 버튼으로 터미널에서 로그인해 주세요.",
                          "Raw API key input is disabled in the dashboard. Use “Add account” below to sign in via terminal.",
                        ),
                      };
                    }
                    accounts.reload();
                    return { ok: true };
                  }}
                />
              </div>
            </div>
          ) : null}
        </KitCard>
      ) : null}

      {loading && providers.length === 0 ? (
        <KitCard>
          <CardSkeleton label={tr("AI 계정을 불러오는 중…", "Loading AI accounts…")} />
        </KitCard>
      ) : providers.length === 0 && !error ? (
        <KitCard>
          <CardNote className="border-t-0">
            {tr(
              "표시할 계정이 없어요. 터미널에서 각 AI 도구에 로그인했는지 확인한 뒤 다시 불러와 주세요.",
              "No accounts to show. Check that each AI tool is signed in, then reload.",
            )}
          </CardNote>
        </KitCard>
      ) : (
        <div className="grid gap-3">
          {providers.map((provider) => (
            <ProviderCard
              key={provider.id}
              provider={provider}
              accounts={accounts}
              warningPct={warningPct}
              dangerPct={dangerPct}
              tr={tr}
            />
          ))}
        </div>
      )}
    </div>
  );
}

function ProviderCard({
  provider,
  accounts,
  warningPct,
  dangerPct,
  tr,
}: {
  provider: ProviderAuthProvider;
  accounts: ProviderAccounts;
  warningPct: number;
  dangerPct: number;
  tr: Tr;
}) {
  const name = providerDisplayName(provider.id);
  const starting = accounts.startingProviderId === provider.id;
  const accountCount = (provider.accounts ?? []).length;
  return (
    <KitCard as="section" data-testid={`settings-provider-${provider.id}`} aria-label={name}>
      <div className="flex flex-wrap items-center gap-3 px-4 py-3">
        <span
          aria-hidden
          className="grid size-8 shrink-0 place-items-center rounded-[var(--r-sm)] text-sm font-semibold"
          style={{ background: `var(--${provider.id}-soft, var(--bg-3))`, color: `var(--${provider.id}, var(--fg))` }}
        >
          {name.slice(0, 1).toUpperCase()}
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-1.5">
            <h4 className="m-0 text-sm leading-5 font-medium text-[var(--fg)]">{name}</h4>
            <Chip>{tr(`계정 ${accountCount}개`, `${accountCount} ${accountCount === 1 ? "account" : "accounts"}`)}</Chip>
          </div>
          <Cap className="mt-0.5 block [overflow-wrap:anywhere]">
            {tr("기본 로그인 위치", "Default sign-in folder")}: {provider.default_home}
          </Cap>
        </div>
        <SettingsAction
          onClick={() => void accounts.addAccount(provider.id)}
          disabled={starting}
          icon={<Plus />}
          data-testid={`settings-provider-add-${provider.id}`}
        >
          {starting ? tr("로그인 준비 중…", "Starting…") : tr("계정 추가", "Add account")}
        </SettingsAction>
      </div>
      {(provider.accounts ?? []).map((account) => (
        <AccountRow
          key={`${provider.id}:${account.id}`}
          providerName={name}
          account={account}
          isPrimary={(provider.primary_profile_id ?? "default") === account.id}
          removing={accounts.removingAccountKey === `${provider.id}:${account.id}`}
          onRemove={() => accounts.removeAccount(provider.id, account.id)}
          onSetPrimary={() => void accounts.setPrimary(provider.id, account.id)}
          warningPct={warningPct}
          dangerPct={dangerPct}
          tr={tr}
        />
      ))}
    </KitCard>
  );
}

function AccountRow({
  providerName,
  account,
  isPrimary,
  removing,
  onRemove,
  onSetPrimary,
  warningPct,
  dangerPct,
  tr,
}: {
  providerName: string;
  account: ProviderAuthAccount;
  isPrimary: boolean;
  removing: boolean;
  onRemove: () => Promise<void>;
  onSetPrimary: () => void;
  warningPct: number;
  dangerPct: number;
  tr: Tr;
}) {
  const isDefault = accountIsDefault(account);
  const buckets = account.usage?.buckets ?? [];
  return (
    <div className="border-t border-[var(--line-soft)] px-4 py-3" data-testid={`settings-provider-account-${account.id}`}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0 text-[13px] leading-5 font-medium text-[var(--fg)] [overflow-wrap:anywhere]">
          {isDefault ? tr("기본 로그인", "Default sign-in") : account.id}
        </div>
        <div className="ml-auto flex shrink-0 items-center gap-1">
          <SettingsAction
            variant={isPrimary ? "ghost" : "secondary"}
            onClick={onSetPrimary}
            disabled={isPrimary}
            aria-pressed={isPrimary}
            icon={isPrimary ? <Check /> : undefined}
            title={tr("이 서비스에서 먼저 쓸 계정으로 정해요", "Use this account first for this service")}
          >
            {isPrimary ? tr("기본 계정", "Primary") : tr("기본으로 쓰기", "Make primary")}
          </SettingsAction>
          {isDefault ? null : (
            <ActionMenu
              label={tr(`${account.id} 계정 메뉴`, `${account.id} account menu`)}
              items={[
                {
                  key: "unlink",
                  label: removing ? tr("해제 중…", "Unlinking…") : tr("연결 해제", "Unlink"),
                  danger: true,
                  disabled: removing,
                  onSelect: onRemove,
                  confirm: {
                    title: tr(`${providerName} “${account.id}” 계정 연결을 해제할까요?`, `Unlink ${providerName} “${account.id}”?`),
                    description: tr("저장된 로그인 정보 폴더는 그대로 남아요.", "Its saved sign-in folder is kept."),
                    confirmLabel: tr("연결 해제", "Unlink"),
                    cancelLabel: tr("취소", "Cancel"),
                  },
                },
              ]}
            />
          )}
        </div>
      </div>
      <Cap className="mt-0.5 block font-mono leading-[18px] [overflow-wrap:anywhere]">{account.home}</Cap>
      {(account.bound_agents ?? []).length > 0 ? (
        <Cap className="mt-1 block leading-5 [overflow-wrap:anywhere]">
          {tr("이 계정을 쓰는 에이전트", "Agents using this account")}: {(account.bound_agents ?? []).join(", ")}
        </Cap>
      ) : null}
      {(account.bound_channels ?? []).length > 0 ? (
        <Cap className="mt-1 block leading-5 [overflow-wrap:anywhere]">
          {tr("이 계정을 쓰는 채널", "Channels using this account")}: {(account.bound_channels ?? []).join(", ")}
        </Cap>
      ) : null}
      {account.usage?.unsupported ? (
        <p className="m-0 mt-2 text-xs leading-5 break-keep text-[var(--fg-muted)]">
          {tr(`${providerName} 사용량은 아직 볼 수 없어요.`, `${providerName} usage is not available yet.`)}
        </p>
      ) : buckets.length > 0 ? (
        <div className="mt-2.5 space-y-2.5">
          {account.usage?.stale ? (
            <Cap className="block leading-5 break-keep">
              {tr("사용량 정보가 오래됐어요. 곧 다시 받아요.", "Usage data is out of date and will refresh soon.")}
            </Cap>
          ) : null}
          {buckets.map((bucket, index) => (
            <UsageBar
              key={`${account.id}:${bucket.name ?? bucket.label ?? index}`}
              bucket={bucket}
              warningPct={warningPct}
              dangerPct={dangerPct}
              tr={tr}
            />
          ))}
        </div>
      ) : null}
    </div>
  );
}

function formatReset(reset: number | undefined, tr: Tr): string | null {
  if (!reset || reset <= 0) return null;
  const date = new Date(reset < 1e12 ? reset * 1000 : reset);
  if (!Number.isFinite(date.getTime())) return null;
  const text = date.toLocaleString(tr("ko-KR", "en-US"), { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });
  return tr(`${text}에 초기화`, `Resets ${text}`);
}

function UsageBar({
  bucket,
  warningPct,
  dangerPct,
  tr,
}: {
  bucket: ProviderAuthUsageBucket;
  warningPct: number;
  dangerPct: number;
  tr: Tr;
}) {
  const percent = usageBarPercent(bucket);
  const label = usageBucketLabel(bucket.label ?? bucket.name ?? "", tr) || tr("사용량", "Usage");
  const level = percent !== null && percent >= dangerPct ? "danger" : percent !== null && percent >= warningPct ? "warning" : "normal";
  const tone = level === "danger" ? "err" : level === "warning" ? "warn" : "accent";
  const reset = formatReset(bucket.reset, tr);
  return (
    <div className="min-w-0" data-testid="settings-provider-usage-bar" data-level={level}>
      <div className="mb-1 flex flex-wrap items-baseline justify-between gap-x-2 text-xs leading-4">
        <span className="break-keep text-[var(--fg-dim)]">{label}</span>
        <Num className="text-[var(--fg)]">
          {percent === null ? tr("확인 안 됨", "Unknown") : tr(`${percent}% 사용`, `${percent}% used`)}
          {reset ? <span className="ml-2 font-sans text-[var(--fg-muted)]">{reset}</span> : null}
        </Num>
      </div>
      <MeterBar ratio={(percent ?? 0) / 100} tone={tone} />
    </div>
  );
}
