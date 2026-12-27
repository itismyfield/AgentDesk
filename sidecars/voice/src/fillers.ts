import phrases from '../config/phrases.ko.json' with { type: 'json' }

export type FillerGroup = keyof typeof phrases
export type Classification = Exclude<FillerGroup, 'late'> | 'stop'

export function fillerCycle() {
  const next = { check: 0, think: 0, work: 0, late: 0 }
  return <T>(group: FillerGroup, cached: (text: string) => T | undefined) => {
    const list = phrases[group]
    const text = list[next[group]]
    const value = cached(text)
    if (value === undefined) return
    next[group] = (next[group] + 1) % list.length
    return { text, value }
  }
}

export function fillerCache() {
  let key = '', clips = new Map<string, Buffer>(), revision = 0
  let preparing: Promise<boolean> | undefined
  return {
    read(text: string) { return clips.get(text) },
    async prepare(model: string, voice: string, make: (text: string) => Promise<Buffer | undefined>,
      verify: (text: string, pcm16: Buffer) => Promise<boolean>) {
      const next = JSON.stringify([model, voice])
      if (key === next && preparing) return preparing
      if (key !== next) { key = next; clips = new Map() }
      const token = ++revision, target = clips
      const task = (async () => {
        try {
          for (const text of Object.values(phrases).flat()) {
            if (token !== revision) return false
            if (target.has(text)) continue
            const pcm = await make(text)
            if (!pcm?.length || pcm.length % 2 || token !== revision || !await verify(text, pcm) || token !== revision) return false
            target.set(text, pcm)
          }
          return true
        } catch { return false }
      })()
      preparing = task
      try { return await task } finally { if (preparing === task) preparing = undefined }
    },
    clear() { revision++; key = ''; preparing = undefined; clips.clear() },
  }
}
