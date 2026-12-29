import { useEffect, useRef, useState, type PointerEvent } from "react";
import { closed, keys, reply, requestHandoff, sharingEnded, windowClosed, type End, type Frame, type Input } from "./handoffApi";
import "./HandoffPage.css";

type Display = Pick<Frame, "width" | "height"> & {
  url: string;
  loaded: (success: boolean) => void;
};
type Action = { input: Input; tappedAt?: number } | "done";
type Marker = { left: string; top: string };
const encoder = new TextEncoder();

const clamp = (value: number, low: number, high: number) => Math.min(Math.max(value, low), high);

function tapPoint(event: PointerEvent<HTMLImageElement>, frame: Display, release = false) {
  const { naturalWidth, naturalHeight } = event.currentTarget;
  const width = naturalWidth || frame.width;
  const height = naturalHeight || frame.height;
  const rect = event.currentTarget.getBoundingClientRect();
  const scale = Math.min(rect.width / width, rect.height / height);
  if (!scale) return;
  const x = event.clientX - rect.left;
  const y = event.clientY - rect.top;
  const u = (x - rect.width / 2) / (width * scale) + 0.5;
  const v = (y - rect.height / 2) / (height * scale) + 0.5;
  if (!release && (u < 0 || u > 1 || v < 0 || v > 1)) return;
  const input = { u: clamp(u, 0, 1), v: clamp(v, 0, 1) };
  return {
    input,
    id: event.pointerId, x, y, time: performance.now(),
    marker: {
      left: `${50 + (input.u - 0.5) * width * scale * 100 / rect.width}%`,
      top: `${50 + (input.v - 0.5) * height * scale * 100 / rect.height}%`,
    },
  };
}

function Status({ title, message }: End) {
  return (
    <section role="status">
      <h2>{title}</h2>
      <p>{message}</p>
    </section>
  );
}

export function HandoffPage({ id }: { id?: string }) {
  const [end, setEnd] = useState<End | null>(id ? null : closed());
  return (
    <main className="handoff">
      <header>
        <h1>도움 요청</h1>
        <span>발급 후 10분 유효</span>
      </header>
      {end ? <Status {...end} /> : id && <Viewer key={id} id={id} finish={setEnd} />}
    </main>
  );
}

