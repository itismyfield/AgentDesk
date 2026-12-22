const held = new Map<HTMLElement, { layers: number; inert: boolean }>();
let scrollLayers = 0;
let overflowBefore = "";

export function lockBackground(root: HTMLElement): () => void {
  const behind = Array.from(document.body.children).filter(
    (child): child is HTMLElement => child instanceof HTMLElement && !child.contains(root),
  );
  for (const element of behind) {
    const hold = held.get(element) ?? { layers: 0, inert: Boolean(element.inert) };
    hold.layers += 1;
    held.set(element, hold);
    element.inert = true;
  }
  if (scrollLayers === 0) {
    overflowBefore = document.body.style.overflow;
    document.body.style.overflow = "hidden";
  }
  scrollLayers += 1;

  return () => {
    for (const element of behind) {
      const hold = held.get(element);
      if (!hold) continue;
      hold.layers -= 1;
      if (hold.layers > 0) continue;
      element.inert = hold.inert;
      held.delete(element);
    }
    scrollLayers -= 1;
    if (scrollLayers === 0) document.body.style.overflow = overflowBefore;
  };
}
