import type { SkillCatalogEntry } from "../types";
import {
  request,
  readCachedSnapshot,
  SLOW_MUTATION_TIMEOUT_MS,
  type CachedApiSnapshot,
  type RequestOptions,
} from "./httpClient";

// ── Skill Catalog ──

const SKILL_CATALOG_TIMEOUT_MS = 60_000;

export async function getSkillCatalog(
  opts?: RequestOptions,
): Promise<SkillCatalogEntry[]> {
  const data = await request(
    "/api/skills/catalog",
    {
      timeoutMs: SKILL_CATALOG_TIMEOUT_MS,
      suppressErrorToast: true,
      ...opts,
    },
    "SkillCatalogResponse",
  );
  return data.catalog;
}

export function getCachedSkillCatalog(): CachedApiSnapshot<SkillCatalogEntry[]> | null {
  const cached = readCachedSnapshot<import("./generated/dashboardResponses").SkillCatalogResponse>(
    "/api/skills/catalog",
  );
  return cached
    ? { data: cached.data.catalog, fetchedAt: cached.fetchedAt }
    : null;
}
