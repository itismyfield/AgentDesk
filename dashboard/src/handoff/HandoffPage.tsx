import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent, type ReactNode } from "react";
import { closed, keys, reply, requestHandoff, say, sharingEnded, windowClosed, type End, type Frame, type Input } from "./handoffApi";
import "./HandoffPage.css";

type Display = Size & {
  url: string;
  loaded: (success: boolean) => void;
};
type Action = { input: Input; tappedAt?: number } | "done";
type Size = Pick<Frame, "width" | "height">;
type View = { scale: number; x: number; y: number };
type Marker = { left: number; top: number };
type Touch = { x: number; y: number; onImage: boolean };
const whole: View = { scale: 1, x: 0, y: 0 };
const maxScale = 5;
const noFrame: Size = { width: 0, height: 0 };
const encoder = new TextEncoder();

const clamp = (value: number, low: number, high: number) => Math.min(Math.max(value, low), high);

function pictureShare(image: HTMLImageElement, frame: Size, box: DOMRect): Size {
  const width = image.naturalWidth || frame.width;
  const height = image.naturalHeight || frame.height;
  const fit = Math.min(box.width / width, box.height / height);
  return { width: width * fit / box.width, height: height * fit / box.height };
}

function tapPoint(event: PointerEvent, image: HTMLImageElement, frame: Size, release = false) {
  const rect = image.getBoundingClientRect();
  if (!rect.width || !rect.height) return;
  const share = pictureShare(image, frame, rect);
  const u = ((event.clientX - rect.left) / rect.width - 0.5) / share.width + 0.5;
  const v = ((event.clientY - rect.top) / rect.height - 0.5) / share.height + 0.5;
  if (!release && (u < 0 || u > 1 || v < 0 || v > 1)) return;
  const input = { u: clamp(u, 0, 1), v: clamp(v, 0, 1) };
  return {
    input, image,
    id: event.pointerId, x: event.clientX, y: event.clientY, time: performance.now(),
    marker: { left: (input.u - 0.5) * share.width, top: (input.v - 0.5) * share.height },
  };
}

function keepInside(image: HTMLImageElement, frame: Size, view: View): View {
  const { scale, x, y } = view;
  if (scale === 1) return whole;
  const box = image.parentElement!.getBoundingClientRect();
  if (!box.width || !box.height) return view;
  const share = pictureShare(image, frame, box);
  const limit = (offset: number, length: number) => {
    const room = Math.max(0, (length * scale - 1) / 2);
    return clamp(offset, -room, room);
  };
  const inside = { scale, x: limit(x, share.width), y: limit(y, share.height) };
  return inside.x === x && inside.y === y ? view : inside;
}

function Status({ title, message }: End) {
  return (
    <section role="status">
      <h2>{title}</h2>
      <p>{message}</p>
    </section>
  );
}

function Bar({ children, remote }: { children?: ReactNode; remote?: boolean }) {
  const [top, setTop] = useState(() => window.visualViewport?.offsetTop ?? 0);
  useEffect(() => {
    const visible = window.visualViewport;
    if (!visible) return;
    const follow = () => setTop(visible.offsetTop);
    visible.addEventListener("resize", follow);
    visible.addEventListener("scroll", follow);
    return () => {
      visible.removeEventListener("resize", follow);
      visible.removeEventListener("scroll", follow);
    };
  }, []);
  return (
    <header style={{ top }}>
      <div>
        <h1>{remote ? say("도움 요청", "Help request") : "도움 요청"}</h1>
        {!remote && <span>발급 후 10분 유효</span>}
      </div>
      {children}
    </header>
  );
}

export function HandoffPage({ id }: { id?: string }) {
  const [end, setEnd] = useState<End | null>(id ? null : closed());
  if (id && !end) return <Viewer key={id} id={id} finish={setEnd} />;
  return <main className="handoff"><Bar />{end && <Status {...end} />}</main>;
}

function useZoom({ width, height }: Size) {
  const size = useMemo(() => ({ width, height }), [width, height]);
  const image = useRef<HTMLImageElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const touches = useRef(new Map<number, Touch>());
  const pinch = useRef<{ view: View; x: number; y: number; distance: number }>(undefined);
  const [view, setView] = useState(whole);

  const settle = useCallback(() => setView((current) => (
    image.current ? keepInside(image.current, size, current) : current
  )), [size]);
  useEffect(() => {
    const observer = new ResizeObserver(settle);
    if (box.current) observer.observe(box.current);
    return () => observer.disconnect();
  }, [settle]);

  function span() {
    const [a, b] = touches.current.values();
    if (!b || !box.current || !(a.onImage || b.onImage)) return;
    const rect = box.current.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    return {
      x: ((a.x + b.x) / 2 - rect.left) / rect.width - 0.5,
      y: ((a.y + b.y) / 2 - rect.top) / rect.height - 0.5,
      distance: Math.max(1, Math.hypot(a.x - b.x, a.y - b.y)),
    };
  }
  function anchor() {
    const from = span();
    pinch.current = from && { ...from, view };
  }

  return {
    image, box, view, settle,
    reset: () => setView(whole),
    press(event: PointerEvent) {
      if (event.isPrimary) touches.current.clear();
      touches.current.set(event.pointerId, {
        x: event.clientX, y: event.clientY, onImage: event.target === image.current,
      });
      anchor();
      return touches.current.size === 1;
    },
    move(event: PointerEvent) {
      const touch = touches.current.get(event.pointerId);
      if (!touch) return;
      touch.x = event.clientX;
      touch.y = event.clientY;
      const from = pinch.current;
      const to = span();
      if (!from || !to || !image.current) return;
      const scale = clamp(from.view.scale * to.distance / from.distance, 1, maxScale);
      const ratio = scale / from.view.scale;
      setView(keepInside(image.current, size, {
        scale,
        x: to.x - (from.x - from.view.x) * ratio,
        y: to.y - (from.y - from.view.y) * ratio,
      }));
    },
    lift(event: PointerEvent) {
      if (touches.current.delete(event.pointerId)) anchor();
    },
  };
}

