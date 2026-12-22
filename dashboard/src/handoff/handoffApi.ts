export const keys = ["Return", "Delete", "Tab", "Escape", "Up", "Down"] as const;
export type Input =
  | { u: number; v: number; frame_seq: number }
  | { text: string }
  | { key: typeof keys[number] };

export type Frame = {
  seq: number;
  width: number;
  height: number;
  stale: boolean;
  blob: Blob;
};

export type End = { title: string; message: string };
export type WindowStop = { windowStopped: End };
export type Refusal = { refused: string };

export const reply = '일을 마쳤다면 아이메시지로 "했어"라고 답해 주세요.';
export function closed(message = reply): End {
  return {
    title: "이 링크는 닫혔어요",
    message: `${message} 도움이 더 필요하거나 서버가 재시작됐다면 아이메시지로 새 링크를 요청해 주세요.`,
  };
}

export const unconfirmed: End = {
  title: "완료 결과를 확인할 수 없어요",
  message: "다시 보내지 않았어요. 아이메시지로 에이전트가 작업을 이어가는지 확인해 주세요.",
};

function dimension(response: Response, header: string) {
  const value = Number(response.headers.get(header));
  if (!Number.isSafeInteger(value) || value <= 0) throw new Error();
  return value;
}

export async function requestHandoff(
  id: string,
  action: "frame" | "done" | Input,
  signal: AbortSignal,
): Promise<Frame | WindowStop | Refusal | End> {
  const endpoint = typeof action === "string" ? action : "input";
  const response = await fetch(`/api/handoffs/${id}/${endpoint}`, {
    method: action === "frame" ? "GET" : "POST",
    mode: "same-origin",
    credentials: "same-origin",
    redirect: "error",
    cache: "no-store",
    referrerPolicy: action === "frame" ? "no-referrer" : "same-origin",
    signal,
    ...(endpoint === "input" && {
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(action),
    }),
  });
  const { status, headers } = response;
  if (action !== "done" && (status === 200 || status === 409)
    && headers.get("content-type")?.split(";")[0] === "image/png") {
    return {
      seq: dimension(response, "x-frame-seq"),
      width: dimension(response, "x-px-w"),
      height: dimension(response, "x-px-h"),
      stale: status === 409,
      blob: await response.blob(),
    };
  }
  const body = await response.json().catch(() => null);
  if (status === 410) {
    return closed(typeof body?.message === "string" ? body.message : reply);
  }
  if (status === 403) {
    return body?.error === "direct_only"
      ? { windowStopped: { title: "맥에서 직접 처리해 주세요", message: "맥에서 해당 창을 열어 직접 입력해 주세요." } }
      : { title: "접근할 수 없어요", message: "Tailscale에 연결한 뒤 처음 열었던 기기에서 링크를 다시 열어 주세요." };
  }
  if (status === 409 && body?.error === "window_closed") {
    return { windowStopped: { title: "창이 닫혔어요", message: "도움이 필요한 작업을 마쳤는지 확인해 주세요." } };
  }
  if (status === 409 && body?.error === "input_refused") {
    return { refused: "이 부분은 맥에서 직접 해야 해요. 맥에서 해당 창을 열어 누르거나, 여기서 다른 곳을 눌러 주세요." };
  }
  if (status === 409 && body?.error === "no_focused_text_input") {
    return { refused: "글자를 넣을 칸을 먼저 탭해 주세요." };
  }
  if (action === "done" && response.ok) {
    switch (body?.resume_status) {
      case "delivered":
        return { title: "완료를 전달했어요", message: "에이전트가 작업을 이어갈 거예요. 이 페이지를 닫아 주세요." };
      case "failed":
        return { title: "완료를 전달하지 못했어요", message: reply };
    }
  }
  throw new Error();
}
