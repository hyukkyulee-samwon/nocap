import type { ProviderKind } from './types';

export function formatCountdown(iso: string | null | undefined): string {
  if (!iso) return '—';
  const diffMs = new Date(iso).getTime() - Date.now();
  if (Number.isNaN(diffMs)) return '—';
  if (diffMs <= 0) return '곧 리셋';
  const totalMins = Math.floor(diffMs / 60000);
  const days = Math.floor(totalMins / 1440);
  const hours = Math.floor((totalMins % 1440) / 60);
  const mins = totalMins % 60;
  if (days > 0) return `${days}일 ${hours}시간`;
  if (hours > 0) return `${hours}시간 ${mins}분`;
  return `${mins}분`;
}

export function formatShortDate(iso: string | null | undefined): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString('ko-KR', {
    month: 'numeric',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  });
}

export function formatRelativeTime(iso: string | null | undefined): string {
  if (!iso) return '미동기화';
  const diffSec = Math.floor((Date.now() - new Date(iso).getTime()) / 1000);
  if (Number.isNaN(diffSec) || diffSec < 0) return '방금';
  if (diffSec < 60) return '방금 전';
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}분 전`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}시간 전`;
  return `${Math.floor(hrs / 24)}일 전`;
}

export function maskIdentity(text: string | null | undefined, privacy: boolean): string {
  if (!text) return '';
  if (!privacy) return text;
  if (text.includes('@')) {
    // Deterministic 100% anonymous placeholder — zero characters of real email or domain
    let hash = 0;
    for (let i = 0; i < text.length; i++) {
      hash = (hash * 31 + text.charCodeAt(i)) >>> 0;
    }
    const aliases = [
      'work@example.com',
      'personal@example.com',
      'studio@example.com',
      'dev@example.com',
      'main@example.com',
    ];
    return aliases[hash % aliases.length];
  }
  return text;
}

export function formatTokens(tokens: number | null | undefined): string {
  if (tokens === null || tokens === undefined) return '—';
  if (tokens >= 1_000_000_000) return `${(tokens / 1_000_000_000).toFixed(1)}B`;
  if (tokens >= 1_000_000) return `${Math.round(tokens / 1_000_000)}M`;
  if (tokens >= 1_000) return `${Math.round(tokens / 1_000)}K`;
  return `${tokens}`;
}

export function formatMoney(amount: number, currency: string | null | undefined): string {
  if (currency === 'KRW' || currency === '₩') {
    return `₩${Math.round(amount).toLocaleString('ko-KR')}`;
  }
  return `$${amount.toLocaleString('en-US', { maximumFractionDigits: 2 })}`;
}

export function providerMeta(provider: ProviderKind) {
  switch (provider) {
    case 'antigravity':
      return {
        dotColor: '#2563eb',
        name: 'Antigravity',
        short: 'AGY',
      };
    case 'codex':
      return {
        dotColor: '#10b981',
        name: 'Codex',
        short: 'CDX',
      };
    case 'claude':
      return {
        dotColor: '#d97706',
        name: 'Claude',
        short: 'CLD',
      };
  }
}

export function quotaFillColor(remaining: number | null): string {
  if (remaining === null) return '#a1a1aa';
  if (remaining <= 10) return '#dc2626';
  if (remaining <= 30) return '#d97706';
  return '#16a34a';
}
