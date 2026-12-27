import { VoiceStore } from './store.ts'

if (import.meta.main) {
  try {
    const { VOICE_HOST, VOICE_STATE_DIR } = process.env
    if (process.argv[2] !== 'purge' || !VOICE_HOST || !VOICE_STATE_DIR) throw new Error('voice storage maintenance only')
    const store = new VoiceStore(VOICE_STATE_DIR,VOICE_HOST,undefined,false)
    try { store.prune() } finally { store.close() }
  } catch {
    console.error('voice storage maintenance refused')
    process.exitCode = 1
  }
}
