const MD_RULES: [RegExp, string][] = [
  [/!?\[([^\]\n]*)\]\((?:[^()\n]|\([^()\n]*\))*\)/g, '$1'], [/^[ \t]*\[[^\]\n]+\]:[^\n]*$/gm, ''],
  [/\[([^\]\n]+)\]\[[^\]\n]*\]/g, '$1'], [/<(?:https?:\/\/|www\.)[^>\s]+>|\b(?:https?:\/\/|www\.)[^\s<>]+/gi, ''],
  [/^\s*(?:>[ \t]*)+/gm, ''], [/^[ \t]*(?:#{1,6}|[-+*]|\d+[.)])[ \t]+/gm, ''],
  [/^[ \t]*(?:-{3,}|_{3,}|\*{3,})[ \t]*$/gm, ''], [/(`+)([^\n]*?)\1/g, '$2'],
  [/(\*{1,3}|~~)(\S(?:[^\n]*?\S)?)\1/g, '$2'], [/(?<![\p{L}\p{N}])(_{1,3})(\S(?:[^\n]*?\S)?)\1(?![\p{L}\p{N}])/gu, '$2'],
];

export const containsHangul = (text: string) => /\p{Script=Hangul}/u.test(text);
export const replySpeechId = (scope: string, source: 'item' | 'archive', id: string) => JSON.stringify([scope, source, id]);

export function stripMarkdownForSpeech(markdown: string, ko = false): string {
  const lines: string[] = []; let fence = '';
  for (const line of markdown.split(/\r?\n/)) {
    const m = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
    if (fence) { if (m && m[1][0] === fence[0] && m[1].length >= fence.length && !m[2].trim()) fence = ''; }
    else if (m && (m[1][0] === '~' || !m[2].includes('`'))) { fence = m[1]; lines.push('\0'); }
    else lines.push(line);
  }
  const clean = MD_RULES.reduce((s, [re, rep]) => s.replace(re, rep), lines.join('\n')).replace(/\s+/g, ' ').trim();
  const korean = containsHangul(clean) || (ko && !/\p{L}/u.test(clean));
  return clean.replaceAll('\0', korean ? '코드 블록 생략.' : 'Code block omitted.');
}

export function speechChunks(text: string): string[] {
  const chunks: string[] = [];
  for (let i = 0; i < text.length;) {
    const rest = text.slice(i, i + 221); if (rest.length <= 220) { chunks.push(rest.trim()); break; }
    const start = rest.slice(0, 220), sent = start.match(/^.*[.!?。！？]["'”’)]*(?=\s)/u)?.[0].length ?? 0, sp = rest.lastIndexOf(' ');
    const end = sent >= 110 ? sent : sp >= 110 ? sp + 1 : start.replace(/[\uD800-\uDBFF]$/, '').length;
    chunks.push(rest.slice(0, end).trim()); i += end;
  }
  return chunks.filter(Boolean);
}

export function mergeVoiceTranscript(prefix: string, spoken: string): string {
  const words = spoken.trim();
  if (!words) return prefix;
  if (!prefix.trim()) return words;
  return prefix + (/\s$/.test(prefix) || /^[,.!?。！？]/u.test(words) ? '' : ' ') + words;
}
