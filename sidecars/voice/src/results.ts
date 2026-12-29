import { absent, running } from './fillers.ts'
import type { SpeechDecision } from './player.ts'

export interface Target { agentId: string; channelId: string; parentId?: string }
export type Speech = 'intro' | 'arrival' | 'notice' | 'reply' | 'result' | 'progress'
export type Task = { name?: string; state: 'running' | 'sent' }
export type Api = (path: string, init: RequestInit) => Promise<Response>
type Read = <T>(path: string, body?: object) => Promise<T>
type Watcher = { mailbox_active_user_msg_id?: string; relay_health?: { channel_id: string; active_turn: string } }
type Transcript = { turn_id: string; channel_id: string; dispatch_id?: string; parent_turn_id?: string }
type Result = {
  ok: boolean; contract: string; origin_id: string; channel_id: string; agent_id: string; turn_id: string; consumption: string
  terminal?: { outcome: string; status: string; confirmed_at: string; answer_absence_reason?: string; final_answer_text: string; summary?: string; final_answer_boundary?: { turn_id: string } }
}

export function statusText(tasks: Task[]) {
  if (!tasks.length) return absent
  return tasks.some(task => task.state === 'running') ? running : '요청을 넘겼어. 진행 여부는 아직 몰라.'
}
export const snowflake = (id: unknown): id is string =>
  typeof id === 'string' && /^[1-9]\d{14,18}$/.test(id) && BigInt(id) < 8_000_000_000_000_000_000n

export function results({ agentId, channelId, parentId }: Target, read: Read, say: (text: string, kind: Speech) => void, idle: () => boolean) {
  const base = '/api/agents/' + encodeURIComponent(agentId)
  const prefix = 'discord:' + channelId + ':'
  const waiting = new Map<string, string | undefined>(), ignored = new Set<string>(), spoken = new Set<string>()
  const start = BigInt(Date.now() - 1420070400000) << 22n
  let nextStatus = Date.now() + 30_000, progressPaused = false

  function speechDecision(decision: SpeechDecision) {
    if (decision === 'stop') progressPaused = true
    else if (decision === 'continued') progressPaused = false
  }

  function announceProgress() {
    if (progressPaused || Date.now() < nextStatus || !idle()) return
    nextStatus = Date.now() + 30_000
    say(running, 'progress')
  }

  function track(id: string, name?: string) {
    if (ignored.has(id)) return
    if (!waiting.has(id)) nextStatus = Date.now() + 30_000
    if (name || !waiting.has(id)) waiting.set(id, name)
  }

  function tasks(active?: string) {
    const list: Task[] = []
    for (const [id, name] of waiting) if (name) list.push({ name, state: id === active ? 'running' : 'sent' })
    if (active && !ignored.has(active) && !waiting.get(active)) list.push({ state: 'running' })
    return list
  }

  async function snapshot() {
    const w = await read<Watcher>(`/api/channels/${channelId}/watcher-state`)
    const id = w?.mailbox_active_user_msg_id
    return () => {
      if (w?.relay_health?.channel_id !== channelId || !snowflake(id)) return
      if (w.relay_health.active_turn === 'foreground') return id
      waiting.delete(id)
      ignored.add(id)
    }
  }

  async function watcher() { return (await snapshot())() }

  async function cancel(id?: string) {
    if (!id) return say(absent, 'reply')
    const reply = await read<{ ok: boolean }>(`/api/turns/${channelId}/cancel`, { expected_message_id: id })
      .catch(() => ({ ok: false }))
    say(reply.ok ? '작업을 멈춰 달라고 했어.' : '작업이 멈췄는지 확인 못 했어.', 'reply')
  }

  async function discover() {
    const page = await read<{ agent_id: string; transcripts: Transcript[] }>(
      `${base}/transcripts?channel_id=${channelId}&events=summary&limit=32`)
    if (page?.agent_id !== agentId) return
    for (const row of page.transcripts) {
      if (row.channel_id !== channelId || row.dispatch_id || row.parent_turn_id || !row.turn_id.startsWith(prefix)) continue
      const id = row.turn_id.slice(prefix.length)
      if (snowflake(id) && BigInt(id) >= start) track(id)
    }
  }

  async function check(id: string) {
    const origin = 'dlg:' + prefix + id + '#delivered'
    const r = await read<Result>(base + '/input-result?origin_id=' + encodeURIComponent(origin))
    if (!r?.ok || r.contract !== 'input-result-v1' || r.origin_id !== origin || r.agent_id !== agentId ||
        ![channelId, parentId ?? channelId].includes(r.channel_id) || r.consumption !== 'consumed' || !r.terminal) return
    const t = r.terminal
    if (t.answer_absence_reason === 'record_missing' && Date.now() - Date.parse(t.confirmed_at) < 120_000) return
    const primary = r.turn_id?.slice(prefix.length)
    waiting.delete(id)
    if (!r.turn_id?.startsWith(prefix) || !snowflake(primary) || ignored.has(primary)) return
    ignored.add(id)
    if (spoken.has(primary) || t.outcome !== 'completed' || ['failed', 'cancelled'].includes(t.status)
        || !t.final_answer_text?.trim() || t.final_answer_boundary?.turn_id !== r.turn_id) return
    spoken.add(primary)
    const text = (t.summary?.trim() || t.final_answer_text).slice(0, 400)
    const sentences = new Intl.Segmenter('ko', { granularity: 'sentence' }).segment(text)
    say(Array.from(sentences, s => s.segment).slice(0, 2).join('').trim(), 'result')
  }

  async function poll(failed: () => void) {
    const id = await watcher().catch(failed)
    if (id) {
      track(id)
    }
    await discover().catch(failed)
    for (const pending of waiting.keys()) await check(pending).catch(failed)
    if (id && waiting.has(id)) announceProgress()
  }
  return { snapshot, cancel, poll, track, tasks, speechDecision }
}
