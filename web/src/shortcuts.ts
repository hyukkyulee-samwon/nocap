export const isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);

type KeyPress = Pick<KeyboardEvent, 'key' | 'code' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey'>;

/**
 * The app shortcut a key press stands for, such as `k`, `,` or `shift+f`; '' when it is not one.
 *
 * - Only the platform's own modifier counts. On a Mac, Ctrl+letter edits text (⌃K, ⌃F, ⌃N) and ⌃⌘F is full screen.
 * - A Hangul layout or a running IME reports a jamo, `₩` or `Process` as `key`, so there the physical key decides.
 *   Do not add an `isComposing` check: the last Hangul syllable is still composing when ⌘K follows it.
 */
export function shortcutOf(e: KeyPress, mac = isMac): string {
  if (e.altKey || !(mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey)) return '';
  const typed = e.key.toLowerCase();
  const key = /^[\x21-\x7e]$/.test(typed) ? typed
    : /^Key[A-Z]$/.test(e.code) ? e.code.slice(3).toLowerCase()
      : ({ Comma: ',', Backslash: '\\' } as Record<string, string>)[e.code] ?? '';
  return key && (e.shiftKey ? 'shift+' : '') + key;
}
