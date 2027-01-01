const css =
  ".agent-kit-scope :is(.aui-text-field-clean__box,.aui-text-area-clean__box) :is(input,textarea):focus-visible{outline:none}" +
  ".agent-kit-scope :is(.aui-text-field-clean__box,.aui-text-area-clean__box):has(:focus-visible){outline:2px solid var(--th-focus-ring,var(--accent));outline-offset:2px}";

export function AgentManagerStyles() {
  return (
    <style href="agent-manager-styles" precedence="default">
      {css}
    </style>
  );
}
