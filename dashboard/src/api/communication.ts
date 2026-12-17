import type { SkillCatalogEntry } from "../types";
import {
  request, generatedResponse, requestUnchecked,
  readCachedSnapshot,
  SLOW_MUTATION_TIMEOUT_MS,
  type CachedApiSnapshot,
  type RequestOptions,
} from "./httpClient";
import type { GitHubIssuesResponse } from "./analytics";

// ── GitHub Issues ──

export async function getGitHubIssues(
  repo?: string,
  state: "open" | "closed" | "all" = "open",
  limit = 20,
): Promise<GitHubIssuesResponse> {
  const params = new URLSearchParams({ state, limit: String(limit) });
  if (repo) params.set("repo", repo);
  return requestUnchecked(`/api/github-issues?${params}`);
}

export async function closeGitHubIssue(
  repo: string,
  issueNumber: number,
): Promise<{ ok: boolean; repo: string; number: number }> {
  const [owner, repoName] = repo.split("/");
  return requestUnchecked(
    `/api/github-issues/${owner}/${repoName}/${issueNumber}/close`,
    {
      method: "PATCH",
      // #2050 P3 finding 15 — GitHub close round-trip exceeds 15s under
      // rate-limit pressure; treat as slow mutation to avoid double-close.
      timeoutMs: SLOW_MUTATION_TIMEOUT_MS,
    },
  );
}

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
    generatedResponse("SkillCatalogResponse"),
  );
  return data.catalog;
}

export function getCachedSkillCatalog(): CachedApiSnapshot<SkillCatalogEntry[]> | null {
  const cached = readCachedSnapshot<{ catalog: SkillCatalogEntry[] }>(
    "/api/skills/catalog",
  );
  return cached
    ? { data: cached.data.catalog, fetchedAt: cached.fetchedAt }
    : null;
}