function useHandoff(id: string, finish: (end: End) => void) {
  const [windowStop, setWindowStop] = useState<End>();
  const [frame, setFrame] = useState<Display>();
  const [latency, setLatency] = useState<number>();
  const [notice, setNotice] = useState("");
  const [text, setText] = useState("");
  const [sending, setSending] = useState<"input" | "done" | null>(null);
  const submit = useRef<(action: Action) => boolean>(() => false);

  useEffect(() => {
    let stopped = false;
    let mode: "opening" | "active" | "doneOnly" = "opening";
    let timer: number | undefined;
    let controller: AbortController | undefined;
    let url: string | undefined;
    let current: Action | undefined;
    let queue: Action[] = [];
    let socket: WebSocket | undefined;
    let opening: AbortController | undefined;
    let delay = 250;
    let decoding = false;
    let pending: Frame | undefined;

    function display(next: Frame) {
      if (decoding) {
        pending = next;
        return;
      }
      decoding = true;
      if (url) URL.revokeObjectURL(url);
      const src = URL.createObjectURL(next.blob);
      url = src;
      setFrame({ width: next.width, height: next.height, url: src, loaded(success) {
        if (src !== url) return;
        decoding = false;
        if (pending) {
          const latest = pending;
          pending = undefined;
          display(latest);
        } else if (!success) {
          setFrame(undefined);
          disconnect();
          retry();
        }
      } });
    }

    function disconnect() {
      window.clearTimeout(timer);
      opening?.abort();
      opening = undefined;
      socket?.close();
      socket = undefined;
    }

    function releaseImage() {
      disconnect();
      if (url) URL.revokeObjectURL(url);
      url = undefined;
      pending = undefined;
      decoding = false;
    }

    function end(result: End) {
      stopped = true;
      releaseImage();
      finish(result);
    }

    function stopWindow(result: End) {
      if (mode === "opening") return end({ ...result, message: `${result.message} ${reply}` });
      mode = "doneOnly";
      releaseImage();
      setFrame(undefined);
      setText("");
      setWindowStop(result);
      queue = queue.filter((queued) => queued === "done");
    }

    function retry() {
      timer = window.setTimeout(connect, delay);
      delay = Math.min(delay * 2, 8000);
    }

    async function connect() {
      if (document.hidden || stopped || mode === "doneOnly" || current === "done" || opening || socket) return;
      const request = new AbortController();
      opening = request;
      const timeout = window.setTimeout(() => request.abort(), 15000);
      try {
        const first = await requestHandoff(id, "screen", request.signal);
        if (opening !== request) return;
        if ("title" in first) return end(first);
        if ("closed" in first) return mode === "opening" ? end(first.closed) : stopWindow(sharingEnded);
        if ("windowStopped" in first) return stopWindow(first.windowStopped);
        if (!("blob" in first)) throw new Error();
        mode = "active";
        display(first);
        const protocol = location.protocol === "https:" ? "wss" : "ws";
        const ws = new WebSocket(`${protocol}://${location.host}/api/handoff/${id}/stream`);
        socket = ws;
        ws.onmessage = ({ data }) => {
          if (socket !== ws || !(data instanceof Blob)) return;
          delay = 250;
          display({ width: first.width, height: first.height, blob: data });
        };
        ws.onclose = ({ code }) => {
          if (socket !== ws) return;
          socket = undefined;
          if (code === 4001) return stopWindow(sharingEnded);
          if (code === 4002) return stopWindow(windowClosed);
          if (code === 4003) return end({ title: "다른 창에서 연결했어요", message: "새로 연결한 창에서 계속해 주세요." });
          retry();
        };
      } catch {
        if (opening === request) retry();
      } finally {
        window.clearTimeout(timeout);
        if (opening === request) opening = undefined;
      }
    }

    function visibility() {
      if (document.hidden) disconnect();
      else void connect();
    }

    async function run(action: Action) {
      current = action;
      if (action === "done") disconnect();
      const request = new AbortController();
      controller = request;
      const dragging = action !== "done" && "duration_ms" in action.input ? Math.min(action.input.duration_ms, 10000) : 0;
      const timeout = window.setTimeout(() => request.abort(), 15000 + 2 * dragging);
      try {
        const result = await requestHandoff(id, action === "done" ? action : action.input, request.signal);
        if (stopped) return;
        if ("title" in result) return end(result);
        if ("closed" in result) return action === "done" ? end(result.closed) : stopWindow(sharingEnded);
        if ("windowStopped" in result) return stopWindow(result.windowStopped);
        if ("refused" in result) return setNotice(result.refused);
        if (action !== "done") {
          if (action.tappedAt !== undefined) setLatency(Math.round(performance.now() - action.tappedAt));
          if ("text" in action.input) setText("");
          setNotice("");
        }
      } catch {
        if (stopped) return;
        if (action === "done") return stopWindow({
          title: "완료 접수를 확인할 수 없어요",
          message: "연결이 돌아오면 다시 눌러 주세요.",
        });
        setNotice("입력 결과를 확인할 수 없어요. 화면을 확인해 주세요.");
      } finally {
        window.clearTimeout(timeout);
        current = undefined;
        if (!stopped) {
          const next = queue.shift();
          if (next) void run(next);
          else setSending(null);
        }
      }
    }

    submit.current = (action) => {
      if (stopped || document.hidden || current === "done" || queue.includes("done")) return false;
      if (action !== "done" && mode !== "active") return false;
      setNotice("");
      setSending(action === "done" ? "done" : "input");
      if (current) queue.push(action);
      else void run(action);
      return true;
    };
    document.addEventListener("visibilitychange", visibility);
    queueMicrotask(visibility);
    return () => {
      stopped = true;
      document.removeEventListener("visibilitychange", visibility);
      controller?.abort();
      releaseImage();
    };
  }, [id, finish]);

  return { frame, windowStop, notice, latency, text, setText, sending, submit };
}

