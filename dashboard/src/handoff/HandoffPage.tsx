import { useEffect, useRef, useState, type MouseEvent } from "react";
import { closed, keys, reply, requestHandoff, unconfirmed, type End, type Frame, type Input } from "./handoffApi";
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
    let current: Action | "frame" | undefined;
    let queue: Action[] = [];

    function cancelInputs(keepSeq?: number) {
      queue = queue.filter((action) => action === "done" ||
        ("frame_seq" in action.input && action.input.frame_seq === keepSeq));
    }

    function releaseImage() {
      if (url) URL.revokeObjectURL(url);
      url = undefined;
    }

    function poll() {
      if (!document.hidden && !stopped && mode !== "doneOnly" && !current) void run("frame");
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
        if ("windowStopped" in result) {
          const { title, message } = result.windowStopped;
          if (mode === "opening" || action === "done") return end({ title, message: `${message} ${reply}` });
          mode = "doneOnly";
          releaseImage();
          setFrame(undefined);
          setText("");
          setWindowStop(result.windowStopped);
          cancelInputs();
          return;
        }
        if ("refused" in result) {
          cancelInputs();
          setNotice(result.refused);
          return;
        }
        mode = "active";
        if (queue[0] === "done") return;
        const { width, height, seq, stale } = result;
        releaseImage();
        const src = URL.createObjectURL(result.blob);
        url = src;
        const loaded = await new Promise<boolean>((resolve) => {
          setFrame({ width, height, seq, url: src, loaded: resolve });
        });
        if (stopped) return;
        if (!loaded) throw new Error();
        if (typeof action !== "string") {
          if (action.tappedAt !== undefined && !stale) {
            setLatency(Math.round(performance.now() - action.tappedAt));
          }
          if ("text" in action.input && !stale) setText("");
          if (stale) cancelInputs(seq);
          setNotice(stale ? "화면이 바뀌었어요. 확인 후 다시 탭해 주세요." : "");
        }
      } catch {
        if (stopped) return;
        if (action === "done") return end(unconfirmed);
        setFrame(undefined);
        if (action !== "frame") {
          cancelInputs();
          setNotice("입력 결과를 확인할 수 없어요. 화면을 확인해 주세요.");
        }
      } finally {
        window.clearTimeout(timeout);
        current = undefined;
        if (!stopped) {
          const next = queue.shift();
          if (next) {
            void run(next);
          } else {
            setSending(null);
            if (!document.hidden && mode !== "doneOnly") timer = window.setTimeout(poll, 1000);
          }
        }
      }
    }

    submit.current = (action) => {
      if (stopped || document.hidden || current === "done" || queue.includes("done")) return false;
      if (action !== "done" && mode !== "active") return false;
      window.clearTimeout(timer);
      setNotice("");
      setSending(action === "done" ? "done" : "input");
      if (current) queue.push(action);
      else void run(action);
      return true;
    };
    document.addEventListener("visibilitychange", visibility);
    queueMicrotask(poll);
    return () => {
      stopped = true;
      document.removeEventListener("visibilitychange", visibility);
      window.clearTimeout(timer);
      controller?.abort();
      releaseImage();
    };
  }, [id, finish]);

  return { frame, windowStop, notice, latency, text, setText, sending, submit };
}

function Viewer({ id, finish }: { id: string; finish: (end: End) => void }) {
  const { frame, windowStop, notice, latency, text, setText, sending, submit } = useHandoff(id, finish);
  const [marker, setMarker] = useState<Marker>();
  const shown = useRef<Display>(undefined);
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
            onLoad={() => {
              shown.current = frame;
              frame.loaded(true);
            }}
            onError={() => frame.loaded(false)}
            onClick={(event) => {
              if (!tappable || !shown.current) return;
              const point = tapPoint(event, shown.current);
              if (point && submit.current({ input: point.input, tappedAt: performance.now() })) {
                setMarker(point.marker);
              }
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
      {done}
    </>
  );
}
