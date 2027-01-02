import { useIsMutating, useMutation, useQueryClient } from "@tanstack/react-query";
import { Check, ExternalLink } from "lucide-react";
import * as Dialog from "@radix-ui/react-dialog";
import { useEffect, useId, useRef, useState } from "react";
import { getDecisionImage, answeredFirst, refusalReason, selectOptions, sendOpinion, type Answered, type Decision } from "../../api/decisions";
import { formatRelativeTime } from "../../app/shellFormatting";
import { Button } from "../../kit/free/button-clean";
import { TextArea } from "../../kit/free/text-area-clean";
import { plainLine } from "../../lib/plainLine";
import { randomHex } from "../../lib/randomHex";
import type { Agent } from "../../types";
import { SectionErrorRetry, SectionLoading } from "../agent-manager/AgentInfoCardSections";
import AgentPersona from "../AgentPersona";
import { Cap, StatusDot, cn } from "../common/KitPrimitives";
import { SESSION_KEY, useDeviceSession } from "../common/personalData";
import { DiscordText } from "../common/DiscordText";
import { useChildDraftGuard, useReportDraft } from "../../lib/useDraftLeaveGuard";
import { DiscardEditsDialog } from "../common/DiscardEditsDialog";
import { Drawer } from "../common/overlay/Drawer";
import { agentName } from "../home/homeModel";
import { ConnectDeviceDialog } from "./ConnectDeviceDialog";
import { DECISIONS_KEY, decisionKey, decisionStatus, refusalText, useDecision } from "./decisionModel";

type Tr = (ko: string, en: string) => string;
type Answer = { ordinals: number[] } | { text: string; key: string };

const OPINION_LIMIT = 1_800;
const HEADING = "m-0 text-[13.5px] leading-5 font-semibold";

function DecisionImage({ decision, index, tr }: { decision: Decision; index: number; tr: Tr }) {
  const [src, setSrc] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  const id = decision.request_id;
  useEffect(() => {
    const abort = new AbortController();
    let objectUrl: string | undefined;
    setSrc(null);
    setFailed(false);
    void getDecisionImage(id, index, abort.signal).then(blob => {
      if (!abort.signal.aborted) { objectUrl = URL.createObjectURL(blob); setSrc(objectUrl); }
    }).catch(() => { if (!abort.signal.aborted) setFailed(true); });
    return () => { abort.abort(); if (objectUrl) URL.revokeObjectURL(objectUrl); };
  }, [id, index]);
  const name = decision.images[index]?.caption ?? tr("결정 그림 ", "Decision image ") + (index + 1);
  if (failed) return <div role="status">{name}: {tr("그림을 열지 못했어요.", "Image unavailable.")} {decision.discord.thread_url &&
    <a href={decision.discord.thread_url} target="_blank" rel="noopener noreferrer">{tr("Discord 글 보기", "Open Discord post")}</a>}</div>;
  if (!src) return <span role="status">{tr("그림 불러오는 중", "Loading image")}</span>;
  return <Dialog.Root><Dialog.Trigger asChild>
    <button type="button" className="grid min-w-0 gap-2 rounded border border-[var(--line-soft)] p-2 text-left [overflow-wrap:anywhere]" aria-label={name + " · " + tr("크게 보기", "Enlarge")}>
      <img src={src} alt={name} onError={() => setFailed(true)} className="h-24 max-w-full object-contain" />{name}
    </button>
  </Dialog.Trigger><Dialog.Portal>
    <Dialog.Overlay className="fixed inset-0 z-[100] bg-black/80" />
    <Dialog.Content aria-describedby={undefined} className="fixed inset-0 z-[101] flex min-w-0 flex-col items-center gap-3 overflow-y-auto p-4 text-white">
      <Dialog.Close asChild><button className="sticky top-0 z-10 shrink-0 self-end rounded border border-white bg-black px-4 py-2" type="button">{tr("닫기", "Close")}</button></Dialog.Close>
      <Dialog.Title className="w-full max-w-full shrink-0 whitespace-pre-wrap text-center text-base [overflow-wrap:anywhere]">{name}</Dialog.Title>
      <img src={src} alt={name} className="max-h-[78dvh] max-w-full shrink-0 object-contain" />
    </Dialog.Content></Dialog.Portal></Dialog.Root>;
}

