import { useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";

export function Tip({ text, label }: { text: string; label?: string }) {
  const id = useId();
  const button = useRef<HTMLButtonElement>(null);
  const tooltip = useRef<HTMLSpanElement>(null);
  const [rect, setRect] = useState<DOMRect | null>(null);
  const show = () => setRect(button.current?.getBoundingClientRect() ?? null);
  const hide = () => setRect(null);
  useEffect(() => {
    if (!rect) return;
    const outside = (event: PointerEvent) => {
      if (event.target instanceof Node && !button.current?.contains(event.target) && !tooltip.current?.contains(event.target)) hide();
    };
    document.addEventListener("pointerdown", outside, true);
    return () => document.removeEventListener("pointerdown", outside, true);
  }, [rect]);
  return (
    <span className="relative inline-flex shrink-0" onPointerLeave={event => {
      if (label && event.pointerType === "mouse" && document.activeElement !== button.current) hide();
    }}>
      <button ref={button} type="button" aria-label={label ?? text} aria-expanded={Boolean(rect)} aria-describedby={rect ? id : undefined}
        className={label ? "cursor-help underline decoration-dotted underline-offset-4 pointer-coarse:min-h-11" : "inline-flex size-7 items-center justify-center rounded-full border-0 bg-transparent text-xs font-medium text-[var(--fg-muted)] hover:text-[var(--fg)] max-[899px]:size-11 pointer-coarse:size-11"}
        onPointerEnter={event => { if (label && event.pointerType === "mouse") show(); }} onFocus={label ? show : undefined}
        onBlur={hide} onKeyDown={event => { if (event.key === "Escape") hide(); }} onClick={!label && rect ? hide : show}>
        {label ?? <span aria-hidden className="inline-flex size-4 items-center justify-center rounded-full border border-[var(--line)] text-[11px] leading-none">?</span>}
      </button>
      {rect && createPortal(<span ref={tooltip} id={id} role="tooltip" onMouseDown={event => event.preventDefault()}
        className="pointer-events-auto fixed z-[90] max-h-40 w-[min(18rem,calc(100vw-2rem))] overflow-y-auto rounded-[var(--r-md)] border border-[var(--line-soft)] bg-[var(--bg-2)] px-3 py-2.5 text-xs leading-5 font-normal whitespace-pre-wrap text-[var(--fg)] shadow-[var(--shadow-md)] [overflow-wrap:anywhere]"
        style={{
          left: `clamp(1rem, ${rect.left}px, 100vw - 19rem)`,
          ...(rect.bottom + 176 <= window.innerHeight ? { top: rect.bottom } : { bottom: window.innerHeight - rect.top }),
        }}>{text}</span>, document.body)}
    </span>
  );
}
