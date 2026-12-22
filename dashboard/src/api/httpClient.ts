import type { z } from "zod";
import type { DashboardResponses } from "./generated/dashboardResponses";
import { credentialScope, onCredentialChange, requireAuthentication } from "./authState";

const BASE = "";
const REQUEST_TIMEOUT_MS = 15_000;
// Receipt and token-analytics GETs aggregate on the server for up to ~80s. A retry would only
// start the same aggregation again, so these wait once, long enough, and never retry.
export const SLOW_AGGREGATE_GET: Readonly<Pick<RequestOptions, "timeoutMs" | "maxRetries">> = {
  timeoutMs: 120_000,
  maxRetries: 0,
};
// #2050 P3 finding 15 — mutations hitting GitHub/Discord can exceed 15s
// under rate-limit pressure; a longer ceiling prevents client-side timeouts
// for requests the server is still happily processing.
export const SLOW_MUTATION_TIMEOUT_MS = 60_000;
const MAX_RETRIES = 2;
const INITIAL_BACKOFF_MS = 500;

export interface Parser<T> {
  parse(value: unknown): T;
}

export type WireInput<Schema extends z.ZodType, Response extends z.input<Schema>> = Response;

// ── GET deduplication ──
const inflightGets = new Map<string, Promise<unknown>>();
export interface CachedGetEntry<T = unknown> {
  data: T;
  fetchedAt: number;
}
// #2050 P3 finding 12 — bound response cache (insertion-order LRU) + TTL on
// read so a long-lived SPA tab stops leaking memory linearly with unique
// query strings.
const CACHED_GET_MAX_ENTRIES = 200;
const CACHED_GET_TTL_MS = 60_000;
const cachedGets = new Map<string, CachedGetEntry>();
// Last ETag and body per GET, in memory only: authenticated requests use
// no-store, so the browser never revalidates for us.
const ETAG_MAX_ENTRIES = 20;
const etagBodies = new Map<string, { etag: string; payload: unknown }>();
onCredentialChange(() => {
  inflightGets.clear();
  cachedGets.clear();
  etagBodies.clear();
});

// #2050 P3 finding 17 — strip `fresh=1` from cache key so forceRefresh
// updates the same slot non-fresh callers look up.
function cacheKeyForUrl(url: string): string {
  if (!url.includes("fresh=1")) return url;
  return url
    .replace(/([?&])fresh=1(&|$)/, (_match, prefix, suffix) =>
      suffix === "&" ? prefix : prefix === "?" ? "" : "",
    )
    .replace(/\?$/, "");
}

function storeCachedGet(url: string, payload: unknown): void {
  const key = cacheKeyForUrl(url);
  if (cachedGets.size >= CACHED_GET_MAX_ENTRIES) {
    const oldest = cachedGets.keys().next().value;
    if (typeof oldest === "string") cachedGets.delete(oldest);
  }
  cachedGets.set(key, { data: payload, fetchedAt: Date.now() });
}

export function clearCachedGet(url: string): void {
  cachedGets.delete(cacheKeyForUrl(url));
  etagBodies.delete(url);
}

function rememberEtagBody(url: string, etag: string | null, payload: unknown): void {
  etagBodies.delete(url);
  if (!etag) return;
  if (etagBodies.size >= ETAG_MAX_ENTRIES) {
    const oldest = etagBodies.keys().next().value;
    if (typeof oldest === "string") etagBodies.delete(oldest);
  }
  etagBodies.set(url, { etag, payload });
}

// ── Global error listener for toast integration ──
type ApiErrorListener = (url: string, error: Error) => void;
let apiErrorListener: ApiErrorListener | null = null;
export function onApiError(listener: ApiErrorListener | null): void {
  apiErrorListener = listener;
}

// #2050 P2 finding 9 — typed API error carrying status + server `code` so
// the previously-dead isApiRequestError guard has real fields to branch on.
export class ApiRequestError extends Error {
  readonly code: string;
  readonly status: number;
  readonly serverCode?: string;
  /** Parsed JSON error payload, for callers that render server-specific fields. */
  readonly body?: unknown;
  constructor(
    message: string,
    options: { status: number; code?: string; serverCode?: string; body?: unknown },
  ) {
    super(message);
    this.name = "ApiRequestError";
    this.status = options.status;
    this.code = options.code ?? `HTTP_${options.status}`;
    this.serverCode = options.serverCode;
    this.body = options.body;
  }
}

