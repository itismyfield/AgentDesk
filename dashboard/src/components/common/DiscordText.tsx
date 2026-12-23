import MarkdownContent from "./MarkdownContent";

const FENCE_OR_NEWLINE = /^[ \t]*(```|~~~)[\s\S]*?(?:^[ \t]*\1|(?![\s\S]))|\n/gm;

export const withLineBreaks = (text: string) => text.replace(FENCE_OR_NEWLINE, (match) => (match === "\n" ? "  \n" : match));

export function DiscordText({ children, className }: { children: string; className?: string }) {
  return <MarkdownContent content={withLineBreaks(children)} allowImages={false} className={className} />;
}
