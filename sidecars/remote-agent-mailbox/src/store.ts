import { DatabaseSync, type SQLInputValue } from 'node:sqlite'
import { randomBytes, randomUUID, createCipheriv, createDecipheriv, hkdfSync, createHmac } from 'node:crypto'
import { closeSync, constants as fs, lstatSync, mkdirSync, openSync } from 'node:fs'
import { join } from 'node:path'
import { type Config, demand, limit } from './config.js'

export interface Box {
  id: string
  owner: string
  service: string
  sig: string
  body: string | null
  at: number
  expires: number
  lease: string
  final: string | null
  phase: number
}
export interface Job {
  id: string
  rid: string
  kind: 'wake' | 'progress' | 'final'
  digest: string
  body: string | null
  tries: number
  due: number
  result: number
}
export interface Sub {
  id: string
  owner: string
  lease: string
  ref: string
  url: string
  expires: number
  verified: number
}
export const unknown = -1

export class Store {
  readonly db: DatabaseSync
  readonly dot: string
  readonly principals: Map<string, string>
  readonly hashKey: Buffer
  constructor(readonly cfg: Config) {
    mkdirSync(cfg.state, { recursive: true, mode: 0o700 })
    const dir = lstatSync(cfg.state)
    demand(dir.isDirectory() && !(dir.mode & 0o077) && dir.uid === process.getuid?.())
    const file = join(cfg.state, 'mailbox.sqlite')
    const fd = openSync(file, fs.O_NOFOLLOW | fs.O_CREAT | fs.O_RDWR, 0o600)
    closeSync(fd)
    const stat = lstatSync(file)
    demand(stat.isFile() && stat.nlink === 1 && stat.uid === dir.uid && !(stat.mode & 0o077))
    this.db = new DatabaseSync(file)
    this.hashKey = Buffer.from(hkdfSync('sha256', cfg.key, 'mailbox', 'deduplication', 32))
    this.dot = this.hash('principal', cfg.issuer, cfg.resource, cfg.owner, cfg.service)
    this.principals = new Map([[cfg.service, this.dot]])
    if (cfg.grok) {
      const { owner, client } = cfg.grok
      this.principals.set('grokbot', this.hash('principal', cfg.issuer, cfg.resource, owner, 'grokbot', client))
    }
    if (cfg.pickle) this.principals.set('pickle', this.hash('principal', 'pickle', cfg.pickle.home))
    this.db
      .exec(`PRAGMA locking_mode=EXCLUSIVE; PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON; PRAGMA foreign_keys=ON;
      CREATE TABLE IF NOT EXISTS identity (check_key TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS secret_refs (ref TEXT PRIMARY KEY);
      CREATE TABLE IF NOT EXISTS refused_routines (digest TEXT PRIMARY KEY);
      CREATE TABLE IF NOT EXISTS subs (id TEXT PRIMARY KEY, owner TEXT UNIQUE NOT NULL, route TEXT NOT NULL, lease TEXT NOT NULL, ref TEXT NOT NULL, url TEXT NOT NULL, expires INTEGER NOT NULL, verified INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS boxes (id TEXT PRIMARY KEY, owner TEXT NOT NULL, service TEXT NOT NULL, sig TEXT NOT NULL, body TEXT, at INTEGER NOT NULL, expires INTEGER NOT NULL, lease TEXT NOT NULL, final TEXT, phase INTEGER NOT NULL DEFAULT 0);
      CREATE TABLE IF NOT EXISTS jobs (id TEXT PRIMARY KEY, rid TEXT NOT NULL REFERENCES boxes(id) ON DELETE CASCADE, kind TEXT NOT NULL, digest TEXT NOT NULL, body TEXT, tries INTEGER NOT NULL DEFAULT 0, due INTEGER NOT NULL, result INTEGER NOT NULL DEFAULT 0, UNIQUE(rid,kind,digest));
      CREATE INDEX IF NOT EXISTS dispatch ON jobs(result,due);
      CREATE TEMP VIEW ready AS SELECT j.rowid AS seq, j.* FROM jobs j WHERE j.result=0
        AND (j.kind='wake' OR NOT EXISTS (SELECT 1 FROM jobs p WHERE p.rid=j.rid
          AND p.kind='progress' AND p.result=0 AND p.rowid<j.rowid));`)
    const check = this.hash('storage-key'),
      prior = this.one<{ check_key: string }>('SELECT check_key FROM identity')
    if (!prior) this.run('INSERT INTO identity VALUES(?)', check)
    else if (prior.check_key !== check) {
      this.db.close()
      throw new Error('mailbox state key mismatch')
    }
  }
  one<T>(query: string, ...args: SQLInputValue[]) {
    return this.db.prepare(query).get(...args) as T | undefined
  }
  run(q: string, ...args: SQLInputValue[]) {
    return this.db.prepare(q).run(...args)
  }
  atom<T>(work: () => T) {
    this.db.exec('BEGIN IMMEDIATE')
    try {
      const value = work()
      this.db.exec('COMMIT')
      return value
    } catch (e) {
      this.db.exec('ROLLBACK')
      throw e
    }
  }
  hash(...fields: string[]) {
    return createHmac('sha256', this.hashKey).update(JSON.stringify(fields)).digest('hex')
  }
  seal(aad: string, value: string) {
    const iv = randomBytes(12),
      c = createCipheriv('aes-256-gcm', this.cfg.key, iv)
    c.setAAD(Buffer.from(aad))
    return Buffer.concat([iv, c.update(value, 'utf8'), c.final(), c.getAuthTag()]).toString('base64')
  }
  open(aad: string, value: string) {
    const b = Buffer.from(value, 'base64'),
      c = createDecipheriv('aes-256-gcm', this.cfg.key, b.subarray(0, 12))
    c.setAAD(Buffer.from(aad))
    c.setAuthTag(b.subarray(-16))
    return Buffer.concat([c.update(b.subarray(12, -16)), c.final()]).toString('utf8')
  }
  sub() {
    return this.one<Sub>(
      'SELECT * FROM subs WHERE owner=? AND route=?',
      this.dot,
      this.hash('route', this.cfg.origin),
    )
  }
  box(principal: string, rid: string) {
    return this.one<Box>('SELECT * FROM boxes WHERE id=? AND owner=?', rid, principal)
  }
  activeBox(rid: string) {
    const b = this.one<Box>('SELECT * FROM boxes WHERE id=?', rid)
    return b && this.principals.get(b.service) === b.owner ? b : undefined
  }
  wake(rid: string) {
    return this.one<Job>("SELECT * FROM jobs WHERE rid=? AND kind='wake'", rid)!
  }
  private routineDigest() {
    const { grok } = this.cfg
    return this.hash('routine', grok!.key)
  }
  refuseRoutine() {
    this.run('INSERT OR IGNORE INTO refused_routines VALUES(?)', this.routineDigest())
  }
  routineRefused() {
    return !!this.one('SELECT digest FROM refused_routines WHERE digest=?', this.routineDigest())
  }
  job(id: string) {
    return this.one<Job>('SELECT * FROM jobs WHERE id=?', id)
  }
  queue(rid: string, kind: Job['kind'], text: string, now: number) {
    const digest = this.hash(rid, kind, text)
    const old = this.one<Job>('SELECT * FROM jobs WHERE rid=? AND kind=? AND digest=?', rid, kind, digest)
    if (old) return old
    const id = randomUUID()
    this.run(
      'INSERT INTO jobs(id,rid,kind,digest,body,due) VALUES(?,?,?,?,?,?)',
      id,
      rid,
      kind,
      digest,
      kind === 'wake' ? null : this.seal(id, text),
      now,
    )
    return this.job(id)!
  }
  register(rid: string, service: string, text: string, now: number, verified?: Sub) {
    return this.atom(() => {
      const owner = this.principals.get(service),
        sig = this.hash(rid, service, text),
        old = this.one<Box>('SELECT * FROM boxes WHERE id=?', rid)
      if (old) return old.owner === owner && old.sig === sig ? 202 : 409
      if (!owner) return 403
      let lease = ''
      if (owner === this.dot) {
        const s = this.sub()
        if (!s || s.expires <= now) return 403
        if (s.lease !== verified?.lease || s.ref !== verified.ref) return 403
        lease = s.lease
      } else if (service === 'grokbot' && this.routineRefused()) return 403
      this.run(
        'INSERT INTO boxes(id,owner,service,sig,body,at,expires,lease) VALUES(?,?,?,?,?,?,?,?)',
        rid,
        owner,
        service,
        sig,
        this.seal(rid, text),
        now,
        now + limit,
        lease,
      )
      this.queue(rid, 'wake', '', now)
      return 202
    })
  }
  intent(
    principal: string,
    rid: string,
    kind: 'progress' | 'final',
    text: string,
    now: number,
    leading: string[] = [],
  ): Job | number {
    const b = this.box(principal, rid)
    if (!b) return 404
    const sig = this.hash(rid, kind, text)
    if (b.final !== null) {
      if (kind !== 'final') return 410
      if (b.final !== sig) return 409
      return this.one<Job>('SELECT * FROM jobs WHERE rid=? AND kind=? AND digest=?', rid, kind, sig) ?? b.phase
    }
    if (b.phase || b.expires <= now) return 410
    if (kind === 'final') {
      this.run('UPDATE boxes SET final=?,body=NULL WHERE id=?', sig, rid)
      this.run('UPDATE jobs SET result=410,body=NULL WHERE rid=? AND result=0', rid)
      for (const part of leading) this.queue(rid, 'progress', part, now)
    }
    return this.queue(rid, kind, text, now)
  }
  settle(j: Job, code: number) {
    this.run('UPDATE jobs SET result=?,body=NULL WHERE id=? AND result IN (0,?)', code, j.id, unknown)
    const failedPart =
      j.kind === 'progress' &&
      code !== 204 &&
      ([404, 409, 410].includes(code) || this.one('SELECT id FROM boxes WHERE id=? AND final IS NOT NULL', j.rid))
    if (j.kind === 'final' || failedPart) {
      this.run('UPDATE boxes SET phase=?,body=NULL WHERE id=?', code, j.rid)
      this.run('UPDATE jobs SET result=410,body=NULL WHERE rid=? AND result=0', j.rid)
    }
  }
  expire(now: number) {
    this.atom(() => {
      this.run('UPDATE boxes SET phase=410,body=NULL WHERE phase=0 AND expires<=?', now)
      this.run(
        `UPDATE jobs SET result=CASE WHEN kind='final' AND tries>0 THEN ? ELSE 410 END,
         body=NULL WHERE result=0 AND rid IN (SELECT id FROM boxes WHERE phase=410)`,
        unknown,
      )
      this.run('DELETE FROM boxes WHERE expires<=?', now - 7 * 86_400_000)
    })
  }
}
