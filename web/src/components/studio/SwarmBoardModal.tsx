import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown, ArrowUp, ArrowUpRight, Bot, GitBranch, Image as ImageIcon, ListChecks, MessageSquare, RefreshCw,
} from 'lucide-react';
import { api } from '../../api';
import type { SwarmBoardPostView, SwarmMemberView, SwarmSnapshot } from '../../types';
import { formatShortDate } from '../../utils';
import { BrokenImage, ImageLightbox, type LightboxItem } from '../ImageLightbox';
import { LazyMarkdownContent } from '../LazyMarkdownContent';
import { CloseButton, ModalShell, useEscape } from '../modalShared';
import { ProviderMark } from './ProviderControlsBar';
import { StatusDot } from './sessionChrome';

export interface SwarmBoardModalProps {
  sessionId: string;
  ko: boolean;
  privacy?: boolean;
  onClose: () => void;
  onOpenConversation: (conversationId: string) => void;
  onOpenInNativeApp?: () => void;
  initialSnapshot?: SwarmSnapshot | null;
  onSnapshot?: (snapshot: SwarmSnapshot) => void;
}

type SwarmTab = 'overview' | 'board';

const L = (ko: boolean, en: string, kr: string) => (ko ? kr : en);
const handleOf = (raw: string) => (raw.startsWith('@') ? raw : `@${raw}`);
const bareHandle = (raw: string) => raw.replace(/^@+/, '');

function formatPostTime(raw: string | null | undefined, ko: boolean): string {
  if (!raw) return '';
  const parsed = Date.parse(raw);
  if (!Number.isNaN(parsed)) return formatShortDate(raw, ko ? 'ko' : 'en');
  return raw;
}

function memberStateInfo(member: SwarmMemberView, ko: boolean): {
  label: string;
  tone: 'ok' | 'muted' | 'warn' | 'danger';
  working: boolean;
} {
  const key = member.killed ? 'killed' : member.state.trim().toLowerCase();
  if (key === 'working') return { label: L(ko, 'Working', '작업 중'), tone: 'ok', working: true };
  if (key === 'waiting') return { label: L(ko, 'Waiting', '대기'), tone: 'muted', working: false };
  if (key === 'stopped') return { label: L(ko, 'Stopped', '중지됨'), tone: 'warn', working: false };
  if (key === 'killed') return { label: L(ko, 'Killed', '종료됨'), tone: 'danger', working: false };
  return { label: member.state || L(ko, 'Idle', '대기'), tone: 'muted', working: false };
}

function roleLabel(role: string, ko: boolean): string {
  const norm = role.trim().toLowerCase();
  if (norm === 'coordinator') return L(ko, 'Coordinator', 'Coordinator');
  if (norm === 'worker') return L(ko, 'Worker', 'Worker');
  return role || L(ko, 'Worker', 'Worker');
}

