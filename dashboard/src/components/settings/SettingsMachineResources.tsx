import type { ReactNode } from "react";
import type { MachineResources } from "../../api/machineResources";
import { Cap } from "../common/KitPrimitives";
import { MachineSparkline, readings, recentResources, type TrendKind } from "./MachineSparkline";
import type { SettingsTr } from "./SettingsPanelTypes";
import { DetailSection } from "./SettingsPrimitives";

const BYTES_PER_KIB = 1024;
const BYTE_UNITS = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
const CLOCK_SKEW_TOLERANCE_MS = 5_000;
const HIGH_PERCENT = 90;

export function resourceBytes(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value) || value < 0) return "—";
  let unit = 0;
  while (value >= BYTES_PER_KIB && unit < BYTE_UNITS.length - 1) { value /= BYTES_PER_KIB; unit++; }
  return `${value.toLocaleString(undefined, { maximumFractionDigits: unit ? 1 : 0 })} ${BYTE_UNITS[unit]}`;
}

function percentage(used: number | null | undefined, total: number | null | undefined): number | null {
  return used != null && total != null && total > 0 ? Math.min(100, used / total * 100) : null;
}

function Meter({ value, label, tr }: { value: number | null; label: string; tr: SettingsTr }) {
  const high = value != null && value >= HIGH_PERCENT;
  return (
    <div
      className={high ? "font-medium text-[var(--warn)]" : "text-[var(--fg)]"}
      role={value == null ? undefined : "meter"}
      aria-label={label}
      aria-valuemin={value == null ? undefined : 0}
      aria-valuemax={value == null ? undefined : 100}
      aria-valuenow={value ?? undefined}
      aria-valuetext={value == null ? undefined : `${value.toFixed(1)}%${high ? tr(" (높음)", " (high)") : ""}`}
      data-level={high ? "high" : "normal"}
    >
      <span className="sr-only">{label}: </span>
      {value == null ? tr("미확인", "Unknown") : `${value.toFixed(1)}%`}
      {high ? <span className="ml-1.5 text-xs">{tr("높음", "High")}</span> : null}
    </div>
  );
}

export function meaningfulAvailableBytes(memory: MachineResources["memory"] | null | undefined): number | null {
  const available = memory?.available_bytes;
  if (available == null || memory?.total_bytes == null || memory.used_bytes == null || memory.total_bytes <= 0) return null;
  const free = memory.total_bytes - memory.used_bytes;
  return Math.abs(available - free) > memory.total_bytes * 0.01 ? available : null;
}

function Resource({ kind, title, detail, trend, children }: {
  kind: TrendKind; title: string; detail: ReactNode; trend: ReactNode; children?: ReactNode;
}) {
  return (
    <div className="grid min-w-0 grid-cols-[minmax(0,1fr)_64px_6rem] items-center gap-x-4 border-b border-[var(--line-soft)] py-2 last:border-b-0 @min-[30rem]:grid-cols-[minmax(0,1fr)_128px_6.5rem]" data-hardware-kind={kind}>
      <div className="min-w-0 text-[13px] leading-5">
        <span className="font-medium text-[var(--fg)]">{title}</span>
        <Cap className="block [overflow-wrap:anywhere]">{detail}</Cap>
      </div>
      {trend}
      <div className="text-right text-[13px] leading-5 tabular-nums">{children}</div>
    </div>
  );
}

