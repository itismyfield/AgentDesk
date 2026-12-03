import { useQuery } from "@tanstack/react-query";
import { useCallback } from "react";
import { useSearchParams } from "react-router";
import { PageFrame } from "../../app/PageFrame";
import { getReleaseNote, getReleaseNotes, type ReleaseNoteSummary } from "../../api/releaseNotes";
import { useSettings } from "../../contexts/SettingsContext";
import { EmptyState } from "../../kit/free/empty-state-clean";
import { Select } from "../../kit/free/select-clean";
import { SectionErrorRetry, SectionLoading } from "../agent-manager/AgentInfoCardSections";
import ReleaseNoteSurface from "./ReleaseNoteSurface";

const shortDay = (day: string) => `${Number(day.slice(5, 7))}/${Number(day.slice(8, 10))}`;

export function periodLabel(note: Pick<ReleaseNoteSummary, "period_start" | "period_end">): string {
  return note.period_start === note.period_end
    ? shortDay(note.period_end)
    : `${shortDay(note.period_start)}–${shortDay(note.period_end)}`;
}

export default function ReleaseNotesPage() {
  const { settings } = useSettings();
  const isKo = settings.language === "ko";
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const [params, setParams] = useSearchParams();

  const list = useQuery({ queryKey: ["release-notes"], queryFn: ({ signal }) => getReleaseNotes(signal) });
  const notes = list.data ?? [];
  const requested = params.get("note");
  const selected = notes.find((note) => note.id === requested) ?? notes[0];
  const detail = useQuery({
    queryKey: ["release-notes", selected?.id, selected?.updated_at],
    queryFn: ({ signal }) => getReleaseNote(selected!.id, signal),
    enabled: Boolean(selected),
  });

  const choose = (id: string) =>
    setParams((prev) => {
      const next = new URLSearchParams(prev);
      next.set("note", id);
      return next;
    }, { replace: true });

  const picker =
    notes.length > 1 && selected ? (
      <Select
        aria-label={tr("릴리스 노트 기간", "Release note period")}
        className="w-full sm:w-64"
        value={selected.id}
        onChange={choose}
        options={notes.map((note) => ({ value: note.id, label: periodLabel(note), description: note.title }))}
      />
    ) : null;

  let body;
  if (list.isPending) body = <SectionLoading label={tr("릴리스 노트를 불러오는 중", "Loading release notes")} />;
  else if (list.isError)
    body = (
      <SectionErrorRetry
        message={tr("릴리스 노트 목록을 불러오지 못했어요.", "Could not load release notes.")}
        retryLabel={tr("다시 시도", "Retry")}
        onRetry={() => void list.refetch()}
      />
    );
  else if (!selected)
    body = (
      <EmptyState
        title={tr("아직 릴리스 노트가 없어요", "No release notes yet")}
        text={tr(
          "매일 09:00에 바뀐 것을 정리해 올려요. 7일이 지난 노트는 지워져요.",
          "A note about what changed arrives daily at 09:00. Notes older than 7 days are removed.",
        )}
      />
    );
  else if (detail.isPending) body = <SectionLoading label={tr("노트를 불러오는 중", "Loading the note")} />;
  else if (detail.isError)
    body = (
      <SectionErrorRetry
        message={tr("이 노트를 불러오지 못했어요.", "Could not load this note.")}
        retryLabel={tr("다시 시도", "Retry")}
        onRetry={() => void detail.refetch()}
      />
    );
  else
    body = (
      <article aria-label={detail.data.title} className="min-w-0">
        <ReleaseNoteSurface note={detail.data} tr={tr} />
      </article>
    );

  return (
    <PageFrame
      testId="release-notes-page"
      title={tr("릴리스 노트", "Release notes")}
      description={tr("AgentDesk에서 요즘 무엇이 얼마나 바뀌었는지 하루 한 번 정리해요.", "A daily summary of what changed in AgentDesk and by how much.")}
      actions={picker}
    >
      <div className="w-full max-w-[960px] min-w-0">{body}</div>
    </PageFrame>
  );
}