export interface RequestOptions extends RequestInit {
  timeoutMs?: number;
  maxRetries?: number;
  suppressErrorToast?: boolean;
  /** false sends a new GET even while the same URL is already in flight. */
  shareInflight?: boolean;
}

function composeRequestSignal(
  timeoutSignal: AbortSignal,
  externalSignal?: AbortSignal,
  authSignal?: AbortSignal,
): { signal: AbortSignal; cleanup: () => void } {
  if (!externalSignal && !authSignal) {
    return {
      signal: timeoutSignal,
      cleanup: () => {},
    };
  }

  const controller = new AbortController();

  const sources = [timeoutSignal, externalSignal, authSignal].filter((source): source is AbortSignal => !!source);
  const abortFromSource = () => {
    if (controller.signal.aborted) return;
    controller.abort(sources.find((source) => source.aborted)?.reason);
  };

  if (sources.some((source) => source.aborted)) {
    abortFromSource();
  }

  sources.forEach((source) => source.addEventListener("abort", abortFromSource));

  return {
    signal: controller.signal,
    cleanup: () => {
      sources.forEach((source) => source.removeEventListener("abort", abortFromSource));
    },
  };
}

function isRetryable(status: number): boolean {
  return status === 408 || status === 429 || status >= 500;
}

function isAbortError(error: Error): boolean {
  return error.name === "AbortError" || /aborted/i.test(error.message);
}

export function readCachedGet<T>(url: string): CachedGetEntry<T> | null {
  // #2050 P3 finding 12/17 — normalize fresh=1 + expire stale entries on read.
  const key = cacheKeyForUrl(url);
  const cached = cachedGets.get(key);
  if (!cached) return null;
  if (Date.now() - cached.fetchedAt > CACHED_GET_TTL_MS) {
    cachedGets.delete(key);
    return null;
  }
  return cached as CachedGetEntry<T>;
}

export interface CachedApiSnapshot<T> {
  data: T;
  fetchedAt: number;
}

export function readCachedSnapshot<T>(url: string): CachedApiSnapshot<T> | null {
  const cached = readCachedGet<T>(url);
  if (!cached) return null;
  return {
    data: cached.data,
    fetchedAt: cached.fetchedAt,
  };
}

export function request<K extends keyof DashboardResponses>(url: string, opts: RequestOptions | undefined, response: K): Promise<DashboardResponses[K]>;
export function request<T>(url: string, opts: RequestOptions | undefined, parser: Parser<T>): Promise<T>;
export function request<T>(url: string, opts: RequestOptions | undefined, contract: keyof DashboardResponses | Parser<T>) {
  return send<T>(url, opts, typeof contract === "string" ? undefined : contract);
}

export function requestUnchecked<T>(url: string, opts?: RequestOptions): Promise<T> {
  return send<T>(url, opts);
}

