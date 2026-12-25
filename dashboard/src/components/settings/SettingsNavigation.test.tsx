// @vitest-environment happy-dom

import { act, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it, vi } from "vitest";
import { SettingsPhoneCatalog } from "./SettingsNavigation";
import type { CatalogItem } from "./SettingsModel";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const tr = (ko: string) => ko;

function makeItem(key: string, extra: Partial<CatalogItem> = {}): CatalogItem {
  return {
    key,
    source: "config",
    category: "context",
    label: `${key} 라벨`,
    description: "",
    input: "number",
    saved: "5",
    draft: null,
    baseline: "3",
    baselineSource: "hardcoded",
    resetTo: "3",
    overridden: false,
    restartNeeded: false,
    applies: "persist-live-override",
    related: [],
    dangerous: false,
    ...extra,
  };
}

const categories = [
  { id: "context" as const, label: "컨텍스트" },
  { id: "connections" as const, label: "연결" },
];
const context = makeItem("context_compact_percent_codex", { overridden: true });

async function mount(props: Partial<ComponentProps<typeof SettingsPhoneCatalog>>) {
  const container = document.createElement("div");
  const root = createRoot(container);
  const handlers = { onCategory: vi.fn(), onOpen: vi.fn() };
  await act(async () => {
    root.render(
      <SettingsPhoneCatalog
        categories={categories}
        category="all"
        heading="전체"
        tools={<button type="button">기본값과 다름</button>}
        groups={[{ id: "context", label: "컨텍스트", items: [context] }]}
        narrowed={false}
        loading={false}
        notice={null}
        blocks={<div data-testid="block" />}
        tr={tr}
        {...handlers}
        {...props}
      />,
    );
  });
  const find = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
  return { container, find, ...handlers, unmount: () => act(async () => root.unmount()) };
}

describe("SettingsPhoneCatalog", () => {
  it("opens on the category list and leaves settings to the next screen", async () => {
    const view = await mount({ loading: true });
    expect(view.find("settings-category-context")?.textContent).toBe("컨텍스트");
    expect(view.find("settings-category-connections")).not.toBeNull();
    expect(view.find("setting-row-context_compact_percent_codex")).toBeNull();
    expect(view.find("block")).toBeNull();
    expect(view.container.textContent).toContain("기본값과 다름");
    await act(async () => view.find("settings-category-context")!.click());
    expect(view.onCategory).toHaveBeenCalledWith("context");
    await view.unmount();
  });

  it("shows one category with a way back, its rows and its blocks", async () => {
    const view = await mount({ category: "context", heading: "컨텍스트" });
    expect(view.find("settings-category-connections")).toBeNull();
    expect(view.find("settings-phone-title")?.textContent).toBe("컨텍스트");
    expect(view.find("block")).not.toBeNull();
    const row = view.find("setting-row-context_compact_percent_codex")!;
    expect(row.textContent).toContain("5");
    expect(row.textContent).toContain("기본값과 다름");
    await act(async () => row.click());
    expect(view.onOpen).toHaveBeenCalledWith("context_compact_percent_codex");
    await act(async () => view.container.querySelector<HTMLElement>('[aria-label="분류 목록으로"]')!.click());
    expect(view.onCategory).toHaveBeenCalledWith("all");
    await view.unmount();
  });

  it("lists matches across categories while searching and says so when there are none", async () => {
    const found = await mount({ narrowed: true });
    expect(found.find("setting-row-context_compact_percent_codex")).not.toBeNull();
    expect(found.find("settings-category-context")).toBeNull();
    expect(found.container.querySelector("h3")?.textContent).toBe("컨텍스트");
    expect(found.container.querySelector('[aria-label="분류 목록으로"]')).toBeNull();
    await found.unmount();

    const none = await mount({ narrowed: true, groups: [] });
    expect(none.container.textContent).toContain("맞는 설정이 없어요.");
    await none.unmount();

    const waiting = await mount({ narrowed: true, groups: [], loading: true });
    expect(waiting.container.textContent).not.toContain("맞는 설정이 없어요.");
    await waiting.unmount();
  });
});