function Options({ decision, picked, onPick, busy, tr }: {
  decision: Decision;
  picked: number[];
  onPick: (ordinal: number) => void;
  busy: boolean;
  tr: Tr;
}) {
  const id = useId();
  const shown = decision.selectable ? picked : decision.selection?.ordinals ?? [];
  return (
    <div role={!decision.selectable ? "list" : decision.multiple ? "group" : "radiogroup"} aria-label={tr("선택지", "Options")} className="min-w-0 overflow-hidden rounded-[var(--r-lg)] border border-[var(--line-soft)]">
      {decision.options.map(({ ordinal, label, detail, recommended, recommendation_percent: percent }) => {
        const on = shown.includes(ordinal);
        const Label = decision.selectable ? "label" : "span";
        return (
          <div
            key={ordinal}
            role={decision.selectable ? undefined : "listitem"}
            className={cn("flex min-w-0 items-start gap-3 border-t border-[var(--line-soft)] px-3 py-3 first:border-t-0 sm:px-4", on && "bg-[var(--accent-soft)]")}
          >
            {decision.selectable ? (
              <input
                type={decision.multiple ? "checkbox" : "radio"}
                id={`${id}-${ordinal}-input`}
                name={id}
                checked={on}
                disabled={busy}
                onChange={() => onPick(ordinal)}
                aria-labelledby={`${id}-${ordinal}`}
                aria-describedby={`${id}-${ordinal}-detail`}
                className="mt-0.5 size-4 shrink-0 accent-[var(--accent)]"
              />
            ) : (
              <span className="grid size-4 shrink-0 translate-y-0.5 place-items-center text-[var(--accent-fg)]">
                {on ? <Check size={15} strokeWidth={2.5} role="img" aria-label={tr("고른 답", "Chosen")} /> : null}
              </span>
            )}
            <span className="min-w-0 flex-1">
              <Label htmlFor={decision.selectable ? `${id}-${ordinal}-input` : undefined} className={cn("flex min-w-0 flex-wrap items-baseline justify-between gap-3", decision.selectable && "cursor-pointer")}>
                <strong id={`${id}-${ordinal}`} className="min-w-0 text-[13.5px] leading-5 font-semibold [overflow-wrap:anywhere]">{label}</strong>
                {percent === null ? null : <Cap className="shrink-0 tabular-nums">{tr(`추천 ${percent}%`, `${percent}% recommended`)}</Cap>}
                {recommended ? <Cap className="shrink-0">{tr("추천", "Recommended")}</Cap> : null}
              </Label>
              <span id={`${id}-${ordinal}-detail`} className="mt-1 block text-[13px] leading-5 text-[var(--fg-dim)]">
                <DiscordText className="[&_ul]:m-0! [&_ul]:list-none! [&_ul]:p-0!">{detail}</DiscordText>
              </span>
            </span>
          </div>
        );
      })}
    </div>
  );
}

function Opinions({ decision, tr, isKo }: { decision: Decision; tr: Tr; isKo: boolean }) {
  if (decision.opinion_count === 0) return null;
  const readable = decision.opinions?.filter((opinion) => opinion.text) ?? [];
  return (
    <div className="grid gap-1.5 text-[13px] leading-5">
      <Cap>
        {tr(`남긴 의견 ${decision.opinion_count}개`, `${decision.opinion_count} opinions`)}
      </Cap>
      {readable.map((opinion) => (
        <p key={opinion.event_id} className="m-0 whitespace-pre-wrap [overflow-wrap:anywhere]">
          {opinion.text} <Cap>{formatRelativeTime(Date.parse(opinion.created_at), isKo)}</Cap>
        </p>
      ))}
    </div>
  );
}

