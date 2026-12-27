import type {
  AgentDef,
  ChannelAssignment,
  ProviderBotEntry,
  OnboardingResumeState,
  ProviderStatus,
} from "../onboardingDraft";
import { TEMPLATES } from "./templates";
import type {
  ChecklistItem,
  CompletionChecklistItem,
  StepStatusItem,
} from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

interface BuildOnboardingWizardDerivedArgs {
  agents: AgentDef[];
  agentsReady: boolean;
  commandReady: boolean;
  channelAssignments: ChannelAssignment[];
  channelAssignmentsReady: boolean;
  providerBots: ProviderBotEntry[];
  providerBotsReady: boolean;
  completionChecklist: CompletionChecklistItem[] | null;
  completionReady: boolean;
  requiredProgramsReady: boolean;
  customAgentsReady: boolean;
  hasExistingSetup: boolean;
  hasSelectedGuild: boolean;
  isKo: boolean;
  newChannelCount: number;
  notifyReady: boolean;
  notifyToken: string;
  ownerId: string;
  ownerIdValid: boolean;
  overwriteAcknowledged: boolean;
  providerStatuses: Record<string, ProviderStatus>;
  resumeState: OnboardingResumeState;
  selectedTemplate: string | null;
  step: number;
  tr: Tr;
  uniqueProviders: Array<ProviderBotEntry["provider"]>;
  validatedProviderCount: number;
}

export interface OnboardingWizardDerived {
  applySummary: Array<{ key: string; label: string; detail: string }>;
  draftNoticeDetail: string;
  draftNoticeTitle: string;
  step1Checklist: ChecklistItem[];
  step3Checklist: ChecklistItem[];
  step4Checklist: ChecklistItem[];
  step5Checklist: ChecklistItem[];
  stepStatusItems: StepStatusItem[];
}

