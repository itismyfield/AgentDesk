import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import type { ListenModels, Transcript } from './listen.ts'

export function localModels(python: string, turnModel: string, verifiedLoopbackAdapter: string): ListenModels & { close(): void } {
  if (!/^http:\/\/127\.0\.0\.1:\d{1,5}\/[^?#\s]*$/.test(verifiedLoopbackAdapter)) throw Error('explicit loopback STT adapter required')
  const child = spawn(python, ['-s', fileURLToPath(new URL('../models/worker.py', import.meta.url)), turnModel, verifiedLoopbackAdapter], {
    stdio: ['pipe', 'pipe', 'ignore'],
    env: { PATH: process.env.PATH, HOME: process.env.HOME, HF_HUB_OFFLINE: '1', TRANSFORMERS_OFFLINE: '1', PYTHONDONTWRITEBYTECODE: '1' },
  })
  const pending = new Map<number, { settle(value: unknown): void; reject(error: Error): void; timeout: NodeJS.Timeout }>()
  let closed = false, id = 0
  function close() {
    if (closed) return
    closed = true
    for (const p of pending.values()) { clearTimeout(p.timeout); p.reject(Error('local voice model unavailable')) }
    pending.clear()
    child.kill()
  }
  child.on('error', close).on('exit', close)
  child.stdin.on('error', close)
  createInterface({ input: child.stdout }).on('line', line => {
    try {
      const { id, ok, result } = JSON.parse(line)
      const p = pending.get(id)
      if (!p) return close()
      clearTimeout(p.timeout)
      pending.delete(id)
      if (ok === true) p.settle(result)
      else p.reject(Error('local voice model failed'))
    } catch { close() }
  })
  function call(op: string, pcm?: Buffer): Promise<unknown> {
    if (closed || pending.size >= 4) return Promise.reject(Error('local voice model unavailable'))
    return new Promise((settle, reject) => {
      const key = ++id
      pending.set(key, { settle, reject, timeout: setTimeout(close, 30_000) })
      child.stdin.write(JSON.stringify({ id: key, op, pcm: pcm?.toString('base64') }) + '\n')
    })
  }
  return {
    warm: async () => await call('warm') === true,
    complete: async pcm => await call('turn', pcm) === true,
    async transcribe(pcm) {
      const result = await call('transcribe', pcm) as Transcript
      if (typeof result?.text !== 'string' || (result.confidence !== null && typeof result.confidence !== 'number'))
        throw Error('invalid transcript')
      return result
    },
    close,
  }
}
