import { useCallback, useEffect, useState } from "react";
import { z } from "zod";

import type { OnboardingMemoryResponse } from "../../api/generated/dashboardResponses";
import { request } from "../../api/httpClient";
import { CopyWell } from "../agent-manager/CardDetailParts";
import { Cap, type DotTone } from "../common/KitPrimitives";
import { SettingsNotice } from "../settings/SettingsPrimitives";
import { postOptions } from "./OnboardingWizardActions";
import { STATUS_LIST, StatusRow, WizardSection } from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

const doctorReport = z.object({
  artifact: z.object({
    checks: z.array(z.object({
      id: z.string(),
      name: z.string(),
      status: z.enum(["pass", "warn", "fail"]),
      detail: z.string(),
      guidance: z.string().nullish(),
      next_steps: z.array(z.string()).default([]),
      evidence: z.unknown(),
    })),
  }).nullable(),
});
type Check = NonNullable<z.infer<typeof doctorReport>["artifact"]>["checks"][number];
type Health = "ok" | "part" | "broken" | "off";

const HEALTH: Record<Health, [DotTone, string, string]> = {
  ok: ["ok", "정상", "OK"],
  part: ["warn", "일부", "Partial"],
  broken: ["err", "고장", "Broken"],
  off: ["neutral", "꺼짐", "Off"],
};

export function checkHealth({ status, detail, evidence }: Pick<Check, "status" | "detail" | "evidence">): Health {
  if (status !== "pass") return status === "warn" ? "part" : "broken";
  const state = (evidence as { state?: string } | null | undefined)?.state;
  return state === "skipped" || state === "missing_config" || /^(not installed|not configured|(\w+ )?disabled)/.test(detail) ? "off" : "ok";
}

export function SetupFollowUp({ channel, inputStyle, button, tr }: { channel?: string; inputStyle: string; button: string; tr: Tr }) {
  const [checks, setChecks] = useState<Check[] | null>(null);
  const [memory, setMemory] = useState<OnboardingMemoryResponse | null>(null);
  const [saved, setSaved] = useState("");
  const [url, setUrl] = useState("");
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setBusy(true);
    const [report, status] = await Promise.allSettled([
      request("/api/doctor/startup/latest", { suppressErrorToast: true }, doctorReport),
      request("/api/onboarding/memory", { suppressErrorToast: true }, "OnboardingMemoryResponse"),
    ]);
    setChecks(report.status === "fulfilled" ? report.value.artifact?.checks ?? [] : []);
    if (status.status === "fulfilled") setMemory(status.value);
    setBusy(false);
  }, []);
  useEffect(() => void load(), [load]);

  const choose = async (choice: "connect" | "agent" | "skip") => {
    setBusy(true);
    try {
      const reply = await request("/api/onboarding/memory", postOptions(choice === "connect" ? { choice, url, key } : { choice }), "OnboardingMemoryResponse");
      setMemory(reply);
      if (!reply.error) {
        setSaved(choice);
        setKey("");
      }
    } catch (reason) {
      setMemory({ connected: false, error: String(reason), first_message: null });
    }
    setBusy(false);
  };

  const memoryHealth = memory?.connected ? "ok" : memory?.error ? "broken" : "off";
  const rows = (checks ?? []).map((check) => ({
    id: check.id, name: check.name, health: checkHealth(check), lines: [check.detail, ...(check.status === "pass" ? [] : [check.guidance ?? "", ...check.next_steps])].filter(Boolean),
  }));
  if (memory) rows.push({ id: "anchormind", name: "AnchorMind", health: memoryHealth, lines: [memory.error ?? ""].filter(Boolean) });

  return (
    <>
      {memory ? (
        <WizardSection title={tr("기억 저장소 (AnchorMind)", "Memory (AnchorMind)")}>
          {memory.connected ? <Cap role="status">{tr("연결돼 있어요.", "Connected.")}</Cap> : (
            <>
              <input aria-label={tr("서버 주소", "Server address")} placeholder="https://" value={url} onChange={(event) => setUrl(event.target.value)} className={inputStyle} />
              <input aria-label={tr("접속 키", "Access key")} type="password" autoComplete="off" placeholder={tr("접속 키", "Access key")} value={key} onChange={(event) => setKey(event.target.value)} className={inputStyle} />
              <div className="flex flex-wrap gap-2">
                <button type="button" disabled={busy || !url.trim() || !key.trim()} onClick={() => void choose("connect")} className={button}>{tr("이 서버에 연결", "Connect")}</button>
                <button type="button" disabled={busy} onClick={() => void choose("agent")} className={button}>{tr("에이전트에게 보낼 설치 요청 준비", "Prepare an install request for the agent")}</button>
                <button type="button" disabled={busy} onClick={() => void choose("skip")} className={button}>{tr("건너뛰기", "Skip")}</button>
              </div>
              {memory.error ? <SettingsNotice tone="warn">{tr("연결하지 못했어요. ", "Could not connect. ")}{memory.error}</SettingsNotice> : null}
              {saved === "skip" ? <Cap role="status">{tr("파일에 기억해요. 나중에 이 화면을 다시 열어 연결할 수 있어요.", "Memory stays in files. Reopen this screen to connect later.")}</Cap> : null}
            </>
          )}
          {memory.first_message ? (
            <>
              <ol className="m-0 pl-5 text-[13px] leading-6">
                <li>{tr("서버를 재시작하세요: ", "Restart the server: ")}<code>agentdesk restart-dcserver</code></li>
                <li>{tr(`${channel ? `#${channel}` : "에이전트"} 채널에 아래 글을 붙여 넣으세요.`, `Paste the text below into ${channel ? `#${channel}` : "the agent's channel"}.`)}</li>
              </ol>
              <CopyWell title={tr("첫 메시지", "First message")} value={memory.first_message} tr={tr} />
            </>
          ) : null}
        </WizardSection>
      ) : null}
      <WizardSection title={tr("기능 상태", "Feature status")} note={tr("서버가 마지막으로 켜졌을 때 기준", "As of the last server start")}>
        {checks?.length === 0 ? <Cap>{tr("아직 결과가 없어요. 터미널에서 agentdesk doctor를 실행해 주세요.", "No results yet. Run agentdesk doctor in a terminal.")}</Cap> : null}
        <ul className={STATUS_LIST}>
          {rows.map(({ id, name, health, lines }) => (
            <StatusRow key={id} state={health} tone={HEALTH[health][0]} name={name} lines={lines} label={tr(HEALTH[health][1], HEALTH[health][2])} />
          ))}
        </ul>
        <button type="button" disabled={busy} onClick={() => void load()} className={button}>{tr("다시 확인", "Re-check")}</button>
      </WizardSection>
      <WizardSection title={tr("직접 확인할 목록", "Check these yourself")}>
        <ul className="m-0 pl-5 text-[13px] leading-6">
          <li>{tr("재시작한 뒤 Discord 채널에 글을 쓰면 봇이 답해요.", "After a restart, the bot answers in its Discord channel.")}</li>
          <li>{tr("Discord 개발자 화면에서 봇의 Message Content Intent가 켜져 있어요.", "Message Content Intent is on in the Discord developer portal.")}</li>
          <li>{tr("폰에 Discord 알림이 와요.", "Discord notifications reach your phone.")}</li>
        </ul>
      </WizardSection>
    </>
  );
}
