export interface Clip {
  text: string
  pcm16: Buffer
  marks?: { bytes: number; end: number }[]
}

export function heard(clip: Clip, sent: number) {
  if (sent >= clip.pcm16.length) return clip.text
  const word = clip.marks?.findLast(m => m.bytes <= sent)
  return clip.text.slice(0, word?.end ?? 0)
}

export function normalize(text: string) {
  return text.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
}

export function echo(text: string, playing: string) {
  const line = normalize(playing)
  if (!line || !text) return false
  if (text === line || (text.length >= 4 && line.includes(text))) return true
  if (text.length < 4) return false
  const pairs = (s: string) => new Set(Array.from(s.slice(1), (_, i) => s.slice(i, i + 2)))
  const a = pairs(text), b = pairs(line)
  return 2 * [...a].filter(pair => b.has(pair)).length >= 0.75 * (a.size + b.size)
}
