import type { Config } from './config.js'
import type { Hooks } from './transport.js'

export function wakeRoutine(grok: NonNullable<Config['grok']>, hooks: Hooks, rid: string, ms: number) {
  return hooks.routine(
    grok.url,
    JSON.stringify({ request_id: rid }),
    { 'content-type': 'application/json', authorization: 'Bearer ' + grok.key },
    ms,
  )
}
