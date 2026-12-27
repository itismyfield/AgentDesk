import { Bell, Moon, Palette, Search, Sun, WifiOff, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type Dispatch, type MouseEvent, type SetStateAction } from "react";
import { Cap, CardNote, CountBadge, Row, StatusDot } from "../components/common/KitPrimitives";
import { useProjectScope } from "../components/projects/workspaces";
import type { Notification } from "../components/NotificationCenter";
import { IconButton } from "../kit/free/icon-button-clean";
import { Kbd } from "../kit/free/kbd-clean";
import { RunningNow, type RunningNowLabels, type RunningNowTask } from "../kit/pro/running-now";
import { useI18n } from "../i18n";
import { DashboardLogout } from "./DashboardAuthGate";
import type { AppRouteEntry } from "./routes";
import { formatRelativeTime, notificationTone } from "./shellFormatting";
import type { ThemePreference } from "./themePreferences";

interface AppTopBarProps {
  currentRoute: AppRouteEntry | null;
  wsConnected: boolean;
  dismissNotification: (id: string) => void;
  isKo: boolean;
  isMobileViewport: boolean;
  headerZIndex: number;
  notificationBadgeCount: number;
  popoverZIndex: number;
  recentNotifications: Notification[];
  resolvedTheme: Exclude<ThemePreference, "auto">;
  runningTasks?: RunningNowTask[];
  agentsFailed?: boolean;
  onOpenRunningTask?: (taskId: string) => void;
  onStopRunningTask?: (taskId: string) => void;
  onViewAllRunning?: () => void;
  setShowCommandPalette: Dispatch<SetStateAction<boolean>>;
  setShowNotificationPanel: Dispatch<SetStateAction<boolean>>;
  setShowTweaksPanel: Dispatch<SetStateAction<boolean>>;
  showNotificationPanel: boolean;
  toggleShellTheme: () => void;
}

const FOCUS_CLASS = "focus-visible:outline-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))]";

const DESKTOP_ICON_BUTTON_STYLE = {
  "--size": "36px",
  "--icon": "16px",
  "--radius": "var(--r-sm)",
  "--ui-icbc-surface": "var(--bg-2)",
  "--ui-icbc-icon": "var(--fg)",
  "--ui-icbc-ink": "var(--fg)",
  "--ui-icbc-shadow": "inset 0 0 0 1px var(--line)",
  "--ui-icbc-shadow-hover":
    "inset 0 0 0 1px var(--line), inset 0 0 0 99px color-mix(in oklch, var(--fg) 5%, transparent)",
  "--ui-icbc-line": "var(--line)",
  "--ui-icbc-pressed": "var(--bg-3)",
  "--ui-icbc-focus": "var(--th-focus-ring, var(--accent))",
} as CSSProperties;

const PHONE_ICON_BUTTON_STYLE = {
  "--size": "44px",
  "--icon": "16px",
  "--radius": "var(--r-sm)",
  "--ui-icbc-icon": "var(--fg-dim)",
  "--ui-icbc-ink": "var(--fg)",
  "--ui-icbc-wash": "color-mix(in oklch, var(--fg) 5%, transparent)",
  "--ui-icbc-pressed": "var(--bg-3)",
  "--ui-icbc-focus": "var(--th-focus-ring, var(--accent))",
} as CSSProperties;

const SEARCH_KBD_STYLE = {
  "--ui-kbdc-bg": "transparent",
  "--ui-kbdc-edge": "var(--line)",
  "--h": "18px",
  "--pad": "5px",
  "--aui-radius-sm": "6px",
  "--aui-font": "var(--font-mono)",
  boxShadow: "inset 0 0 0 1px var(--line)",
  fontSize: "11px",
  color: "var(--fg-muted)",
} as CSSProperties;

const TOPBAR_COUNT_BADGE_STYLE = {
  "--h": "16px",
  padding: "0 4px",
  fontSize: "10px",
  fontWeight: 600,
  boxShadow: "0 0 0 2px var(--bg)",
} as CSSProperties;

const RUNNING_NOW_STYLE = {
  "--aui-running-now-tray-bg": "var(--bg-2)",
  "--aui-running-now-tray-hover-bg": "var(--bg-3)",
  "--aui-running-now-card-bg": "var(--bg-1)",
  "--aui-running-now-row-hover-bg": "var(--bg-2)",
  "--aui-running-now-button-hover-bg": "var(--bg-3)",
  "--aui-running-now-open-button-bg": "var(--bg-2)",
  "--aui-running-now-focus-ring": "var(--accent)",
} as CSSProperties;

