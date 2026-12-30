import { useCallback, useEffect, useEffectEvent, useMemo, useRef, useState } from "react";
import type { Agent, CliProvider } from "../../types";
import type { DetailPending } from "./AgentOverlay";
import type { Translator } from "./types";
import * as api from "../../api";
import {
  dryRunSetupAgent,
  dryRunDuplicateAgent,
} from "../../api/agentsSetup";
import {
  CHANNEL_ID_RE,
  WIZARD_INPUT_STEPS,
  buildSetupBody,
  buildDuplicateBody,
  detectProviderSuffix,
  validateWizardStep,
  type WizardDraft,
} from "./setupWizardHelpers";

export type WizardMode = "create" | "duplicate";

export interface AgentSetupWizardProps {
  open: boolean;
  mode: WizardMode;
  sourceAgent?: Agent | null;
  pending?: DetailPending;
  onRetry?: () => void;
  locale: string;
  tr: Translator;
  onClose: () => void;
  onDone: () => void;
}

export const steps = [...WIZARD_INPUT_STEPS, "preview"] as const;

function setupReport(value: unknown): api.AgentSetupResponse | null {
  if (!value || typeof value !== "object") return null;
  const report = "setup" in value ? (value as api.AgentDuplicateResponse).setup : value;
  return Array.isArray((report as Partial<api.AgentSetupResponse>).errors) ? (report as api.AgentSetupResponse) : null;
}

export function buildDefaultDraft(sourceAgent?: Agent | null): WizardDraft {
  const sourceId = sourceAgent?.id ?? "";
  const fallbackId = sourceId ? `${sourceId}-copy` : "";
  return {
    agentId: fallbackId,
    name: sourceAgent ? `${sourceAgent.name} Copy` : "",
    nameKo: sourceAgent?.name_ko ? `${sourceAgent.name_ko} Copy` : "",
    provider: sourceAgent?.cli_provider ?? "codex",
    channelId: "",
    promptTemplatePath:
      sourceAgent?.prompt_path ?? "~/.adk/release/config/agents/_shared.prompt.md",
    promptContent: sourceAgent?.prompt_content ?? "",
    skillsText: "",
    cronEnabled: false,
    cronSpec: "0 9 * * 1-5",
  };
}

export function labelForStep(step: (typeof steps)[number], tr: Translator): string {
  switch (step) {
    case "role":
      return tr("역할", "Role");
    case "discord":
      return tr("Discord", "Discord");
    case "prompt":
      return tr("프롬프트", "Prompt");
    case "workspace":
      return tr("작업 폴더", "Workspace");
    case "cron":
      return tr("Cron", "Cron");
    case "preview":
      return tr("확인", "Confirm");
  }
}

