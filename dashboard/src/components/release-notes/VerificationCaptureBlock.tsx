import { useEffect, useId, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { ZoomIn } from "lucide-react";
import { z } from "zod";
import { useI18n } from "../../i18n";
import { credentialScope, getAuthSnapshot, subscribeAuth } from "../../api/authState";
import { getProtectedReleaseNoteAsset, releaseNoteAssetUrl } from "../../api/releaseNotes";
import { Modal } from "../common/overlay/Modal";

const PREVIEW_HEIGHT = 320;
const belongsToIssue = ({ assetName, issue }: { assetName: string; issue: number }) =>
  assetName.startsWith(`-${issue}-`, 10) && z.iso.date().safeParse(assetName.slice(0, 10)).success;

const captureSchema = z.object({
  issue: z.number().int().positive(),
  caption: z.string().trim().min(1).regex(/^[^\r\n\u2028\u2029]+$/u),
  assetName: z.string().regex(/^\d{4}-\d{2}-\d{2}-[1-9]\d*-[\p{L}\p{N}][\p{L}\p{N}\p{M}_ -]*\.(?:png|jpe?g|webp)$/iu),
}).refine(belongsToIssue);

function useAssetSource(name: string, protectedAsset: boolean) {
  const [url, setUrl] = useState<string>();
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!protectedAsset) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, credentialScope().signal]);
    let objectUrl: string | undefined;
    const revoke = () => {
      if (objectUrl) URL.revokeObjectURL(objectUrl);
      objectUrl = undefined;
    };
    signal.addEventListener("abort", revoke, { once: true });
    void getProtectedReleaseNoteAsset(name, signal).then((blob) => {
      signal.throwIfAborted();
      objectUrl = URL.createObjectURL(blob);
      setUrl(objectUrl);
    }).catch(() => {
      if (!signal.aborted) setFailed(true);
    });
    return () => controller.abort();
  }, [name, protectedAsset]);
  return { url: protectedAsset ? url : releaseNoteAssetUrl(name), failed };
}

export function VerificationCaptureBlock({ value }: { value: unknown }) {
  const auth = useSyncExternalStore(subscribeAuth, getAuthSnapshot);
  if (value == null || (auth.authEnabled && auth.phase !== "authenticated")) return null;
  const result = captureSchema.safeParse(value);
  if (!result.success) {
    console.error("Release note capture data is malformed:", result.error.issues);
    return null;
  }
  return <Capture key={`${auth.generation}:${result.data.assetName}`} protectedAsset={Boolean(credentialScope().token)} {...result.data} />;
}

function Capture({ issue, caption, assetName, protectedAsset }: z.infer<typeof captureSchema> & { protectedAsset: boolean }) {
  const { t } = useI18n();
  const { url: src, failed } = useAssetSource(assetName, protectedAsset);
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
    if (!target) return;
    const measure = () => setTall(target.getBoundingClientRect().height > PREVIEW_HEIGHT);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(target);
    return () => observer.disconnect();
  }, [status, src]);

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
      {status === "failed" || failed ? (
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
          {src && <img ref={image} className="block h-auto w-full" src={src} alt={alt}
            onLoad={() => setStatus("ready")} onError={() => setStatus("failed")} />}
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
          {src && <img src={src} alt={alt} className="block h-auto w-auto max-w-none" />}
        </div>
      </Modal>
    </figure>
  );
}

const videoSchema = z.object({
  issue: captureSchema.shape.issue,
  caption: captureSchema.shape.caption,
  assetName: z.string().regex(/^\d{4}-\d{2}-\d{2}-[1-9]\d*-[\p{L}\p{N}][\p{L}\p{N}\p{M}_ -]*\.(?:mp4|webm)$/iu),
  posterName: captureSchema.shape.assetName,
}).refine(({ issue, assetName, posterName }) =>
  belongsToIssue({ issue, assetName }) && belongsToIssue({ issue, assetName: posterName }) &&
  assetName.slice(0, 10) === posterName.slice(0, 10) &&
  [assetName, posterName].every((name) => !/[\r\n\u2028\u2029]/u.test(name) && new TextEncoder().encode(name).length <= 2048),
);

export function DemoVideoBlock({ value }: { value: unknown }) {
  const auth = useSyncExternalStore(subscribeAuth, getAuthSnapshot);
  if (value == null || (auth.authEnabled && auth.phase !== "authenticated")) return null;
  const result = videoSchema.safeParse(value);
  if (!result.success) {
    console.error("Release note demo video data is malformed:", result.error.issues);
    return null;
  }
  return <DemoVideo key={`${auth.generation}:${result.data.assetName}:${result.data.posterName}`} protectedAsset={Boolean(credentialScope().token)} {...result.data} />;
}

function DemoVideo({ issue, caption, assetName, posterName, protectedAsset }: z.infer<typeof videoSchema> & { protectedAsset: boolean }) {
  const { t } = useI18n();
  const [failed, setFailed] = useState(false);
  const video = useAssetSource(assetName, protectedAsset);
  const poster = useAssetSource(posterName, protectedAsset);
  return (
    <figure className="m-0! w-full min-w-0 max-w-full">
      <figcaption className="mb-2! flex flex-wrap items-center gap-2 text-sm text-[var(--fg)] [overflow-wrap:anywhere]">
        <span className="font-semibold text-[var(--accent)]">#{issue}</span>
        <span className="min-w-0 flex-1">{caption}</span>
        {video.url && <a href={video.url} target="_blank" rel="noopener" referrerPolicy="same-origin" className="text-xs text-[var(--fg-muted)] underline">
          {t({ ko: "원본 영상 보기", en: "View original video" })}
        </a>}
      </figcaption>
      {failed || video.failed || poster.failed ? (
        <p role="status" className="text-sm text-[var(--fg-muted)]">
          {t({ ko: "시연 영상을 불러오지 못했어요.", en: "Could not load the demo video." })}
        </p>
      ) : video.url && poster.url ? (
        <video
          className="block h-auto w-full min-w-0 max-w-full bg-[var(--bg-1)]"
          aria-label={`#${issue} · ${caption}`}
          src={video.url}
          poster={poster.url}
          controls
          data-vaul-no-drag
          playsInline
          preload="metadata"
          onError={() => setFailed(true)}
        />
      ) : (
        <p role="status" className="text-sm text-[var(--fg-muted)]">
          {t({ ko: "시연 영상을 불러오는 중이에요.", en: "Loading the demo video." })}
        </p>
      )}
    </figure>
  );
}
