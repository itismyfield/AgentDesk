import { credentialScope } from "./authState";
import { z } from "zod";
import { ApiRequestError, request, type WireInput } from "./httpClient";
import type * as Wire from "./generated/dashboardResponses";

const selectionSchema = z.object({
  ordinals: z.array(z.number()),
  label: z.string().nullable(),
  selected_at: z.string(),
  source: z.string(),
});

const decisionSchema = z.object({
  request_id: z.string(),
  title: z.string(),
  context: z.string(),
  agent_id: z.string(),
  agent_name: z.string().nullish(),
  project_name: z.string().nullish(),
  item_title: z.string().nullish(),
  created_at: z.string(),
  lifecycle: z.enum(["open", "selecting", "closed"]),
  selectable: z.boolean(),
  not_selectable_reason: z.string().nullish(),
  multiple: z.boolean(),
  options: z.array(z.object({
    ordinal: z.number(),
    label: z.string(),
    detail: z.string(),
    recommendation_percent: z.number().nullable(),
    recommended: z.boolean(),
  })),
  selection: selectionSchema.nullable(),
  delivery: z.string().nullable(),
  opinion_count: z.number(),
  images: z.array(z.object({ filename: z.string(), caption: z.string().nullable() })),
  conclusion: z.string().nullable(),
  closed_at: z.string().nullable(),
  discord: z.object({ publication: z.string(), thread_url: z.string().nullable() }),
  opinions: z.array(z.object({ event_id: z.string(), created_at: z.string(), text: z.string().nullable() })).optional(),
});

const pageSchema = z.object({
  open_count: z.number(),
  decisions: z.array(decisionSchema),
  next_cursor: z.string().nullable(),
});
const detailSchema = z.object({ decision: decisionSchema });
const recordedSchema = z.object({ recorded: z.boolean() });
const answeredSchema = decisionSchema.pick({ lifecycle: true, selection: true });
const alreadySelectedSchema = z.object({ context: z.object({ reason: z.literal("already_selected"), selection: selectionSchema }) });

const pairingSchema = z.object({
  pairing: z.object({
    pairing_id: z.string(),
    display_code: z.string(),
    state: z.enum(["pending", "approved", "rejected", "expired", "consumed"]),
    dm_state: z.enum(["pending", "sent", "failed"]),
  }),
});
const sessionSchema = z.object({ show_start: z.boolean().optional(), authenticated: z.boolean(), user: z.object({ id: z.string(), home_start_views: z.number().optional() }).nullish(), expires_at: z.string().nullish() });
const refusalSchema = z.object({ context: z.object({ reason: z.string() }) });

export type DecisionPageResponseInput = WireInput<typeof pageSchema, Wire.DecisionPageResponse>;
export type DecisionDetailResponseInput = WireInput<typeof detailSchema, Wire.DecisionDetailResponse>;
export type DecisionOpinionResponseInput = WireInput<typeof recordedSchema, Wire.DecisionOpinionResponse>;
export type DecisionSelectionResponseInput = WireInput<typeof answeredSchema, Wire.DecisionSelectionResponse>;
export type PairingResponseInput = WireInput<typeof pairingSchema, Wire.PairingResponse>;
export type UserSessionResponseInput = WireInput<typeof sessionSchema, Wire.UserSessionResponse>;
export type Decision = z.infer<typeof decisionSchema>;
export type DecisionPage = z.infer<typeof pageSchema>;
export type Answered = z.infer<typeof answeredSchema>;
export type Pairing = z.infer<typeof pairingSchema>["pairing"];

const QUIET = { suppressErrorToast: true, cache: "no-store" } as const;
const post = (body: unknown, signal?: AbortSignal) => ({ ...QUIET, method: "POST", body: JSON.stringify(body), signal });
const decisionPath = (id: string) => `/api/decision-inbox/${encodeURIComponent(id)}`;

export function listDecisions(status: "open" | "all", cursor: string | null, signal?: AbortSignal): Promise<DecisionPage> {
  const query = new URLSearchParams({ status, ...(status === "open" && { limit: "200" }), ...(cursor && { cursor }) });
  return request(`/api/decision-inbox?${query}`, { ...QUIET, signal }, pageSchema);
}

export async function getDecisionImage(id: string, index: number, signal: AbortSignal): Promise<Blob> {
  const auth = credentialScope();
  const scoped = AbortSignal.any([signal, auth.signal]);
  const response = await fetch(decisionPath(id) + "/images/" + index, { credentials: "same-origin", cache: "no-store",
    redirect: "error", headers: auth.token ? { Authorization: "Bearer " + auth.token } : {}, signal: scoped });
  if (!response.ok || !["image/png", "image/jpeg"].includes(response.headers.get("Content-Type") ?? "")) throw new Error("Decision image unavailable");
  const blob = await response.blob();
  scoped.throwIfAborted();
  if (blob.size > 2 * 1024 * 1024 || !blob.size) throw new Error("Invalid decision image");
  return blob;
}

export async function getDecision(id: string, signal?: AbortSignal): Promise<Decision> {
  return (await request(decisionPath(id), { ...QUIET, signal }, detailSchema)).decision;
}

export const selectOptions = (id: string, ordinals: number[], multiple: boolean) =>
  request(`${decisionPath(id)}/selection`, post(multiple ? { option_ordinals: ordinals } : { option_ordinal: ordinals[0] }), answeredSchema);

export const sendOpinion = (id: string, text: string, key: string) =>
  request(`${decisionPath(id)}/opinions`, post({ text, idempotency_key: key }), recordedSchema);

export const claimHomeStart = () =>
  request("/api/user-session/home-start", { ...post({}), maxRetries: 0 }, sessionSchema);

export const getUserSession = (signal?: AbortSignal) =>
  request("/api/user-session", { ...QUIET, signal }, sessionSchema);

export async function openPairing(signal: AbortSignal): Promise<Pairing> {
  return (await request("/api/user-session/pairings", post({}, signal), pairingSchema)).pairing;
}

export async function getPairing(id: string, signal: AbortSignal): Promise<Pairing> {
  return (await request(`/api/user-session/pairings/${encodeURIComponent(id)}`, { ...QUIET, signal }, pairingSchema)).pairing;
}

export const redeemPairing = (id: string, signal: AbortSignal) =>
  request("/api/user-session", post({ pairing_id: id }, signal), sessionSchema);

export function refusalReason(error: unknown): string | null {
  const parsed = refusalSchema.safeParse(error instanceof ApiRequestError ? error.body : null);
  return parsed.success ? parsed.data.context.reason : null;
}

export function answeredFirst(error: unknown): Answered | null {
  const parsed = alreadySelectedSchema.safeParse(error instanceof ApiRequestError ? error.body : null);
  return parsed.success ? { lifecycle: "selecting", selection: parsed.data.context.selection } : null;
}