async function send<T>(
  url: string,
  opts?: RequestOptions,
  parser?: Parser<T>,
): Promise<T> {
  const auth = credentialScope();
  const method = opts?.method?.toUpperCase() ?? "GET";
  const isGet = method === "GET";
  const shouldDedupe = isGet && !opts?.signal && opts?.shareInflight !== false;
  const timeoutMs = opts?.timeoutMs ?? REQUEST_TIMEOUT_MS;
  const maxRetries = opts?.maxRetries ?? MAX_RETRIES;

  if (shouldDedupe) {
    const existing = inflightGets.get(url);
    if (existing) return existing as Promise<T>;
  }

  const execute = async (): Promise<T> => {
    let lastError: Error | null = null;
    for (let attempt = 0; attempt <= maxRetries; attempt++) {
      auth.signal.throwIfAborted();
      if (attempt > 0) {
        const delay = INITIAL_BACKOFF_MS * 2 ** (attempt - 1);
        await new Promise((resolve) => setTimeout(resolve, delay));
        auth.signal.throwIfAborted();
      }
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), timeoutMs);
      const externalSignal = opts?.signal ?? undefined;
      const { signal, cleanup } = composeRequestSignal(controller.signal, externalSignal, auth.signal);
      try {
        const {
          timeoutMs: _timeoutMs,
          signal: _signal,
          maxRetries: _maxRetries,
          suppressErrorToast: _suppressErrorToast,
          shareInflight: _shareInflight,
          ...fetchOpts
        } = opts ?? {};
        const headers = new Headers(fetchOpts.headers);
        if (!headers.has("Content-Type")) headers.set("Content-Type", "application/json");
        const remembered = isGet ? etagBodies.get(url) : undefined;
        if (remembered && !headers.has("If-None-Match")) headers.set("If-None-Match", remembered.etag);
        if (auth.token) {
          if (!url.startsWith("/") || url.startsWith("//")) throw new Error("Authenticated API requests must use same-origin paths");
          headers.set("Authorization", `Bearer ${auth.token}`);
        }
        const res = await fetch(`${BASE}${url}`, {
          credentials: "include",
          ...fetchOpts,
          cache: auth.token || auth.authEnabled ? "no-store" : fetchOpts.cache,
          signal,
          headers,
        });
        auth.signal.throwIfAborted();
        if (res.status === 304 && remembered) {
          storeCachedGet(url, remembered.payload);
          return remembered.payload as T;
        }
        if (!res.ok) {
          const body: unknown = await res.json().catch(() => undefined);
          const err = (body ?? { error: "unknown" }) as { error?: string; code?: unknown; error_code?: unknown };
          auth.signal.throwIfAborted();
          if (res.status === 401) requireAuthentication("인증이 만료되었거나 토큰이 변경되었습니다. 다시 로그인해 주세요.");
          // #2050 P2 finding 9 — throw typed ApiRequestError with status +
          // server-supplied code so isApiRequestError has a real field.
          const serverCode =
            typeof err.code === "string"
              ? err.code
              : typeof err.error_code === "string"
                ? err.error_code
                : undefined;
          const error = new ApiRequestError(
            err.error || `HTTP ${res.status}`,
            { status: res.status, serverCode, body },
          );
          if (isGet && isRetryable(res.status) && attempt < maxRetries) {
            lastError = error;
            continue;
          }
          throw error;
        }
        const rawPayload: unknown = await res.json();
        auth.signal.throwIfAborted();
        const payload = parser ? parser.parse(rawPayload) : (rawPayload as T);
        if (isGet) {
          // Only validated payloads reach this cache when a parser is supplied.
          storeCachedGet(url, payload);
          rememberEtagBody(url, res.headers?.get("ETag") ?? null, payload);
        }
        return payload;
      } catch (error) {
        auth.signal.throwIfAborted();
        const resolvedError =
          error instanceof Error ? error : new Error(String(error));
        if (resolvedError.name === "AbortError") {
          if (externalSignal?.aborted) throw resolvedError;
          lastError = new Error(`Request timeout: ${url}`);
          if (isGet && attempt < maxRetries) continue;
        } else if (
          isGet &&
          attempt < maxRetries &&
          !(resolvedError instanceof ApiRequestError) &&
          !resolvedError.message.startsWith("HTTP ")
        ) {
          lastError = resolvedError;
          continue;
        }
        throw lastError ?? resolvedError;
      } finally {
        clearTimeout(timer);
        cleanup();
      }
    }
    throw lastError ?? new Error(`Request failed: ${url}`);
  };

  // #2050 P2 finding 11 — wire apiErrorListener into the deduplicated promise
  // so concurrent callers sharing the same in-flight GET observe consistent
  // error reporting. Previously only the *first* caller's outer .catch
  // triggered the toast; B/C/etc got the rejection silently.
  const decorated = execute()
    .catch((error) => {
      const resolvedError =
        error instanceof Error ? error : new Error(String(error));
      if (!opts?.suppressErrorToast && !isAbortError(resolvedError)) {
        apiErrorListener?.(url, resolvedError);
      }
      throw resolvedError;
    })
    .finally(() => {
      if (shouldDedupe && inflightGets.get(url) === decorated) inflightGets.delete(url);
    });

  if (shouldDedupe) inflightGets.set(url, decorated);

  return decorated;
}

/**
 * For handlers that answer failures with a JSON body the caller renders as data
 * (onboarding). 401 still goes through the shared re-login flow and rejects.
 */
export async function requestOnboardingCompleteWithErrorBody(opts: RequestOptions): Promise<Partial<DashboardResponses["OnboardingCompleteResponse"]>> {
  try {
    return await request("/api/onboarding/complete", { ...opts, suppressErrorToast: true }, "OnboardingCompleteResponse");
  } catch (error) {
    if (error instanceof ApiRequestError && error.body !== undefined) return error.body as Partial<DashboardResponses["OnboardingCompleteResponse"]>;
    throw error;
  }
}
