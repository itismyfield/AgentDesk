import { Suspense, lazy, useState } from "react";
import { useI18n } from "../../i18n";
import { Modal } from "../common/overlay/Modal";

const EmojiPickerLibraryPanel = lazy(() => import("./EmojiPickerLibraryPanel"));

export default function EmojiPicker({
  id,
  value,
  onChange,
  size = "md",
  "aria-label": ariaLabel,
  dialogLabel,
}: {
  id?: string;
  value: string;
  onChange: (emoji: string) => void;
  size?: "sm" | "md";
  "aria-label"?: string;
  dialogLabel?: string;
}) {
  const [open, setOpen] = useState(false);
  const { t: tr } = useI18n();

  const btnSize = size === "sm" ? "w-11 h-11 text-lg" : "w-14 h-11 text-xl";
  const pickerWidth = size === "sm" ? 300 : 336;
  const pickerHeight = size === "sm" ? 360 : 420;
  const resolvedDialogLabel =
    dialogLabel ||
    tr({ ko: "아이콘 선택", en: "Choose an icon", ja: "アイコンを選択", zh: "选择图标" });

  const handleEmojiSelect = (emoji: string) => {
    onChange(emoji);
    setOpen(false);
  };

  return (
    <div className="relative">
      <button
        id={id}
        type="button"
        onClick={() => setOpen(!open)}
        className={`${btnSize} rounded-lg border flex items-center justify-center transition-all hover:scale-105 hover:shadow-md`}
        style={{ background: "var(--th-input-bg)", borderColor: "var(--th-input-border)" }}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-label={
          ariaLabel ||
          (value
            ? tr({
                ko: `선택된 아이콘: ${value}, 아이콘 변경`,
                en: `Selected icon: ${value}, change icon`,
                ja: `選択中のアイコン: ${value}、アイコンを変更`,
                zh: `已选图标: ${value}，更改图标`,
              })
            : tr({
                ko: "아이콘 선택기 열기",
                en: "Open icon picker",
                ja: "アイコン選択を開く",
                zh: "打开图标选择器",
              }))
        }
      >
        {value || "❓"}
      </button>
      <Modal
        open={open}
        onClose={() => setOpen(false)}
        size="sm"
        hideHeader
        ariaLabel={resolvedDialogLabel}
      >
        <Suspense
          fallback={(
            <div
              className="flex items-center justify-center text-sm"
              style={{
                color: "var(--th-text-muted)",
                height: pickerHeight,
                width: pickerWidth,
                maxWidth: "100%",
                maxHeight: "calc(100dvh - 4rem)",
              }}
            >
              {tr({
                ko: "이모지 불러오는 중…",
                en: "Loading emoji…",
                ja: "絵文字を読み込み中…",
                zh: "正在加载表情…",
              })}
            </div>
          )}
        >
          <div className="flex justify-center">
            <EmojiPickerLibraryPanel
              height={pickerHeight}
              onSelect={handleEmojiSelect}
              width={pickerWidth}
              value={value}
            />
          </div>
        </Suspense>
      </Modal>
    </div>
  );
}
