import { lazy, Suspense, useState } from 'react';
import { Bot } from 'lucide-react';
import type { ChatItem, ProviderKind, PublicAccount, SessionMessage } from '../../types';
import type { BotEditorSeed } from './BotEditorModal';
import { chatBotSeed, rememberBotThread } from './chatBot';

const Editor = lazy(() => import('./BotEditorModal').then(m => ({ default: m.BotEditorModal })));

export function ChatBotAction({ messages, provider, cwd, threadId, ko, accounts, className, onToast }: {
  messages: ChatItem[] | SessionMessage[]; provider: ProviderKind; cwd?: string | null; threadId?: string;
  ko: boolean; accounts: PublicAccount[]; className: string; onToast: (text: string) => void;
}) {
  const [seed, setSeed] = useState<BotEditorSeed | null>(null);
  const label = ko ? '이 대화로 봇 만들기' : 'Create bot from chat';
  return <>
    <button type="button" className={className} aria-label={label} title={label}
      onClick={() => setSeed(chatBotSeed(messages, provider, cwd, ko))}>
      <Bot size={14} aria-hidden="true"/>
    </button>
    {seed && <Suspense fallback={null}><Editor open seed={seed} lang={ko ? 'ko' : 'en'} privacy={false} presentationMode={false}
      accounts={accounts} onClose={() => setSeed(null)} onToast={onToast}
      onSaveCreate={async req => {
        const { botsApi } = await import('./botsApi');
        const bot = await botsApi.createBot(req);
        rememberBotThread(bot.spec.id, threadId);
        onToast(ko ? '봇을 등록했습니다. 봇 탭에서 관리할 수 있습니다.' : 'Bot created. Manage it in Bots.');
      }}
      onSaveUpdate={async () => { throw Error('invalid_bot_action'); }}
    /></Suspense>}
  </>;
}
