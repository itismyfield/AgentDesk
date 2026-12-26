import { ChevronDown, Library, Plus, Rocket, Wrench, type LucideIcon } from "lucide-react";
import { useId, type Dispatch, type RefObject, type SetStateAction } from "react";

import { Select } from "../../kit/free/select-clean";
import { Cap, cn } from "../common/KitPrimitives";
import type { AgentDef, AgentKind } from "../onboardingDraft";
import { SELECT_TOKEN_CLASS } from "../settings/SettingsPrimitives";
import questions from "./secretaryAnswers.json";
import { TEMPLATES } from "./templates";
import {
  ChecklistPanel,
  secretaryDescription,
  StepIntro,
  WizardSection,
  type ChecklistItem,
} from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

const TEMPLATE_ICONS: Record<string, LucideIcon> = { delivery: Rocket, operations: Wrench, insight: Library };

interface Step3AgentSelectionProps {
  actionRow: string;
  addCustomAgent: () => void;
  agents: AgentDef[];
  borderInput: string;
  btnPrimary: string;
  btnSecondary: string;
  btnSmall: string;
  customDesc: string;
  customDescEn: string;
  customName: string;
  customNameEn: string;
  chooseAgentKind: (agentId: string, kind: AgentKind | undefined) => Promise<void>;
  expandedAgent: string | null;
  generateAiPrompt: (agentId: string) => Promise<void>;
  generatingPrompt: boolean;
  goToStep: (step: number) => void;
  inputStyle: string;
  labelStyle: string;
  removeAgent: (agentId: string) => void;
  selectTemplate: (key: string) => void;
  selectedTemplate: string | null;
  setAgents: Dispatch<SetStateAction<AgentDef[]>>;
  setCustomDesc: Dispatch<SetStateAction<string>>;
  setCustomDescEn: Dispatch<SetStateAction<string>>;
  setCustomName: Dispatch<SetStateAction<string>>;
  setCustomNameEn: Dispatch<SetStateAction<string>>;
  setExpandedAgent: Dispatch<SetStateAction<string | null>>;
  step3Checklist: ChecklistItem[];
  stepBox: string;
  stepHeadingRef: RefObject<HTMLHeadingElement | null>;
  tr: Tr;
}

type SecretaryAnswerFieldsProps = Pick<Step3AgentSelectionProps, "borderInput" | "inputStyle" | "tr"> &
  { agent: AgentDef; change: (id: string, next: Partial<AgentDef>) => void };

function SecretaryAnswerFields({ agent, borderInput, change, inputStyle, tr }: SecretaryAnswerFieldsProps) {
  const answers = agent.secretaryAnswers;
  return (
    <fieldset disabled={!answers} className="m-0 grid min-w-0 grid-cols-1 gap-2 border-0 p-0 pb-4 sm:grid-cols-2">
      <legend className="mb-2 p-0"><Cap>{answers
        ? tr("비서가 답하는 방식이에요. 비워 둬도 돼요.", "How the secretary responds. You can leave these empty.")
        : tr("저장한 답을 읽지 못해 지금은 바꿀 수 없어요. 종류를 다시 골라 보고, 역할 프롬프트에서 직접 고친 구역이면 그곳에서 바꿔 주세요.", "The saved answers could not be read, so they cannot be changed now. Choose the kind again, or edit the role prompt if you changed this section by hand.")}</Cap></legend>
      {questions.map(([open, ko, exampleKo, en, exampleEn], index) => (
        <label key={open} className="flex min-w-0 flex-col gap-1">
          <Cap>{tr(ko, en)}</Cap>
          <input type="text" className={inputStyle} style={{ borderColor: borderInput }}
            placeholder={tr(`예: ${exampleKo}`, `e.g. ${exampleEn}`)} value={answers?.[index] ?? ""}
            onChange={(event) => change(agent.id, { secretaryAnswers:
              answers?.map((answer, at) => (at === index ? event.target.value : answer)) })} />
        </label>
      ))}
    </fieldset>
  );
}

