import type { SkillCatalogEntry } from "../types";
import {
  request,
  readCachedGet,
  type CachedGetEntry,
  type RequestOptions,
} from "./httpClient";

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

export function getCachedSkillCatalog(): CachedGetEntry<SkillCatalogEntry[]> | null {
  const cached = readCachedGet<import("./generated/dashboardResponses").SkillCatalogResponse>(
    "/api/skills/catalog",
  );
  return cached
    ? { data: cached.data.catalog, fetchedAt: cached.fetchedAt }
    : null;
}
