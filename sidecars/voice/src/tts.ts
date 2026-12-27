import type { Models } from './model_config.ts'

export async function synthesize(models: Models, text: string, signal?: AbortSignal, first?: () => void) {
  const chunks: Buffer[] = []
  await models.run(true, text, data => {
    if (!chunks.length) first?.()
    chunks.push(Buffer.from(data, 'base64'))
  }, signal)
  const raw = Buffer.concat(chunks)
  if (raw.length < 6 || raw.length % 2) throw new Error('invalid PCM')
  const pcm16 = Buffer.alloc(Math.floor(raw.length / 6) * 4)
  for (let i = 0, j = 0; j < pcm16.length; i += 6, j += 4) {
    const middle = raw.readInt16LE(i + 2)
    pcm16.writeInt16LE(Math.round((2 * raw.readInt16LE(i) + middle) / 3), j)
    pcm16.writeInt16LE(Math.round((middle + 2 * raw.readInt16LE(i + 4)) / 3), j + 2)
  }
  return { text, pcm16 }
}
