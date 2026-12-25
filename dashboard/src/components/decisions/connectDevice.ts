import { getPairing, openPairing, redeemPairing, refusalReason, type Pairing } from "../../api/decisions";
import { ApiRequestError } from "../../api/httpClient";

export type ConnectEnd = "connected" | "rejected" | "expired" | "dm_failed" | "limited" | "failed";

const POLL_MS = 2_000;
const GIVE_UP_MS = 10 * 60_000;

const pause = (signal: AbortSignal) => new Promise<void>((resolve) => {
  const done = () => {
    clearTimeout(timer);
    document.removeEventListener("visibilitychange", done);
    signal.removeEventListener("abort", done);
    resolve();
  };
  const timer = setTimeout(done, POLL_MS);
  document.addEventListener("visibilitychange", done);
  signal.addEventListener("abort", done);
});

const refused = (error: unknown) => error instanceof ApiRequestError && error.status < 500;

export async function connectDevice(show: (pairing: Pairing) => void, signal: AbortSignal): Promise<ConnectEnd> {
  const giveUpAt = Date.now() + GIVE_UP_MS;
  try {
    let pairing = await openPairing(signal);
    while (Date.now() < giveUpAt) {
      signal.throwIfAborted();
      if (pairing.state === "approved") {
        await redeemPairing(pairing.pairing_id, signal);
        return "connected";
      }
      if (pairing.state === "consumed") return "connected";
      if (pairing.state !== "pending") return pairing.state;
      if (pairing.dm_state === "failed") return "dm_failed";
      show(pairing);
      await pause(signal);
      pairing = await getPairing(pairing.pairing_id, signal).catch((error: unknown) => {
        if (refused(error)) throw error;
        return pairing;
      });
    }
    return "expired";
  } catch (error) {
    switch (refusalReason(error)) {
      case "pairing_rejected": return "rejected";
      case "pairing_expired": return "expired";
      case "pairing_already_used": return "connected";
      case "pairing_rate_limited": return "limited";
      default: return "failed";
    }
  }
}
