import { HttpError } from '../../api';
import type {
  BotRunRecord,
  BotRunsResponse,
  BotsListResponse,
  BotTemplate,
  BotView,
  CreateBotRequest,
  DryRunResponse,
  NeedsYouListResponse,
  RespondNeedsYouRequest,
  RespondNeedsYouResponse,
  RunBotResponse,
  RunNowRequest,
  UpdateBotRequest,
} from './botsTypes';

const TIMEOUT = 30_000;
const RUN_TIMEOUT = 180_000;

const etagCache = new Map<string, { etag: string; data: unknown }>();
const inflightGet = new Map<string, Promise<unknown>>();
let cacheEpoch = 0;

export function invalidateBotsCache() {
  cacheEpoch += 1;
  etagCache.clear();
  inflightGet.clear();
}

async function botRequest<T>(
  path: string,
  init?: RequestInit,
  timeoutMs = TIMEOUT,
  acceptedStatuses?: readonly number[],
): Promise<T> {
  const isGet = !init?.method || init.method === 'GET';
  if (isGet && !init?.signal) {
    const active = inflightGet.get(path);
    if (active) return active as Promise<T>;
  }
  const reqEpoch = cacheEpoch;

  const run = (async (): Promise<T> => {
    const ctrl = new AbortController();
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      ctrl.abort();
    }, timeoutMs);
    const outer = init?.signal;
    const fwd = () => ctrl.abort();
    if (outer?.aborted) ctrl.abort();
    else outer?.addEventListener('abort', fwd, { once: true });

    try {
      const cached = isGet ? etagCache.get(path) : undefined;
      const headers: Record<string, string> = {
        ...(init?.body !== undefined ? { 'Content-Type': 'application/json' } : {}),
        ...(cached ? { 'If-None-Match': cached.etag } : {}),
        ...(init?.headers as Record<string, string> | undefined),
      };
      const res = await fetch(path, { ...init, headers, signal: ctrl.signal });
      if (res.status === 304 && cached) return cached.data as T;
      const isAccepted = Boolean(acceptedStatuses?.includes(res.status));
      if (!res.ok && !isAccepted) {
        let msg = `HTTP ${res.status}`;
        try {
          const b = await res.json();
          if (typeof b?.error === 'string' && b.error) msg = b.error;
          else if (typeof b?.message === 'string' && b.message) msg = b.message;
        } catch {
          /* ignore non-json error body */
        }
        throw new HttpError(res.status, msg);
      }
      const text = await res.text();
      const data = text ? (JSON.parse(text) as T) : (undefined as T);
      const etag = res.ok && isGet ? res.headers.get('etag') : null;
      if (etag && reqEpoch === cacheEpoch) {
        if (etagCache.size >= 32) etagCache.delete(etagCache.keys().next().value!);
        etagCache.set(path, { etag, data });
      }
      return data;
    } catch (e) {
      if (timedOut) throw new HttpError(504, 'request_timeout');
      throw e;
    } finally {
      // The next refresh must skip even polls started while the write was in flight.
      if (!isGet) invalidateBotsCache();
      clearTimeout(timer);
      outer?.removeEventListener('abort', fwd);
    }
  })();

  if (isGet && !init?.signal) {
    inflightGet.set(path, run);
    return run.finally(() => {
      if (inflightGet.get(path) === run) inflightGet.delete(path);
    });
  }
  return run;
}

const enc = encodeURIComponent;
const bp = (id: string, sub = '') => `/api/bots/${enc(id)}${sub}`;
const send = (method: 'POST' | 'PATCH' | 'DELETE', body?: unknown): RequestInit =>
  body === undefined ? { method } : { method, body: JSON.stringify(body) };

function unwrapBotView(raw: BotView | { bot: BotView }): BotView {
  return 'bot' in raw && raw.bot && 'spec' in raw.bot ? raw.bot : (raw as BotView);
}

