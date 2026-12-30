import { createHash, randomBytes } from 'node:crypto'
import type { DatabaseSync } from 'node:sqlite'
import timers from 'node:timers/promises'
import { history } from './record.ts'
import { snowflake, type Api } from './results.ts'

const header = '통화 기록 · 이 방 채팅을 볼 수 있는 사람에게 공개돼. 채팅과 기기에 30일 남고 원음은 저장하지 않아.\n주인 말을 기기에서 받아쓰고 말끝 전 분류와 답변, 음성 합성에 외부 서비스를 써.\n맡긴 일과 앞 대화는 작업 글방에도 남아. 세션은 90일, 보관본 포함 180일이야.'

function pages(db: DatabaseSync, call: string) {
  const parts = [header]
  for (const { role, text } of history(db, call)) {
    const label = role === 'user' ? '주인' : '비서'
    let line = label + ' · ' + text.replaceAll('\n', '\n  ')
    if (parts.at(-1)!.length + line.length < 2000) parts[parts.length - 1] += '\n' + line
    else {
      while (line.length > 2000) {
        const n = /[\uD800-\uDBFF]/.test(line[1999]) ? 1999 : 2000
        parts.push(line.slice(0, n))
        line = line.slice(n)
      }
      parts.push(line)
    }
  }
  return parts
}

export function roomChat(db: DatabaseSync, http: Api, token: string, failed: () => void, stopping?: AbortSignal) {
  const next = { POST: 0, PATCH: 0, DELETE: 0 }
  let globalReset = 0
  const controller = new AbortController()
  async function send(channel: string, message = '', content?: string | object, nonce?: string): Promise<Response> {
    const method = content === undefined ? 'DELETE' : message ? 'PATCH' : 'POST'
    const url = 'https://discord.com/api/v10/channels/' + channel + '/messages' + (message && '/' + message)
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(65_000), ...stopping ? [stopping] : []])
    let retryCreate = !!nonce
    for (;;) {
      const delayMs = Math.max(globalReset, next[method]) - Date.now()
      if (delayMs > 0) { await timers.setTimeout(delayMs, undefined, { signal }); continue }
      const r = await http(url, { method, redirect: 'error', signal: AbortSignal.any([signal, AbortSignal.timeout(10000)]),
        headers: { authorization: 'Bot ' + token, 'content-type': 'application/json' },
        body: content === undefined ? undefined : JSON.stringify({ ...typeof content === 'string' ? { content, flags: 4 } : { components: [content], flags: 1 << 15 }, allowed_mentions: { parse: [] },
          nonce, enforce_nonce: nonce ? true : undefined }) }).catch(error => {
        if (!retryCreate || signal.aborted) throw error
      })
      if (!r) { retryCreate = false; continue }
      if (r.headers.get('x-ratelimit-remaining') === '0')
        next[method] = Date.now() + Math.ceil(Number(r.headers.get('x-ratelimit-reset-after')) * 1000)
      if (retryCreate && r.status >= 500) { retryCreate = false; continue }
      if (r.status !== 429) return r
      const delay = Number(r.headers.get('retry-after') ?? (await r.json() as { retry_after: number }).retry_after)
      if (!(delay > 0 && delay <= 60)) throw new Error('voice room limited')
      next[method] = Math.max(next[method], Date.now() + Math.ceil(delay * 1000))
      if (r.headers.get('x-ratelimit-global') === 'true' || r.headers.get('x-ratelimit-scope') === 'global')
        globalReset = next[method]
    }
  }
  async function card(room: string, ref: string, title: string, text: string) {
    const body = { type: 17, components: [{ type: 10, content: `### ${title}\n${text}` }] }
    const r = await send(room, '', body, createHash('sha256').update(ref).digest('base64url').slice(0, 22))
    if (!r.ok) throw new Error('voice room unavailable')
    const { id } = await r.json() as { id: string }
    db.prepare('INSERT OR IGNORE INTO voice_posts(channel,message) VALUES(?,?)').run(room, id)
  }
  async function prune() {
    for (const row of db.prepare('SELECT channel,message FROM voice_posts WHERE created<=voice_now()-2592000').all()) {
      try {
        if (!token || !snowflake(row.channel) || !snowflake(row.message)) throw new Error()
        const result = await send(row.channel, row.message)
        if (!result.ok && result.status !== 404) throw new Error()
        db.prepare('DELETE FROM voice_posts WHERE message=?').run(row.message)
      } catch { failed() }
    }
  }
  function open(call: string, room: string, bot: string, deny: () => void) {
    let page = 0, message = '', dirty = false, writing: Promise<void> | undefined
    let nonce: string | undefined, retry = false
    async function flush() {
      retry = false
      do {
        dirty = false
        const parts = pages(db, call)
        for (; page < parts.length; page++) {
          const recovering = !!nonce
          if (!message) nonce ??= randomBytes(16).toString('base64url')
          const r = await send(room, message, parts[page], nonce)
          if (message && r.status === 404) {
            message = ''
            dirty = true
            break
          }
          if (r.status === 401 || r.status === 403) {
            console.error('음성방의 봇 인증과 글 게시 권한(SEND_MESSAGES)을 확인해 주세요.')
            deny()
          }
          if (!r.ok) throw new Error('voice room unavailable')
          const receipt = await r.json() as { id: string; channel_id: string; content: string; author: { id: string } }
          if (receipt.author?.id !== bot || receipt.channel_id !== room || !snowflake(receipt.id) || message && receipt.id !== message)
            throw new Error('invalid voice room receipt')
          if (!message) db.prepare('INSERT INTO voice_posts(channel,message) VALUES(?,?)').run(room, receipt.id)
          message = receipt.id
          nonce = undefined
          if (recovering && receipt.content !== parts[page]) { dirty = true; break }
          if (page === parts.length - 1) break
          message = ''
        }
      } while (dirty)
    }
    function changed() {
      dirty = true
      writing ??= flush().catch(() => {
        retry = !controller.signal.aborted
        failed()
      }).finally(() => {
        writing = undefined
        if (dirty) changed()
      })
    }
    return {
      flush: () => writing = flush().finally(() => { writing = undefined }),
      changed,
      async finish() {
        while (writing) await writing
        if (retry && !controller.signal.aborted) await flush()
      },
    }
  }
  return { open, card, prune, abort: () => controller.abort() }
}
