import { DatabaseSync, type SQLInputValue } from 'node:sqlite'
import { randomBytes, randomUUID, createCipheriv, createDecipheriv, hkdfSync, createHmac } from 'node:crypto'
import { closeSync, constants as fs, lstatSync, mkdirSync, openSync } from 'node:fs'
import { join } from 'node:path'
import { type Config, type Pickup, demand, limit } from './config.js'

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
  direct: number
}
export interface Job {
  id: string
  owner: string
  rid: string
  kind: 'wake' | 'progress' | 'final' | 'publish'
  extended: number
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
  readonly pickups = new Map<string, Pickup>()
  readonly owners: string[]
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
    for (const p of cfg.pulls)
      this.pickups.set(this.hash('principal', cfg.issuer, cfg.resource, cfg.owner, p.service), p)
    this.owners = [this.dot, ...this.pickups.keys()]
    this.db
      .exec(`PRAGMA locking_mode=EXCLUSIVE; PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON; PRAGMA foreign_keys=ON;
      CREATE TABLE IF NOT EXISTS identity (check_key TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS secret_refs (ref TEXT PRIMARY KEY);
      CREATE TABLE IF NOT EXISTS subs (id TEXT PRIMARY KEY, owner TEXT UNIQUE NOT NULL, route TEXT NOT NULL, lease TEXT NOT NULL, ref TEXT NOT NULL, url TEXT NOT NULL, expires INTEGER NOT NULL, verified INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS boxes (id TEXT PRIMARY KEY, owner TEXT NOT NULL, service TEXT NOT NULL, sig TEXT NOT NULL, body TEXT, at INTEGER NOT NULL, expires INTEGER NOT NULL, lease TEXT NOT NULL, final TEXT, phase INTEGER NOT NULL DEFAULT 0);
      CREATE TABLE IF NOT EXISTS jobs (id TEXT PRIMARY KEY, rid TEXT NOT NULL REFERENCES boxes(id) ON DELETE CASCADE, kind TEXT NOT NULL, digest TEXT NOT NULL, body TEXT, tries INTEGER NOT NULL DEFAULT 0, due INTEGER NOT NULL, result INTEGER NOT NULL DEFAULT 0, UNIQUE(rid,kind,digest));
      CREATE INDEX IF NOT EXISTS dispatch ON jobs(result,due);
      CREATE TABLE IF NOT EXISTS outgoing (id TEXT PRIMARY KEY, rid TEXT NOT NULL, kind TEXT NOT NULL, digest TEXT NOT NULL,
        body TEXT, tries INTEGER NOT NULL DEFAULT 0, due INTEGER NOT NULL, result INTEGER NOT NULL DEFAULT 0,
        owner TEXT NOT NULL, UNIQUE(owner,rid,kind,digest));
      CREATE INDEX IF NOT EXISTS outgoing_due ON outgoing(result,due);
      CREATE TEMP VIEW work AS
        SELECT 0 AS extended, j.rowid AS seq, j.*, b.owner FROM jobs j JOIN boxes b ON b.id=j.rid
        UNION ALL SELECT 1, rowid, * FROM outgoing;
      CREATE TEMP VIEW ready AS SELECT * FROM work j WHERE j.result=0
        AND (j.kind='wake' OR NOT EXISTS (SELECT 1 FROM work p WHERE p.owner=j.owner AND p.rid=j.rid
          AND p.kind='progress' AND p.result=0 AND (p.extended,p.seq)<(j.extended,j.seq)));`)
    const check = this.hash('storage-key'),
      prior = this.one<{ check_key: string }>('SELECT check_key FROM identity')
    if (!prior) this.run('INSERT INTO identity VALUES(?)', check)
    else if (prior.check_key !== check) {
      this.db.close()
      throw new Error('mailbox state key mismatch')
    }
    if (!this.one("SELECT 1 FROM pragma_table_info('boxes') WHERE name='direct'"))
      this.db.exec('ALTER TABLE boxes ADD COLUMN direct INTEGER NOT NULL DEFAULT 0')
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
  box(rid: string, owner = this.dot) {
    return this.one<Box>('SELECT * FROM boxes WHERE id=? AND owner=?', rid, owner)
  }
  job(id: string) {
    const job = this.one<Job>('SELECT * FROM work WHERE id=?', id)
    return job && this.owners.includes(job.owner) ? job : undefined
  }
  queue(rid: string, kind: Job['kind'], text: string, now: number, owner = this.dot) {
    const digest = this.hash(rid, kind, text)
    const old = this.one<Job>(
      `SELECT * FROM work WHERE owner=? AND rid=? AND kind=? AND (kind='publish' OR digest=?)`,
      owner, rid, kind, digest,
    )
    if (old) return old.digest === digest ? old : 409
    const id = randomUUID()
    const args = [id, rid, kind, digest, kind === 'wake' ? null : this.seal(id, text), now]
    if (kind === 'publish' || text.length > 1600 || this.one('SELECT 1 FROM outgoing WHERE rid=? AND owner=?', rid, owner))
      this.run('INSERT INTO outgoing(id,rid,kind,digest,body,due,owner) VALUES(?,?,?,?,?,?,?)', ...args, owner)
    else this.run('INSERT INTO jobs(id,rid,kind,digest,body,due) VALUES(?,?,?,?,?,?)', ...args)
    return this.job(id)!
  }
  register(rid: string, service: string, text: string, now: number, verified?: Sub, deadline?: number, direct = false) {
    return this.atom(() => {
      const owner = this.hash('principal', this.cfg.issuer, this.cfg.resource, this.cfg.owner, service)
      const pull = this.pickups.get(owner)?.enabled && deadline !== undefined
      if (!pull && service !== this.cfg.service) return 403
      const sig = direct ? this.hash(rid, service, text, 'direct') : this.hash(rid, service, text),
        old = this.one<Box>('SELECT * FROM boxes WHERE id=?', rid)
      if (old) return old.owner === owner && old.sig === sig ? 202 : 409
      if (pull) {
        if (!Number.isSafeInteger(deadline) || deadline <= now) return 410
      } else {
        const s = this.sub()
        if (!s || s.expires <= now || s.lease !== verified?.lease || s.ref !== verified.ref) return 403
      }
      this.run(
        'INSERT INTO boxes(id,owner,service,sig,body,at,expires,lease,direct) VALUES(?,?,?,?,?,?,?,?,?)',
        rid,
        owner,
        service,
        sig,
        this.seal(rid, text),
        now,
        pull ? deadline : now + limit,
        verified?.lease ?? '',
        Number(direct),
      )
      if (!pull) this.queue(rid, 'wake', '', now)
      return 202
    })
  }
  pull(now: number, owner: string) {
    return this.atom(() => {
      const b = this.one<Box>(
        `SELECT * FROM boxes WHERE owner=? AND phase=0 AND final IS NULL AND expires>?
         ORDER BY expires,at,id LIMIT 1`,
        owner, now,
      )
      if (!b?.body) return
      this.queue(b.id, 'progress', 'Picked up', now, b.owner)
      return { request_id: b.id, text: this.open(b.id, b.body), direct: b.direct === 1 }
    })
  }
  intent(
    rid: string,
    kind: 'progress' | 'final' | 'publish',
    text: string,
    now: number,
    owner = this.dot,
  ): Job | number {
    if (kind === 'publish') return this.queue(rid, kind, text, now, owner)
    if (owner !== this.dot && kind !== 'final') return 403
    const b = this.box(rid, owner)
    if (!b) return 404
    if (owner !== this.dot && !this.one("SELECT 1 FROM work WHERE owner=? AND rid=? AND kind='progress'", owner, rid)) return 404
    const sig = this.hash(rid, kind, text)
    if (b.final !== null) {
      if (kind !== 'final') return 410
      if (b.final !== sig) return 409
      return this.one<Job>('SELECT * FROM work WHERE owner=? AND rid=? AND kind=? AND digest=?', owner, rid, kind, sig) ?? b.phase
    }
    if (b.phase || b.expires <= now) return 410
    if (kind === 'final') {
      this.run('UPDATE boxes SET final=?,body=NULL WHERE id=?', sig, rid)
      this.run("UPDATE jobs SET result=410,body=NULL WHERE rid=? AND kind='wake' AND result=0", rid)
    }
    return this.queue(rid, kind, text, now, owner)
  }
  settle(j: Job, code: number) {
    if (j.kind === 'publish' && code === 429) {
      this.run('DELETE FROM outgoing WHERE id=?', j.id)
      return
    }
    this.run(`UPDATE ${j.extended ? 'outgoing' : 'jobs'} SET result=?,body=NULL WHERE id=? AND result IN (0,?)`, code, j.id, unknown)
    if (j.kind === 'final' || (j.kind === 'progress' && [404, 409, 410].includes(code))) {
      this.run('UPDATE boxes SET phase=?,body=NULL WHERE id=?', code, j.rid)
      for (const table of ['jobs', 'outgoing'])
        this.run(`UPDATE ${table} SET result=410,body=NULL WHERE rid=? AND result=0`, j.rid)
    }
  }
  expire(now: number) {
    this.atom(() => {
      this.run('UPDATE boxes SET phase=410,body=NULL WHERE phase=0 AND expires<=?', now)
      for (const table of ['jobs', 'outgoing']) this.run(
        `UPDATE ${table} SET result=CASE WHEN kind='final' AND tries>0 THEN ? ELSE 410 END,
         body=NULL WHERE result=0 AND rid IN (SELECT id FROM boxes WHERE phase=410)`,
        unknown,
      )
      this.run("DELETE FROM outgoing WHERE kind<>'publish' AND rid NOT IN (SELECT id FROM boxes WHERE expires>?)", now - 7 * 86_400_000)
      this.run('DELETE FROM boxes WHERE expires<=?', now - 7 * 86_400_000)
    })
  }
}
