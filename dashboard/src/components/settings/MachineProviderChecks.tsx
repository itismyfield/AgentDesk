import { useEffect, useRef, useState } from "react";
import { probeClusterNode, type ClusterNode } from "../../api/clusterNodes";
import { ApiRequestError } from "../../api/httpClient";
import { Cap, StatusDot, toneText } from "../common/KitPrimitives";
import { providerDisplayName } from "./SettingsCopy";
import { machineOnline, machineProviderRows, newerObservation } from "./SettingsMachineModel";
import type { SettingsTr } from "./SettingsPanelTypes";
import { DetailSection, SettingsAction } from "./SettingsPrimitives";

const PROBE_TIMEOUT_MS = 13_000;

const PROBE_ERRORS: Record<string, [string, string]> = {
  node_offline: ["컴퓨터가 꺼져 있어요. 켠 뒤 다시 검사해 주세요.", "Node offline. Reconnect the device and retry."],
  node_unregistered: ["등록되지 않은 컴퓨터예요. 목록을 새로 고쳐 주세요.", "Device not registered. Refresh the list."],
  untrusted_target: ["작업을 보낼 주소와 네트워크 설정을 확인해 주세요.", "Check the trusted forwarding address and network settings."],
  auth_failed: ["컴퓨터 사이 인증에 실패했어요. 연결 설정을 확인해 주세요.", "Node authentication failed. Check the connection settings."],
  unsupported: ["컴퓨터의 서버를 업데이트한 뒤 다시 검사해 주세요.", "Update the device server to enable rechecks."],
  timeout: ["검사 시간이 초과됐어요. 연결을 확인하고 다시 시도해 주세요.", "Recheck timed out. Check connectivity and retry."],
  identity_mismatch: ["컴퓨터가 바뀌었어요. 목록을 새로 고친 뒤 다시 검사해 주세요.", "Device identity changed. Refresh the list and retry."],
  evidence_stale: ["새 검사 결과가 없어요. 잠시 뒤 다시 검사해 주세요.", "No new evidence. Retry shortly."],
  invalid_response: ["검사 결과를 읽지 못했어요. 서버 버전을 확인해 주세요.", "Invalid check result. Check the device server version."],
  invalid_request: ["요청이 잘못됐어요. 목록을 새로 고쳐 주세요.", "Invalid request. Refresh the device list."],
  unavailable: ["검사하지 못했어요. 연결을 확인하고 다시 시도해 주세요.", "Recheck failed. Check the connection and retry."],
};

export function MachineProviderChecks({ node, now, stale, leaseTtlSeconds, tr }: {
  node: ClusterNode; now: number; stale: boolean; leaseTtlSeconds?: number | null; tr: SettingsTr;
}) {
  const [last, setLast] = useState(node.provider_readiness);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const active = useRef<AbortController | null>(null);
  const observation = newerObservation(last, node.provider_readiness);
  const probe = node.capabilities.execution_readiness;
  const rows = machineProviderRows({ node, observation, stale, now, leaseTtlSeconds, tr });
  const checkedAt = Math.max(observation?.observed_at_ms ?? 0, probe?.observed_at_ms ?? 0);
  const expired = stale || !machineOnline(node, now, leaseTtlSeconds) || Math.max(observation?.expires_at_ms ?? 0, probe?.expires_at_ms ?? 0) <= now;

  useEffect(() => { setLast((previous) => newerObservation(previous, node.provider_readiness)); }, [node.provider_readiness]);
  useEffect(() => () => { active.current?.abort(); }, []);

  async function recheck() {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    setPending(true);
    setError(null);
    const deadline = setTimeout(() => {
      if (controller.signal.aborted) return;
      controller.abort();
      active.current = null;
      setError("timeout");
      setPending(false);
    }, PROBE_TIMEOUT_MS);
    controller.signal.addEventListener("abort", () => clearTimeout(deadline), { once: true });
    try {
      const result = await probeClusterNode(node, controller.signal);
      if (!controller.signal.aborted) setLast((previous) => newerObservation(previous, result));
    } catch (failure) {
      if (!controller.signal.aborted) {
        setError(failure instanceof ApiRequestError ? failure.serverCode ?? "unavailable" : "unavailable");
      }
    } finally {
      clearTimeout(deadline);
      if (!controller.signal.aborted) {
        active.current = null;
        setPending(false);
      }
    }
  }

  return (
    <DetailSection
      title={tr("AI 서비스", "Providers")}
      aside={
        <span className="flex flex-wrap items-center gap-3">
          {checkedAt > 0 ? (
            <Cap>{tr("마지막 검사", "Last check")} {new Date(checkedAt).toLocaleTimeString(tr("ko-KR", "en-US"))}{expired ? tr(" · 오래됨", " · Expired") : ""}</Cap>
          ) : null}
          <SettingsAction onClick={() => void recheck()} disabled={pending || stale} aria-busy={pending}>
            {pending ? tr("검사 중…", "Checking…") : tr("다시 검사", "Recheck")}
          </SettingsAction>
        </span>
      }
    >
      {error ? (
        <p role="alert" className="m-0 py-1 text-[13px] leading-5 text-[var(--err)]">{tr(...(Object.hasOwn(PROBE_ERRORS, error) ? PROBE_ERRORS[error] : PROBE_ERRORS.unavailable))}</p>
      ) : null}
      <ul aria-live="polite" className="m-0 list-none p-0">
        {rows.map((row) => (
          <li key={row.id} className="flex min-w-0 items-start gap-2.5 border-b border-[var(--line-soft)] py-2 text-[13px] leading-5 last:border-b-0">
            <StatusDot tone={row.tone} className="mt-[7px]" />
            <span className="min-w-0 flex-1">
              <span className="font-medium text-[var(--fg)]">{providerDisplayName(row.id)}</span>
              <Cap className="ml-2">{row.cli}</Cap>
              {row.reasons.length > 0 ? <Cap className="block break-keep">{row.reasons.join(" · ")}</Cap> : null}
            </span>
            <span className="shrink-0 text-[var(--fg-dim)]" style={{ color: toneText(row.tone) }}>{row.readiness}</span>
          </li>
        ))}
      </ul>
      {rows.length === 0 ? (
        <Cap className="block py-1">
          {probe?.providers
            ? tr("설치된 AI 서비스 CLI가 없어요.", "No installed provider CLIs were detected.")
            : tr("CLI 정보를 기다리고 있어요.", "Waiting for CLI installation information.")}
        </Cap>
      ) : null}
      <Cap className="mt-1 block break-keep">{tr("CLI와 로그인 정보가 있는지만 봐요. 원격 로그인과 남은 한도는 확인하지 않아요.", "Checks the local CLI and credentials only, not remote sign-in or limits.")}</Cap>
    </DetailSection>
  );
}
