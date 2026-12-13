import { useEffect, useRef, useState, type MouseEvent } from "react";
import { closed, keys, requestHandoff, unconfirmed, type End, type Frame, type Input } from "./handoffApi";
import "./HandoffPage.css";

type Display = Pick<Frame, "seq" | "width" | "height"> & {
  url: string;
  loaded: (success: boolean) => void;
};
type Action = { input: Input; tappedAt?: number } | "done";
type Marker = { left: string; top: string };
const encoder = new TextEncoder();

function tapPoint(event: MouseEvent<HTMLImageElement>, frame: Display) {
  const rect = event.currentTarget.getBoundingClientRect();
  const scale = Math.min(rect.width / frame.width, rect.height / frame.height);
  if (!scale) return;
  const x = event.clientX - rect.left;
  const y = event.clientY - rect.top;
  const u = (x - rect.width / 2) / (frame.width * scale) + 0.5;
  const v = (y - rect.height / 2) / (frame.height * scale) + 0.5;
  if (u < 0 || u > 1 || v < 0 || v > 1) return;
  return {
    input: { u, v, frame_seq: frame.seq },
    marker: { left: `${100 * x / rect.width}%`, top: `${100 * y / rect.height}%` },
  };
}

export function HandoffPage({ id }: { id?: string }) {
  const [end, setEnd] = useState<End | null>(id ? null : closed());
  return (
    <main className="handoff">
      <header>
        <h1>도움 요청</h1>
        <span>발급 후 10분 유효</span>
      </header>
      {end ? (
        <section role="status">
          <h2>{end.title}</h2>
          <p>{end.message}</p>
        </section>
      ) : id && <Viewer key={id} id={id} finish={setEnd} />}
    </main>
  );
}

function useHandoff(id: string, finish: (end: End) => void) {
  const [frame, setFrame] = useState<Display>();
  const displayed = useRef<number>(0);
  const [latency, setLatency] = useState<number>();
  const [notice, setNotice] = useState("");
  const [text, setText] = useState("");
  const [sending, setSending] = useState<"input" | "done" | null>(null);
  const submit = useRef<(action: Action) => void>(() => {});

  useEffect(() => {
    let stopped = false;
    let timer: number | undefined;
    let controller: AbortController | undefined;
    let url: string | undefined;
    let current: Action | "frame" | undefined;
    let pending: Action | undefined;

    function poll() {
      if (!document.hidden && !stopped && !current) void run("frame");
    }

    function visibility() {
      window.clearTimeout(timer);
      poll();
    }

    function end(result: End) {
      stopped = true;
      finish(result);
    }

    async function run(action: Action | "frame") {
      current = action;
      const request = new AbortController();
      controller = request;
      const timeout = window.setTimeout(() => request.abort(), 15000);
      try {
        const result = await requestHandoff(id, typeof action === "string" ? action : action.input, request.signal);
        if (stopped) return;
        if ("title" in result) return end(result);
        if (pending === "done") return;
        const { width, height, seq, stale } = result;
        if (url) URL.revokeObjectURL(url);
        const src = URL.createObjectURL(result.blob);
        url = src;
        const loaded = await new Promise<boolean>((resolve) => {
          setFrame({ width, height, seq, url: src, loaded: resolve });
        });
        if (stopped) return;
        if (!loaded) throw new Error();
        displayed.current = seq;
        if (typeof action !== "string") {
          if (action.tappedAt !== undefined && !stale) {
            setLatency(Math.round(performance.now() - action.tappedAt));
          }
          if ("text" in action.input && !stale) setText("");
          setNotice(stale ? "화면이 바뀌었어요. 확인 후 다시 탭해 주세요." : "");
        }
      } catch {
        if (stopped) return;
        if (action === "done") return end(unconfirmed);
        setFrame(undefined);
        if (action !== "frame") setNotice("입력 결과를 확인할 수 없어요. 화면을 확인해 주세요.");
      } finally {
        window.clearTimeout(timeout);
        current = undefined;
        if (!stopped) {
          if (action !== "frame") setSending(null);
          if (pending) {
            const next = pending;
            pending = undefined;
            void run(next);
          } else if (!document.hidden) {
            timer = window.setTimeout(poll, 1000);
          }
        }
      }
    }

    submit.current = (action) => {
      if (stopped || document.hidden || pending || (current && current !== "frame")) return;
      window.clearTimeout(timer);
      setNotice("");
      setSending(action === "done" ? "done" : "input");
      if (current) pending = action;
      else void run(action);
    };
    document.addEventListener("visibilitychange", visibility);
    queueMicrotask(poll);
    return () => {
      stopped = true;
      document.removeEventListener("visibilitychange", visibility);
      window.clearTimeout(timer);
      controller?.abort();
      if (url) URL.revokeObjectURL(url);
    };
  }, [id, finish]);

  return { frame, displayed, notice, latency, text, setText, sending, submit };
}

function Viewer({ id, finish }: { id: string; finish: (end: End) => void }) {
  const { frame, displayed, notice, latency, text, setText, sending, submit } = useHandoff(id, finish);
  const [marker, setMarker] = useState<Marker>();
  const composing = useRef(false);
  const tooLong = encoder.encode(text).length > 4096;
  const disabled = !frame || sending !== null;
  const canSend = !disabled && !tooLong && text.length > 0;
  const send = () => {
    if (canSend && !composing.current) submit.current({ input: { text } });
  };

  return (
    <>
      <div className="handoff-screen">
        {frame ? (
          <img
            src={frame.url}
            alt="도움이 필요한 맥 창"
            draggable={false}
            onLoad={() => frame.loaded(true)}
            onError={() => frame.loaded(false)}
            onClick={(event) => {
              if (disabled || displayed.current !== frame.seq) return;
              const point = tapPoint(event, frame);
              if (!point) return;
              setMarker(point.marker);
              submit.current({ input: point.input, tappedAt: performance.now() });
            }}
          />
        ) : <span>창을 불러오는 중…</span>}
        {marker && <i style={marker} onAnimationEnd={() => setMarker(undefined)} />}
      </div>
      <div className="handoff-status">
        <span role="status">
          {notice || (!frame ? "연결을 확인하고 있어요." : sending ? "처리 중…" : "창 안을 탭해 주세요.")}
        </span>
        {latency !== undefined && <small>최근 탭 {latency} ms</small>}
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
      <button className="handoff-done" disabled={disabled} onClick={() => submit.current("done")}>
        {sending === "done" ? "완료 전달 중…" : "다 했어요"}
      </button>
    </>
  );
}