export function SettingsMachineResources({ resources, history = [], historyFailed = false, stale, now, tr }: {
  resources: MachineResources | null | undefined; history?: MachineResources[]; historyFailed?: boolean; stale: boolean; now: number; tr: SettingsTr;
}) {
  const title = tr("하드웨어", "Hardware");
  if (!resources) {
    return <DetailSection title={title}><Cap>{tr("하드웨어 정보를 기다리고 있어요.", "Waiting for hardware information.")}</Cap></DetailSection>;
  }
  const current = !stale && resources.observed_at_ms <= now + CLOCK_SKEW_TOLERANCE_MS && resources.expires_at_ms > now;
  const { cpu, memory, disks, gpus, network } = resources;
  const samples = recentResources(history, resources, now);
  const trend = (
    kind: TrendKind,
    label: string,
    select: (sample: MachineResources) => number | null | undefined,
    secondary?: (sample: MachineResources) => number | null | undefined,
  ) => (
    <MachineSparkline
      values={readings(samples, select)}
      secondary={secondary && readings(samples, secondary)}
      kind={kind}
      label={label}
      stale={!current}
      now={now}
      tr={tr}
    />
  );
  const available = current ? meaningfulAvailableBytes(memory) : null;
  return (
    <DetailSection
      title={title}
      aside={
        <Cap>
          {current ? tr("최근 15분", "Last 15 minutes") : tr("측정값이 오래됐어요", "Sample expired")} · {new Date(resources.observed_at_ms).toLocaleTimeString(tr("ko-KR", "en-US"))}
        </Cap>
      }
    >
      <Resource
        kind="cpu"
        title="CPU"
        detail={[cpu.model || tr("모델 미확인", "Model unknown"), cpu.physical_cores == null ? null : tr(`${cpu.physical_cores}코어`, `${cpu.physical_cores} cores`), tr(`${cpu.logical_cores} 스레드`, `${cpu.logical_cores} logical processors`)].filter(Boolean).join(" · ")}
        trend={trend("cpu", "CPU", (sample) => sample.cpu.usage_percent)}
      >
        <Meter value={current ? cpu.usage_percent : null} label={tr("CPU 사용률", "CPU utilization")} tr={tr} />
      </Resource>
      <Resource
        kind="memory"
        title={tr("메모리", "Memory")}
        detail={
          <>
            {resourceBytes(current ? memory?.used_bytes : null)} / {resourceBytes(memory?.total_bytes)}
            {available != null ? tr(` · 바로 쓸 수 있음 ${resourceBytes(available)}`, ` · Available ${resourceBytes(available)}`) : null}
          </>
        }
        trend={trend("memory", tr("메모리", "Memory"), (sample) => percentage(sample.memory?.used_bytes, sample.memory?.total_bytes))}
      >
        <Meter value={current ? percentage(memory?.used_bytes, memory?.total_bytes) : null} label={tr("메모리 사용률", "Memory utilization")} tr={tr} />
      </Resource>
      {gpus.map((gpu, index) => {
        const ordinal = gpus.slice(0, index).filter((item) => item.name === gpu.name).length;
        return (
          <Resource
            key={`${gpu.name}-${ordinal}`}
            kind="gpu"
            title={gpus.length > 1 ? `GPU ${index}` : "GPU"}
            detail={
              <>
                {gpu.name} · {gpu.shared_memory ? tr("공유 메모리 사용", "Shared memory used") : "VRAM"} {resourceBytes(current ? gpu.memory_used_bytes : null)}
                {gpu.shared_memory ? null : ` / ${resourceBytes(gpu.memory_total_bytes)}`}
              </>
            }
            trend={trend("gpu", gpu.name, (sample) => sample.gpus.filter((item) => item.name === gpu.name)[ordinal]?.usage_percent)}
          >
            <Meter value={current ? gpu.usage_percent : null} label={tr("GPU 사용률", "GPU utilization")} tr={tr} />
          </Resource>
        );
      })}
      {disks.map((disk) => (
        <Resource
          key={disk.mount_point}
          kind="disk"
          title={`${tr("디스크", "Disk")} ${disk.mount_point}`}
          detail={
            <>
              {resourceBytes(current ? disk.used_bytes : null)} / {resourceBytes(disk.total_bytes)} · {disk.kind === "disk" ? disk.name : disk.kind}
            </>
          }
          trend={trend("disk", disk.mount_point, (sample) => {
            const prior = sample.disks.find((item) => item.mount_point === disk.mount_point);
            return percentage(prior?.used_bytes, prior?.total_bytes);
          })}
        >
          <Meter value={current ? percentage(disk.used_bytes, disk.total_bytes) : null} label={tr("디스크 공간 사용률", "Disk space utilization")} tr={tr} />
        </Resource>
      ))}
      <Resource
        kind="network"
        title={network?.wired ? tr("이더넷", "Ethernet") : tr("네트워크", "Network")}
        detail={network ? network.interface : tr("활성 네트워크를 확인하고 있어요.", "Waiting for active network data.")}
        trend={trend(
          "network",
          network?.interface ?? tr("네트워크", "Network"),
          (sample) => (sample.network?.interface === network?.interface ? sample.network?.received_bytes_per_sec : null),
          (sample) => (sample.network?.interface === network?.interface ? sample.network?.transmitted_bytes_per_sec : null),
        )}
      >
        {network ? (
          <span className="block text-xs leading-[18px] text-[var(--fg-dim)]">
            <span className="block">{tr("받기", "Receive")} {resourceBytes(current ? network.received_bytes_per_sec : null)}/s</span>
            <span className="block">{tr("보내기", "Send")} {resourceBytes(current ? network.transmitted_bytes_per_sec : null)}/s</span>
          </span>
        ) : null}
      </Resource>
      {gpus.length === 0 || disks.length === 0 ? (
        <Cap className="block pt-2">
          {[disks.length === 0 ? tr("디스크 정보 미확인", "Disk information unavailable") : null, gpus.length === 0 ? tr("GPU 정보 미확인", "GPU information unavailable") : null].filter(Boolean).join(" · ")}
        </Cap>
      ) : null}
      {historyFailed ? <Cap className="block pt-2">{tr("지난 기록을 불러오지 못했어요. 다음에 다시 시도해요.", "Saved history is unavailable. It will be retried on the next refresh.")}</Cap> : null}
    </DetailSection>
  );
}
