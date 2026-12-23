import MarkdownContent from "./MarkdownContent";

export function DiscordText({ children, className }: { children: string; className?: string }) {
  return <MarkdownContent content={children.replace(/\n/g, "  \n")} allowImages={false} className={className} />;
}
