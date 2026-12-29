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

export function roomChat(db: DatabaseSync, http: Api, token: string, failed: () => void) {
  let next = 0
  const controller = new AbortController()
  async function send(channel: string, message = '', content?: string): Promise<Response> {
    const method = content === undefined ? 'DELETE' : message ? 'PATCH' : 'POST'
    const url = 'https://discord.com/api/v10/channels/' + channel + '/messages' + (message && '/' + message)
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(65_000)])
    for (;;) {
      if (next > Date.now()) await timers.setTimeout(next - Date.now(), undefined, { signal })
      const r = await http(url, { method, redirect: 'error', signal: AbortSignal.any([signal, AbortSignal.timeout(10000)]),
        headers: { authorization: 'Bot ' + token, 'content-type': 'application/json' },
        body: content === undefined ? undefined : JSON.stringify({ content, flags: 4, allowed_mentions: { parse: [] } }) })
      if (r.headers.get('x-ratelimit-remaining') === '0')
        next = Date.now() + Math.ceil(Number(r.headers.get('x-ratelimit-reset-after')) * 1000)
      if (r.status !== 429) return r
      const delay = Number(r.headers.get('retry-after') ?? (await r.json() as { retry_after: number }).retry_after)
      if (!(delay > 0 && delay <= 60)) throw new Error('voice room limited')
      next = Math.max(next, Date.now() + Math.ceil(delay * 1000))
    }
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
    async function flush() {
      do {
        dirty = false
        const parts = pages(db, call)
        for (; page < parts.length; page++) {
          const r = await send(room, message, parts[page])
          if (r.status === 401 || r.status === 403) {
            console.error('음성방의 봇 인증과 글 게시 권한(SEND_MESSAGES)을 확인해 주세요.')
            deny()
          }
          if (!r.ok) throw new Error('voice room unavailable')
          const receipt = await r.json() as { id: string; channel_id: string; author: { id: string } }
          if (receipt.author?.id !== bot || receipt.channel_id !== room || !snowflake(receipt.id) || message && receipt.id !== message)
            throw new Error('invalid voice room receipt')
          if (!message) db.prepare('INSERT INTO voice_posts(channel,message) VALUES(?,?)').run(room, receipt.id)
          message = receipt.id
          if (page === parts.length - 1) break
          message = ''
        }
      } while (dirty)
    }
    function changed() {
      dirty = true
      writing ??= flush().catch(failed).finally(() => {
        writing = undefined
        if (dirty) changed()
      })
    }
    return {
      flush: () => writing = flush().finally(() => { writing = undefined }),
      changed,
      async finish() { while (writing) await writing },
    }
  }
  return { open, prune, abort: () => controller.abort() }
}
