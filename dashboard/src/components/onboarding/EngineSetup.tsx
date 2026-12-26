import { type Dispatch, type SetStateAction, useCallback, useEffect, useState } from "react";

import type { CoreEngineUsability, EngineInstall, OnboardingEnginesResponse, OnboardingProgram } from "../../api/generated/dashboardResponses";
import { request } from "../../api/httpClient";
import { Cap, type DotTone } from "../common/KitPrimitives";
import { SettingsNotice } from "../settings/SettingsPrimitives";
import { postOptions } from "./OnboardingWizardActions";
import { STATUS_LIST, StatusRow, WizardSection } from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

const STATE: Record<CoreEngineUsability["state"], [DotTone, string, string]> = {
  usable: ["ok", "쓸 수 있음", "Ready"],
  absent: ["neutral", "없음", "Not installed"],
  unanswered: ["warn", "답하지 않음", "Not responding"],
};

const usable = (found: OnboardingEnginesResponse, engine: string | null) =>
  found.engines.some((item) => item.engine === engine && item.usability.state === "usable");

export type EngineSetup = NonNullable<ReturnType<typeof useEngineSetup>>;

export function useEngineSetup(enabled: boolean, engine: string | null, setEngine: Dispatch<SetStateAction<string | null>>) {
  const [found, setFound] = useState<OnboardingEnginesResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const ready = Boolean(!busy && found && (found.step === "not_required" || usable(found, engine))
    && found.programs.some((item) => item.required)
    && found.programs.every((item) => !item.required || item.state === "ready"));

  const load = useCallback(async (install?: string) => {
    setBusy(true);
    setError("");
    try {
      if (install) {
        const options = { ...postOptions({ engine: install }), timeoutMs: 11 * 60_000 };
        const done = await request("/api/onboarding/install-engine", options, "OnboardingEngineInstallResponse");
        if (done.error) return setError(done.error);
      }
      setFound(null);
      const next = await request("/api/onboarding/engines", { suppressErrorToast: true, timeoutMs: 60_000, maxRetries: 0 }, "OnboardingEnginesResponse");
      setFound(next);
      setEngine((picked) => usable(next, picked) ? picked : next.selected);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }, [setEngine]);

  useEffect(() => {
    if (enabled) void load();
  }, [enabled, load]);

  return enabled ? { found, engine, setEngine, ready, busy, error, load } : null;
}

function InstallAction({ install, id, setup, button, tr }: { install: EngineInstall; id: string; setup: EngineSetup; button: string; tr: Tr }) {
  return install.kind === "open" ? (
    <a href={install.value} target="_blank" rel="noreferrer" className={`${button} mt-2`}>{tr("공식 받는 곳 열기", "Open the official download page")}</a>
  ) : (
    <>
      <code className="mt-2 block text-xs [overflow-wrap:anywhere]">{install.value}</code>
      <button type="button" disabled={setup.busy} onClick={() => void setup.load(id)} className={`${button} mt-2`}>{tr("이 명령으로 설치", "Run this command")}</button>
    </>
  );
}

const PROGRAM_STATE: Record<OnboardingProgram["state"], [DotTone, string, string]> = {
  ready: ["ok", "쓸 수 있음", "Ready"],
  missing: ["neutral", "없음", "Not installed"],
  login_required: ["warn", "로그인 필요", "Login required"],
  unavailable: ["warn", "쓸 수 없음", "Unavailable"],
};

function ProgramSection({ setup, required, button, tr }: { setup: EngineSetup; required: boolean; button: string; tr: Tr }) {
  const items = setup.found?.programs.filter((item) => item.required === required && (required || item.state !== "ready")) ?? [];
  if (!items.length) return null;
  return (
    <WizardSection title={required ? tr("필수 프로그램", "Required programs") : tr("권유 프로그램", "Recommended programs")}>
      {!required && <Cap>{tr("필요한 기능만 골라 설치하거나 모두 건너뛸 수 있어요.", "Install only the features you want, or skip all of them.")}</Cap>}
      <ul className={STATUS_LIST}>
        {items.map(({ id, name, note, state, install, manual }) => {
          const [tone, ko, en] = PROGRAM_STATE[state];
          return <StatusRow key={id} tone={tone} name={name} state={state} label={tr(ko, en)} lines={manual ? [note, manual] : [note]}>
            {(state === "missing" || (required && state !== "ready" && install.kind === "open")) && <InstallAction install={install} id={id} setup={setup} button={button} tr={tr} />}
          </StatusRow>;
        })}
      </ul>
    </WizardSection>
  );
}

export function EngineSection({ setup, button, tr }: { setup: EngineSetup; button: string; tr: Tr }) {
  const { found, engine, setEngine, busy, error } = setup;
  const guide = found && {
    not_required: null,
    chosen: tr(`${found.selected} 하나만 쓸 수 있어 기본 엔진으로 정했어요.`, `Only ${found.selected} is ready, so it is the default.`),
    ask: tr("새 채널이 쓸 엔진을 골라 주세요. 이미 쓰던 채널은 그대로예요.", "Pick the engine for new channels. Existing channels keep theirs."),
    recheck: tr("엔진이 설치돼 있지만 답하지 않아요. 아래 오류를 해결한 뒤 다시 확인해 주세요.", "The engine is installed but not responding. Fix the error below, then re-check."),
    install: tr("쓸 수 있는 엔진이 없어요. 하나를 설치해 주세요.", "No engine is ready. Install one."),
  }[found.step];
  return (
    <>
    <ProgramSection setup={setup} required button={button} tr={tr} />
    {found?.step !== "not_required" && <WizardSection title={tr("터미널 엔진", "Terminal engine")}>
      <Cap role="status">{busy ? tr("확인 중…", "Checking...") : guide}</Cap>
      <ul className={STATUS_LIST}>
        {found?.engines.map(({ engine: id, note, usability, install }) => {
          const [tone, ko, en] = STATE[usability.state];
          const name = found.step === "ask" && usability.state === "usable"
            ? <label><input type="radio" name="engine" value={id} checked={engine === id} onChange={() => setEngine(id)} className="mr-2 accent-[var(--accent)]" />{id}</label>
            : id;
          return (
            <StatusRow key={id} tone={tone} name={name} state={usability.state} label={tr(ko, en)}
              lines={usability.state === "unanswered" ? [note, usability.error] : [note]}>
              {found.step === "install" && <InstallAction install={install} id={id} setup={setup} button={button} tr={tr} />}
            </StatusRow>
          );
        })}
      </ul>
      {error ? <SettingsNotice tone="warn">{tr("하지 못했어요. 다시 누르거나 위 명령을 터미널에서 실행해 주세요.", "That failed. Retry, or run the command above in a terminal.")}<br />{error}</SettingsNotice> : null}
    </WizardSection>}
    <ProgramSection setup={setup} required={false} button={button} tr={tr} />
    </>
  );
}