function DecisionBody({ decision, agent, isKo, tr, report }: { decision: Decision; agent?: Agent; isKo: boolean; tr: Tr; report: (dirty: boolean) => void }) {
  const client = useQueryClient();
  const session = useDeviceSession();
  const [picked, setPicked] = useState<number[]>([]);
  const [opinion, setOpinion] = useState("");
  const [connecting, setConnecting] = useState<Answer | null>(null);
  const opinionKey = useRef({ text: "", key: "" });
  useReportDraft(decision.selectable && opinion.trim() !== "", report);

  const settle = (answered: Answered) => client.setQueryData<Decision>(decisionKey(decision.request_id, session.data?.user?.id ?? null), { ...decision, ...answered, selectable: false });
  const mutationKey = ["decision-answer", decision.request_id];
  const busy = useIsMutating({ mutationKey }) > 0;
  const send = useMutation({
    mutationKey,
    networkMode: "always",
    mutationFn: async (answer: Answer) => {
      if ("ordinals" in answer) {
        settle(await selectOptions(decision.request_id, answer.ordinals, decision.multiple));
        return;
      }
      await sendOpinion(decision.request_id, answer.text, answer.key);
      opinionKey.current = { text: "", key: "" };
      setOpinion("");
    },
    onError: (error, answer) => {
      if (refusalReason(error) === "user_session_required") setConnecting(answer);
      const first = answeredFirst(error);
      if (first) settle(first);
    },
    onSettled: () => client.invalidateQueries({ queryKey: DECISIONS_KEY }),
  });
  const answer = (next: Answer) => {
    if (busy) return;
    if (session.data?.authenticated === false) setConnecting(next);
    else send.mutate(next);
  };
  const say = () => {
    const text = opinion.trim();
    if (!text) return;
    if (opinionKey.current.text !== text) opinionKey.current = { text, key: randomHex(16) };
    answer(opinionKey.current);
  };

  const pick = (ordinal: number) => setPicked(!decision.multiple ? [ordinal] : picked.includes(ordinal) ? picked.filter((other) => other !== ordinal) : [...picked, ordinal]);
  const recommended = decision.options.filter((option) => option.recommended).map((option) => option.ordinal);
  const choosing = send.isPending && "ordinals" in send.variables;
  const saying = send.isPending && "text" in send.variables;
  const status = decisionStatus(decision, tr);
  const reason = refusalReason(send.error);
  const problem = send.isError && reason !== "user_session_required" ? refusalText(reason, tr) : null;
  const sentOpinion = send.isSuccess && "text" in send.variables;
  const url = decision.discord.thread_url;

  return (
    <div data-testid="decision-detail" className="grid min-w-0 gap-5 text-[13.5px] leading-[22px] [overflow-wrap:anywhere]">
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-[13px] leading-5 text-[var(--fg-dim)]">
        <span className="flex min-w-0 items-center gap-2">
          {agent ? <AgentPersona agent={agent} size={20} /> : null}
          <span className="min-w-0 truncate">{agent ? agentName(agent, isKo) : decision.agent_id}</span>
          <Cap>{formatRelativeTime(Date.parse(decision.created_at), isKo)}</Cap>
        </span>
        <span className="flex items-center gap-2"><StatusDot tone={status.tone} />{status.label}</span>
      </div>

      <DiscordText>{decision.context}</DiscordText>

      {decision.images.length > 0 && <div className="grid min-w-0 gap-3 sm:grid-cols-2">
        {decision.images.map((image, index) => <DecisionImage key={image.filename} decision={decision} index={index} tr={tr} />)}
      </div>}

      <section className="grid min-w-0 gap-3">
        <h3 className={HEADING}>{decision.selectable ? tr("무엇으로 할까요?", "Which one?") : tr("선택지", "Options")}</h3>
        <Options decision={decision} picked={picked} onPick={pick} busy={busy} tr={tr} />
        {decision.selection?.ordinals.length === 0 ? <Cap>{tr("모두 제외했어요", "None was chosen")}</Cap> : null}
        {decision.selectable ? (
          <Button
            size="lg"
            className="justify-self-start"
            disabled={!picked.length || (busy && !choosing)}
            loading={choosing}
            onClick={() => { if (picked.length) answer({ ordinals: picked }); }}
          >
            {decision.multiple ? tr("이대로 결정", "Confirm these") : tr("이걸로 정하기", "Choose this")}
          </Button>
        ) : null}
        {decision.selectable && decision.multiple ? (
          <div className="flex flex-wrap gap-2">
            {recommended.length ? <Button variant="secondary" size="lg" disabled={busy} onClick={() => answer({ ordinals: recommended })}>{tr("추천대로", "As recommended")}</Button> : null}
            <Button variant="secondary" size="lg" disabled={busy} onClick={() => answer({ ordinals: [] })}>{tr("모두 제외", "None of them")}</Button>
          </div>
        ) : null}
        {problem ? <p role="alert" className="m-0 text-[13px] leading-5 text-[var(--err-fg)]">{problem}</p> : null}
      </section>

      {decision.conclusion ? (
        <section className="grid gap-1">
          <h3 className={HEADING}>{tr("결론", "Conclusion")}</h3>
          <DiscordText>{decision.conclusion}</DiscordText>
        </section>
      ) : null}

      {decision.selectable ? (
        <section className="grid min-w-0 gap-2">
          <TextArea
            label={tr("고르기 전에 할 말이 있으면", "Something to say first")}
            hint={tr("의견을 보내도 결정은 열려 있어요.", "The decision stays open after an opinion.")}
            value={opinion}
            maxLength={OPINION_LIMIT}
            counter
            minRows={2}
            disabled={busy}
            onChange={(event) => setOpinion(event.target.value)}
            onSubmitShortcut={say}
          />
          <Button
            variant="secondary"
            size="lg"
            className="justify-self-start"
            disabled={!opinion.trim() || (busy && !saying)}
            loading={saying}
            onClick={say}
          >
            {tr("의견 보내기", "Send opinion")}
          </Button>
          {sentOpinion ? <p role="status" className="m-0 text-[13px] leading-5 text-[var(--fg-dim)]">{tr("의견을 보냈어요.", "Opinion sent.")}</p> : null}
        </section>
      ) : null}
      <Opinions decision={decision} tr={tr} isKo={isKo} />

      {url ? (
        <a href={url} target="_blank" rel="noopener noreferrer" className="inline-flex min-h-11 items-center gap-1.5 justify-self-start text-[13px] font-medium text-[var(--accent-fg)] hover:underline">
          {tr("Discord 글 보기", "Open the Discord post")}
          <ExternalLink size={13} aria-hidden />
        </a>
      ) : null}

      {connecting ? (
        <ConnectDeviceDialog
          tr={tr}
          followUp={tr("누르면 고른 답이 이어서 전달돼요.", "Your answer is sent right after that.")}
          onClose={() => setConnecting(null)}
          onConnected={() => {
            setConnecting(null);
            void client.invalidateQueries({ queryKey: SESSION_KEY });
            send.mutate(connecting);
          }}
        />
      ) : null}
    </div>
  );
}

