export function mergeVoiceTranscript(prefix: string, spoken: string): string {
  const words = spoken.trim();
  if (!words) return prefix;
  if (!prefix.trim()) return words;
  return prefix + (/\s$/.test(prefix) || /^[,.!?。！？]/u.test(words) ? '' : ' ') + words;
}
