import { Check, Plus, RefreshCw } from "lucide-react";
import { useMemo, useState } from "react";
import { useProviderCatalog } from "../../api/providers";
import { ActionMenu } from "../common/ActionMenu";
import { Cap, CardSkeleton, MeterBar, type DotTone } from "../common/KitPrimitives";
import { ClaudeAccountList, useClaudeAccounts } from "../stats/StatsAccountLimits";
import { providerDisplayName, usageBucketLabel } from "./SettingsCopy";
import { SettingsAction, SettingsDisclosure, SettingsNotice, SettingsSectionHead } from "./SettingsPrimitives";
import {
  accountIsDefault,
  summarizeProviders,
  usageBarPercent,
  type ProviderAuthAccount,
  type ProviderAuthProvider,
  type ProviderAuthUsageBucket,
  type ProviderHealth,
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

const HEALTH_TONE: Record<ProviderHealth, DotTone> = { operational: "ok", degraded: "warn", outage: "err", unknown: "neutral" };
const HEALTH_LABEL: Record<ProviderHealth, [string, string]> = { operational: ["정상", "Healthy"], degraded: ["주의", "Warning"], outage: ["쓸 수 없음", "Unavailable"], unknown: ["확인 안 됨", "Unknown"] };

export function SettingsProvidersPanel({ accounts, warningPct, dangerPct, tr }: SettingsProvidersPanelProps) {
  const { providers, loading, error, pendingLogin } = accounts;
  const { entries, loading: loadingCatalog } = useProviderCatalog();
  const [open, setOpen] = useState<string | null>(null);
  const cswap = useClaudeAccounts(({ ko, en }) => tr(ko, en), "settings", providers.some((p) => p.id === "claude"));
  const summaries = useMemo(() => summarizeProviders(providers, warningPct, dangerPct, tr), [providers, warningPct, dangerPct, tr]);

  return (
    <section className="min-w-0" data-testid="settings-providers-panel" aria-label={tr("AI 계정", "AI accounts")}>
      <SettingsSectionHead
        title={tr("AI 계정", "AI accounts")}
        description={tr("추가 로그인을 지원하는 서비스만 보여요.", "Only services that support extra sign-ins are listed.")}
        actions={
          <SettingsAction variant="ghost" onClick={() => { accounts.reload(); cswap.refresh(); }} disabled={loading} icon={<RefreshCw />} aria-label={tr("AI 계정 다시 불러오기", "Reload AI accounts")} />
        }
      />

      {error ? <SettingsNotice role="alert" tone="err" className="mt-3">{error}</SettingsNotice> : null}

      {pendingLogin ? (
        <div className="flex min-w-0 flex-col items-start gap-2 border-b border-[var(--line-soft)] py-4" data-testid="settings-providers-login-pending">
          <p className="m-0 text-[13.5px] leading-5 font-medium text-[var(--fg)]">
            {tr(`${providerDisplayName(pendingLogin.providerId)} 추가 계정에 로그인하는 중`, `Signing in an additional ${providerDisplayName(pendingLogin.providerId)} account`)}
          </p>
          <Cap className="break-keep">{tr("터미널에서 아래 명령으로 접속해 로그인을 마친 뒤 확인을 눌러 주세요.", "Attach with this command in a terminal, finish signing in, then check.")}</Cap>
          <pre className="m-0 w-full overflow-x-auto rounded-[var(--r-sm)] border border-[var(--line-soft)] px-3 py-2 font-mono text-xs leading-5">{pendingLogin.attach}</pre>
          <SettingsAction onClick={() => void accounts.completeLogin()} data-testid="settings-providers-login-complete">
            {tr("로그인 확인", "Check sign-in")}
          </SettingsAction>
        </div>
      ) : null}

      {loading && providers.length === 0 ? <CardSkeleton label={tr("AI 계정을 불러오는 중…", "Loading AI accounts…")} /> : null}
      {!loading && providers.length === 0 && !error ? (
        <SettingsNotice className="mt-3">
          {tr("보여 줄 계정이 없어요. 터미널에서 AI 도구에 로그인한 뒤 다시 불러와 주세요.", "No accounts to show. Sign in to an AI tool in a terminal, then reload.")}
        </SettingsNotice>
      ) : null}

      {providers.map((provider, index) => {
        const summary = summaries[index];
        const slots = provider.id === "claude" && cswap.status !== "notInstalled" && cswap.rows.length ? cswap : undefined;
        const count = slots?.rows.length;
        const active = slots?.rows.find((row) => row.account.active);
        return (
          <SettingsDisclosure
            key={provider.id}
            testId={`settings-provider-${provider.id}`}
            tone={HEALTH_TONE[summary.status]}
            name={summary.name}
            meta={`${tr(...HEALTH_LABEL[summary.status])} · ${count ? tr(`cswap 계정 ${count}개`, `${count} cswap ${count === 1 ? "account" : "accounts"}`) : summary.meta}`}
            value={active ? tr(`${active.name} 사용 중`, `${active.name} in use`) : summary.value}
            open={open === provider.id}
            onToggle={() => setOpen((current) => (current === provider.id ? null : provider.id))}
          >
            <ProviderDetail slots={slots} provider={provider} name={summary.name} reason={summary.reason} accounts={accounts} warningPct={warningPct} dangerPct={dangerPct} tr={tr} />
          </SettingsDisclosure>
        );
      })}
      <ProviderFeatures entries={entries} pending={loadingCatalog} accounts={providers} tr={tr} />
    </section>
  );
}

function ProviderFeatures({ entries, pending, accounts, tr }: {
  entries: ReturnType<typeof useProviderCatalog>["entries"];
  pending: boolean;
  accounts: ProviderAuthProvider[];
  tr: Tr;
}) {
  const catalog = new Map(entries.map((entry) => [entry.id, entry]));
  const ids = new Set([...catalog.keys(), ...accounts.map((provider) => provider.id)]);
  if (!ids.size && !pending) return null;
  const status = (supported?: boolean, reason?: string) => {
    if (supported === true) return tr("지원", "Supported");
    if (supported !== false) return tr("확인 불가", "Unknown");
    return [tr("미지원", "Unsupported"), reason].filter(Boolean).join(" · ");
  };
  return (
    <section className="mt-6 border-t border-[var(--line-soft)] pt-4">
      <h3 className="m-0 text-sm font-semibold">{tr("대화 기능", "Conversation features")}</h3>
      {pending ? <Cap>{tr("지원 기능을 확인하는 중…", "Checking features…")}</Cap> : (
        <dl className="m-0 divide-y divide-[var(--line-soft)]">
          {[...ids].map((id) => {
            const entry = catalog.get(id);
            return (
              <div key={id} className="grid gap-1 py-3 text-[13px] leading-5 break-words sm:grid-cols-[1fr_2fr_2fr] sm:gap-4">
                <dt className="font-medium">{entry?.display_name || providerDisplayName(id)}</dt>
                <dd className="m-0">{tr("대화 재개", "Resume")} · {status(entry?.supports_resume, entry?.resume_unavailable_reason)}</dd>
                <dd className="m-0">{tr("파일 첨부", "Attachments")} · {status(entry?.supports_attachments, entry?.attachments_unavailable_reason)}</dd>
              </div>
            );
          })}
        </dl>
      )}
    </section>
  );
}

function ProviderDetail({ slots, provider, name, reason, accounts, warningPct, dangerPct, tr }: {
  slots?: ReturnType<typeof useClaudeAccounts>;
  provider: ProviderAuthProvider; name: string; reason?: string; accounts: ProviderAccounts; warningPct: number; dangerPct: number; tr: Tr;
}) {
  const starting = accounts.startingProviderId === provider.id;
  const profiles = provider.accounts ?? [];
  const primary = profiles.find(accountIsDefault);
  const row = (account: ProviderAuthAccount) => (
    <AccountRow
      key={account.id}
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
  );
  return (
    <div className="flex min-w-0 flex-col items-start gap-4">
      {reason ? <p className="m-0 text-[13px] leading-5 break-keep text-[var(--fg-dim)]">{reason}</p> : null}
      {primary && row(primary)}
      {slots && <div className="w-full"><ClaudeAccountList source={slots} allowSwitch onSwitched={accounts.reload} /></div>}
      {provider.id === "claude" && <h4 className="m-0 text-[13px] font-semibold">{tr("에이전트·채널별 추가 로그인", "Extra sign-ins for agents and channels")}</h4>}
      {profiles.filter((account) => !accountIsDefault(account)).map(row)}
      <div className="flex w-full flex-wrap items-center gap-x-3 gap-y-1.5">
        <SettingsAction onClick={() => void accounts.addAccount(provider.id)} disabled={starting} icon={<Plus />} data-testid={`settings-provider-add-${provider.id}`}>
          {starting ? tr("로그인 준비 중…", "Starting…") : tr("계정 추가", "Add account")}
        </SettingsAction>
        {provider.id === "claude" && (
          <Cap className="min-w-[14rem] flex-1 break-keep">{tr("~/.adk/profiles/claude/ 아래에 저장해 특정 에이전트나 채널에 지정할 수 있어요.", "Saved under ~/.adk/profiles/claude/ for assignment to a specific agent or channel.")}</Cap>
        )}
        {provider.id === "codex" ? (
          <Cap className="min-w-[14rem] flex-1 break-keep">{tr("기본 로그인과 다른 계정을 쓰세요. 같은 계정이면 서로 로그인이 풀릴 수 있어요.", "Use a different account from the default sign-in; the same one can sign both out.")}</Cap>
        ) : null}
      </div>
    </div>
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
  const agents = account.bound_agents ?? [];
  const channels = account.bound_channels ?? [];
  return (
    <div className="w-full min-w-0" data-testid={`settings-provider-account-${account.id}`}>
      <div className="flex min-h-8 flex-wrap items-center gap-x-3 gap-y-1">
        <span className="min-w-0 flex-1 text-[13px] leading-5 font-medium text-[var(--fg)] [overflow-wrap:anywhere]">
          {isDefault ? tr("기본 로그인", "Default sign-in") : account.id}
        </span>
        {isPrimary ? (
          <span className="inline-flex items-center gap-1 text-xs text-[var(--fg-dim)]"><Check size={13} aria-hidden />{tr("먼저 쓰는 계정", "Used first")}</span>
        ) : (
          <SettingsAction variant="ghost" onClick={onSetPrimary}>{tr("먼저 쓰기", "Use first")}</SettingsAction>
        )}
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
      <Cap className="block leading-[18px] [overflow-wrap:anywhere]"><span className="font-mono">{account.home}</span></Cap>
      {agents.length > 0 ? <Cap className="block leading-[18px] [overflow-wrap:anywhere]">{tr("에이전트", "Agents")}: {agents.join(", ")}</Cap> : null}
      {channels.length > 0 ? <Cap className="block leading-[18px] [overflow-wrap:anywhere]">{tr("채널", "Channels")}: {channels.join(", ")}</Cap> : null}
      {account.usage?.stale ? (
        <Cap role="status" className="mt-1 block text-[var(--warn-fg)]!">{tr("사용량 정보가 오래됐어요. 곧 다시 받아요.", "Usage data is out of date and will refresh soon.")}</Cap>
      ) : null}
      {buckets.length > 0 && !account.usage?.unsupported ? (
        <div className="mt-2.5 flex flex-col gap-2.5">
          {buckets.map((bucket, index) => (
            <UsageBar key={bucket.name ?? index} bucket={bucket} warningPct={warningPct} dangerPct={dangerPct} tr={tr} />
          ))}
        </div>
      ) : isPrimary ? null : (
        <Cap className="mt-1 block">{tr("사용량을 볼 수 없어요.", "Usage is not available.")}</Cap>
      )}
    </div>
  );
}

function formatReset(reset: number | null | undefined, tr: Tr): string | null {
  if (!reset || reset <= 0) return null;
  const date = new Date(reset < 1e12 ? reset * 1000 : reset);
  if (!Number.isFinite(date.getTime())) return null;
  const text = date.toLocaleString(tr("ko-KR", "en-US"), { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });
  return tr(`${text}에 초기화`, `Resets ${text}`);
}

function UsageBar({ bucket, warningPct, dangerPct, tr }: { bucket: ProviderAuthUsageBucket; warningPct: number; dangerPct: number; tr: Tr }) {
  const percent = usageBarPercent(bucket);
  const label = usageBucketLabel(bucket.name ?? "", tr) || tr("사용량", "Usage");
  const level = percent !== null && percent >= dangerPct ? "danger" : percent !== null && percent >= warningPct ? "warning" : "normal";
  const tone = level === "danger" ? "err" : level === "warning" ? "warn" : "muted";
  const reset = formatReset(bucket.reset, tr);
  const status = level === "danger" ? tr("한도 임박", "Near limit") : level === "warning" ? tr("주의", "Warning") : tr("정상", "Normal");
  return (
    <div className="min-w-0" data-testid="settings-provider-usage-bar" data-level={level}>
      <div className="mb-1 flex flex-wrap items-baseline justify-between gap-x-3 text-xs leading-4 tabular-nums">
        <span className="break-keep text-[var(--fg-dim)]">{label}</span>
        <span className="text-[var(--fg)]">
          {reset ? <span className="mr-2 text-[var(--fg-muted)]">{reset}</span> : null}
          {percent === null ? tr("확인 안 됨", "Unknown") : `${percent}% · ${status}`}
        </span>
      </div>
      {percent === null ? <MeterBar ratio={0} tone={tone} /> : (
        <div role="meter" aria-label={label} aria-valuemin={0} aria-valuemax={100} aria-valuenow={percent} aria-valuetext={`${percent}% · ${status}`}>
          <MeterBar ratio={percent / 100} tone={tone} />
        </div>
      )}
    </div>
  );
}
