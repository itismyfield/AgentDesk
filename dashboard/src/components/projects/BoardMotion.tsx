import { Component, createRef, type ReactNode } from "react";

const DURATION = 420;
const EASING = "cubic-bezier(0.65, 0, 0.35, 1)";
const STAGGER = 45;
const MAX_FLIGHTS = 12;
const RETURN_GRACE_MS = 4_000;

export type Placement = ReadonlyMap<string, string>;

interface Snapshot {
  rects: Map<string, DOMRect>;
  clones: Map<string, HTMLElement>;
}

interface BoardMotionProps {
  placement: Placement;
  viewKey: string;
  className?: string;
  children: ReactNode;
}

const reducedMotion = () => typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;

export function movedTasks(before: Placement, after: Placement): string[] {
  return [...after].flatMap(([id, column]) => (before.has(id) && before.get(id) !== column ? [id] : []));
}

function sameOrder(before: Placement, after: Placement): boolean {
  const [was, now] = [[...before.keys()].filter((id) => after.has(id)), [...after.keys()].filter((id) => before.has(id))];
  return was.every((id, index) => id === now[index]);
}

export class BoardMotion extends Component<BoardMotionProps> {
  private root = createRef<HTMLDivElement>();
  private visibleSince = 0;
  private flights = new Set<HTMLElement>();

  componentDidMount() {
    document.addEventListener("visibilitychange", this.onVisibility);
  }

  componentWillUnmount() {
    document.removeEventListener("visibilitychange", this.onVisibility);
    for (const flight of this.flights) flight.remove();
    this.flights.clear();
  }

  private onVisibility = () => {
    this.visibleSince = document.visibilityState === "visible" ? Date.now() : Number.POSITIVE_INFINITY;
  };

  private cards() {
    return [...(this.root.current?.querySelectorAll<HTMLElement>("[data-board-card]") ?? [])];
  }

  private column(id: string | undefined) {
    return [...(this.root.current?.querySelectorAll<HTMLElement>("[data-board-column]") ?? [])].find((element) => element.dataset.boardColumn === id);
  }

  getSnapshotBeforeUpdate(previous: BoardMotionProps): Snapshot | null {
    if (previous.placement === this.props.placement || previous.viewKey !== this.props.viewKey) return null;
    const moved = new Set(movedTasks(previous.placement, this.props.placement));
    if (moved.size === 0 && sameOrder(previous.placement, this.props.placement)) return null;
    const rects = new Map<string, DOMRect>();
    const clones = new Map<string, HTMLElement>();
    for (const card of this.cards()) {
      const id = card.dataset.boardCard!;
      rects.set(id, card.getBoundingClientRect());
      if (moved.has(id) && clones.size < MAX_FLIGHTS) clones.set(id, card.cloneNode(true) as HTMLElement);
    }
    return { rects, clones };
  }

  componentDidUpdate(previous: BoardMotionProps, _state: unknown, snapshot: Snapshot | null) {
    if (!snapshot || typeof Element.prototype.animate !== "function") return;
    const moved = movedTasks(previous.placement, this.props.placement);
    const cards = new Map(this.cards().map((card) => [card.dataset.boardCard!, card]));
    const settle = reducedMotion() || Date.now() - this.visibleSince < RETURN_GRACE_MS;
    if (settle) {
      new Set(moved.map((id) => cards.get(id) ?? this.column(this.props.placement.get(id)))).forEach((target) => this.highlight(target));
      return;
    }
    const flying = new Set(moved);
    for (const [id, card] of cards) {
      const from = snapshot.rects.get(id);
      if (!from || flying.has(id)) continue;
      const to = card.getBoundingClientRect();
      const [x, y] = [from.left - to.left, from.top - to.top];
      if (Math.abs(x) + Math.abs(y) > 1) {
        card.animate([{ transform: `translate(${x}px, ${y}px)` }, { transform: "none" }], { duration: DURATION, easing: EASING });
      }
    }
    new Set(moved.map((id, index) => this.fly(id, index, snapshot, cards.get(id)))).forEach((target) => this.highlight(target));
  }

  private fly(id: string, index: number, snapshot: Snapshot, card: HTMLElement | undefined): HTMLElement | undefined {
    const from = snapshot.rects.get(id);
    const clone = snapshot.clones.get(id);
    const target = card ?? this.column(this.props.placement.get(id));
    if (!from || !clone || !target) return target;
    const to = target.getBoundingClientRect();
    clone.removeAttribute("data-board-card");
    clone.setAttribute("aria-hidden", "true");
    clone.inert = true;
    Object.assign(clone.style, {
      position: "fixed", left: `${from.left}px`, top: `${from.top}px`, width: `${from.width}px`, height: `${from.height}px`,
      margin: "0", zIndex: "45", pointerEvents: "none", boxShadow: "var(--shadow-md)",
    });
    document.body.append(clone);
    this.flights.add(clone);
    if (card) card.style.visibility = "hidden";
    const end = `translate(${to.left - from.left}px, ${to.top - from.top}px)`;
    const flight = clone.animate(
      [{ transform: "none", opacity: 1 }, { transform: end, opacity: card ? 1 : 0 }],
      { duration: DURATION, delay: Math.min(index, 6) * STAGGER, easing: EASING, fill: "both" },
    );
    const land = () => {
      clone.remove();
      this.flights.delete(clone);
      if (!card) return;
      card.style.visibility = "";
      this.highlight(card);
    };
    flight.onfinish = land;
    flight.oncancel = land;
    return undefined;
  }

  private highlight(target: HTMLElement | undefined) {
    if (!target || typeof target.animate !== "function") return;
    target.animate([{ backgroundColor: "var(--accent-soft)", offset: 0 }], { duration: 1_200, easing: "ease-out" });
  }

  render() {
    return <div ref={this.root} className={this.props.className}>{this.props.children}</div>;
  }
}
