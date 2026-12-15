import type {
  AddCodebaseBody,
  AddedCodebase,
  AnswerBody,
  AnswerResult,
  ApiItem,
  AttentionAnswer,
  Codebase,
  EndBody,
  ForgeSubjects,
  HoldBody,
  HoldLifted,
  Holds,
  HoldSet,
  Identities,
  ItemsWindow,
  PackGraph,
  ProviderEventsRead,
  Quality,
  Rights,
  RunActionResult,
  RunDetail,
} from './types';

export class ApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
    this.name = 'ApiError';
  }
}

const isAbort = (e: unknown): boolean => e instanceof DOMException && e.name === 'AbortError';
export { isAbort };

function messageOf(data: unknown): string | null {
  if (data && typeof data === 'object') {
    const d = data as Record<string, unknown>;
    for (const k of ['error', 'message']) {
      const v = d[k];
      if (typeof v === 'string' && v) return v;
    }
  }
  return null;
}

interface CallInit {
  method?: 'GET' | 'POST' | 'DELETE';
  body?: unknown;
  signal?: AbortSignal;
}

async function call<T>(path: string, init: CallInit = {}): Promise<T> {
  let res: Response;
  try {
    res = await fetch(path, {
      method: init.method ?? 'GET',
      headers:
        init.body === undefined
          ? { accept: 'application/json' }
          : { accept: 'application/json', 'content-type': 'application/json' },
      body: init.body === undefined ? undefined : JSON.stringify(init.body),
      // What the engine answers is read each time: a browser's copy would show the factory as it was.
      cache: 'no-store',
      signal: init.signal,
    });
  } catch (e) {
    if (isAbort(e)) throw e;
    throw new ApiError(0, 'The engine does not answer.');
  }
  const text = await res.text();
  let data: unknown = null;
  let readable = true;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      readable = false;
    }
  }
  if (!res.ok) {
    const said = messageOf(data);
    // A gateway error with nothing readable in it comes from whatever stands in front of the engine: the engine itself is not there.
    if (!said && res.status >= 500) throw new ApiError(res.status, 'The engine does not answer.');
    throw new ApiError(res.status, said ?? `The engine refused the request (${res.status}).`);
  }
  // The engine serves its web page for a path it does not know: a page here means the API moved.
  if (!readable) throw new ApiError(res.status, 'The engine answered with something that is not JSON.');
  return data as T;
}

/** An id that goes into a path: never `.` or `..`, which a browser folds away, nor anything outside what the engine's ids hold. */
export function segment(id: string): string {
  if (id === '.' || id === '..' || !/^[\w.:@-]+$/.test(id)) throw new ApiError(0, 'The console will not send this id: it is not one the engine would give.');
  return encodeURIComponent(id);
}

function query(params: Record<string, string | string[] | undefined>): string {
  const s = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined) continue;
    for (const x of Array.isArray(v) ? v : [v]) s.append(k, x);
  }
  const out = s.toString();
  return out ? `?${out}` : '';
}

const MAX_PAGES = 6;

export interface ItemsRead {
  items: ApiItem[];
  /** True when the engine had more pages than the console reads: some tickets are not shown. */
  more: boolean;
}

/** The items of a project with a run in the engine's default window (the last 30 days), page after page. */
async function allItems(codebaseId: string, signal?: AbortSignal): Promise<ItemsRead> {
  const items: ApiItem[] = [];
  let after: string | undefined;
  for (let page = 0; page < MAX_PAGES; page++) {
    const res = await call<ItemsWindow>(`/api/items/window${query({ project: codebaseId, after })}`, { signal });
    items.push(...res.items);
    if (!res.next) return { items, more: false };
    after = res.next;
  }
  return { items, more: true };
}

const runAction = (runId: string, action: 'resume' | 'cancel') =>
  call<RunActionResult>(`/api/workflows/runs/${segment(runId)}/${action}`, { method: 'POST' });

export const api = {
  health: (signal?: AbortSignal) => call<unknown>('/api/health', { signal }),
  codebases: (signal?: AbortSignal) => call<Codebase[]>('/api/codebases', { signal }),
  /** Registers a repository as a project: the engine clones it. */
  addCodebase: (body: AddCodebaseBody, signal?: AbortSignal) => call<AddedCodebase>('/api/codebases', { method: 'POST', body, signal }),
  graph: (pack: string, codebaseId: string, signal?: AbortSignal) =>
    call<PackGraph>(`/api/packs/${segment(pack)}/graph${query({ codebaseId })}`, { signal }),
  items: allItems,
  subjects: (codebaseId: string, issues: number[], signal?: AbortSignal) =>
    call<ForgeSubjects>(`/api/forge/subjects${query({ codebaseId, issue: issues.map(String) })}`, { signal }),
  attention: (signal?: AbortSignal) => call<AttentionAnswer>('/api/runs/attention', { signal }),
  answer: (body: AnswerBody) => call<AnswerResult>('/api/attention/answer', { method: 'POST', body }),
  resume: (runId: string) => runAction(runId, 'resume'),
  cancel: (runId: string) => runAction(runId, 'cancel'),
  /** A run and its events, as the engine recorded them. */
  run: (runId: string, signal?: AbortSignal) => call<RunDetail>(`/api/workflows/runs/${segment(runId)}`, { signal }),
  /**
   * What the agents of one step of a run streamed. With `after`, only what came after that point of that attempt:
   * the engine takes the cursor for one step only, so `step` is always sent.
   */
  providerEvents: (runId: string, step: string, after?: { attemptId: string; afterSeq: number }, signal?: AbortSignal) =>
    call<ProviderEventsRead>(
      `/api/workflows/runs/${segment(runId)}/provider-events${query({ step, attemptId: after?.attemptId, afterSeq: after === undefined ? undefined : String(after.afterSeq) })}`,
      { signal },
    ),
  end: (body: EndBody) => call<unknown>('/api/items/ends', { method: 'POST', body }),

  // What the engine adds to the operations above (api/foundry.openapi.json).
  /** The holds in force and the starts that wait behind them. */
  holds: (signal?: AbortSignal) => call<Holds>('/api/holds', { signal }),
  /** Sets a hold: new starts it covers wait until it is lifted. Running runs finish. */
  setHold: (body: HoldBody) => call<HoldSet>('/api/holds', { method: 'POST', body }),
  /** Lifts a hold: the starts no other hold covers leave. */
  liftHold: (id: string) => call<HoldLifted>(`/api/holds/${segment(id)}`, { method: 'DELETE' }),
  /** What each step of a project's workflows may do. */
  rights: (codebaseId: string, signal?: AbortSignal) => call<Rights>(`/api/rights${query({ codebaseId })}`, { signal }),
  /** The identities a project declares: names and facts, never a value. */
  identities: (codebaseId: string, signal?: AbortSignal) => call<Identities>(`/api/identities${query({ codebaseId })}`, { signal }),
  /** The quality figures of one project, or of every project when none is named, from a day on when one is given. */
  quality: (params: { codebaseId?: string; since?: string }, signal?: AbortSignal) =>
    call<Quality>(`/api/quality${query({ codebaseId: params.codebaseId, since: params.since })}`, { signal }),
};
