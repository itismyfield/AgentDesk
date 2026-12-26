import { useEffect, useRef, useState, type CSSProperties } from "react";
import EmojiPickerReact, {
  EmojiStyle,
  Theme,
  type EmojiClickData,
} from "emoji-picker-react";
import { useI18n } from "../../i18n";

interface EmojiPickerLibraryPanelProps {
  height: number;
  onSelect: (emoji: string) => void;
  width: number;
  value?: string;
}

export default function EmojiPickerLibraryPanel({
  height,
  onSelect,
  width,
  value,
}: EmojiPickerLibraryPanelProps) {
  const { t } = useI18n();
  const containerRef = useRef<HTMLDivElement>(null);
  const [theme, setTheme] = useState(() => document.documentElement.dataset.theme === "light" ? Theme.LIGHT : Theme.DARK);

  useEffect(() => {
    const observer = new MutationObserver(() => setTheme(document.documentElement.dataset.theme === "light" ? Theme.LIGHT : Theme.DARK));
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    return () => observer.disconnect();
  }, []);

  const handleEmojiClick = (emojiData: EmojiClickData) => {
    onSelect(emojiData.emoji);
  };

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    const normalize = (text: string) => text.replace(/\uFE0F/g, "").trim();
    const target = value ? normalize(value) : null;

    const syncSelected = () => {
      container.querySelectorAll("button.epr-emoji").forEach((button) => {
        const isSelected = target !== null && normalize(button.textContent ?? "") === target;
        button.setAttribute("aria-pressed", isSelected ? "true" : "false");
      });
    };

    syncSelected();
    const observer = new MutationObserver(syncSelected);
    observer.observe(container, { childList: true, subtree: true });
    return () => observer.disconnect();
  }, [value]);

  return (
    <div
      ref={containerRef}
      className="[&_button]:min-h-11 [&_button]:min-w-11 [&_.epr-category-nav]:flex-wrap [&_.epr-category-nav]:gap-1 [&_.epr-cat-btn]:shrink-0 max-[899px]:[&_input.epr-search]:text-base pointer-coarse:[&_input.epr-search]:text-base"
      style={{ width: `min(${width}px, calc(100vw - 2rem))` }}
    >
      <EmojiPickerReact
        autoFocusSearch
        emojiStyle={EmojiStyle.NATIVE}
        height={Math.min(height, window.innerHeight - 64)}
        lazyLoadEmojis
        onEmojiClick={handleEmojiClick}
        previewConfig={{ showPreview: false }}
        searchClearButtonLabel={t({
          ko: "이모지 검색 지우기",
          en: "Clear emoji search",
          ja: "絵文字検索をクリア",
          zh: "清除表情搜索",
        })}
        searchPlaceholder={t({
          ko: "이모지 검색",
          en: "Search emoji",
          ja: "絵文字を検索",
          zh: "搜索表情",
        })}
        skinTonesDisabled={false}
        theme={theme}
        width="100%"
        style={{ "--epr-emoji-size": "32px", "--epr-emoji-padding": "6px", "--epr-search-input-height": "44px", "--epr-category-navigation-button-size": "44px" } as CSSProperties}
      />
    </div>
  );
}