export function AppTopBar({
  wsConnected,
  currentRoute,
  dismissNotification,
  isKo,
  isMobileViewport,
  headerZIndex,
  notificationBadgeCount,
  popoverZIndex,
  recentNotifications,
  resolvedTheme,
  runningTasks = [],
  agentsFailed = false,
  onOpenRunningTask,
  onStopRunningTask,
  onViewAllRunning,
  setShowCommandPalette,
  setShowNotificationPanel,
  setShowTweaksPanel,
  showNotificationPanel,
  toggleShellTheme,
}: AppTopBarProps) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const { t } = useI18n();
  const agentLoadFailure = t({ ko: "에이전트 목록을 불러오지 못했어요", en: "Could not load agents", ja: "エージェント一覧を読み込めませんでした", zh: "无法加载代理列表" });
  const routeLabel = currentRoute ? (isKo ? currentRoute.labelKo : currentRoute.labelEn) : tr("홈", "Home");
  const workspaceName = useProjectScope()?.workspace.name ?? "AgentDesk";
  const [runningOpen, setRunningOpen] = useState(false);
  const notificationRef = useRef<HTMLDivElement>(null);
  const bellButtonRef = useRef<HTMLButtonElement>(null);
  const notificationDialogRef = useRef<HTMLDivElement>(null);
  const notificationCloseRef = useRef<HTMLButtonElement>(null);
  const wasNotificationOpenRef = useRef(false);
  const shouldRestoreBellFocusRef = useRef(false);

  useEffect(() => {
    setRunningOpen(false);
  }, [currentRoute?.path]);

  useEffect(() => {
    const wasOpen = wasNotificationOpenRef.current;
    wasNotificationOpenRef.current = showNotificationPanel;
    if (!wasOpen && showNotificationPanel) {
      shouldRestoreBellFocusRef.current = false;
      notificationCloseRef.current?.focus({ preventScroll: true });
    } else if (wasOpen && !showNotificationPanel) {
      const shouldRestore =
        shouldRestoreBellFocusRef.current ||
        !document.activeElement ||
        document.activeElement === document.body ||
        Boolean(notificationRef.current?.contains(document.activeElement));
      shouldRestoreBellFocusRef.current = false;
      if (shouldRestore) {
        bellButtonRef.current?.focus({ preventScroll: true });
      }
    }
  }, [showNotificationPanel]);

  useEffect(() => {
    if (!showNotificationPanel) return undefined;
    const onPointerDown = (event: PointerEvent) => {
      if (!notificationRef.current?.contains(event.target as Node)) {
        setShowNotificationPanel(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        shouldRestoreBellFocusRef.current = true;
        setShowNotificationPanel(false);
        return;
      }
      if (event.key === "Tab") {
        const dialog = notificationDialogRef.current;
        if (!dialog) return;
        const focusable = Array.from(
          dialog.querySelectorAll<HTMLElement>(
            'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])',
          ),
        );
        if (focusable.length === 0) {
          event.preventDefault();
          return;
        }
        const first = focusable[0];
        const last = focusable[focusable.length - 1];
        const active = document.activeElement as HTMLElement | null;
        if (event.shiftKey) {
          if (!active || !dialog.contains(active) || active === first) {
            event.preventDefault();
            last.focus({ preventScroll: true });
          }
        } else if (!active || !dialog.contains(active) || active === last) {
          event.preventDefault();
          first.focus({ preventScroll: true });
        }
      }
    };
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [setShowNotificationPanel, showNotificationPanel]);

  const themeLabel = tr(
    resolvedTheme === "dark" ? "밝은 화면으로 전환" : "어두운 화면으로 전환",
    resolvedTheme === "dark" ? "Switch to light theme" : "Switch to dark theme",
  );
  const iconButtonVariant = "ghost";
  const iconButtonStyle = isMobileViewport ? PHONE_ICON_BUTTON_STYLE : DESKTOP_ICON_BUTTON_STYLE;
  const notificationLabel =
    notificationBadgeCount > 0
      ? tr(`알림 ${notificationBadgeCount}개`, `${notificationBadgeCount} notifications`)
      : tr("알림", "Notifications");

  const runningLabels = useMemo<Partial<RunningNowLabels>>(
    () => ({
      title: tr("실시간 실행 중", "Running now"),
      running: isMobileViewport ? "" : tr("작업 중", "Running"),
      waitingOne: isMobileViewport ? "" : tr("기다림", "Waiting"),
      waitingMany: isMobileViewport ? "" : tr("기다림", "Waiting"),
      paused: tr("멈춤", "Paused"),
      done: tr("끝남", "Done"),
      open: tr("열기", "Open"),
      pause: tr("응답 중단", "Stop turn"),
      resume: tr("재개", "Resume"),
      empty: agentsFailed ? agentLoadFailure : tr("지금 일하는 에이전트가 없어요.", "No agents or lanes are running right now."),
      idle: agentsFailed ? (isMobileViewport ? t({ ko: "조회 실패", en: "Load failed", ja: "取得失敗", zh: "加载失败" }) : agentLoadFailure)
        : isMobileViewport ? "0" : tr("실행 없음", "0 running"),
      viewAll:
        currentRoute?.id === "home"
          ? tr("에이전트에서 모두 보기", "See all in Agents")
          : tr("홈에서 모두 보기", "See all on Home"),
      close: tr("닫기", "Close"),
      steps: (done, total) => tr(`단계 ${done}/${total} 완료`, `Step ${done}/${total} done`),
    }),
    [currentRoute?.id, isMobileViewport, tr, agentsFailed, agentLoadFailure, t],
  );

  const openCommandPalette = (event: MouseEvent<HTMLButtonElement>) => {
    event.currentTarget.focus();
    setRunningOpen(false);
    setShowCommandPalette(true);
  };

  const openRunningTaskHandler = onOpenRunningTask ?? (onViewAllRunning ? () => onViewAllRunning() : undefined);

  return (
    <header
      data-testid="topbar"
      className="relative shrink-0 bg-[var(--bg)] sm:border-b sm:border-[var(--line-soft)]"
      style={{ zIndex: headerZIndex }}
    >
      <div className={`flex w-full items-center ${isMobileViewport ? "h-14 gap-1 pr-2 pl-4" : "h-12 gap-1.5 pr-3 pl-6"}`}>
        {isMobileViewport ? (
          <h1
            data-testid="topbar-title"
            className="m-0 min-w-0 flex-1 truncate text-[19px] leading-7 font-semibold tracking-[-0.015em] text-[var(--fg)]"
          >
            {routeLabel}
          </h1>
        ) : (
          <div
            data-testid="topbar-breadcrumb"
            className="flex min-w-0 flex-1 items-center gap-2 truncate text-[13px] leading-5 text-[var(--fg-muted)]"
          >
            <span className="sr-only">{routeLabel}</span>
            <span aria-hidden className="shrink-0">{workspaceName}</span>
            <span aria-hidden className="shrink-0 text-[var(--fg-faint)]">/</span>
            <span aria-hidden className="truncate font-medium text-[var(--fg)]">{routeLabel}</span>
          </div>
        )}

        <div data-testid="topbar-running-now" className="flex shrink-0 items-center">
          <RunningNow
            tasks={runningTasks}
            open={runningOpen}
            onOpenChange={(next) => {
              setRunningOpen(next);
              if (next) {
                setShowNotificationPanel(false);
                setShowTweaksPanel(false);
              }
            }}
            align="end"
            labels={runningLabels}
            onOpenTask={
              openRunningTaskHandler
                ? (taskId) => {
                    setRunningOpen(false);
                    openRunningTaskHandler(taskId);
                  }
                : undefined
            }
            onPause={
              onStopRunningTask
                ? (taskId) => {
                    setRunningOpen(false);
                    onStopRunningTask(taskId);
                  }
                : undefined
            }
            onViewAll={
              onViewAllRunning
                ? () => {
                    setRunningOpen(false);
                    onViewAllRunning();
                  }
                : undefined
            }
            style={RUNNING_NOW_STYLE}
          />
        </div>

        {isMobileViewport ? (
          <IconButton
            data-testid="topbar-search"
            variant="ghost"
            label={tr("찾기", "Search")}
            icon={<Search />}
            style={PHONE_ICON_BUTTON_STYLE}
            onClick={openCommandPalette}
          />
        ) : (
          <button
            type="button"
            data-testid="topbar-search"
            onClick={openCommandPalette}
            aria-keyshortcuts="Meta+K Control+K"
            className={`flex h-8 w-[220px] min-w-0 shrink items-center gap-2 rounded-[var(--r-sm)] border border-[var(--line-soft)] bg-[var(--bg-1)] px-2.5 text-[13px] leading-5 text-[var(--fg-muted)] transition-colors hover:bg-[var(--bg-3)] lg:w-[280px] pointer-coarse:h-11 ${FOCUS_CLASS}`}
          >
            <Search size={16} aria-hidden className="shrink-0" />
            <span className="min-w-0 flex-1 truncate text-left">{tr("찾기", "Search")}</span>
            <Kbd keys={["mod", "K"]} style={SEARCH_KBD_STYLE} aria-hidden="true" />
          </button>
        )}

        <DashboardLogout />

        {!isMobileViewport ? (
          <IconButton
            variant="ghost"
            label={themeLabel}
            icon={resolvedTheme === "dark" ? <Sun /> : <Moon />}
            style={DESKTOP_ICON_BUTTON_STYLE}
            className="pointer-coarse:[--size:44px]!"
            onClick={toggleShellTheme}
          />
        ) : null}

        <div ref={notificationRef} className="relative flex shrink-0">
          <IconButton
            ref={bellButtonRef}
            variant={iconButtonVariant}
            label={notificationLabel}
            aria-expanded={showNotificationPanel}
            icon={<Bell />}
            style={iconButtonStyle}
            className={!isMobileViewport ? "pointer-coarse:[--size:44px]!" : undefined}
            onClick={() => {
              setRunningOpen(false);
              setShowNotificationPanel((prev) => {
                if (!prev) setShowTweaksPanel(false);
                return !prev;
              });
            }}
          />
          {notificationBadgeCount > 0 ? (
            <span aria-hidden className="pointer-events-none absolute -top-1 -right-1 flex">
              <CountBadge count={notificationBadgeCount} max={9} tone="warn" style={TOPBAR_COUNT_BADGE_STYLE} />
            </span>
          ) : null}

          {showNotificationPanel ? (
            <>
              <div
                aria-hidden="true"
                className="fixed inset-0 bg-black/25 sm:hidden"
                style={{ zIndex: popoverZIndex - 1 }}
                onClick={() => {
                  shouldRestoreBellFocusRef.current = true;
                  setShowNotificationPanel(false);
                }}
              />
              <div
                ref={notificationDialogRef}
                role="dialog"
                aria-label={tr("알림", "Notifications")}
                className="fixed inset-x-4 top-16 max-h-[calc(100dvh-10rem)] overflow-auto rounded-[var(--r-md)] border border-[var(--line-soft)] bg-[var(--bg-2)] text-[var(--fg)] shadow-[var(--shadow-md)] sm:absolute sm:inset-x-auto sm:top-11 sm:right-0 sm:w-[22rem]"
                style={{ zIndex: popoverZIndex }}
              >
                <div className="flex items-center justify-between gap-3 px-4 py-3">
                  <div className="min-w-0">
                    <div className="text-sm leading-5 font-semibold text-[var(--fg)]">
                      {tr("알림", "Notifications")}
                    </div>
                    <Cap className="block">
                      {tr("최근 1분 동안의 이벤트", "Events from the last minute")}
                    </Cap>
                  </div>
                  <IconButton
                    ref={notificationCloseRef}
                    variant="ghost"
                    label={tr("알림 창 닫기", "Close notification panel")}
                    icon={<X />}
                    style={PHONE_ICON_BUTTON_STYLE}
                    onClick={() => {
                      shouldRestoreBellFocusRef.current = true;
                      setShowNotificationPanel(false);
                    }}
                  />
                </div>

                {recentNotifications.length === 0 ? (
                  <CardNote>{tr("새 알림이 없어요.", "No recent notifications.")}</CardNote>
                ) : (
                  <div>
                    {recentNotifications.map((notification) => (
                      <Row key={notification.id} className="items-start border-t border-[var(--line-soft)] first:border-t">
                        <StatusDot tone={notificationTone(notification.type)} className="mt-1.5" />
                        <div className="min-w-0 flex-1">
                          <div className="text-sm leading-5 text-[var(--fg)]">{notification.message}</div>
                          <Cap className="mt-1 block">{formatRelativeTime(notification.ts, isKo)}</Cap>
                        </div>
                        <IconButton
                          variant="ghost"
                          label={tr("알림 지우기", "Dismiss notification")}
                          icon={<X />}
                          style={PHONE_ICON_BUTTON_STYLE}
                          className="shrink-0"
                          onClick={() => dismissNotification(notification.id)}
                        />
                      </Row>
                    ))}
                  </div>
                )}
              </div>
            </>
          ) : null}
        </div>

        {!isMobileViewport ? (
          <IconButton
            variant="ghost"
            label={tr("화면 꾸미기", "Appearance")}
            icon={<Palette />}
            style={DESKTOP_ICON_BUTTON_STYLE}
            className="pointer-coarse:[--size:44px]!"
            onClick={() => {
              setRunningOpen(false);
              setShowTweaksPanel((prev) => {
                if (!prev) setShowNotificationPanel(false);
                return !prev;
              });
            }}
          />
        ) : null}
      </div>
      {!wsConnected ? (
        <div
          data-testid="connection-status"
          role="status"
          className="flex w-full items-start gap-2 border-t border-[var(--line-soft)] px-4 py-2 text-xs leading-5 text-[var(--warn)] sm:px-6"
        >
          <WifiOff size={14} className="mt-0.5 shrink-0" aria-hidden="true" />
          <span>{tr("서버 연결 끊김 · 다시 연결하고 있어요.", "Server disconnected · Reconnecting.")}</span>
        </div>
      ) : null}
    </header>
  );
}
