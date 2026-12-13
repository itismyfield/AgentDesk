import { useId, useLayoutEffect, useRef, useState } from "react";
import { ZoomIn } from "lucide-react";
import { z } from "zod";
import { useI18n } from "../../i18n";
import { Modal } from "../common/overlay/Modal";

const PREVIEW_HEIGHT = 320;
const captureSchema = z.object({
  issue: z.number().int().positive(),
  caption: z.string().trim().min(1).regex(/^[^\r\n\u2028\u2029]+$/u),
  assetName: z.string().regex(/^\d{4}-\d{2}-\d{2}-[1-9]\d*-[\p{L}\p{N}][\p{L}\p{N}\p{M}_ -]*\.(?:png|jpe?g|webp)$/iu),
}).refine(({ assetName, issue }) =>
  assetName.startsWith(`-${issue}-`, 10) && z.iso.date().safeParse(assetName.slice(0, 10)).success,
);

export function VerificationCaptureBlock({ value }: { value: unknown }) {
  if (value == null) return null;
  const result = captureSchema.safeParse(value);
  if (!result.success) {
    console.error("Release note capture data is malformed:", result.error.issues);
    return null;
  }
  return <Capture key={result.data.assetName} {...result.data} />;
}

function Capture({ issue, caption, assetName }: z.infer<typeof captureSchema>) {
  const { t } = useI18n();
  const src = `/api/release-notes/assets/${encodeURIComponent(assetName)}`;
  const alt = `#${issue} · ${caption}`;
  const original = t({ ko: "원본 보기", en: "View original" });
  const previewId = useId();
  const image = useRef<HTMLImageElement>(null);
  const [tall, setTall] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [open, setOpen] = useState(false);
  const [status, setStatus] = useState<"loading" | "ready" | "failed">("loading");

  useLayoutEffect(() => {
    const target = image.current;
    if (status !== "ready" || !target) return;
    const measure = () => setTall(target.getBoundingClientRect().height > PREVIEW_HEIGHT);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(target);
    return () => observer.disconnect();
  }, [status]);

  return (
    <figure className="m-0! w-full min-w-0 max-w-full">
      <figcaption className="mb-2! flex flex-wrap items-center gap-2 text-sm text-[var(--fg)] [overflow-wrap:anywhere]">
        <span className="font-semibold text-[var(--accent)]">#{issue}</span>
        <span className="min-w-0 flex-1">{caption}</span>
        {status === "ready" && (
          <label htmlFor={previewId} className="inline-flex cursor-zoom-in items-center gap-1 text-xs text-[var(--fg-muted)]">
            <ZoomIn size={14} aria-hidden="true" />
            {original}
          </label>
        )}
      </figcaption>
      {status === "failed" ? (
        <p role="status" className="text-sm text-[var(--fg-muted)]">
          {t({ ko: "캡처를 불러오지 못했어요.", en: "Could not load the capture." })}
        </p>
      ) : (
        <button
          id={previewId}
          type="button"
          disabled={status !== "ready"}
          aria-label={`${original}: ${alt}`}
          aria-haspopup="dialog"
          className="block w-full min-w-0 enabled:cursor-zoom-in overflow-hidden bg-[var(--bg-1)]"
          style={{ maxHeight: tall && !expanded ? PREVIEW_HEIGHT : undefined }}
          onClick={(event) => {
            event.currentTarget.focus({ preventScroll: true });
            setOpen(true);
          }}
        >
          <img ref={image} className="block h-auto w-full" src={src} alt={alt}
            onLoad={() => setStatus("ready")} onError={() => setStatus("failed")} />
        </button>
      )}
      {tall && status === "ready" && (
        <button
          type="button"
          className="min-h-11 w-full text-sm font-medium text-[var(--accent)]"
          aria-controls={previewId}
          aria-expanded={expanded}
          onClick={() => setExpanded((current) => !current)}
        >
          {expanded ? t({ ko: "접기", en: "Collapse" }) : t({ ko: "펼치기", en: "Expand" })}
        </button>
      )}
      <Modal open={open} onClose={() => setOpen(false)} title={`#${issue} · ${original}`} size="xl">
        <div tabIndex={0} role="region" aria-label={alt} className="max-h-[60dvh] max-w-full overflow-auto overscroll-contain">
          <img src={src} alt={alt} className="block h-auto w-auto max-w-none" />
        </div>
      </Modal>
    </figure>
  );
}
