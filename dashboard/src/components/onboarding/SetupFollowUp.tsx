import { useCallback, useEffect, useRef, useState } from "react";
import { z } from "zod";

import type { OnboardingCompletionState, OnboardingConnectionStatus, OnboardingMemoryResponse } from "../../api/generated/dashboardResponses";
import { TextField } from "../../kit/free/text-field-clean";
import { SecretField } from "../common/SecretField";
import { CURRENT_PASSWORD_INPUT_SEMANTICS } from "../../lib/credentialInputSemantics";
import { readLocalStorageValue, removeLocalStorageValue, writeLocalStorageValue } from "../../lib/useLocalStorage";
import { ONBOARDING_DRAFT_STORAGE_KEY } from "../onboardingDraft";
import { ApiRequestError, request } from "../../api/httpClient";
import { CopyWell } from "../agent-manager/CardDetailParts";
import { Cap, type DotTone } from "../common/KitPrimitives";
import { SettingsNotice } from "../settings/SettingsPrimitives";
import { postOptions } from "./OnboardingWizardActions";
import { btnSecondary, inputStyle, STATUS_LIST, StatusRow, WizardSection } from "./OnboardingWizardSections";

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
  broken: ["err", "오류", "Broken"],
  off: ["neutral", "꺼짐", "Off"],
};

export function checkHealth({ status, detail, evidence }: Pick<Check, "status" | "detail" | "evidence">): Health {
  if (status !== "pass") return status === "warn" ? "part" : "broken";
  const state = (evidence as { state?: string } | null | undefined)?.state;
  return state === "skipped" || state === "missing_config" || /^(not installed|not configured|(\w+ )?disabled)/.test(detail) ? "off" : "ok";
}

const inputResult = z.object({
  contract: z.literal("input-result-v1"),
  ok: z.literal(true),
  agent_id: z.string(),
  channel_id: z.string(),
  origin_id: z.string(),
  consumption: z.enum(["accepted", "consumed", "retained"]),
  terminal: z.object({
    outcome: z.string(),
    status: z.string(),
    final_answer_text: z.string().nullish(),
  }).nullable(),
});

const replyAttempt = z.object({
  origin_id: z.string().regex(/^setup-[a-f0-9]{32}$/),
  until: z.number().int(),
});
type Attempt = z.infer<typeof replyAttempt>;
const replyWindow = 120_000;
const savedAttempt = (key: string) =>
  replyAttempt.safeParse(readLocalStorageValue<unknown>(key, null, { warnOnInvalid: false })).data;
type Target = { agent: string; channel: string; label: string; key: string };
type ReplyPhase = "idle" | "waiting" | "expired" | "failed" | "received";

function replyTarget(status: OnboardingConnectionStatus): Target | null {
  if (!status.completed || status.partial_apply || !status.guild_id) return null;
  const saved = status.completion_state as OnboardingCompletionState | null;
  if (saved && (saved.stage !== "completed" || saved.guild_id !== status.guild_id)) return null;
  const first = saved?.channels?.[0];
  const connected = status.agents.filter((a) => a.agent_id && /^[1-9]\d*$/.test(a.channel_id ?? ""));
  const agent = connected.find((a) => a.agent_id === first?.role_id) ?? connected[0];
  if (!agent?.channel_id) return null;
  const name = first?.role_id === agent.agent_id && first.channel_id === agent.channel_id ? first.channel_name : null;
  return {
    agent: agent.agent_id,
    channel: agent.channel_id,
    label: name ? `#${name} (${agent.channel_id})` : agent.channel_id,
    key: [ONBOARDING_DRAFT_STORAGE_KEY, "reply", status.guild_id, agent.agent_id, agent.channel_id].join(":"),
  };
}

function lostResponse(error: unknown) {
  return error instanceof TypeError || (error instanceof Error && error.message.startsWith("Request timeout:"));
}

