import { z } from "zod";
import type { ProjectItem } from "../../api/projects";
import { readLocalStorageValue } from "../../lib/useLocalStorage";
import { cardName } from "./projectView";

export type Point = { x: number; y: number };
export const width = 760;
export const edgeKey = (from: string, to: string) => JSON.stringify([from, to]);
const endpoints = z.tuple([z.string().min(1), z.string().min(1)]);
const member = z.string().refine((value) => {
  try {
    const pair = endpoints.parse(JSON.parse(value));
    return value === edgeKey(...pair);
  } catch {
    return false;
  }
});
const unique = <T,>(values: T[]) => new Set(values).size === values.length;
const tie = z.object({
  id: z.number().int().positive(),
  x: z.number().min(190).max(width - 190),
  y: z.number().min(36).max(1000000),
  members: z.array(member).min(1).refine(unique),
});
const saved = z.object({ version: z.literal(1), ties: z.array(tie).refine((rows) => unique(rows.map((row) => row.id))) });
export type Tie = z.infer<typeof tie>;
export const readTies = (key: string) => saved.safeParse(readLocalStorageValue(key, null, { warnOnInvalid: false })).data?.ties ?? [];

export function retained(ties: Tie[], keys: Set<string>) {
  return ties.flatMap((tie) => {
    const members = tie.members.filter((key) => keys.has(key));
    return members.length ? [{ ...tie, members }] : [];
  });
}

export function place({ x, y }: Point, height: number) {
  return { x: Math.max(190, Math.min(width - 190, x)), y: Math.max(36, Math.min(height - 36, y)) };
}

export function connections(keys: Set<string>, items: Map<string, ProjectItem>) {
  return [...keys].sort().map((key) => {
    const [from, to] = JSON.parse(key) as [string, string];
    const source = items.get(from), target = items.get(to);
    const pair = JSON.stringify([source?.board_stage, target?.board_stage]);
    return { key, from, to, source, target, pair, name: `${cardName(source, from)} → ${cardName(target, to)}` };
  });
}

type Edge = ReturnType<typeof connections>[number];

function ports(edges: Edge[], end: "from" | "to", groups: Map<string, string> | null, order: Map<string, number>) {
  const labels = new Map<string, string>();
  const rows = new Map<string, string[]>();
  for (const edge of edges) {
    const item = end === "from" ? edge.source! : edge.target!;
    const id = groups ? item.board_stage : item.id;
    labels.set(id, groups ? groups.get(id) ?? id : cardName(item, id));
    if (!rows.has(id)) rows.set(id, []);
    rows.get(id)!.push(edge.key);
  }
  const positions = new Map<string, number>();
  let top = 16;
  const nodes = [...rows].sort(([a], [b]) => (order.get(a) ?? Infinity) - (order.get(b) ?? Infinity)).map(([id, keys]) => {
    const height = Math.max(40, keys.length * 12 + 12);
    const y = top + height / 2;
    keys.forEach((key, i) => positions.set(key, y + (i - (keys.length - 1) / 2) * 12));
    top += height + 12;
    return { id, y, height, label: labels.get(id)!, keys };
  });
  return { nodes, positions, top };
}

export function layout(edges: Edge[], ties: Tie[], groups: Map<string, string> | null, visible: Map<string, number>) {
  const order = groups ? new Map([...groups.keys()].map((id, i) => [id, i])) : visible;
  const left = ports(edges, "from", groups, order), right = ports(edges, "to", groups, order);
  const via = new Map<string, Point[]>();
  for (const tie of [...ties].sort((a, b) => a.x - b.x || a.id - b.id)) {
    const gap = Math.min(7, 48 / tie.members.length);
    tie.members.forEach((key, i) => {
      if (!via.has(key)) via.set(key, []);
      const y = tie.y + (i - (tie.members.length - 1) / 2) * gap;
      via.get(key)!.push({ x: tie.x - 14, y }, { x: tie.x + 14, y });
    });
  }
  const lines = edges.map((edge) => {
    const start = { x: 146, y: left.positions.get(edge.key)! }, end = { x: width - 146, y: right.positions.get(edge.key)! };
    const points = [start, ...(via.get(edge.key) ?? []), { ...end, x: end.x - 14 }, end];
    return { ...edge, points };
  });
  return { left, right, lines, height: Math.max(210, left.top, right.top, ...ties.map((t) => t.y + 40)) };
}

function side(a: Point, b: Point, p: Point) {
  return (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
}

export function crosses(a: Point, b: Point, points: Point[]) {
  return points.some((d, i) => {
    if (!i) return false;
    const c = points[i - 1];
    return side(a, b, c) * side(a, b, d) <= 0 && side(c, d, a) * side(c, d, b) <= 0
      && Math.max(a.x, b.x) >= Math.min(c.x, d.x) && Math.min(a.x, b.x) <= Math.max(c.x, d.x)
      && Math.max(a.y, b.y) >= Math.min(c.y, d.y) && Math.min(a.y, b.y) <= Math.max(c.y, d.y);
  });
}
