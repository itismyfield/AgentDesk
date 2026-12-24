import { describe, expect, it } from "vitest";
import { normalizeActiveEventIndex } from "./turn-transcript-utils";

describe("normalizeActiveEventIndex", () => {
  it("defaults to the first event when nothing is selected", () => {
    expect(normalizeActiveEventIndex(null, 3)).toBe(0);
  });

  it("clamps out-of-range selections to the last event", () => {
    expect(normalizeActiveEventIndex(9, 3)).toBe(2);
  });

  it("returns null when there are no events", () => {
    expect(normalizeActiveEventIndex(0, 0)).toBeNull();
  });
});