function FirstReply({ target, tr }: { target: Target; tr: Tr }) {
  const [phase, setPhase] = useState<ReplyPhase>("idle");
  const [answer, setAnswer] = useState("");
  const active = useRef<AbortController | null>(null);
  const { agent, channel, key } = target;

  const track = useCallback((attempt: Attempt, send: boolean) => {
    if (active.current) return;
    const control = new AbortController();
    active.current = control;
    const signal = control.signal;
    const { origin_id, until } = attempt;
    const base = `/api/agents/${encodeURIComponent(agent)}`;
    const options = { signal, maxRetries: 0, suppressErrorToast: true };
    let timer: ReturnType<typeof setTimeout>;
    const finish = (state: ReplyPhase, text = "") => {
      if (signal.aborted) return;
      control.abort();
      active.current = null;
      if (savedAttempt(key)?.origin_id === origin_id) removeLocalStorageValue(key);
      setPhase(state);
      setAnswer(text);
    };
    const remaining = until - Date.now();
    if (remaining <= 0 || remaining > replyWindow) return finish("idle");
    const deadline = setTimeout(() => finish("expired"), remaining);
    signal.addEventListener("abort", () => {
      clearTimeout(timer);
      clearTimeout(deadline);
    }, { once: true });
    const current = () => {
      if (signal.aborted) return false;
      if (Date.now() >= until) finish("expired");
      else if (savedAttempt(key)?.origin_id !== origin_id) finish("failed");
      return !signal.aborted;
    };
    const poll = async () => {
      if (!current()) return;
      try {
        const result = await request(`${base}/input-result?origin_id=${encodeURIComponent(origin_id)}`, options, inputResult);
        if (!current()) return;
        if (result.agent_id !== agent || result.channel_id !== channel || result.origin_id !== origin_id) return finish("failed");
        if (result.consumption === "retained") return finish("failed");
        const terminal = result.terminal;
        if (terminal) {
          const text = terminal.final_answer_text?.trim();
          return result.consumption === "consumed" && terminal.outcome === "completed" && terminal.status === "success" && text
            ? finish("received", text) : finish("failed");
        }
      } catch (error) {
        const pending = error instanceof ApiRequestError && error.status === 404 &&
          (error.body as { error?: string })?.error === "origin_not_found";
        const unavailable = error instanceof ApiRequestError &&
          (error.status === 408 || error.status === 429 || error.status >= 500);
        if (!pending && !unavailable && !lostResponse(error)) return finish("failed");
      }
      if (current()) timer = setTimeout(() => void poll(), 1500);
    };
    setPhase("waiting");
    if (!send) return void poll();
    writeLocalStorageValue(key, attempt);
    if (!current()) return;
    const prompt = "AgentDesk 연결 확인입니다. 도구를 사용하거나 작업을 수행하지 말고 짧게 인사해 주세요.";
    void request(`${base}/turn/start`, {
      ...options, method: "POST", body: JSON.stringify({ channel_id: channel, origin_id, prompt }),
    }, z.object({ ok: z.literal(true), channel_id: z.literal(channel) }))
      .then(poll, (error) => lostResponse(error) ? poll() : finish("failed"));
  }, [agent, channel, key]);

  useEffect(() => {
    const saved = savedAttempt(key);
    if (saved) track(saved, false);
    return () => {
      active.current?.abort();
      active.current = null;
    };
  }, [key, track]);

  const start = () => {
    const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), (n) => n.toString(16).padStart(2, "0")).join("");
    track({ origin_id: `setup-${id}`, until: Date.now() + replyWindow }, true);
  };
  return (
    <WizardSection title={tr("첫 답변 확인", "Check the first reply")}>
      <div className="text-sm break-words">{agent} · {target.label}</div>
      <Cap>{tr("선택한 에이전트에 짧은 인사를 요청해요. AI 사용량이 발생할 수 있어요.", "Ask this agent for a greeting. AI usage may be billed.")}</Cap>
      <div role="status" className="text-sm whitespace-pre-wrap break-words">
        {phase === "waiting" && tr("답변을 기다리고 있어요.", "Waiting for the reply.")}
        {phase === "expired" && tr("답변이 제때 오지 않았어요. 늦게 온 답변은 여기에 나오지 않아요.", "Timed out. Late replies are ignored.")}
        {phase === "failed" && tr("답변을 확인하지 못했어요. 봇 재시작, 로그인과 채널 권한을 확인해 주세요.", "No verified reply. Check bot restart, sign-in and channel permissions.")}
        {phase === "received" && <>{tr("첫 답변을 받았어요.", "First reply received.")}<p>{answer}</p></>}
      </div>
      {phase !== "received" && <button type="button" className={btnSecondary} disabled={phase === "waiting"} onClick={start}>
        {phase === "idle" || phase === "waiting" ? tr("시험 전송", "Send test") : tr("다시 전송", "Send again")}
      </button>}
    </WizardSection>
  );
}