export function buildOnboardingWizardDerived({
  agents,
  agentsReady,
  commandReady,
  channelAssignments,
  channelAssignmentsReady,
  providerBots,
  providerBotsReady,
  completionChecklist,
  completionReady,
  requiredProgramsReady,
  customAgentsReady,
  hasExistingSetup,
  hasSelectedGuild,
  newChannelCount,
  notifyReady,
  ownerIdValid,
  overwriteAcknowledged,
  providerStatuses,
  resumeState,
  selectedTemplate,
  step,
  tr,
  uniqueProviders,
  validatedProviderCount,
}: BuildOnboardingWizardDerivedArgs): OnboardingWizardDerived {
  const selectedTemplateInfo =
    TEMPLATES.find((template) => template.key === selectedTemplate) ?? null;
  const hasCustomAgents = agents.some((agent) => agent.custom);
  const step1Checklist: ChecklistItem[] = [
    {
      key: "provider-bots",
      label: tr("AI 서비스 봇 확인", "Provider bots validated"),
      ok: providerBotsReady,
      detail: tr(
        `${validatedProviderCount}/${providerBots.length}개 토큰을 확인했어요.`,
        `${validatedProviderCount}/${providerBots.length} provider bot tokens are validated.`,
      ),
    },
    {
      key: "command-bot",
      label: tr("커맨드 봇 검증", "Command bot validated"),
      ok: commandReady,
      detail: tr(
        "커맨드 봇이 없으면 Discord 채널을 만들 수 없어요.",
        "Without the command bot, real Discord channel setup cannot run.",
      ),
    },
    {
      key: "notify-bot",
      label: tr("알림 봇 (선택)", "Notification bot status"),
      ok: notifyReady,
      detail: tr("아직 확인되지 않은 토큰이에요. 토큰 검증을 눌러 주세요.", "This token is not validated yet. Validate the tokens."),
    },
  ];

  const step2Ready = requiredProgramsReady && uniqueProviders.every((provider) => {
    const status = providerStatuses[provider];
    return status?.installed && status.logged_in && status.install && status.login;
  });

  const step3Checklist: ChecklistItem[] = [
    {
      key: "preset",
      label: tr("에이전트 고르기", "Role preset or custom team selected"),
      ok: agents.length > 0,
      detail: selectedTemplateInfo
        ? tr(
            `${selectedTemplateInfo.name} 팀으로 에이전트 ${agents.length}개를 골랐어요.`,
            `${selectedTemplateInfo.nameEn} preset selected with ${agents.length} agents.`,
          )
        : tr(
            `직접 추가한 에이전트 ${agents.length}개예요.`,
            `${agents.length} custom agents configured manually.`,
          ),
    },
    {
      key: "prompts",
      label: tr("모든 에이전트의 프롬프트", "All agent prompts prepared"),
      ok: agentsReady,
      detail: tr("비어 있는 프롬프트를 채워야 설정을 마칠 수 있어요.", "Blank system prompts block completion."),
    },
    {
      key: "custom-guidance",
      label: tr("직접 추가한 에이전트의 설명", "Custom agent descriptions ready"),
      ok: customAgentsReady,
      detail:
        !hasCustomAgents
          ? tr("직접 추가한 에이전트가 없어요.", "Only preset agents are in use right now.")
          : tr("이름과 설명을 채우면 AI 초안이 더 정확해져요.", "Fill in custom agent names and descriptions for better AI prompt drafts."),
    },
  ];

  const step4Checklist: ChecklistItem[] = [
    {
      key: "guild",
      label: tr("Discord 서버 선택", "Discord server selected"),
      ok: hasSelectedGuild,
      detail: tr("채널을 만들려면 Discord 서버를 골라야 해요.", "Selecting a Discord server is required for real channel setup."),
    },
    {
      key: "assignments",
      label: tr("에이전트별 채널", "Agent-to-channel mapping ready"),
      ok: channelAssignmentsReady,
      detail: tr("모든 에이전트에 채널을 정해 주세요.", "Each agent needs a channel name or existing channel."),
    },
    {
      key: "new-channels",
      label: tr("새 채널 만들기", "New channel creation ready"),
      ok: newChannelCount === 0 || commandReady,
      detail: tr(
        `설정을 마칠 때 채널 ${newChannelCount}개를 만들어요. 먼저 커맨드 봇을 확인해 주세요.`,
        `${newChannelCount} channels will be created automatically on completion.`,
      ),
    },
  ];

  const step5Checklist: ChecklistItem[] = [
    {
      key: "owner-id",
      label: tr("소유자 ID 형식", "Owner ID format"),
      ok: ownerIdValid,
      detail: tr("17~20자리 숫자인지 확인해 주세요.", "Enter the 17-20 digit Discord user ID."),
    },
    {
      key: "apply-ready",
      label: tr("앞 단계 모두 끝내기", "Ready to apply real setup"),
      ok: completionReady,
      detail: tr("아직 끝나지 않은 단계가 있어서 설정을 마칠 수 없어요.", "A previous step is still failing, so completion is blocked."),
    },
    ...(hasExistingSetup
      ? [
          {
            key: "rerun-overwrite",
            label: tr("기존 설정 변경 동의", "Rerun overwrite acknowledgement"),
            ok: overwriteAcknowledged,
            detail: tr(
              "위 확인란에 동의해야 설정을 마칠 수 있어요.",
              "The current API does not prefill the existing agent layout. Completion requires acknowledging that the same role IDs may be applied again.",
            ),
          },
        ]
      : []),
  ];

  const stepStatusFor = (stepNumber: number, ok: boolean): StepStatusItem["status"] => {
    if (step === stepNumber) return "active";
    if (step > stepNumber) return ok ? "complete" : "blocked";
    return "pending";
  };
  const stepStatusItems: StepStatusItem[] = [
    { step: 1, label: tr("봇", "Bots"), status: stepStatusFor(1, step1Checklist.every((item) => item.ok)) },
    { step: 2, label: tr("AI 서비스", "Providers"), status: stepStatusFor(2, step2Ready) },
    { step: 3, label: tr("에이전트", "Agents"), status: stepStatusFor(3, step3Checklist.every((item) => item.ok)) },
    { step: 4, label: tr("채널", "Channels"), status: stepStatusFor(4, step4Checklist.every((item) => item.ok)) },
    {
      step: 5,
      label: tr("적용", "Apply"),
      status: stepStatusFor(5, (completionChecklist ?? step5Checklist).every((item) => item.ok)),
    },
  ];

  const applySummary = [
    {
      key: "channels",
      label: tr("Discord 채널", "Discord channels"),
      detail: hasSelectedGuild
        ? tr(
            `에이전트 ${channelAssignments.length}개를 채널에 잇고 새 채널 ${newChannelCount}개를 만들어요. 네트워크 오류가 났다면 다시 하기 전에 Discord에 채널이 이미 생겼는지 확인해 주세요.`,
            `Applies ${channelAssignments.length} agent channel mappings and creates ${newChannelCount} new channels on completion. After a network error, check whether some channels were already created in Discord before retrying.`,
          )
        : tr(
            "서버를 골라야 채널을 만들거나 이을 수 있어요.",
            "Select a server before real channel creation and existing-channel reuse can be finalized.",
          ),
    },
    {
      key: "settings",
      label: tr("설정 저장", "Settings write"),
      detail: tr(
        "소유자, 봇, AI 서비스 구성을 서버에 저장해요.",
        "Writes the owner ID, provider/command bot, and provider wiring to the server.",
      ),
    },
    {
      key: "verification",
      label: tr("저장 결과 확인", "Post-apply verification"),
      detail: tr(
        "서버가 저장된 설정을 확인한 뒤에 결과를 보여 줘요.",
        "A success response arrives only after settings artifacts are verified. The current checklist is a summary of creation/verification, not a read-back diff.",
      ),
    },
  ];

  const draftNoticeTitle =
    resumeState === "partial_apply"
      ? tr("중간에 멈춘 설정을 불러왔어요", "Restored the onboarding state from a partial apply.")
      : tr("지난번에 하던 설정을 불러왔어요", "Restored your saved onboarding progress.");
  const draftNoticeDetail =
    resumeState === "partial_apply"
      ? tr(
          "같은 내용으로 다시 마치면 이미 만든 Discord 채널을 이어서 써요.",
          "A previous apply stopped mid-flight. Re-running completion with the same setup will continue from the saved draft and any Discord channels that were already created.",
        )
      : tr(
          "토큰은 다시 넣어야 할 수 있어요.",
          "You can resume from the server-side draft even after switching browsers or refreshing. Clear the draft if you want to start over.",
        );

  return {
    applySummary,
    draftNoticeDetail,
    draftNoticeTitle,
    step1Checklist,
    step3Checklist,
    step4Checklist,
    step5Checklist,
    stepStatusItems,
  };
}
