import { FolderKanban, RefreshCw } from "lucide-react";
import { Link } from "react-router";
import { formatRelativeTime } from "../../app/shellFormatting";
import type { Campaign } from "../../api/campaigns";
import { IconButton } from "../../kit/free/icon-button-clean";
import { BUCKET_LABELS, type CampaignBucket, type CampaignEntry } from "../campaigns/campaignOverviewModel";
import type { Tr } from "../campaigns/campaignPresentation";
import { campaignLocationQuery } from "../campaigns/relationsEditorModel";
import { Cap, KitCard, MeterBar, ROW_HOVER_CLASS, StatusDot, cn } from "../common/KitPrimitives";
import { NotConnected } from "../common/NotConnected";
import { progressOf } from "./progress";

const BUCKETS: CampaignBucket[] = ["running", "ready", "done"];

export default function ProjectList({ entries, campaigns, workspaceName, loading, onRefresh, isKo, tr }: {
  entries: CampaignEntry[]; campaigns: Campaign[]; workspaceName: string; loading: boolean; onRefresh: () => void; isKo: boolean; tr: Tr;
}) {
  const updated = new Map(campaigns.map((campaign) => [campaign.id, campaign.updated_at]));
  return (
    <div data-testid="project-list" className="grid min-w-0 gap-5">
      {!entries.length && !loading ? (
        <NotConnected icon={FolderKanban} title={tr(`${workspaceName}에는 아직 프로젝트가 없어요`, `No projects in ${workspaceName} yet`)}>
          {tr("프로젝트는 엄브렐라 이슈 하나와 그 아래 이슈들로 이루어져요.", "A project is one umbrella issue and the issues under it.")}
        </NotConnected>
      ) : null}
      {BUCKETS.map((bucket, index) => {
        const rows = entries.filter((entry) => entry.bucket === bucket);
        if (!rows.length) return null;
        const first = BUCKETS.slice(0, index).every((other) => !entries.some((entry) => entry.bucket === other));
        return (
          <section key={bucket} aria-label={tr(...BUCKET_LABELS[bucket])} className="grid min-w-0 gap-1.5">
            <div className="flex h-8 items-center justify-between">
              <h2 className="m-0 px-1 text-[13px] leading-5 font-semibold">{tr(...BUCKET_LABELS[bucket])} <span className="font-medium text-[var(--fg-muted)] tabular-nums">{rows.length}</span></h2>
              {first ? <IconButton variant="ghost" size="sm" icon={<RefreshCw />} label={tr("새로고침", "Refresh")} disabled={loading} onClick={onRefresh} /> : null}
            </div>
            <KitCard>
              {rows.map((entry) => {
                const progress = progressOf(entry);
                const at = Date.parse(updated.get(entry.id) ?? "");
                return (
                  <Link
                    key={entry.key}
                    data-campaign-key={entry.key}
                    to={`/projects${campaignLocationQuery({ mode: "legacy", campaign: entry.id, node: null })}`}
                    className={cn("flex min-h-12 min-w-0 items-center gap-x-4 gap-y-1 border-t border-[var(--line-soft)] px-3 py-2.5 first:border-t-0 max-[899px]:flex-wrap sm:px-4", ROW_HOVER_CLASS)}
                  >
                    <StatusDot tone={entry.attention ? "warn" : bucket === "running" ? "info" : entry.status === "completed" ? "ok" : "neutral"} />
                    <span className="grid min-w-0 flex-1">
                      <span className="truncate text-[13.5px] leading-5 font-medium text-[var(--fg)]">{entry.title}</span>
                      <Cap className="truncate">{[entry.statusLabel, entry.attention].filter(Boolean).join(" · ")}</Cap>
                    </span>
                    <span className="flex shrink-0 items-center gap-3 max-[899px]:w-full max-[899px]:pl-6">
                      <MeterBar ratio={progress.ratio} tone="ok" className="w-28 max-[899px]:w-auto max-[899px]:flex-1" />
                      <span className="w-9 text-right text-xs text-[var(--fg-dim)] tabular-nums">{progress.percent}%</span>
                      <Cap className="w-24 truncate text-right tabular-nums">{Number.isNaN(at) ? "" : formatRelativeTime(at, isKo)}</Cap>
                    </span>
                  </Link>
                );
              })}
            </KitCard>
          </section>
        );
      })}
    </div>
  );
}
