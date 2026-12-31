import { z } from "zod";
import { request } from "./httpClient";

const phoneSchema = z.object({
  device_id: z.string(),
  name: z.string(),
  connected_at: z.string(),
});
const phonesSchema = z.object({ devices: z.array(phoneSchema) });
const revokedSchema = z.object({ revoked: z.boolean() });

export type Phone = z.infer<typeof phoneSchema>;

const QUIET = { suppressErrorToast: true, cache: "no-store" } as const;

export async function listPhones(signal?: AbortSignal): Promise<Phone[]> {
  return (await request("/api/mobile/v2/devices", { ...QUIET, maxRetries: 0, signal }, phonesSchema)).devices;
}

export const revokePhone = (id: string) =>
  request(`/api/mobile/v2/devices/${encodeURIComponent(id)}`, { ...QUIET, method: "DELETE" }, revokedSchema);
