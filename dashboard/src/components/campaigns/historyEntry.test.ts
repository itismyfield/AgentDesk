// @vitest-environment happy-dom
import { expect, it } from "vitest";
import { pushEntry } from "./historyEntry";

it("gives each added entry its own key and place so going forward is seen as a move", () => {
  window.history.replaceState({ key: "first", idx: 3, usr: { workspace: "daily" } }, "", "/projects");
  pushEntry({ ...window.history.state, mark: true }, "/projects?node=a");
  const added = window.history.state;
  expect(added).toMatchObject({ idx: 4, mark: true, usr: { workspace: "daily" } });
  expect(added.key).not.toBe("first");
  pushEntry(added, "/projects?node=b");
  expect(window.history.state.key).not.toBe(added.key);
});