function Viewer({ id, finish }: { id: string; finish: (end: End) => void }) {
  const { frame, windowStop, notice, latency, text, setText, sending, submit } = useHandoff(id, finish);
  const [marker, setMarker] = useState<Marker>();
  const start = useRef<ReturnType<typeof tapPoint>>(undefined);
  const composing = useRef(false);
  const tooLong = encoder.encode(text).length > 4096;
  const disabled = !frame || sending !== null;
  const tappable = frame !== undefined && sending !== "done";
  const canSend = !disabled && !tooLong && text.length > 0;
  const send = () => {
    if (canSend && !composing.current) submit.current({ input: { text } });
  };

  const done = (
    <button
      className="handoff-done"
      disabled={sending !== null || (!frame && !windowStop)}
      onClick={() => submit.current("done")}
    >
      {sending === "done" ? "완료 전달 중…" : "다 했어요"}
    </button>
  );
  if (windowStop) return <><Status {...windowStop} />{done}</>;

  return (
    <>
      <div className="handoff-screen">
        {frame ? (
          <img
            src={frame.url}
            alt="도움이 필요한 맥 창"
            draggable={false}
            aria-disabled={!tappable}
            onLoad={() => frame.loaded(true)}
            onError={() => frame.loaded(false)}
            onPointerDown={(event) => {
              if (!tappable || start.current || event.button !== 0) return;
              start.current = tapPoint(event, frame);
              if (start.current) event.currentTarget.setPointerCapture(event.pointerId);
            }}
            onLostPointerCapture={(event) => {
              if (start.current?.id === event.pointerId) start.current = undefined;
            }}
            onPointerCancel={(event) => {
              if (start.current?.id === event.pointerId) start.current = undefined;
            }}
            onPointerUp={(event) => {
              const from = start.current;
              if (!from || from.id !== event.pointerId) return;
              start.current = undefined;
              const to = tapPoint(event, frame, true);
              if (!tappable || !to) return;
              const input = Math.hypot(to.x - from.x, to.y - from.y) < 10 ? from.input : {
                start_x: from.input.u, start_y: from.input.v, end_x: to.input.u, end_y: to.input.v,
                duration_ms: Math.round(to.time - from.time),
              };
              if (submit.current({ input, tappedAt: to.time })) setMarker(to.marker);
            }}
          />
        ) : <span>창을 불러오는 중…</span>}
        {marker && <i style={marker} onAnimationEnd={() => setMarker(undefined)} />}
      </div>
      <div className="handoff-status">
        <span role="status">
          {notice || (!frame ? "연결을 확인하고 있어요." : sending ? "처리 중…" : "창 안을 탭하거나 드래그해 주세요.")}
        </span>
        {latency !== undefined && <small>최근 입력 {latency} ms</small>}
      </div>
      <div className="handoff-compose">
        <input
          aria-label="창에 보낼 글자"
          placeholder="창에 보낼 글자"
          value={text}
          readOnly={disabled}
          autoComplete="off"
          autoCorrect="off"
          autoCapitalize="none"
          spellCheck={false}
          enterKeyHint="send"
          onChange={(event) => setText(event.target.value)}
          onCompositionStart={() => { composing.current = true; }}
          onCompositionEnd={() => { composing.current = false; }}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.nativeEvent.isComposing && event.keyCode !== 229) send();
          }}
        />
        <button disabled={!canSend} onClick={send}>보내기</button>
      </div>
      {tooLong && <span role="alert">글자를 4096바이트 이내로 줄여 주세요.</span>}
      <div className="handoff-keys">
        {keys.map((key) => (
          <button key={key} disabled={disabled} onClick={() => submit.current({ input: { key } })}>
            {key}
          </button>
        ))}
      </div>
      {done}
    </>
  );
}
