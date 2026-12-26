import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("../api/client", () => ({
  getSession: vi.fn(),
  getAgents: vi.fn(),
  getSettings: vi.fn(),
  getDispatchedSessions: vi.fn(),
  getStats: vi.fn(),
}));

import * as api from "../api/client";
import { getDispatchedSessions } from "../api/agentActivity";
import { ApiRequestError } from "../api/httpClient";
import {
  fetchBootstrapSessions,
  fetchBootstrapStats,
  fetchDashboardBootstrap,
} from "./bootstrapQuery";

describe("fetchDashboardBootstrap", () => {
  afterEach(() => {
    vi.resetAllMocks();
    vi.restoreAllMocks();
  });

  it("loads shell essentials without a duplicate getSession round-trip or blocking on stats/sessions", async () => {
    vi.mocked(api.getAgents).mockResolvedValue([]);
    vi.mocked(api.getSettings).mockResolvedValue({ language: "ko", theme: "dark" } as never);

    const data = await fetchDashboardBootstrap();

    expect(api.getSession).not.toHaveBeenCalled();
    expect(api.getDispatchedSessions).not.toHaveBeenCalled();
    expect(api.getStats).not.toHaveBeenCalled();
    expect(data.agents).toEqual([]);
    expect(data.settings.language).toBe("ko");
  });

  it("isolates a server error from the initial agent list", async () => {
    const error = new ApiRequestError("Database unavailable", { status: 503 });
    vi.mocked(api.getAgents).mockRejectedValueOnce(error);
    vi.mocked(api.getSettings).mockResolvedValue({ language: "ko" });

    await expect(fetchDashboardBootstrap()).resolves.toMatchObject({ agents: null, settings: { language: "ko" } });
    expect(api.getAgents).toHaveBeenCalledWith({ suppressErrorToast: true, maxRetries: 0 });
  });

  it("requests live sessions on parallel bootstrap and falls back to null on failure", async () => {
    vi.mocked(api.getDispatchedSessions).mockImplementationOnce(getDispatchedSessions);
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(new Response(null, { status: 400 }));
    vi.mocked(api.getStats).mockRejectedValueOnce(new Error("boom"));

    await expect(fetchBootstrapSessions()).resolves.toBeNull();
    await expect(fetchBootstrapStats()).resolves.toBeNull();
    expect(fetchSpy).toHaveBeenCalledWith("/api/dispatched-sessions?view=live", expect.any(Object));
  });
});