export function useAgentSetupWizardState({
  open,
  mode,
  sourceAgent,
  onDone,
}: Pick<AgentSetupWizardProps, "open" | "mode" | "sourceAgent" | "onDone">) {
  const [stepIndex, setStepIndex] = useState(0);
  const [draft, setDraft] = useState<WizardDraft>(() => buildDefaultDraft(sourceAgent));
  const activeDraft = useRef(draft);
  const [preview, setPreview] = useState<api.AgentSetupResponse | null>(null);
  const [liveValidation, setLiveValidation] = useState<api.AgentSetupResponse | null>(null);
  const [liveValidationError, setLiveValidationError] = useState<string | null>(null);
  const [validating, setValidating] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ message: string; retry: "preview" | "confirm" } | null>(null);
  const [rollback, setRollback] = useState<api.AgentSetupResponse["rolled_back"]>([]);
  const [providerAuto, setProviderAuto] = useState<string | null>(null);
  const [channelName, setChannelName] = useState<string | null>(null);
  const providerTouchedRef = useRef(false);

  useEffect(() => {
    if (!open) return;
    setStepIndex(0);
    setDraft(buildDefaultDraft(sourceAgent));
    setProviderAuto(null);
    setChannelName(null);
    providerTouchedRef.current = false;
  }, [open, sourceAgent]);

  useEffect(() => {
    activeDraft.current = draft;
    setPreview(null);
    setError(null);
    setRollback([]);
  }, [draft]);

  useEffect(() => {
    if (!open) return;
    const channelId = draft.channelId.trim();
    if (!CHANNEL_ID_RE.test(channelId)) {
      setChannelName(null);
      return;
    }
    let cancelled = false;
    const timer = setTimeout(() => {
      api
        .getDiscordChannelInfo(channelId)
        .then((info) => {
          if (!cancelled) setChannelName(info.name ?? null);
        })
        .catch(() => {
          if (!cancelled) setChannelName(null);
        });
    }, 400);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [draft.channelId, open]);

  useEffect(() => {
    if (!open) return;
    const detection = detectProviderSuffix(channelName, draft.agentId);
    if (detection.provider && detection.suffix) {
      setProviderAuto(
        `${detection.suffix} → ${detection.provider} (${detection.source})`,
      );
      if (!providerTouchedRef.current && draft.provider !== detection.provider) {
        setDraft((prev) => ({ ...prev, provider: detection.provider as CliProvider }));
      }
    } else {
      setProviderAuto(null);
    }
  }, [channelName, draft.agentId, draft.provider, open]);

  const validationByStep = useMemo(() => {
    const valid = WIZARD_INPUT_STEPS.map((step) => validateWizardStep(step, draft, mode).valid);
    return [...valid, valid.every(Boolean)];
  }, [draft, mode]);
  const [roleValid, discordValid, promptValid] = validationByStep;
  const currentValid = validationByStep[stepIndex];
  const currentStep = steps[stepIndex];
  const readDraft = useEffectEvent(() => draft);

  useEffect(() => {
    setLiveValidation(null);
    setLiveValidationError(null);
    setValidating(false);
    if (!open || !roleValid || !discordValid || !promptValid) return;
    const snapshot = readDraft();
    let cancelled = false;
    const timer = setTimeout(() => {
      setValidating(true);
      const request =
        mode === "duplicate" && sourceAgent
          ? dryRunDuplicateAgent(sourceAgent.id, buildDuplicateBody(snapshot, true))
          : dryRunSetupAgent(buildSetupBody(snapshot, true));
      request
        .then((result) => {
          if (cancelled) return;
          setLiveValidation(setupReport(result));
          setLiveValidationError(null);
        })
        .catch((caught) => {
          if (cancelled) return;
          setLiveValidation(null);
          setLiveValidationError(
            caught instanceof Error ? caught.message : String(caught),
          );
        })
        .finally(() => {
          if (!cancelled) setValidating(false);
        });
    }, 500);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [
    open,
    mode,
    sourceAgent,
    draft.agentId,
    draft.channelId,
    draft.provider,
    draft.promptTemplatePath,
    draft.skillsText,
    roleValid,
    discordValid,
    promptValid,
  ]);

  const runPreview = useCallback(async () => {
    setBusy(true);
    setError(null);
    setRollback([]);
    try {
      const result =
        mode === "duplicate" && sourceAgent
          ? await api.duplicateAgent(sourceAgent.id, buildDuplicateBody(draft, true))
          : await api.setupAgent(buildSetupBody(draft, true));
      if (activeDraft.current === draft) setPreview(setupReport(result));
    } catch (caught) {
      if (activeDraft.current !== draft) return;
      setPreview(null);
      setError({ message: caught instanceof Error ? caught.message : String(caught), retry: "preview" });
    } finally {
      setBusy(false);
    }
  }, [draft, mode, sourceAgent]);

  const runConfirm = useCallback(async () => {
    setBusy(true);
    setError(null);
    setRollback([]);
    try {
      if (mode === "duplicate" && sourceAgent) {
        await api.duplicateAgent(sourceAgent.id, buildDuplicateBody(draft, false));
        if (draft.promptContent.trim()) {
          await api.updateAgent(draft.agentId.trim(), {
            prompt_content: draft.promptContent,
            auto_commit: false,
          });
        }
      } else {
        await api.setupAgent(buildSetupBody(draft, false));
        await api.updateAgent(draft.agentId.trim(), {
          name: draft.name.trim(),
          name_ko: draft.nameKo.trim() || draft.name.trim(),
          cli_provider: draft.provider,
          ...(draft.promptContent.trim() ? { prompt_content: draft.promptContent } : {}),
          auto_commit: false,
        });
      }
      onDone();
    } catch (caught) {
      setError({ message: caught instanceof Error ? caught.message : String(caught), retry: "confirm" });
      const report = setupReport(caught instanceof api.ApiRequestError ? caught.body : null);
      if (report) {
        setPreview(report);
        setRollback(report.rolled_back);
      }
    } finally {
      setBusy(false);
    }
  }, [draft, mode, onDone, sourceAgent]);

  return {
    stepIndex,
    setStepIndex,
    draft,
    setDraft,
    preview,
    liveValidation,
    liveValidationError,
    validating,
    busy,
    error,
    rollback,
    providerAuto,
    channelName,
    providerTouchedRef,
    validationByStep,
    currentValid,
    currentStep,
    runPreview,
    runConfirm,
  };
}
