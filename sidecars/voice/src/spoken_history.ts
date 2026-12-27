export function spokenHistory() {
  const chunks: string[] = []
  return {
    confirm(text: string) { if (text) chunks.push(text) },
    read: () => chunks.join(' '),
  }
}
