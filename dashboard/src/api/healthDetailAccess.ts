import { onCredentialChange } from "./authState";
import { ApiRequestError } from "./httpClient";

let healthDetailForbidden = false;
onCredentialChange(() => { healthDetailForbidden = false; });

export function healthDetailBlocked(): boolean {
  return healthDetailForbidden;
}

export function noteHealthDetailError(error: unknown): "forbidden" | "failed" {
  const forbidden = error instanceof ApiRequestError && error.status === 403;
  if (forbidden) healthDetailForbidden = true;
  return forbidden ? "forbidden" : "failed";
}
