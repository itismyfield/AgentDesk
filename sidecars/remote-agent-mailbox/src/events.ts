import { randomBytes, randomUUID, timingSafeEqual } from 'node:crypto'
import { Webhook } from 'standardwebhooks'
import { McpError } from '@modelcontextprotocol/sdk/types.js'
import { z } from 'zod'
import { demand, timeout } from './config.js'
import { type Hooks, callbackUrl } from './transport.js'
import { Store, type Box } from './store.js'

export const eventName = 'mailbox.requested'
export const objectSchema = (properties: Record<string, unknown>) => ({
  type: 'object',
  properties,
  required: Object.keys(properties),
  additionalProperties: false,
})
export const requestKey = { request_id: { type: 'string', format: 'uuid' } }
const target = z.object({ mode: z.literal('webhook'), url: z.string().max(4096) }).strict()
const filter = {
  name: z.literal(eventName),
  arguments: z.object({}).strict(),
  _meta: z.record(z.string(), z.unknown()).optional(),
}
export const enlist = z
  .object({
    ...filter,
    delivery: target.extend({ secret: z.string().max(100) }),
    cursor: z.string().nullable().optional(),
    ttlMs: z.number().finite().positive().nullable().optional(),
    maxAgeMs: z.number().finite().nonnegative().nullable().optional(),
  })
  .strict()
export const delist = z.object({ ...filter, delivery: target }).strict()
export const definition = {
  name: eventName,
  description: 'An ordinary message is ready in your private Dot mailbox. Read it with read_request.',
  delivery: ['webhook'],
  inputSchema: objectSchema({}),
  payloadSchema: objectSchema(requestKey),
}
export class Locks {
  private chains = new Map<string, Promise<void>>()
  run<T>(key: string, fn: () => Promise<T>) {
    const promise = (this.chains.get(key) ?? Promise.resolve()).then(fn)
    const tail = promise.then(
      () => {},
      () => {},
    )
    this.chains.set(key, tail)
    void tail.then(() => {
      if (this.chains.get(key) === tail) this.chains.delete(key)
    })
    return promise
  }
  busy(key: string) {
    return this.chains.has(key)
  }
  async idle() {
    await Promise.all([...this.chains.values()])
  }
}

