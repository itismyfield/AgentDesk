import { useEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import {
  authenticationUnavailable, beginAuthentication, credentialScope, getAuthSnapshot,
  requireAuthentication, resolveAuthentication, subscribeAuth,
} from "../api/authState";
import { getDashboardSession } from "../api/dashboardAuth";
import { useI18n } from "../i18n";
import { CURRENT_PASSWORD_INPUT_SEMANTICS } from "../lib/credentialInputSemantics";
import { pollWhileVisible } from "../lib/pollWhileVisible";

const RECONNECT_MS = 5_000;
const reconnect = () => beginAuthentication(credentialScope().token);

function localizeAuthMessage(message: string, tr: (ko: string, en: string) => string): string {
  switch (message) {
    case "서버 토큰으로 로그인해 주세요.":
      return tr("서버 토큰으로 로그인해 주세요.", "Sign in with your server token.");
    case "서버 토큰을 확인해 주세요.":
      return tr("서버 토큰을 확인해 주세요.", "Check your server token.");
    case "로그아웃했어요.":
      return tr("로그아웃했어요.", "Signed out.");
    default:
      return message;
  }
}

export function DashboardAuthGate({ children }: { children: ReactNode }) {
  const auth = useSyncExternalStore(subscribeAuth, getAuthSnapshot);
  const [input, setInput] = useState("");
  const [lost, setLost] = useState(false);
  const i18n = useI18n();
  const isKo = i18n.__fromProvider ? i18n.language === "ko" : true;
  const tr = (ko: string, en: string) => (isKo ? ko : en);
  useEffect(() => {
    if (auth.phase !== "checking") return;
    const controller = new AbortController();
    void getDashboardSession(controller.signal).then((session) => {
      resolveAuthentication(auth.generation, session.authenticated, session.auth_enabled);
    }).catch(() => {
      if (!controller.signal.aborted) authenticationUnavailable(auth.generation);
    });
    return () => controller.abort();
  }, [auth.generation, auth.phase]);

  useEffect(() => {
    if (auth.phase !== "checking") setLost(auth.phase === "unavailable");
    return auth.phase === "unavailable" ? pollWhileVisible(reconnect, RECONNECT_MS) : undefined;
  }, [auth.phase]);

  if (auth.phase === "authenticated") return <>{children}</>;
  if (auth.phase !== "required") return (
    <main className="grid min-h-dvh place-content-center justify-items-center gap-3 bg-[var(--bg)] p-5 text-center text-[var(--fg)]">
      <p role="status" className="m-0 text-sm text-[var(--fg-dim)]">
        {lost || auth.phase === "unavailable"
          ? tr("서버에 연결할 수 없어요. 서버가 돌아오면 바로 이어서 열어요.", "Cannot reach the server. This page opens as soon as it is back.")
          : tr("서버에 연결하는 중이에요.", "Connecting to the server.")}
      </p>
      {lost || auth.phase === "unavailable" ? (
        <button type="button" onClick={reconnect} disabled={auth.phase === "checking"}
          className="min-h-11 rounded-[var(--r-sm)] border border-[var(--line)] bg-transparent px-4 text-sm text-[var(--fg)] hover:bg-[var(--bg-1)]">
          {tr("지금 다시 연결", "Reconnect now")}
        </button>
      ) : null}
    </main>
  );
  return (
    <main className="flex min-h-dvh items-center justify-center bg-[var(--bg)] p-5 text-[var(--fg)]">
      <form className="w-full max-w-sm rounded-[var(--r-lg)] border border-[var(--line-soft)] bg-[var(--bg-2)] p-6 text-[var(--fg)]"
        onSubmit={(event) => { event.preventDefault(); beginAuthentication(input); setInput(""); }}>
        <h1 className="mb-3 text-xl font-semibold">{tr("AgentDesk 로그인", "Sign in to AgentDesk")}</h1>
        <p className="mb-5 text-sm text-[var(--fg-muted)]" role="status">
          {localizeAuthMessage(auth.message, tr)}
        </p>
        <label className="mb-2 block text-sm" htmlFor="dashboard-token">{tr("서버 토큰", "Server token")}</label>
        <input id="dashboard-token" type="password" {...CURRENT_PASSWORD_INPUT_SEMANTICS}
          className="mb-4 w-full rounded border border-[var(--line)] bg-[var(--bg)] p-3 text-[var(--fg)]"
          value={input} onChange={(event) => setInput(event.target.value)}
          required />
        <button type="submit"
          className="min-h-11 w-full rounded-[var(--r-sm)] bg-[var(--accent)] px-4 py-3 font-medium text-[var(--accent-ink)]">
          {tr("로그인", "Sign in")}
        </button>
        <p className="mt-4 text-xs leading-relaxed text-[var(--fg-muted)]">
          {tr(
            "토큰은 이 탭에서만 써요. 새로고침하면 다시 로그인해야 해요.",
            "The token stays in this tab only. Reloading the page requires signing in again.",
          )}
        </p>
      </form>
    </main>
  );
}

export function DashboardLogout() {
  const auth = useSyncExternalStore(subscribeAuth, getAuthSnapshot);
  const i18n = useI18n();
  const isKo = i18n.__fromProvider ? i18n.language === "ko" : true;
  const tr = (ko: string, en: string) => (isKo ? ko : en);
  if (!auth.authEnabled) return null;
  return <button type="button" onClick={() => requireAuthentication("로그아웃했어요.")}
    className="min-h-11 rounded-[var(--r-sm)] border border-th-border px-3 text-xs text-th-text-secondary min-[900px]:min-h-9 max-[899px]:min-h-11 pointer-coarse:min-h-11"
    title={tr("이 탭의 토큰과 데이터를 지워요", "Clear token and data in this tab")}>{tr("로그아웃", "Sign out")}</button>;
}
