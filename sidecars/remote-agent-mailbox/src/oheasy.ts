import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { z } from 'zod'
import type { Config } from './config.js'
import type { Mailbox } from './mailbox.js'
import type { Hooks } from './transport.js'
import { type Box, type Job, Store, unknown } from './store.js'

const maxOutput = 4 * 1024 * 1024
const sendLimit = 30_000
const recheck = 20_000
const deliveryMargin = 10_000
const partSize = 1580
const confirmation = '피클 앱에서 확인이 필요합니다.'
const sendOutput = z.object({ sent: z.literal(true) })
const waitOutput = z.object({
  status: z.string(),
  replies: z.array(z.object({ kind: z.string(), text: z.string().catch('') })),
})

const marker = (rid: string) => '[ADK-' + rid.slice(0, 8) + ']'

function markedAnswer(output: z.infer<typeof waitOutput>, mark: string) {
  if (output.status !== 'completed') return ''
  return output.replies
    .filter((r) => r.kind === 'reply' && r.text.includes(mark))
    .map((r) => r.text.replaceAll(mark, '').replaceAll('\0', '').toWellFormed().trim())
    .filter(Boolean)
    .join('\n\n')
}

function split(text: string) {
  if (text.length <= 1600) return [text]
  const parts: string[] = []
  for (let at = 0; at < text.length; ) {
    let end = Math.min(text.length, at + partSize)
    if (end < text.length && /[\ud800-\udbff]/.test(text[end - 1])) end--
    parts.push(text.slice(at, end))
    at = end
  }
  return parts.map((part, i) => `(${i + 1}/${parts.length})\n${part}`)
}

export class OhEasy {
  private turn?: Promise<void>
  private retryAt = 0
  private readonly halt = new AbortController()
  constructor(
    readonly cfg: NonNullable<Config['pickle']>,
    readonly principal: string,
    readonly s: Store,
    readonly hooks: Hooks,
    readonly mail: Pick<Mailbox, 'write' | 'finish' | 'kick'>,
  ) {}
  advance(now: number) {
    if (this.turn || this.halt.signal.aborted) return Infinity
    if (this.retryAt > now) return this.retryAt
    const box = this.s.one<Box>(
      `SELECT b.* FROM boxes b JOIN jobs j ON j.rid=b.id AND j.kind='wake'
       WHERE b.owner=? AND b.phase=0 AND b.final IS NULL AND b.expires>? AND j.result IN (0,204)
       ORDER BY j.result DESC,b.rowid LIMIT 1`,
      this.principal,
      now,
    )
    if (!box) return Infinity
    this.turn = this.step(box)
      .catch(() => recheck)
      .then((delay) => {
        this.retryAt = this.hooks.now() + delay
        this.turn = undefined
        this.mail.kick()
      })
    return Infinity
  }
  async close() {
    this.halt.abort()
    await this.turn
  }
  private async run(args: string[], timeout: number, budget: number) {
    const child = spawn(this.cfg.bin, [...args, '--to', 'pickle'], {
      env: {
        HOME: this.cfg.userHome,
        PATH: this.cfg.path,
        OHEASY_HOME: this.cfg.home,
        OHEASY_NO_DOWNLOAD: '1',
        OHEASY_WAIT_CAP: String(budget),
      },
      timeout,
      stdio: ['ignore', 'pipe', 'ignore'],
      signal: this.halt.signal,
      killSignal: 'SIGKILL',
    })
    const chunks: Buffer[] = []
    let size = 0
    child.stdout.on('data', (chunk: Buffer) => {
      size += chunk.length
      if (size > maxOutput) child.kill('SIGKILL')
      else chunks.push(chunk)
    })
    const [code] = await once(child, 'close')
    if (code !== 0 || size > maxOutput) throw new Error('OhEasy command failed')
    return JSON.parse(Buffer.concat(chunks).toString()) as unknown
  }
  private async step(b: Box) {
    const remaining = Math.max(1, b.expires - this.hooks.now()),
      budget = Math.max(1, Math.floor((remaining - deliveryMargin) / 1000)),
      job = this.s.wake(b.id)
    if (job.result === 0) {
      await this.send(b, job, Math.min(sendLimit, remaining), budget)
      return 0
    }
    const output = waitOutput.parse(await this.run(['wait', String(budget)], remaining, budget))
    if (output.status === 'input_required') await this.mail.write(b.owner, b.id, 'progress', confirmation)
    const text = markedAnswer(output, marker(b.id))
    if (!text) return recheck
    const parts = split(text),
      final = parts.pop()!
    await this.mail.write(b.owner, b.id, 'final', final, parts)
    return 0
  }
  private async send(b: Box, job: Job, timeout: number, budget: number) {
    if (!this.s.run('UPDATE jobs SET tries=1 WHERE id=? AND tries=0 AND result=0', job.id).changes) {
      this.mail.finish(job, unknown, true)
      return
    }
    const mark = marker(b.id),
      text = `${mark}\n답은 메시지 하나로 보내고 첫 줄에 ${mark} 표식을 그대로 적어 주세요.\n\n${this.s.open(b.id, b.body!)}`
    const sent = await this.run(['send', text, '--from', 'agentdesk'], timeout, budget).then(
      (output) => sendOutput.safeParse(output).success,
      () => false,
    )
    this.mail.finish(job, sent ? 204 : unknown, !sent)
  }
}