export function DecisionDrawer({ id, listed, agents, isKo, tr, onClose }: {
  id: string | null;
  listed?: Decision;
  agents: ReadonlyMap<string, Agent>;
  isKo: boolean;
  tr: Tr;
  onClose: () => void;
}) {
  const guard = useChildDraftGuard();
  const query = useDecision(id, listed);
  const missing = refusalReason(query.error) === "decision_not_found";
  const decision = missing ? undefined : query.data ?? listed;
  const title = decision ? plainLine(decision.title) : tr("결정", "Decision");
  return (
    <Drawer open={Boolean(id)} onClose={() => guard.confirmLeave(onClose)} title={title} ariaLabel={title} width="min(560px, 100vw)">
      {query.isError ? (
        <div className={cn(decision && "mb-4")}>
          <SectionErrorRetry
            message={missing ? tr("이 결정을 찾지 못했어요.", "This decision was not found.") : tr("최신 내용을 불러오지 못했어요.", "Could not load the latest.")}
            retryLabel={tr("다시 시도", "Retry")}
            onRetry={missing ? undefined : () => void query.refetch()}
          />
        </div>
      ) : null}
      {decision ? <DecisionBody key={decision.request_id} decision={decision} agent={agents.get(decision.agent_id)} isKo={isKo} tr={tr} report={guard.report} />
        : query.isError ? null : <SectionLoading label={tr("결정을 불러오는 중", "Loading the decision")} />}
      <DiscardEditsDialog guard={guard} tr={tr} title={tr("보내지 않은 의견이 있어요.", "Discard your unsent opinion?")} />
    </Drawer>
  );
}
