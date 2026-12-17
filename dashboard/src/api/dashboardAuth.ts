import { request } from "./httpClient";

export async function getDashboardSession(signal?: AbortSignal) {
  const session = await request("/api/auth/session", { signal, cache: "no-store", maxRetries: 0, suppressErrorToast: true }, "DashboardSession");
  if (!session.ok || typeof session.authenticated !== "boolean" || typeof session.auth_enabled !== "boolean" || typeof session.csrf_token !== "string") throw new Error("Invalid authentication state");
  return session;
}

export async function getDashboardSocketTicket(signal: AbortSignal) {
  const result = await request("/api/auth/ws-ticket", {
    method: "POST", body: "{}", signal, maxRetries: 0, suppressErrorToast: true,
  }, "DashboardSocketTicket");
  if (typeof result.ticket !== "string" || result.ticket.length < 32 || !(result.expires_in > 0)) throw new Error("Invalid socket ticket");
  return result;
}
