import { expect, it } from "vitest";
import { plainLine } from "./plainLine";

it.each([
  ["issue-11377이 끝나면 이어서 해요", "#11377이 끝나면 이어서 해요"],
  ["배포본 953881cdd 위에서 진행할까요?", "배포본 커밋 위에서 진행할까요?"],
  ["커밋 1f0c5e2a9를 되돌릴까요?", "커밋을 되돌릴까요?"],
  ["설계 리뷰(884e2c0a1f): 대시보드", "설계 리뷰: 대시보드"],
  ["`project/issue-11376-884e2c0a` 가지를 지울까요?", "#11376 작업 가지를 지울까요?"],
  ["https://github.com/o/r/commit/884e2c0a1f22884e2c0a1f22884e2c0a1f228855 를 볼까요?", "… 를 볼까요?"],
])("hides internal names and commit numbers: %s", (raw, shown) => {
  expect(plainLine(raw)).toBe(shown);
});

it("leaves dates, amounts, issue numbers and model names alone", () => {
  const text = "2026-12-26에 1234567원을 쓰고 claude-opus-5-6으로 #11376을 12,000번 돌려요";
  expect(plainLine(text)).toBe(text);
});