function useHandoff(id: string, finish: (end: End) => void) {
  const [windowStop, setWindowStop] = useState<End>();
  const [frame, setFrame] = useState<Display>();
  const [blocked, setBlocked] = useState("");
  const [shared, setShared] = useState(false);
  const [latency, setLatency] = useState<number>();
  const [notice, setNotice] = useState("");
  const [text, setText] = useState("");
  const [sending, setSending] = useState<"input" | "done" | null>(null);
  const submit = useRef<(action: Action) => boolean>(() => false);
  const reopen = useRef(() => {});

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
    let refused = false;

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
      if (document.hidden || stopped || refused || mode === "doneOnly" || current === "done" || opening || socket) return;
      const request = new AbortController();
      opening = request;
      const timeout = window.setTimeout(() => request.abort(), mode === "opening" ? 45000 : 15000);
      try {
        const first = await requestHandoff(id, "screen", request.signal);
        if (opening !== request) return;
        if ("title" in first) return end(first);
        if ("blocked" in first) {
          refused = true;
          return setBlocked(first.blocked);
        }
        if ("remote" in first) {
          setShared(first.shared);
          timer = window.setTimeout(() => location.replace(first.remote), first.shared ? 1500 : 0);
          return;
        }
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
        if (opening !== request) return;
        if (mode === "active") return retry();
        refused = true;
        setBlocked(say("연결이 끊겼거나 준비가 늦어지고 있어요. 잠시 뒤 다시 열어 주세요.",
          "The connection was lost or preparing is taking longer. Open it again in a moment."));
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
    reopen.current = () => {
      refused = false;
      setBlocked("");
      void connect();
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

  return { frame, blocked, shared, reopen, windowStop, notice, latency, text, setText, sending, submit };
}

function Viewer({ id, finish }: { id: string; finish: (end: End) => void }) {
  const { frame, blocked, shared, reopen, windowStop, notice, latency, text, setText, sending, submit } = useHandoff(id, finish);
  const zoom = useZoom(frame ?? noFrame);
  const { image, box, view } = zoom;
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
  if (blocked) return (
    <main className="handoff">
      <Bar remote><button onClick={() => reopen.current()}>{say("화면 열기", "Open screen")}</button></Bar>
      <Status title={say("화면을 열지 못했어요", "Could not open the screen")} message={blocked} />
    </main>
  );
  if (!frame && !windowStop) return (
    <main className="handoff">
      <p role="status">{shared
        ? say("다른 창도 함께 보여요.", "Other windows are visible too.")
        : say("화면을 준비하고 있어요. 10초쯤 걸려요.", "Preparing the screen. This takes about 10 seconds.")}</p>
    </main>
  );
  if (windowStop) return <main className="handoff"><Bar>{done}</Bar><Status {...windowStop} /></main>;

  const drop = (event: PointerEvent) => {
    zoom.lift(event);
    if (start.current?.id === event.pointerId) start.current = undefined;
  };

  return (
    <main
      className="handoff"
      onPointerDown={(event) => {
        if (event.button !== 0) return;
        start.current = undefined;
        if (!zoom.press(event) || !tappable || !image.current || event.target !== image.current) return;
        start.current = tapPoint(event, image.current, frame);
        if (start.current) image.current.setPointerCapture(event.pointerId);
      }}
      onPointerMove={zoom.move}
      onLostPointerCapture={drop}
      onPointerCancel={drop}
      onPointerUp={(event) => {
        const from = start.current;
        drop(event);
        if (!tappable || !from || from.id !== event.pointerId || from.image !== image.current) return;
        const to = tapPoint(event, from.image, frame, true);
        if (!to) return;
        const input = Math.hypot(to.x - from.x, to.y - from.y) < 10 ? from.input : {
          start_x: from.input.u, start_y: from.input.v, end_x: to.input.u, end_y: to.input.v,
          duration_ms: Math.round(to.time - from.time),
        };
        if (submit.current({ input, tappedAt: to.time })) setMarker(to.marker);
      }}
    >
      <Bar>{done}</Bar>
      <div className="handoff-screen" ref={box}>
        {frame ? (
          <img
            ref={image}
            src={frame.url}
            alt="도움이 필요한 맥 창"
            draggable={false}
            aria-disabled={!tappable}
            style={{ transform: `translate(${view.x * 100}%, ${view.y * 100}%) scale(${view.scale})` }}
            onLoad={() => {
              frame.loaded(true);
              zoom.settle();
            }}
            onError={() => frame.loaded(false)}
          />
        ) : <span>창을 불러오는 중…</span>}
        {marker && <i
          style={{
            left: `${50 + (view.x + marker.left * view.scale) * 100}%`,
            top: `${50 + (view.y + marker.top * view.scale) * 100}%`,
          }}
          onAnimationEnd={() => setMarker(undefined)}
        />}
      </div>
      <div className="handoff-status">
        <span role="status">
          {notice || (!frame ? "연결을 확인하고 있어요." : sending ? "처리 중…" : "창 안을 탭하거나 드래그해 주세요.")}
        </span>
        {latency !== undefined && <small>최근 입력 {latency} ms</small>}
        {view.scale > 1 && <button onClick={zoom.reset}>원래 크기</button>}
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
    </main>
  );
}
