import { config } from './config.js'
import { launch } from './server.js'

if (process.env.ADK_MAILBOX_ENABLED === '1') {
  try {
    process.umask(0o077)
    const app = await launch(config(process.env))
    process.stdout.write('mailbox ready\n')
    const stop = () => {
      void app.close().catch(() => {
        process.exitCode = 1
      })
    }
    process.once('SIGINT', stop)
    process.once('SIGTERM', stop)
  } catch {
    process.stderr.write('mailbox startup failed\n')
    process.exitCode = 1
  }
} else {
  process.stdout.write('mailbox disabled\n')
}
