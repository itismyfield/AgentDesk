import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { setTimeout } from 'node:timers/promises'
import type { Models } from './model_config.ts'
import { synthesize } from './tts.ts'

export type Group = 'check' | 'think' | 'task' | 'wait'
const file = new URL('../config/phrases.ko.json', import.meta.url)
export const phrases: Record<Group, string[]> = JSON.parse(readFileSync(file, 'utf8'))

export function rotate(cache: Map<string, Buffer>) {
  const next = { check: 0, think: 0, task: 0, wait: 0 }
  return (group: Group) => {
    const list = phrases[group]
    const text = list[next[group]++ % list.length]
    return { text, pcm16: cache.get(text)! }
  }
}

export async function prepare(models: Models, directory: string) {
  const cache = new Map<string, Buffer>()
  mkdirSync(directory, { recursive: true, mode: 0o700 })
  let generated = false
  for (const text of Object.values(phrases).flat()) {
    const key = createHash('sha256').update(JSON.stringify([models.engine, models.voice, text])).digest('hex')
    const path = join(directory, key + '.pcm')
    if (!existsSync(path)) {
      if (generated) await setTimeout(6100)
      writeFileSync(path, (await synthesize(models, text)).pcm16, { mode: 0o600 })
      generated = true
    }
    cache.set(text, readFileSync(path))
  }
  return rotate(cache)
}