export function SetupFollowUp({ channel, tr }: { channel?: string; tr: Tr }) {
  const [loaded, setLoaded] = useState<{ channel?: string; target: Target | null } | null>(null);
  const target = loaded?.channel === channel ? loaded?.target : null;
  const [restart, setRestart] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    void request("/api/onboarding/status", { signal: controller.signal, suppressErrorToast: true }, "OnboardingConnectionStatus")
      .then((status) => {
        if (controller.signal.aborted) return;
        setRestart(Boolean(status.bot_restart_required));
        setLoaded({ channel, target: replyTarget(status) });
      }).catch(() => { if (!controller.signal.aborted) setLoaded(null); });
    return () => controller.abort();
  }, [channel]);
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
      {restart ? <SettingsNotice tone="warn">{tr("새 봇을 쓰려면 agentdesk restart-dcserver 실행 후 다시 열어 주세요.", "Run agentdesk restart-dcserver and reopen setup to use the new bots.")}</SettingsNotice> : null}
      {target ? <FirstReply key={target.key} target={target} tr={tr} /> : <Cap>{tr("첫 답변을 확인하려면 에이전트와 Discord 채널 연결을 확인하고 다시 열어 주세요.", "Check the agent and Discord channel bindings, then reopen setup to test a reply.")}</Cap>}
      {memory ? (
        <WizardSection title={tr("기억 저장소 (AnchorMind)", "Memory (AnchorMind)")}>
          {memory.connected ? <Cap role="status">{tr("연결돼 있어요.", "Connected.")}</Cap> : (
            <form
              className="flex min-w-0 flex-col gap-2.5"
              onSubmit={(event) => {
                event.preventDefault();
                if (!busy && url.trim() && key.trim()) void choose("connect");
              }}
            >
              <TextField size="lg" aria-label={tr("서버 주소", "Server address")} type="url" autoComplete="url" placeholder="https://" value={url} onChange={(event) => setUrl(event.target.value)} />
              <SecretField tr={tr} aria-label={tr("접속 키", "Access key")} {...CURRENT_PASSWORD_INPUT_SEMANTICS} placeholder={tr("접속 키", "Access key")} value={key} onChange={(event) => setKey(event.target.value)} />
              <div className="flex flex-wrap gap-2">
                <button type="submit" disabled={busy || !url.trim() || !key.trim()} className={btnSecondary}>{tr("이 서버에 연결", "Connect")}</button>
                <button type="button" disabled={busy} onClick={() => void choose("agent")} className={btnSecondary}>{tr("에이전트에게 보낼 설치 요청 준비", "Prepare an install request for the agent")}</button>
                <button type="button" disabled={busy} onClick={() => void choose("skip")} className={btnSecondary}>{tr("건너뛰기", "Skip")}</button>
              </div>
              {memory.error ? <SettingsNotice tone="warn">{tr("연결하지 못했어요. ", "Could not connect. ")}{memory.error}</SettingsNotice> : null}
              {saved === "skip" ? <Cap role="status">{tr("파일에 기억해요. 나중에 이 화면을 다시 열어 연결할 수 있어요.", "Memory stays in files. Reopen this screen to connect later.")}</Cap> : null}
            </form>
          )}
          {memory.first_message ? (
            <>
              <ol className="m-0 pl-5 text-[13px] leading-6">
                <li>{tr("다음 명령으로 서버를 다시 시작해 주세요. ", "Restart the server: ")}<code>agentdesk restart-dcserver</code></li>
                <li>{tr(`${channel ? `#${channel}` : "에이전트"} 채널에 아래 글을 붙여 넣어 주세요.`, `Paste the text below into ${channel ? `#${channel}` : "the agent's channel"}.`)}</li>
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
        <button type="button" disabled={busy} onClick={() => void load()} className={btnSecondary}>{tr("다시 확인", "Re-check")}</button>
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
