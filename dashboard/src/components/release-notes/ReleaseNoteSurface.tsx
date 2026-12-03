import { useMemo, type CSSProperties } from "react";
import { A2uiSurface, MarkdownComponentContext } from "@a2ui/react";
import { MessageProcessor } from "@a2ui/web_core";
import { basicCatalog } from "@a2ui/web_core/catalogs/basic/v1";
import type { ReleaseNote } from "../../api/releaseNotes";
import { EmptyState } from "../../kit/free/empty-state-clean";
import MarkdownContent from "../common/MarkdownContent";
import { releaseNotesCatalog } from "./releaseNotesCatalog";

type Tr = (ko: string, en: string) => string;

/** Feeds a stored note to a fresh processor; the numbers arrive last, from `data_model`, so the model never writes them. */
export function buildNoteSurfaces(note: Pick<ReleaseNote, "messages" | "data_model">) {
  const processor = new MessageProcessor([releaseNotesCatalog, basicCatalog]);
  const errors = processor.processMessagesWithErrors(note.messages);
  const surfaces = [...processor.model.surfacesMap.values()];
  if (note.data_model) {
    for (const surface of surfaces) {
      errors.push(
        ...processor.processMessagesWithErrors({
          version: "1.0",
          updateDataModel: { surfaceId: surface.id, path: "/", value: note.data_model },
        }),
      );
    }
  }
  if (errors.length > 0) console.error("Release note A2UI errors:", errors);
  return { surfaces, errorCount: errors.length };
}

// A2UI's stylesheet is unlayered, so it beats Tailwind's layered utilities: margins need `!`, variables go inline.
const NoteMarkdown = ({ markdown }: { markdown: string }) => (
  <MarkdownContent content={markdown} className="break-keep! [&_li+li]:mt-1! [&_ol]:list-decimal! [&_ol]:pl-5! [&_p+p]:mt-2.5! [&_ul]:list-disc! [&_ul]:pl-5!" />
);

// `a2ui-light` makes A2UI re-declare its derived variables on this box so they follow these values;
// color-scheme stays the dashboard's.
const A2UI_VARS = {
  colorScheme: "inherit",
  "--a2ui-color-background": "var(--bg)",
  "--a2ui-color-on-background": "var(--fg)",
  "--a2ui-color-surface": "var(--bg-1)",
  "--a2ui-color-on-surface": "var(--fg)",
  "--a2ui-color-primary": "var(--accent)",
  "--a2ui-color-on-primary": "var(--accent-ink)",
  "--a2ui-color-secondary": "var(--bg-2)",
  "--a2ui-color-on-secondary": "var(--fg)",
  "--a2ui-color-border": "var(--line)",
  "--a2ui-border-radius": "12px",
  "--a2ui-font-size": "15px",
  "--a2ui-font-size-xs": "13px",
  "--a2ui-font-family-monospace": "var(--font-mono)",
  "--a2ui-text-color-text": "var(--fg)",
  "--a2ui-text-caption-color": "var(--fg-muted)",
  "--a2ui-column-gap": "12px",
  "--a2ui-list-padding": "0",
  "--a2ui-list-gap": "12px",
  "--a2ui-card-padding": "16px",
  "--a2ui-card-margin": "0",
  "--a2ui-card-box-shadow": "none",
  "--a2ui-card-border": "1px solid var(--line-soft)",
} as CSSProperties;

export default function ReleaseNoteSurface({ note, tr }: { note: ReleaseNote; tr: Tr }) {
  const built = useMemo(() => buildNoteSurfaces(note), [note]);

  if (built.surfaces.length === 0) {
    return (
      <EmptyState
        title={tr("이 노트를 그리지 못했어요", "This note could not be drawn")}
        text={tr("저장된 A2UI 메시지에 화면이 없어요. 생성기 기록을 확인해 주세요.", "The stored A2UI messages create no surface. Check the generator log.")}
      />
    );
  }

  return (
    <MarkdownComponentContext.Provider value={NoteMarkdown}>
      <div
        data-testid="release-note-surface"
        className="a2ui-light min-w-0 text-[15px] leading-6 break-keep [overflow-wrap:anywhere]"
        style={A2UI_VARS}
      >
        {built.surfaces.map((surface) => (
          <A2uiSurface key={surface.id} surface={surface} />
        ))}
      </div>
      {built.errorCount > 0 ? (
        <p className="m-0 mt-3 text-xs text-[var(--fg-muted)]">
          {tr(`일부 요소 ${built.errorCount}개를 그리지 못했어요.`, `${built.errorCount} part(s) could not be drawn.`)}
        </p>
      ) : null}
    </MarkdownComponentContext.Provider>
  );
}