export class DotEvents {
  private readonly locks = new Locks()
  constructor(
    readonly s: Store,
    readonly hooks: Hooks,
  ) {}
  id(url: string) {
    return this.s.hash('subscription', this.s.dot, eventName, '{}', url)
  }
  async clean() {
    await this.locks.run('subscription', async () => {
      this.s.run('DELETE FROM subs WHERE expires<=?', this.hooks.now())
      const dead = this.s.db
        .prepare('SELECT ref FROM secret_refs WHERE ref NOT IN (SELECT ref FROM subs) LIMIT 8')
        .all()
      for (const { ref } of dead) {
        try {
          await this.hooks.secrets.remove(String(ref))
          this.s.run('DELETE FROM secret_refs WHERE ref=?', ref)
        } catch {}
      }
    })
  }
  signed(url: string, secret: string, subscription: string, id: string, payload: object, ms = timeout) {
    const body = JSON.stringify(payload),
      date = new Date(this.hooks.now())
    return this.hooks.callback(
      url,
      body,
      {
        'content-type': 'application/json',
        'webhook-id': id,
        'webhook-timestamp': String(Math.floor(+date / 1000)),
        'webhook-signature': new Webhook(secret).sign(id, date, body),
        'x-mcp-subscription-id': subscription,
      },
      ms,
      'challenge' in payload,
    )
  }
  async subscribe(p: z.infer<typeof enlist>, grantUntil: number) {
    return this.locks.run('subscription', async () => {
      const given = URL.parse(p.delivery.url)?.origin
      if (given && given !== this.s.cfg.origin) process.stderr.write('mailbox callback origin refused: ' + given + '\n')
      const url = callbackUrl(p.delivery.url, this.s.cfg.origin).href,
        secret = p.delivery.secret
      const key = Buffer.from(secret.slice(6), 'base64')
      demand(
        secret.startsWith('wh' + 'sec_') &&
          key.length >= 24 &&
          key.length <= 64 &&
          key.toString('base64') === secret.slice(6),
      )
      const id = this.id(url),
        ref = this.s.hash('key', id, secret),
        old = this.s.sub(),
        now = this.hooks.now()
      if (old && old.expires > now && old.id !== id)
        throw new McpError(-32602, 'A different subscription is active')
      let verified = old?.verified ?? 0
      if (!old || old.ref !== ref || old.expires <= now || now - verified >= 300_000) {
        const challenge = randomBytes(32).toString('hex')
        try {
          const r = await this.signed(url, secret, id, randomUUID(), { type: 'verification', challenge })
          const echoed = JSON.parse(r.body).challenge
          demand(
            r.status >= 200 &&
              r.status < 300 &&
              typeof echoed === 'string' &&
              Buffer.byteLength(echoed) === challenge.length &&
              timingSafeEqual(Buffer.from(echoed), Buffer.from(challenge)),
          )
          verified = this.hooks.now()
        } catch {
          throw new McpError(-32015, 'Callback verification failed', { reason: 'challenge_failed' })
        }
      }
      this.s.run('INSERT OR IGNORE INTO secret_refs(ref) VALUES(?)', ref)
      await this.hooks.secrets.set(ref, secret)
      const issued = this.hooks.now(),
        lease = old?.id === id && old.expires > issued ? old.lease : randomUUID(),
        expiry = Math.min(issued + Math.min(p.ttlMs ?? 86_400_000, 86_400_000), grantUntil)
      demand(expiry > issued)
      this.s.run(
        'INSERT OR REPLACE INTO subs(id,owner,route,lease,ref,url,expires,verified) VALUES(?,?,?,?,?,?,?,?)',
        id,
        this.s.dot,
        this.s.hash('route', this.s.cfg.origin),
        lease,
        ref,
        this.s.seal(id, url),
        expiry,
        verified,
      )
      return { id, refreshBefore: new Date(expiry).toISOString(), cursor: null, truncated: p.cursor != null }
    })
  }
  async unsubscribe(p: z.infer<typeof delist>) {
    const id = this.id(callbackUrl(p.delivery.url, this.s.cfg.origin).href)
    await this.locks.run('subscription', async () => {
      this.s.run('DELETE FROM subs WHERE id=? AND owner=?', id, this.s.dot)
    })
    await this.clean()
    return {}
  }
  private async signingKey(lease?: string) {
    const sub = this.s.sub()
    if (!sub || (lease && lease !== sub.lease) || sub.expires <= this.hooks.now()) return
    const secret = await this.hooks.secrets.get(sub.ref).catch(() => null)
    if (secret && this.s.hash('key', sub.id, secret) === sub.ref) return { sub, secret }
  }
  async register(rid: string, service: string, text: string, direct: boolean) {
    const dot = service === this.s.cfg.service && !this.s.box(rid)
    const key = dot ? await this.signingKey() : undefined
    return this.s.register(rid, service, text, this.hooks.now(), key?.sub, undefined, direct)
  }
  async send(b: Box, eventId: string) {
    return this.locks.run('subscription', async () => {
      const key = await this.signingKey(b.lease)
      if (!key) return 410
      const { sub: s, secret } = key
      const ms = Math.min(timeout, s.expires - this.hooks.now(), b.expires - this.hooks.now())
      if (ms < 1) return 410
      const r = await this.signed(
        this.s.open(s.id, s.url),
        secret,
        s.id,
        eventId,
        {
          name: eventName,
          eventId: eventId,
          timestamp: new Date(b.at).toISOString(),
          data: { request_id: b.id },
          cursor: null,
        },
        ms,
      )
      if ([401, 403, 404, 410].includes(r.status)) this.s.run('DELETE FROM subs WHERE lease=?', s.lease)
      return r.status
    })
  }
}