export const botsApi = {
  listBots: (signal?: AbortSignal) =>
    botRequest<BotsListResponse>('/api/bots', signal ? { signal } : undefined),

  getBot: async (id: string) =>
    unwrapBotView(await botRequest<BotView | { bot: BotView }>(bp(id))),

  getTemplates: async (): Promise<BotTemplate[]> => {
    const res = await botRequest<BotTemplate[] | { templates: BotTemplate[] }>('/api/bots/templates');
    return Array.isArray(res) ? res : res.templates ?? [];
  },

  createBot: async (req: CreateBotRequest): Promise<BotView> =>
    unwrapBotView(await botRequest<BotView | { bot: BotView }>('/api/bots', send('POST', req))),

  updateBot: async (id: string, req: UpdateBotRequest): Promise<BotView> =>
    unwrapBotView(await botRequest<BotView | { bot: BotView }>(bp(id), send('PATCH', req))),

  deleteBot: (id: string) =>
    botRequest<{ ok?: boolean } | void>(bp(id), send('DELETE')),

  dryRunDraft: (req: CreateBotRequest, signal?: AbortSignal) =>
    botRequest<DryRunResponse>('/api/bots/dry-run', { ...send('POST', req), ...(signal ? { signal } : {}) }),

  dryRunBot: (id: string, signal?: AbortSignal) =>
    botRequest<DryRunResponse>(bp(id, '/dry-run'), { ...send('POST'), ...(signal ? { signal } : {}) }),

  runBot: async (id: string, req?: RunNowRequest): Promise<RunBotResponse> => {
    const raw = await botRequest<Record<string, unknown>>(
      bp(id, '/run'),
      send('POST', req ?? {}),
      RUN_TIMEOUT,
      [409, 429],
    );
    const codeTag = typeof raw?.code === 'string' ? raw.code : undefined;
    const errStr =
      typeof raw?.error === 'string'
        ? raw.error
        : typeof raw?.message === 'string'
          ? raw.message
          : undefined;
    const inferredConflictStatus =
      !raw?.status && !codeTag && errStr
        ? /concurren/i.test(errStr)
          ? 'concurrency_limited'
          : /already.*(running|progress)/i.test(errStr)
            ? 'already_running'
            : undefined
        : undefined;
    const rawStatus =
      typeof raw?.status === 'string' ? raw.status : (codeTag ?? inferredConflictStatus);
    if (
      rawStatus &&
      rawStatus !== 'started' &&
      rawStatus !== 'denied' &&
      rawStatus !== 'already_running' &&
      rawStatus !== 'concurrency_limited'
    ) {
      const errMsg =
        typeof raw?.error === 'string' && raw.error
          ? raw.error
          : typeof raw?.message === 'string' && raw.message
            ? raw.message
            : 'HTTP 409';
      throw new HttpError(409, errMsg);
    }
    const statusTag = rawStatus as RunBotResponse['status'];
    const ok = typeof raw?.ok === 'boolean' ? raw.ok : statusTag === 'started';
    return {
      ok,
      status: statusTag,
      run_id: typeof raw?.run_id === 'string' ? raw.run_id : null,
      active_run_id: typeof raw?.active_run_id === 'string' ? raw.active_run_id : null,
      record: (raw?.record as RunBotResponse['record']) ?? null,
      gate: (raw?.gate as RunBotResponse['gate']) ?? null,
      message:
        typeof raw?.message === 'string'
          ? raw.message
          : typeof raw?.error === 'string'
            ? raw.error
            : null,
    };
  },

  listRuns: async (id: string, limit = 20): Promise<BotRunRecord[]> => {
    const res = await botRequest<BotRunsResponse | BotRunRecord[]>(
      bp(id, `/runs?limit=${Math.max(1, Math.min(50, limit))}`),
    );
    return Array.isArray(res) ? res : res.runs ?? [];
  },

  listNeedsYou: (status: 'pending' | 'all' = 'pending', signal?: AbortSignal) =>
    botRequest<NeedsYouListResponse>(
      `/api/bots/needs-you?status=${enc(status)}`,
      signal ? { signal } : undefined,
    ),

  respondNeedsYou: (itemId: string, req: RespondNeedsYouRequest) =>
    botRequest<RespondNeedsYouResponse>(
      `/api/bots/needs-you/${enc(itemId)}/respond`,
      send('POST', req),
      RUN_TIMEOUT,
    ),
};
