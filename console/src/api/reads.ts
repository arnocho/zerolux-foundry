// What the two pages beside the flow read from the engine: the rights and identities of a project, and the quality figures.
// Each hook lives in its page: it reads when the page opens, again when the project on screen changes, and again on
// demand. Nothing is read while the page is closed.
import { useCallback, useEffect, useRef, useState } from 'react';
import { api, ApiError, isAbort } from './client';
import { within } from './live';
import type { Identity, Quality, Rights } from './types';

export interface Read<T> {
  /** `idle` when there is nothing to read; `reading` covers a first reading and one asked again. */
  phase: 'idle' | 'reading' | 'ready' | 'failed';
  /** The last reading that went through for what is asked now; kept on screen while it is read again or after a failure. */
  data: T | null;
  /** Why the last reading failed, in words. */
  error: string | null;
  readAt: number | null;
  reload: () => void;
}

interface State<T> {
  key: string | null;
  phase: Read<T>['phase'];
  data: T | null;
  error: string | null;
  readAt: number | null;
}

const UNREADABLE = 'The console could not read what the engine answered.';

/**
 * Reads something by a key: again whenever the key changes or `reload` is called, never two at once.
 * A reading for another key says nothing of this one and is dropped; the same key keeps its last reading on screen.
 */
function useRead<T>(key: string | null, read: (signal: AbortSignal) => Promise<T>, timeoutMs: number): Read<T> {
  const [state, setState] = useState<State<T>>({ key: null, phase: 'idle', data: null, error: null, readAt: null });
  const [turn, setTurn] = useState(0);
  const latest = useRef(read);
  latest.current = read;

  useEffect(() => {
    if (key === null) {
      setState({ key: null, phase: 'idle', data: null, error: null, readAt: null });
      return;
    }
    const abort = new AbortController();
    setState((s) => (s.key === key ? { ...s, phase: 'reading', error: null } : { key, phase: 'reading', data: null, error: null, readAt: null }));
    within(timeoutMs, abort.signal, (signal) => latest.current(signal)).then(
      (data) => {
        if (!abort.signal.aborted) setState({ key, phase: 'ready', data, error: null, readAt: Date.now() });
      },
      (e: unknown) => {
        if (abort.signal.aborted) return;
        setState((s) => ({ ...s, key, phase: 'failed', error: e instanceof ApiError ? e.message : UNREADABLE }));
      },
    );
    return () => abort.abort();
  }, [key, turn, timeoutMs]);

  const reload = useCallback(() => setTurn((t) => t + 1), []);
  // After the key changes, the state still holds the answer to the old one for a moment: it must not be taken for the new one.
  if (state.key !== key) return { phase: key === null ? 'idle' : 'reading', data: null, error: null, readAt: null, reload };
  return { phase: state.phase, data: state.data, error: state.error, readAt: state.readAt, reload };
}

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);

/** The rights of a project and its identities. The identities fail alone: the rights still show, without them. */
export interface RightsRead {
  rights: Rights;
  /** Null when the identities could not be read. */
  identities: Identity[] | null;
  identitiesError: string | null;
}

const RIGHTS_TIMEOUT_MS = 20_000;

/** Reads the rights and the identities of one project; nothing while `codebaseId` is null. */
export function useRights(codebaseId: string | null): Read<RightsRead> {
  return useRead<RightsRead>(
    codebaseId,
    async (signal) => {
      if (codebaseId === null) throw new ApiError(0, UNREADABLE);
      const [rights, identities] = await Promise.all([
        api.rights(codebaseId, signal),
        api.identities(codebaseId, signal).then(
          (read) => (Array.isArray(read?.identities) ? { list: read.identities, error: null } : { list: null, error: UNREADABLE }),
          (e: unknown) => {
            if (isAbort(e)) throw e;
            return { list: null, error: e instanceof ApiError ? e.message : UNREADABLE };
          },
        ),
      ]);
      if (!Array.isArray(rights?.workflows)) throw new ApiError(0, 'The engine answered with something that is no list of rights.');
      return { rights, identities: identities.list, identitiesError: identities.error };
    },
    RIGHTS_TIMEOUT_MS,
  );
}

/** The quality figures can take a while: the program behind them may read the forge, page after page. */
const QUALITY_TIMEOUT_MS = 90_000;

/**
 * Reads the quality figures of one project, or of every project when `codebaseId` is null, from the day `since` on
 * when given. Nothing is read while `enabled` is false: the page waits until it knows which project is on screen.
 */
export function useQuality(enabled: boolean, codebaseId: string | null, since: string | undefined): Read<Quality> {
  return useRead<Quality>(
    enabled ? `${codebaseId ?? ''}|${since ?? ''}` : null,
    async (signal) => {
      const read = await api.quality({ codebaseId: codebaseId ?? undefined, since }, signal);
      if (!isRecord(read) || !isRecord(read.approvals) || !isRecord(read.findings) || !isRecord(read.gate)) {
        throw new ApiError(0, 'The engine answered with something that is no set of quality figures.');
      }
      return read;
    },
    QUALITY_TIMEOUT_MS,
  );
}
