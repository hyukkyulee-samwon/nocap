export function containsHangul(text: string): boolean {
  return /\p{Script=Hangul}/u.test(text);
}

export function replySpeechId(scope: string, source: 'item' | 'archive', id: string): string {
  return JSON.stringify([scope, source, id]);
}

export function stripMarkdownForSpeech(markdown: string, ko = false): string {
  const marker = '\0';
  const lines: string[] = [];
  let fence = '';
  for (const line of markdown.split(/\r?\n/)) {
    const match = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
    if (fence) {
      if (match && match[1][0] === fence[0] && match[1].length >= fence.length && !match[2].trim()) fence = '';
    } else if (match && (match[1][0] === '~' || !match[2].includes('`'))) {
      fence = match[1];
      lines.push(marker);
    } else {
      lines.push(line);
    }
  }
  const clean = lines.join('\n')
    .replace(/!?\[([^\]\n]*)\]\((?:[^()\n]|\([^()\n]*\))*\)/g, '$1')
    .replace(/^[ \t]*\[[^\]\n]+\]:[^\n]*$/gm, '')
    .replace(/\[([^\]\n]+)\]\[[^\]\n]*\]/g, '$1')
    .replace(/<(?:https?:\/\/|www\.)[^>\s]+>|\b(?:https?:\/\/|www\.)[^\s<>]+/gi, '')
    .replace(/^\s*(?:>[ \t]*)+/gm, '')
    .replace(/^[ \t]*(?:#{1,6}|[-+*]|\d+[.)])[ \t]+/gm, '')
    .replace(/^[ \t]*(?:-{3,}|_{3,}|\*{3,})[ \t]*$/gm, '')
    .replace(/(`+)([^\n]*?)\1/g, '$2')
    .replace(/(\*{1,3}|~~)(\S(?:[^\n]*?\S)?)\1/g, '$2')
    .replace(/(?<![\p{L}\p{N}])(_{1,3})(\S(?:[^\n]*?\S)?)\1(?![\p{L}\p{N}])/gu, '$2')
    .replace(/\s+/g, ' ').trim();
  const korean = containsHangul(clean) || (ko && !/\p{L}/u.test(clean));
  return clean.replaceAll(marker, korean ? '코드 블록 생략.' : 'Code block omitted.');
}

// Short utterances avoid browser time limits without truncating the reply.
export function speechChunks(text: string): string[] {
  const limit = 220;
  const chunks: string[] = [];
  for (let offset = 0; offset < text.length;) {
    const rest = text.slice(offset, offset + limit + 1);
    if (rest.length <= limit) {
      chunks.push(rest.trim());
      break;
    }
    const start = rest.slice(0, limit);
    const sentence = start.match(/^.*[.!?。！？]["'”’)]*(?=\s)/u)?.[0].length ?? 0;
    const space = rest.lastIndexOf(' ');
    const end = sentence >= limit / 2 ? sentence
      : space >= limit / 2 ? space + 1 : start.replace(/[\uD800-\uDBFF]$/, '').length;
    chunks.push(rest.slice(0, end).trim());
    offset += end;
  }
  return chunks.filter(Boolean);
}

export function mergeVoiceTranscript(prefix: string, spoken: string): string {
  const words = spoken.trim();
  if (!words) return prefix;
  if (!prefix.trim()) return words;
  return prefix + (/\s$/.test(prefix) || /^[,.!?。！？]/u.test(words) ? '' : ' ') + words;
}