export function Step3AgentSelection({
  actionRow,
  addCustomAgent,
  agents,
  borderInput,
  btnPrimary,
  btnSecondary,
  btnSmall,
  customDesc,
  customDescEn,
  customName,
  customNameEn,
  chooseAgentKind,
  expandedAgent,
  generateAiPrompt,
  generatingPrompt,
  goToStep,
  inputStyle,
  labelStyle,
  removeAgent,
  selectTemplate,
  selectedTemplate,
  setAgents,
  setCustomDesc,
  setCustomDescEn,
  setCustomName,
  setCustomNameEn,
  setExpandedAgent,
  step3Checklist,
  stepBox,
  stepHeadingRef,
  tr,
}: Step3AgentSelectionProps) {
  const promptId = useId();
  const change = (id: string, next: Partial<AgentDef>) =>
    setAgents((current) => current.map((candidate) => (candidate.id === id ? { ...candidate, ...next } : candidate)));
  const customFields = [
    [tr("에이전트 이름", "Agent name"), customName, setCustomName],
    [tr("한 줄 설명", "Brief description"), customDesc, setCustomDesc],
    [tr("영문 이름 (선택)", "English name (optional)"), customNameEn, setCustomNameEn],
    [tr("영문 설명 (선택)", "English description (optional)"), customDescEn, setCustomDescEn],
  ] as const;

  const adding = !agents.length || customFields.some(([, text]) => text.trim());

  return (
    <div className={stepBox}>
      <StepIntro headingRef={stepHeadingRef} title={tr("에이전트 고르기", "Role Presets & Agents")}>
        {tr("역할이 짜인 팀으로 시작하거나 필요한 에이전트만 직접 추가하세요.", "Start from a role-based preset or add the exact agents you need.")}
      </StepIntro>

      <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
        {TEMPLATES.map((template) => {
          const Icon = TEMPLATE_ICONS[template.key] ?? Library;
          const selected = selectedTemplate === template.key;
          return (
            <button type="button"
              key={template.key}
              aria-pressed={selected}
              onClick={() => selectTemplate(template.key)}
              className="flex min-w-0 flex-col items-start gap-1.5 rounded-[var(--r-lg)] border border-[var(--line-soft)] bg-transparent p-3.5 text-left hover:border-[var(--line)] aria-pressed:border-[var(--accent)] aria-pressed:shadow-[0_0_0_3px_var(--accent-soft)]"
            >
              <Icon size={18} strokeWidth={1.75} aria-hidden className={selected ? "text-[var(--accent-fg)]" : "text-[var(--fg-muted)]"} />
              <span className="text-[13.5px] leading-5 font-medium text-[var(--fg)]">{tr(template.name, template.nameEn)}</span>
              <Cap className="leading-[18px] break-keep">{tr(template.description, template.descriptionEn)}</Cap>
              <Cap className="leading-[18px] break-keep text-[var(--fg-dim)]">{template.agents.map((agent) => tr(agent.name, agent.nameEn)).join(", ")}</Cap>
            </button>
          );
        })}
      </div>

      {agents.length > 0 && (
        <WizardSection title={tr(`에이전트 ${agents.length}개`, `${agents.length} agents`)}>
          <div className="border-t border-[var(--line-soft)]">
            {agents.map((agent) => {
              const open = expandedAgent === agent.id;
              const missingPrompt = !agent.prompt.trim();
              return (
                <div key={agent.id} className="border-b border-[var(--line-soft)]">
                  <div className="flex min-w-0 items-center gap-2">
                    <button type="button" aria-expanded={open}
                      onClick={() => setExpandedAgent(open ? null : agent.id)}
                      className="flex min-h-14 min-w-0 flex-1 items-center gap-3 rounded-[var(--r-sm)] border-0 bg-transparent py-2 text-left">
                      <span className="min-w-0 flex-1">
                        <span className="block text-[13.5px] leading-5 font-medium text-[var(--fg)] [overflow-wrap:anywhere]">{tr(agent.name, agent.nameEn || agent.name)}</span>
                        <Cap className="block leading-[18px] [overflow-wrap:anywhere]">{tr(agent.description, agent.descriptionEn || agent.description)}</Cap>
                      </span>
                      {!open && missingPrompt && <Cap className="text-[var(--err-fg)]">{tr("프롬프트 필요", "Prompt required")}</Cap>}
                      <ChevronDown size={15} aria-hidden className={cn("shrink-0 text-[var(--fg-faint)] transition-transform motion-reduce:transition-none", open && "rotate-180")} />
                    </button>
                    {agent.custom ? <button type="button" onClick={() => removeAgent(agent.id)} className="min-h-11 min-w-11 shrink-0 rounded-[var(--r-sm)] border-0 bg-transparent px-2 text-[13px] text-[var(--err)] hover:underline">{tr("삭제", "Del")}</button> : null}
                  </div>
                  <div className="min-w-0 pb-3">
                    <Select
                      label={tr("에이전트 종류", "Agent kind")}
                      aria-label={tr(`${agent.name} 에이전트 종류`, `Agent kind for ${agent.nameEn || agent.name}`)}
                      size="lg"
                      className={`${SELECT_TOKEN_CLASS} w-full min-w-0 [&_[class$=option-hint]]:whitespace-normal! [&_[class$=option-hint]]:[overflow-wrap:anywhere]`}
                      value={agent.kind ?? ""}
                      onChange={(value) =>
                        void chooseAgentKind(agent.id, value === "general" || value === "secretary" ? value : undefined)}
                      options={[
                        { value: "", label: tr("기본값 (기존 설정 유지)", "Default (keep existing)") },
                        { value: "general", label: tr("일반", "General") },
                        { value: "secretary", label: tr("비서", "Secretary"), description: secretaryDescription(tr) },
                      ]}
                      hint={secretaryDescription(tr) + (agent.kind === undefined ? ` ${tr("기본값은 기존 종류를 유지하고 새 에이전트는 일반으로 만들어요.", "Default keeps the existing kind, or uses General for a new agent.")}` : "")}
                    />
                  </div>
                  {agent.kind === "secretary" && (
                    <SecretaryAnswerFields {...{ agent, borderInput, change, inputStyle, tr }} />
                  )}
                  {open && (
                    <div className="flex min-w-0 flex-col gap-2 pb-4">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <label htmlFor={promptId} className={labelStyle}>{tr("시스템 프롬프트", "System Prompt")}</label>
                        {agent.custom && (
                          <button type="button" onClick={() => void generateAiPrompt(agent.id)} disabled={generatingPrompt} className={btnSmall}>
                            {generatingPrompt ? tr("만드는 중…", "Generating...") : tr("AI 초안", "AI Draft")}
                          </button>
                        )}
                      </div>
                      <textarea
                        id={promptId}
                        aria-invalid={missingPrompt || undefined}
                        aria-describedby={missingPrompt ? `${promptId}-error` : undefined}
                        aria-label={tr(
                          `${agent.name} 시스템 프롬프트`,
                          `System prompt for ${agent.nameEn || agent.name}`,
                        )}
                        value={agent.prompt}
                        onChange={(event) => change(agent.id, { prompt: event.target.value })}
                        rows={6}
                        className={cn(inputStyle, "resize-y leading-5")}
                        style={{ borderColor: borderInput }}
                        placeholder={tr("맡을 일과 지킬 규칙을 적어 주세요", "Define the agent's role and behavior")}
                      />
                      {missingPrompt && <Cap id={`${promptId}-error`} className="text-[var(--err-fg)]">{tr("에이전트가 할 일을 입력해 주세요.", "Enter instructions for this agent.")}</Cap>}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </WizardSection>
      )}

      <WizardSection title={tr("직접 추가", "Add your own")}>
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          {customFields.map(([label, value, setValue], index) => {
            const missing = adding && index < 2 && !value.trim();
            const messageId = `${promptId}-custom-${index}`;
            return (
              <div key={label}>
                <input
                  aria-invalid={missing || undefined}
                  aria-describedby={missing ? messageId : undefined}
                  type="text"
                  aria-label={label}
                  placeholder={label}
                  value={value}
                  onChange={(event) => setValue(event.target.value)}
                  className={inputStyle}
                  style={{ borderColor: borderInput }}
                />
                {missing && <Cap id={messageId} className="text-[var(--err-fg)]">{tr("직접 추가하려면 이 칸을 채워 주세요.", "Required to add a custom agent.")}</Cap>}
              </div>
            );
          })}
        </div>
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <button type="button" onClick={addCustomAgent} disabled={!customName.trim() || !customDesc.trim()} className={btnSecondary}>
            <Plus size={14} aria-hidden />{tr("추가", "Add")}
          </button>
          <Cap className="min-w-[14rem] flex-1 leading-[18px] break-keep">
            {tr(
              "추가한 뒤 펼쳐서 ‘AI 초안’을 누르면 프롬프트 초안을 만들어 줘요. 영문 칸은 비워도 돼요.",
              "Expand an added agent and press AI Draft for a first prompt. The English fields can stay empty.",
            )}
          </Cap>
        </div>
      </WizardSection>

      <ChecklistPanel title={tr("확인할 것", "Checklist")} items={step3Checklist} />

      <div className={actionRow}>
        <button type="button" onClick={() => goToStep(2)} className={cn(btnSecondary, "mr-auto")}>
          {tr("이전", "Back")}
        </button>
        <button type="button" onClick={() => goToStep(4)} disabled={!agents.length || agents.some((agent) => !agent.prompt.trim())} className={btnPrimary}>
          {tr("다음", "Next")}
        </button>
      </div>
    </div>
  );
}
