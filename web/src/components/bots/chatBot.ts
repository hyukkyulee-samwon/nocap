import { isSlashCommandText } from '../studio/promptText';
import type { ChatItem, ProviderKind } from '../../types';
import type { BotEditorSeed } from './BotEditorModal';

type Message = Pick<ChatItem, 'role' | 'text'> & Partial<Pick<ChatItem, 'id' | 'kind' | 'parent_tool_use_id'>>;

/** No history, response text, pending drafts, attachments or account keys are copied into a bot. */
export function chatBotSeed(messages: readonly Message[], provider: ProviderKind, cwd: string | null | undefined, ko: boolean): BotEditorSeed {
  let prompt = '';
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (m.role !== 'user' || (m.kind && m.kind !== 'message') || m.parent_tool_use_id || m.id?.startsWith('local:')) continue;
    const text = m.text.split('\n').filter(line => !line.trim().startsWith('[Attached ')).join('\n').trim();
    if (!text || isSlashCommandText(text) || text.includes('--- end of earlier conversation ---') ||
        /^(You are taking over this chat|Another assistant carried this chat|This chat continues an earlier )/.test(text)) continue;
    prompt = text;
    break;
  }
  const folder = cwd?.split(/[\\/]/).filter(Boolean).at(-1);
  return {
    mode: 'create', fromChat: true, defaultCwd: cwd ?? '',
    draft: {
      name: [folder, ko ? '자동화' : 'Automation'].filter(Boolean).join(' · '),
      prompt, providerRoute: provider,
      enabled: false, permissionMode: 'read_only', schedTab: 'manual_only',
    },
  };
}

// The shortcut belongs to this browser window. Keep just two identifiers here.
const key = (botId: string) => 'nocap-bot-thread:' + botId;
export function rememberBotThread(botId: string, threadId?: string) {
  if (!threadId) return;
  try { sessionStorage.setItem(key(botId), threadId); } catch { /* private browsing */ }
}
export function sourceOfBot(botId: string) {
  try { return sessionStorage.getItem(key(botId)); } catch { return null; }
}