export default function SwarmBoardModal({
  sessionId,
  ko,
  privacy = false,
  onClose,
  onOpenConversation,
  onOpenInNativeApp,
  initialSnapshot = null,
  onSnapshot,
}: SwarmBoardModalProps) {
  const [snapshot, setSnapshot] = useState<SwarmSnapshot | null>(initialSnapshot);
  const [loading, setLoading] = useState(!initialSnapshot);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [tab, setTab] = useState<SwarmTab>('overview');
  const [agentFilter, setAgentFilter] = useState<string>('all');
  const [newestFirst, setNewestFirst] = useState(true);
  const [failedImages, setFailedImages] = useState<Record<string, boolean>>({});
  const [lightboxIndex, setLightboxIndex] = useState<number | null>(null);
  const onSnapshotRef = useRef(onSnapshot);
  onSnapshotRef.current = onSnapshot;
  const inflightRef = useRef<AbortController | null>(null);

  useEscape(true, onClose, () => lightboxIndex !== null);

  const fetchSwarm = useCallback(async (manual = false) => {
    if (typeof api.getSessionSwarm !== 'function') {
      setLoading(false);
      return;
    }
    inflightRef.current?.abort();
    const ctrl = new AbortController();
    inflightRef.current = ctrl;
    if (manual) setRefreshing(true);
    try {
      const next = await api.getSessionSwarm('antigravity', sessionId, ctrl.signal);
      if (ctrl.signal.aborted) return;
      setSnapshot(next);
      setError(null);
      onSnapshotRef.current?.(next);
    } catch (e) {
      if (ctrl.signal.aborted) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (inflightRef.current === ctrl) {
        inflightRef.current = null;
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [sessionId]);

  useEffect(() => {
    setSnapshot(initialSnapshot ?? null);
    setLoading(!initialSnapshot);
    setError(null);
    setAgentFilter('all');
    void fetchSwarm(false);
    const timer = globalThis.setInterval(() => {
      if (typeof document !== 'undefined' && document.hidden) return;
      void fetchSwarm(false);
    }, 2500);
    const onFocus = () => { void fetchSwarm(false); };
    if (typeof window !== 'undefined') window.addEventListener('focus', onFocus);
    return () => {
      globalThis.clearInterval(timer);
      if (typeof window !== 'undefined') window.removeEventListener('focus', onFocus);
      inflightRef.current?.abort();
      inflightRef.current = null;
    };
  }, [sessionId, fetchSwarm]);

  const members = snapshot?.members ?? [];
  const board = snapshot?.board ?? [];
  const screenshots = snapshot?.screenshots ?? [];
  const plan = snapshot?.plan ?? null;
  const head = snapshot?.head ?? 0;

  const workingCount = useMemo(
    () => members.filter(m => !m.killed && m.state.trim().toLowerCase() === 'working').length,
    [members],
  );

  const memberByName = useMemo(() => {
    const map = new Map<string, SwarmMemberView>();
    for (const m of members) map.set(bareHandle(m.name).toLowerCase(), m);
    return map;
  }, [members]);

  const agentNames = useMemo(() => {
    const seen = new Set<string>();
    const list: string[] = [];
    for (const m of members) {
      const bare = bareHandle(m.name);
      const key = bare.toLowerCase();
      if (bare && !seen.has(key)) { seen.add(key); list.push(bare); }
    }
    for (const p of board) {
      const bare = bareHandle(p.agent);
      const key = bare.toLowerCase();
      if (bare && !seen.has(key)) { seen.add(key); list.push(bare); }
    }
    return list;
  }, [members, board]);

  const sortedBoard = useMemo(() => {
    const filtered = agentFilter === 'all'
      ? board
      : board.filter(p => bareHandle(p.agent).toLowerCase() === agentFilter.toLowerCase());
    return [...filtered].sort((a, b) => (newestFirst ? b.seq - a.seq : a.seq - b.seq));
  }, [board, agentFilter, newestFirst]);

  const latestPreviewPosts = useMemo(
    () => [...board].sort((a, b) => b.seq - a.seq).slice(0, 3),
    [board],
  );

  const lightboxItems = useMemo<LightboxItem[]>(
    () => screenshots.map(s => ({
      src: s.url,
      name: `${handleOf(s.agent)} · #${s.seq}${s.caption ? ` — ${s.caption}` : ''}`,
    })),
    [screenshots],
  );

  const headerTitle = (!privacy && (plan?.goal?.title?.trim() || snapshot?.title?.trim()))
    || L(ko, 'Antigravity Swarm UI', 'Antigravity 스웜 보드');
  const headerSubtitle = !privacy ? plan?.goal?.line?.trim() : '';

  const renderPostCard = (post: SwarmBoardPostView) => {
    const formattedTime = formatPostTime(post.time, ko);
    return (
      <article
        key={`${post.seq}:${post.agent}`}
        className="rounded-[8px] border border-[var(--border)] bg-[var(--surface)] p-3.5 shadow-[var(--card-shadow)]"
      >
        <div className="mb-2 flex flex-wrap items-center gap-1.5 text-[11px]">
          <span className="rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono-num text-[10.5px] font-semibold text-[var(--ink-secondary)]">
            #{post.seq}
          </span>
          <span className="inline-flex items-center gap-1 rounded-[4px] border border-[var(--border-strong)] bg-[var(--surface-subtle)] px-2 py-0.5 font-mono text-[11px] font-semibold text-[var(--ink)]">
            {privacy ? L(ko, '@agent', '@에이전트') : handleOf(post.agent)}
          </span>
          {post.kind && (
            <span data-tone="info" className="te-chip rounded-[4px] border px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase">
              {post.kind}
            </span>
          )}
          {!privacy && post.mentions.length > 0 && (
            <span className="flex flex-wrap items-center gap-1 text-[10.5px] text-[var(--ink-muted)]">
              <span>→</span>
              {post.mentions.slice(0, 4).map(m => (
                <span key={m} className="rounded-[4px] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--ink-secondary)]">
                  {handleOf(m)}
                </span>
              ))}
            </span>
          )}
          {formattedTime && (
            <span className="ml-auto font-mono-num text-[10.5px] text-[var(--ink-muted)]">{formattedTime}</span>
          )}
        </div>
        <div className="min-w-0 text-[12.5px] text-[var(--ink)]">
          {privacy ? (
            <p className="text-xs text-[var(--ink-muted)]">{L(ko, '[Board message hidden in privacy mode]', '[프라이버시 모드에서 메시지 숨김]')}</p>
          ) : (
            <LazyMarkdownContent text={post.text} ko={ko} compact />
          )}
        </div>
      </article>
    );
  };

  return (
    <>
      <ModalShell framed labelledBy="swarm-board-title" className="max-w-4xl" onClose={onClose}>
        <header className="flex shrink-0 flex-col gap-3 border-b border-dashed border-[var(--border)] bg-[var(--surface)] px-5 py-3.5">
          <div className="flex items-start justify-between gap-3">
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-2">
                <span className="inline-flex items-center gap-1.5">
                  <ProviderMark provider="antigravity" size={14} className="text-[var(--ink)]" />
                  <span className="te-label">{L(ko, 'ANTIGRAVITY SWARM', 'ANTIGRAVITY 스웜')}</span>
                </span>
                <span className="rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono-num text-[10px] font-semibold text-[var(--ink-secondary)]">
                  {L(ko, `${members.length} members`, `팀원 ${members.length}명`)}
                </span>
                <span
                  data-tone={workingCount > 0 ? 'ok' : 'muted'}
                  className="te-chip inline-flex items-center gap-1.5 rounded-[4px] border px-1.5 py-0.5 font-mono-num text-[10px] font-semibold"
                >
                  {workingCount > 0 && <StatusDot status="working" decorative />}
                  {L(ko, `${workingCount} working`, `작업 중 ${workingCount}`)}
                </span>
                <span className="rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono-num text-[10px] font-semibold text-[var(--ink-secondary)]">
                  #{head} {L(ko, 'messages', '메시지')}
                </span>
              </div>
              <h3 id="swarm-board-title" className="mt-1 truncate text-[15px] font-semibold tracking-[-0.01em] text-[var(--ink)]">
                {headerTitle}
              </h3>
              {headerSubtitle && (
                <p className="mt-0.5 line-clamp-2 text-xs leading-relaxed text-[var(--ink-secondary)]">
                  {headerSubtitle}
                </p>
              )}
            </div>

            <div className="flex shrink-0 items-center gap-1.5">
              {onOpenInNativeApp && (
                <button
                  type="button"
                  onClick={onOpenInNativeApp}
                  className="te-key inline-flex h-7 cursor-pointer items-center gap-1 rounded-[5px] px-2.5 text-[11px] font-semibold"
                >
                  <span>{L(ko, 'Open in Antigravity', '원본 앱에서 열기')}</span>
                  <ArrowUpRight size={13} aria-hidden="true" />
                </button>
              )}
              <button
                type="button"
                onClick={() => void fetchSwarm(true)}
                disabled={refreshing}
                title={L(ko, 'Refresh swarm state', '스웜 상태 새로고침')}
                aria-label={L(ko, 'Refresh swarm state', '스웜 상태 새로고침')}
                className="te-key inline-flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-[5px] disabled:cursor-default disabled:opacity-45"
              >
                <RefreshCw size={13} aria-hidden="true" className={refreshing ? 'animate-spin' : ''} />
              </button>
              <CloseButton label={L(ko, 'Close', '닫기')} onClick={onClose} />
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2">
            <div role="tablist" aria-label={L(ko, 'Swarm views', '스웜 보기 탭')} className="te-well inline-flex items-center gap-0.5 p-0.5 text-[11.5px]">
              <button
                type="button"
                role="tab"
                aria-selected={tab === 'overview'}
                onClick={() => setTab('overview')}
                className={`inline-flex cursor-pointer items-center gap-1.5 rounded-[5px] px-3 py-1 font-semibold ${
                  tab === 'overview'
                    ? 'te-key-primary'
                    : 'text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]'
                }`}
              >
                <ListChecks size={13} aria-hidden="true" />
                <span>{L(ko, 'Overview', '개요')}</span>
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={tab === 'board'}
                onClick={() => setTab('board')}
                className={`inline-flex cursor-pointer items-center gap-1.5 rounded-[5px] px-3 py-1 font-semibold ${
                  tab === 'board'
                    ? 'te-key-primary'
                    : 'text-[var(--ink-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--ink)]'
                }`}
              >
                <MessageSquare size={13} aria-hidden="true" />
                <span>{L(ko, 'Board', '메시지 보드')}</span>
                <span className={`rounded-[4px] px-1.5 py-0.5 font-mono-num text-[10px] ${
                  tab === 'board' ? 'bg-black/15 text-current' : 'bg-[var(--surface)] text-[var(--ink-secondary)]'
                }`}>
                  {board.length}
                </span>
              </button>
            </div>
            {snapshot?.swarm_id && !privacy && (
              <span className="truncate font-mono text-[10.5px] text-[var(--ink-muted)]">
                ID: {snapshot.swarm_id}
              </span>
            )}
          </div>
        </header>

        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain bg-[var(--bg)]/45 px-5 py-4">
          {loading && !snapshot ? (
            <div className="py-16 text-center text-xs text-[var(--ink-muted)]">
              {L(ko, 'Loading swarm state…', '스웜 상태 불러오는 중…')}
            </div>
          ) : error && !snapshot ? (
            <div role="alert" className="rounded-[8px] border border-[var(--danger-border)] bg-[var(--danger-bg)] p-4 text-xs text-[var(--danger-ink)]">
              <p className="font-medium">{L(ko, 'Could not load Swarm UI.', '스웜 보드를 불러오지 못했습니다.')}</p>
              {!privacy && <p className="mt-1 font-mono text-[11px] opacity-85">{error}</p>}
              <button
                type="button"
                onClick={() => void fetchSwarm(true)}
                className="te-key mt-3 inline-flex cursor-pointer items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11px] font-semibold text-[var(--ink)]"
              >
                <RefreshCw size={12} aria-hidden="true" />
                {L(ko, 'Retry', '다시 시도')}
              </button>
            </div>
          ) : !snapshot?.available ? (
            <div className="rounded-[8px] border border-dashed border-[var(--border-strong)] bg-[var(--surface)] px-4 py-12 text-center">
              <Bot size={22} aria-hidden="true" className="mx-auto text-[var(--ink-muted)]" />
              <p className="mt-2.5 text-xs font-medium text-[var(--ink)]">
                {L(ko, 'No Swarm UI data found for this session.', '이 세션에 연결된 스웜 보드 데이터가 없습니다.')}
              </p>
              <p className="mt-1 text-[11px] text-[var(--ink-muted)]">
                {L(ko, 'Start a /swarm session in Antigravity to populate the live roster and message board.', 'Antigravity에서 /swarm 세션을 시작하면 팀원 상태와 메시지 보드가 여기에 실시간 표시됩니다.')}
              </p>
            </div>
          ) : tab === 'overview' ? (
            <div className="space-y-5">
              {!!plan?.threads?.length && (
                <section className="space-y-2.5">
                  <div className="flex items-center justify-between">
                    <h4 className="te-label">{L(ko, 'Outcome Groups', '목표 그룹')} · {plan.threads.length}</h4>
                  </div>
                  <div className="grid gap-2.5 sm:grid-cols-2">
                    {plan.threads.map(group => (
                      <div
                        key={group.id}
                        className="rounded-[8px] border border-[var(--border)] bg-[var(--surface)] p-3.5 shadow-[var(--card-shadow)]"
                      >
                        <div className="flex items-center justify-between gap-2">
                          <h5 className="min-w-0 truncate text-[12.5px] font-semibold text-[var(--ink)]">
                            {privacy ? L(ko, 'Outcome Group', '목표 그룹') : group.title || group.id}
                          </h5>
                          <span className="shrink-0 rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--ink-muted)]">
                            {group.id}
                          </span>
                        </div>
                        {!privacy && group.goal && (
                          <p className="mt-1 text-[11.5px] leading-relaxed text-[var(--ink-secondary)]">
                            {group.goal}
                          </p>
                        )}
                        {group.tasks.length > 0 && (
                          <ul className="mt-2.5 space-y-1.5 border-t border-dashed border-[var(--border)] pt-2">
                            {group.tasks.map(workerKey => {
                              const bare = bareHandle(workerKey);
                              const desc = plan.tasks?.[workerKey] ?? plan.tasks?.[bare] ?? '';
                              const linkedMember = memberByName.get(bare.toLowerCase());
                              return (
                                <li key={workerKey} className="flex items-start gap-2 text-[11px]">
                                  {linkedMember?.conversation_id ? (
                                    <button
                                      type="button"
                                      onClick={() => onOpenConversation(linkedMember.conversation_id!)}
                                      className="shrink-0 cursor-pointer rounded-[4px] border border-[var(--border-strong)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono text-[10.5px] font-semibold text-[var(--ink)] transition-colors hover:bg-[var(--surface-hover)]"
                                    >
                                      {privacy ? L(ko, '@worker', '@워커') : handleOf(bare)}
                                    </button>
                                  ) : (
                                    <span className="shrink-0 rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono text-[10.5px] font-semibold text-[var(--ink-secondary)]">
                                      {privacy ? L(ko, '@worker', '@워커') : handleOf(bare)}
                                    </span>
                                  )}
                                  {!privacy && desc && (
                                    <span className="min-w-0 flex-1 leading-snug text-[var(--ink-secondary)]">{desc}</span>
                                  )}
                                </li>
                              );
                            })}
                          </ul>
                        )}
                      </div>
                    ))}
                  </div>
                </section>
              )}

              <section className="space-y-2.5">
                <div className="flex items-center justify-between">
                  <h4 className="te-label">{L(ko, 'Roster', '팀원 상태')} · {members.length}</h4>
                </div>
                {members.length === 0 ? (
                  <p className="rounded-[8px] border border-dashed border-[var(--border)] bg-[var(--surface)] px-4 py-6 text-center text-xs text-[var(--ink-muted)]">
                    {L(ko, 'No swarm members registered yet.', '아직 등록된 스웜 팀원이 없습니다.')}
                  </p>
                ) : (
                  <div className="grid gap-2.5 sm:grid-cols-2">
                    {members.map((member, idx) => {
                      const st = memberStateInfo(member, ko);
                      const bare = bareHandle(member.name);
                      const taskText = member.task || plan?.tasks?.[member.name] || plan?.tasks?.[bare] || '';
                      const wsMode = member.workspace_mode?.trim().toLowerCase();
                      const showWsBadge = wsMode === 'share' || wsMode === 'branch';
                      const isCoordinator = member.role.trim().toLowerCase() === 'coordinator';
                      return (
                        <div
                          key={member.name || idx}
                          className="flex flex-col justify-between gap-2.5 rounded-[8px] border border-[var(--border)] bg-[var(--surface)] p-3.5 shadow-[var(--card-shadow)]"
                        >
                          <div className="space-y-2">
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                                <span className="truncate font-mono text-[12.5px] font-bold text-[var(--ink)]">
                                  {privacy ? `@agent-${idx + 1}` : handleOf(bare)}
                                </span>
                                <span
                                  data-tone={isCoordinator ? 'info' : 'muted'}
                                  className="te-chip rounded-[4px] border px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                                >
                                  {roleLabel(member.role, ko)}
                                </span>
                              </div>
                              <span
                                data-tone={st.tone}
                                className="te-chip inline-flex shrink-0 items-center gap-1.5 rounded-[4px] border px-1.5 py-0.5 font-mono-num text-[10px] font-semibold"
                              >
                                {st.working && <StatusDot status="working" decorative />}
                                {st.label}
                              </span>
                            </div>

                            <div className="flex flex-wrap items-center gap-1.5 text-[10.5px]">
                              {member.model && (
                                <span className="rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--ink-secondary)]">
                                  {member.model}
                                </span>
                              )}
                              {showWsBadge && (
                                <span className="inline-flex items-center gap-1 rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--ink-secondary)]">
                                  <GitBranch size={10} aria-hidden="true" className="text-[var(--ok-ink)]" />
                                  {wsMode}
                                </span>
                              )}
                              <span className="rounded-[4px] border border-[var(--border)] bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono-num text-[10px] text-[var(--ink-muted)]">
                                read #{member.last_read_seq} / #{head}
                              </span>
                            </div>

                            {!privacy && taskText && (
                              <p className="line-clamp-3 text-[11.5px] leading-relaxed text-[var(--ink-secondary)]">
                                {taskText}
                              </p>
                            )}
                          </div>

                          {member.conversation_id && (
                            <div className="flex items-center justify-end border-t border-dashed border-[var(--border)] pt-2">
                              <button
                                type="button"
                                onClick={() => onOpenConversation(member.conversation_id!)}
                                className="te-key inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11px] font-semibold"
                              >
                                <span>{L(ko, 'View Chat', '대화 열기')}</span>
                                <ArrowUpRight size={12} aria-hidden="true" />
                              </button>
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </section>

              {!privacy && screenshots.length > 0 && (
                <section className="space-y-2.5">
                  <div className="flex items-center justify-between">
                    <h4 className="te-label inline-flex items-center gap-1.5">
                      <ImageIcon size={12} aria-hidden="true" />
                      <span>{L(ko, 'Screenshot Timeline', '스크린샷 타임라인')} · {screenshots.length}</span>
                    </h4>
                  </div>
                  <div className="grid gap-3 sm:grid-cols-2 md:grid-cols-3">
                    {screenshots.map((shot, idx) => {
                      const broken = !!failedImages[shot.url];
                      return (
                        <figure
                          key={`${shot.seq}:${shot.url}`}
                          className="overflow-hidden rounded-[8px] border border-[var(--border)] bg-[var(--surface)] shadow-[var(--card-shadow)]"
                        >
                          {broken ? (
                            <div className="p-3">
                              <BrokenImage name={shot.caption || `#${shot.seq}`} ko={ko} attachment={false} />
                            </div>
                          ) : (
                            <button
                              type="button"
                              onClick={() => setLightboxIndex(idx)}
                              title={L(ko, 'Click to expand', '클릭하여 확대')}
                              className="block w-full cursor-zoom-in bg-[var(--surface-subtle)]"
                            >
                              <img
                                src={shot.url}
                                alt={shot.caption || `${handleOf(shot.agent)} #${shot.seq}`}
                                loading="lazy"
                                onError={() => setFailedImages(p => ({ ...p, [shot.url]: true }))}
                                className="h-36 w-full object-cover"
                              />
                            </button>
                          )}
                          <figcaption className="space-y-1 p-2.5">
                            <div className="flex items-center justify-between gap-1.5 font-mono-num text-[10px] text-[var(--ink-muted)]">
                              <span className="truncate font-semibold text-[var(--ink-secondary)]">
                                {handleOf(shot.agent)} · #{shot.seq}
                              </span>
                              {shot.time && <span>{formatPostTime(shot.time, ko)}</span>}
                            </div>
                            {shot.caption && (
                              <p className="line-clamp-2 text-[11px] leading-snug text-[var(--ink)]">{shot.caption}</p>
                            )}
                          </figcaption>
                        </figure>
                      );
                    })}
                  </div>
                </section>
              )}

              <section className="space-y-2.5">
                <div className="flex items-center justify-between gap-2">
                  <h4 className="te-label">{L(ko, 'Latest Board Updates', '최근 보드 메시지')} · {board.length}</h4>
                  {board.length > 0 && (
                    <button
                      type="button"
                      onClick={() => setTab('board')}
                      className="cursor-pointer text-[11.5px] font-semibold text-[var(--ink-secondary)] transition-colors hover:text-[var(--ink)] hover:underline"
                    >
                      {L(ko, 'View full board ->', '전체 보드 보기 ->')}
                    </button>
                  )}
                </div>
                {latestPreviewPosts.length === 0 ? (
                  <p className="rounded-[8px] border border-dashed border-[var(--border)] bg-[var(--surface)] px-4 py-6 text-center text-xs text-[var(--ink-muted)]">
                    {L(ko, 'No messages posted to the swarm board yet.', '아직 보드에 게시된 메시지가 없습니다.')}
                  </p>
                ) : (
                  <div className="space-y-2.5">
                    {latestPreviewPosts.map(renderPostCard)}
                  </div>
                )}
              </section>
            </div>
          ) : (
            <div className="space-y-3.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex flex-wrap items-center gap-1" role="group" aria-label={L(ko, 'Filter by agent', '에이전트 필터')}>
                  <button
                    type="button"
                    aria-pressed={agentFilter === 'all'}
                    onClick={() => setAgentFilter('all')}
                    className={`cursor-pointer rounded-[5px] border px-2 py-0.5 text-[11px] font-semibold transition-colors ${
                      agentFilter === 'all'
                        ? 'border-transparent bg-[var(--btn-primary-bg)] text-[var(--btn-primary-ink)]'
                        : 'border-[var(--border)] bg-[var(--surface)] text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]'
                    }`}
                  >
                    {L(ko, 'All', '전체')}
                  </button>
                  {!privacy && agentNames.map(agent => {
                    const active = agentFilter.toLowerCase() === agent.toLowerCase();
                    return (
                      <button
                        key={agent}
                        type="button"
                        aria-pressed={active}
                        onClick={() => setAgentFilter(active ? 'all' : agent)}
                        className={`cursor-pointer rounded-[5px] border px-2 py-0.5 font-mono text-[11px] font-medium transition-colors ${
                          active
                            ? 'border-transparent bg-[var(--btn-primary-bg)] text-[var(--btn-primary-ink)]'
                            : 'border-[var(--border)] bg-[var(--surface)] text-[var(--ink-secondary)] hover:bg-[var(--surface-hover)]'
                        }`}
                      >
                        {handleOf(agent)}
                      </button>
                    );
                  })}
                </div>

                <button
                  type="button"
                  onClick={() => setNewestFirst(v => !v)}
                  className="te-key inline-flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2.5 text-[11px] font-semibold"
                >
                  {newestFirst ? <ArrowDown size={12} aria-hidden="true" /> : <ArrowUp size={12} aria-hidden="true" />}
                  <span>{newestFirst ? L(ko, 'Newest first', '최신순') : L(ko, 'Oldest first', '오래된순')}</span>
                </button>
              </div>

              {sortedBoard.length === 0 ? (
                <p className="rounded-[8px] border border-dashed border-[var(--border)] bg-[var(--surface)] px-4 py-10 text-center text-xs text-[var(--ink-muted)]">
                  {L(ko, 'No board posts match this filter.', '선택한 필터와 일치하는 보드 메시지가 없습니다.')}
                </p>
              ) : (
                <div className="space-y-2.5">
                  {sortedBoard.map(renderPostCard)}
                </div>
              )}
            </div>
          )}
        </div>
      </ModalShell>

      {lightboxIndex !== null && lightboxItems.length > 0 && (
        <ImageLightbox
          items={lightboxItems}
          initialIndex={lightboxIndex}
          ko={ko}
          onClose={() => setLightboxIndex(null)}
        />
      )}
    </>
  );
}
