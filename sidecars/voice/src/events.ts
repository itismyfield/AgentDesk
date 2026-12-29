export type VoiceStage = 'negotiation' | 'receive' | 'send' | 'reconnect'
export type PlaybackEnd = 'finished' | 'interrupted' | 'failed'

export interface VoiceFrame {
  generation: number
  userId: string
  pcm16: Buffer
  microphone?: true
  stream?: 'chunk' | 'end'
}

export type VoiceEvent =
  | (VoiceFrame & { type: 'frame' })
  | ({ generation: number } & (
      | { type: 'joined' | 'left' }
      | { type: 'reconnecting'; attempt: number }
      | { type: 'participant'; userId: string; present: boolean }
      | { type: 'speechStart' | 'speechEnd' | 'sent'; userId: string }
      | { type: 'playbackProgress'; userId: string; acceptedBytes: number }
      | { type: 'playbackStopped'; userId: string; reason: PlaybackEnd }
      | { type: 'error'; stage: VoiceStage; fatal: boolean }
    ))

export interface VoiceCall {
  waitForSend?(signal: AbortSignal): Promise<void> | undefined
  play(frame: VoiceFrame): boolean
  stopPlayback(): void
  leave(): void
}
