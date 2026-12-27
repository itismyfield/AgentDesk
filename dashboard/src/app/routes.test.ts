import { describe, expect, it } from "vitest";
import { LEGACY_ROUTE_REDIRECTS, findRouteByPath, legacyRedirectTarget } from "./routes";

describe("v3 route contract", () => {
  it("keeps old addresses working with their query", () => {
    const target = (path: string) => LEGACY_ROUTE_REDIRECTS.find((redirect) => redirect.path === path)!.to;
    expect(legacyRedirectTarget(target("/campaigns"), "?mode=legacy&campaign=c1&node=n1")).toBe("/projects?mode=legacy&campaign=c1&node=n1");
    expect(legacyRedirectTarget(target("/audit"), "?agent=ada")).toBe("/agents/prompts?agent=ada");
    expect(legacyRedirectTarget(target("/release-notes"), "?note=21")).toBe("/calendar?note=21");
    expect(legacyRedirectTarget(target("/ops"), "?x=1")).toBe("/settings?category=connections");
    expect(findRouteByPath("/agents/prompts/")?.id).toBe("agents");
  });

  it("sends ops bookmarks to the settings connections category", () => {
    expect(findRouteByPath("/ops")).toBeNull();
    for (const path of ["/ops", "/control"]) {
      expect(LEGACY_ROUTE_REDIRECTS.find((redirect) => redirect.path === path)?.to).toBe("/settings?category=connections");
    }
  });
});
