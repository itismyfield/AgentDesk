import { useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, ExternalLink } from "lucide-react";
import { useId, useRef, useState } from "react";
import { answeredFirst, getUserSession, refusalReason, selectOptions, sendOpinion, type Answered, type Decision } from "../../api/decisions";
import { formatRelativeTime } from "../../app/shellFormatting";
import { Button } from "../../kit/free/button-clean";
import { TextArea } from "../../kit/free/text-area-clean";
import { randomHex } from "../../lib/randomHex";
import type { Agent } from "../../types";
import { SectionErrorRetry, SectionLoading } from "../agent-manager/AgentInfoCardSections";
import AgentPersona from "../AgentPersona";
import { Cap, StatusDot, cn } from "../common/KitPrimitives";
import { DiscordText } from "../common/DiscordText";
import { Drawer } from "../common/overlay/Drawer";
import { agentName } from "../home/homeModel";
import { ConnectDeviceDialog } from "./ConnectDeviceDialog";
import { DECISIONS_KEY, decisionKey, decisionStatus, refusalText, useDecision } from "./decisionModel";

type Tr = (ko: string, en: string) => string;
type Answer = { ordinals: number[] } | { text: string; key: string };

const OPINION_LIMIT = 1_800;
const SESSION_KEY = ["user-session"];
const HEADING = "m-0 text-[13.5px] leading-5 font-semibold";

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
        const Row = decision.selectable ? "label" : "div";
        return (
          <Row
            key={ordinal}
            role={decision.selectable ? undefined : "listitem"}
            className={cn("flex min-w-0 items-start gap-3 border-t border-[var(--line-soft)] px-3 py-3 first:border-t-0 sm:px-4", decision.selectable && "cursor-pointer", on && "bg-[var(--accent-soft)]")}
          >
            {decision.selectable ? (
              <input
                type={decision.multiple ? "checkbox" : "radio"}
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
              <span className="flex min-w-0 items-baseline justify-between gap-3">
                <strong id={`${id}-${ordinal}`} className="min-w-0 text-[13.5px] leading-5 font-semibold [overflow-wrap:anywhere]">{label}</strong>
                {percent === null ? null : <Cap className="shrink-0 tabular-nums">{tr(`추천 ${percent}%`, `${percent}% recommended`)}</Cap>}
                {recommended ? <Cap className="shrink-0">{tr("추천", "Recommended")}</Cap> : null}
              </span>
              <span id={`${id}-${ordinal}-detail`} className="mt-1 block text-[13px] leading-5 text-[var(--fg-dim)]">
                <DiscordText className="[&_ul]:m-0! [&_ul]:list-none! [&_ul]:p-0!">{detail}</DiscordText>
              </span>
            </span>
          </Row>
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

function DecisionBody({ decision, agent, isKo, tr }: { decision: Decision; agent?: Agent; isKo: boolean; tr: Tr }) {
  const client = useQueryClient();
  const session = useQuery({
    queryKey: SESSION_KEY,
    queryFn: ({ signal }) => getUserSession(signal),
    refetchOnWindowFocus: true,
    retry: false,
  });
  const [picked, setPicked] = useState<number[]>([]);
  const [opinion, setOpinion] = useState("");
  const [connecting, setConnecting] = useState<Answer | null>(null);
  const opinionKey = useRef({ text: "", key: "" });

  const settle = (answered: Answered) => client.setQueryData<Decision>(decisionKey(decision.request_id), { ...decision, ...answered, selectable: false });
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

      {decision.images.length ? (
        <div className="grid gap-1 text-[13px] leading-5 text-[var(--fg-dim)]">
          <span>{tr(`그림 ${decision.images.length}장은 Discord 글에서 볼 수 있어요.`, `${decision.images.length} images are in the Discord post.`)}</span>
          {decision.images.map((image) => image.caption ? <Cap key={image.filename}>{image.caption}</Cap> : null)}
        </div>
      ) : null}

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
          next={tr("누르면 고른 답이 이어서 전달돼요.", "Your answer is sent right after that.")}
          onClose={() => setConnecting(null)}
          onConnected={() => {
            setConnecting(null);
            client.setQueryData(SESSION_KEY, { authenticated: true });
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
  const query = useDecision(id, listed);
  const decision = query.data ?? listed;
  const missing = refusalReason(query.error) === "decision_not_found";
  const name = tr("결정", "Decision");
  return (
    <Drawer open={Boolean(id)} onClose={onClose} title={decision?.title ?? name} ariaLabel={decision?.title ?? name} width="min(560px, 100vw)">
      {query.isError ? (
        <div className={cn(decision && "mb-4")}>
          <SectionErrorRetry
            message={missing ? tr("이 결정을 찾지 못했어요.", "This decision was not found.") : tr("최신 내용을 불러오지 못했어요.", "Could not load the latest.")}
            retryLabel={tr("다시 시도", "Retry")}
            onRetry={missing ? undefined : () => void query.refetch()}
          />
        </div>
      ) : null}
      {decision ? <DecisionBody key={decision.request_id} decision={decision} agent={agents.get(decision.agent_id)} isKo={isKo} tr={tr} />
        : query.isError ? null : <SectionLoading label={tr("결정을 불러오는 중", "Loading the decision")} />}
    </Drawer>
  );
}
