import { expect, it } from "vitest";
import { withLineBreaks } from "./DiscordText";

it("keeps single line breaks as Discord does and leaves code blocks as written", () => {
  expect(withLineBreaks("a\nb")).toBe("a  \nb");
  const code = "```sh\ncat <<EOF \\\n  x\nEOF\n```";
  expect(withLineBreaks(`a\n${code}\nb\nc`)).toBe(`a  \n${code}  \nb  \nc`);
  expect(withLineBreaks("```\nstill open\nEOF")).toBe("```\nstill open\nEOF");
});
