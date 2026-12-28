// @vitest-environment happy-dom
import { act, Profiler } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AgentNowSection } from "../../components/agent-manager/AgentInfoProfileSections";
import type { MonitorView } from "../../components/home/homeModel";
import type { Agent } from "../../types";
import { AgentMonitor, type AgentMonitorStep } from "./agent-monitor";

const BASE_AGENT: Agent = {
  id: "agent-1",
  name: "Worker",
  name_ko: "워커",
  avatar_emoji: "🤖",
  personality: null,
  status: "working",
  stats_tasks_done: 3,
  stats_tokens: 100,
  created_at: 1_700_000_000_000,
};

const tr = (_ko: string, en: string) => en;

function readClock(container: HTMLElement): string {
  const el = container.querySelector(".aui-agent-monitor-clock");
  return (el?.textContent ?? "").replace(/.*(\d+:\d{2}(?::\d{2})?).*/, "$1").trim();
}

describe("AgentMonitor clock cadence and visibility pause", () => {
  let container: HTMLDivElement;
  let root: Root;
  let hidden = false;

  beforeEach(() => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-11-25T00:00:00Z"));
    hidden = false;
    Object.defineProperty(document, "hidden", {
      configurable: true,
      get: () => hidden,
    });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("ticks fallback clock at 1 Hz when visible, 0 Hz when hidden, and syncs immediately on resume", async () => {
    const setIntervalSpy = vi.spyOn(window, "setInterval");
    const clearIntervalSpy = vi.spyOn(window, "clearInterval");
    let totalRenders = 0;
    let updateRenders = 0;
    const onRender = (_id: string, phase: string) => {
      totalRenders += 1;
      if (phase === "update") updateRenders += 1;
    };
    const started = Date.now();
    const steps: AgentMonitorStep[] = [
      { id: "s1", label: "Read config", status: "done", kind: "read", duration: 1_200 },
      { id: "s2", label: "Run tests", status: "running", kind: "run", started },
    ];

    await act(async () => {
      root.render(
        <Profiler id="monitor" onRender={onRender}>
          <AgentMonitor status="running" agent={{ name: "Worker" }} steps={steps} started={started} />
        </Profiler>,
      );
    });

    expect(setIntervalSpy).toHaveBeenCalledTimes(1);
    expect(setIntervalSpy.mock.calls[0]?.[1]).toBe(1_000);
    expect(readClock(container)).toBe("0:00");

    const updatesAfterMount = updateRenders;
    await act(async () => {
      vi.advanceTimersByTime(500);
    });
    expect(updateRenders - updatesAfterMount).toBe(0);
    expect(readClock(container)).toBe("0:00");

    await act(async () => {
      vi.advanceTimersByTime(500);
    });
    expect(updateRenders - updatesAfterMount).toBe(1);
    expect(readClock(container)).toBe("0:01");

    await act(async () => {
      vi.advanceTimersByTime(1_000);
    });
    await act(async () => {
      vi.advanceTimersByTime(1_000);
    });
    expect(updateRenders - updatesAfterMount).toBe(3);
    expect(readClock(container)).toBe("0:03");

    await act(async () => {
      hidden = true;
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(clearIntervalSpy).toHaveBeenCalledTimes(1);

    const rendersWhileHidden = totalRenders;
    await act(async () => {
      vi.advanceTimersByTime(5_000);
    });
    expect(totalRenders - rendersWhileHidden).toBe(0);
    expect(readClock(container)).toBe("0:03");

    await act(async () => {
      hidden = false;
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(readClock(container)).toBe("0:08");
    expect(setIntervalSpy).toHaveBeenCalledTimes(2);
    expect(setIntervalSpy.mock.calls[1]?.[1]).toBe(1_000);

    await act(async () => {
      vi.advanceTimersByTime(1_000);
    });
    expect(readClock(container)).toBe("0:09");
  });

  it("allocates zero timers when mounted hidden or when now prop is provided", async () => {
    const setIntervalSpy = vi.spyOn(window, "setInterval");
    const started = Date.now();

    hidden = true;
    await act(async () => {
      root.render(<AgentMonitor status="running" agent={{ name: "Worker" }} started={started} />);
    });
    expect(setIntervalSpy).not.toHaveBeenCalled();

    await act(async () => {
      vi.advanceTimersByTime(4_000);
    });
    expect(readClock(container)).toBe("0:00");

    await act(async () => {
      hidden = false;
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(readClock(container)).toBe("0:04");
    expect(setIntervalSpy).toHaveBeenCalledTimes(1);

    setIntervalSpy.mockClear();
    await act(async () => {
      root.render(
        <AgentMonitor status="running" agent={{ name: "Worker" }} started={started} now={started + 12_000} />,
      );
    });
    expect(setIntervalSpy).not.toHaveBeenCalled();
    expect(readClock(container)).toBe("0:12");
  });

  it("passes shared 1 Hz useNow clock from AgentNowSection and allocates zero timers when monitor is null", async () => {
    const setIntervalSpy = vi.spyOn(window, "setInterval");
    const clearIntervalSpy = vi.spyOn(window, "clearInterval");

    await act(async () => {
      root.render(
        <AgentNowSection
          agent={{ ...BASE_AGENT, status: "idle" }}
          tr={tr}
          isKo={false}
          summary={null}
          monitor={null}
          onOpenLog={() => {}}
          reasons={[]}
          warnings={[]}
        />,
      );
    });
    expect(setIntervalSpy).not.toHaveBeenCalled();

    const started = Date.now();
    const monitor: MonitorView = {
      started,
      label: "Running checks",
      kind: "run",
      role: "builder",
    };

    await act(async () => {
      root.render(
        <AgentNowSection
          agent={BASE_AGENT}
          state="working"
          tr={tr}
          isKo={false}
          summary="Running checks"
          monitor={monitor}
          onOpenLog={() => {}}
          reasons={[]}
          warnings={[]}
        />,
      );
    });

    expect(setIntervalSpy).toHaveBeenCalledTimes(1);
    expect(setIntervalSpy.mock.calls[0]?.[1]).toBe(1_000);
    expect(readClock(container)).toBe("0:00");

    await act(async () => {
      vi.advanceTimersByTime(2_000);
    });
    expect(readClock(container)).toBe("0:02");

    await act(async () => {
      hidden = true;
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(clearIntervalSpy).toHaveBeenCalledTimes(1);

    await act(async () => {
      vi.advanceTimersByTime(4_000);
    });
    expect(readClock(container)).toBe("0:02");

    await act(async () => {
      hidden = false;
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(readClock(container)).toBe("0:06");
  });
});
