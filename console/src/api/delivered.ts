// The reading of what the checks left: the pictures a ticket's check runs stored, for the panel and the Gallery.
// A completed run never changes, so what was found in one is kept for the page's life, in one memory both share.
// Requests are few: at most three in flight for the whole page, one per run however many ask, and each one stops
// as soon as nobody waits for it any more.
import { useEffect, useMemo, useRef, useState } from 'react';
import { checkRuns, chooseDelivered, readingOrder, readRun, type CheckRun, type Delivered, type RunReading } from '../model/delivered';
import type { Ticket } from '../model/flow';
import { api, isAbort } from './client';
import { within } from './live';

export type DeliveredRead = { state: 'loading' } | { state: 'none' } | { state: 'error' } | { state: 'ready'; delivered: Delivered };

// ---------------------------------------------------------------------------------------------------------------
// The memory of runs already read

/** Enough for a full Gallery (60 tickets, up to 6 runs each) and the panel: each entry holds a few short addresses and a sentence. */
const REMEMBERED_MAX = 600;
/** At most this many runs are read at the same time, whoever asks. */
const IN_FLIGHT_MAX = 3;
/** A run that takes longer than this counts as a failed reading: it would hold one of the three places for ever. */
const CALL_TIMEOUT_MS = 10_000;

/**
 * What was found in each run read so far, by repository and run: its reading, or null when it held no picture.
 * The repository is part of the key because the reading keeps only that repository's pictures.
 */
const remembered = new Map<string, RunReading | null>();

const memoryKey = (repo: string, runId: string): string => `${repo.toLowerCase()}\n${runId}`;

/** What is known of a run: its reading, null for nothing, undefined when it was never read. A plain look, safe while drawing. */
function peek(repo: string, runId: string): RunReading | null | undefined {
  const key = memoryKey(repo, runId);
  return remembered.has(key) ? (remembered.get(key) ?? null) : undefined;
}

/** The same, from a reading under way (never while drawing): the run goes to the back, so the one unused longest goes first. */
function recall(repo: string, runId: string): RunReading | null | undefined {
  const reading = peek(repo, runId);
  if (reading !== undefined) remember(repo, runId, reading);
  return reading;
}

function remember(repo: string, runId: string, reading: RunReading | null): void {
  const key = memoryKey(repo, runId);
  remembered.delete(key);
  remembered.set(key, reading);
  while (remembered.size > REMEMBERED_MAX) {
    const oldest = remembered.keys().next();
    if (oldest.done) break;
    remembered.delete(oldest.value);
  }
}

/** The stages seen on this page to store pictures: their runs are read first. A pack has a handful of stages. */
const picturing = new Set<string>();
const PICTURING_MAX = 20;

function learn(stage: string): void {
  if (picturing.has(stage)) return;
  picturing.add(stage);
  const oldest = picturing.values().next();
  if (picturing.size > PICTURING_MAX && !oldest.done) picturing.delete(oldest.value);
}

// ---------------------------------------------------------------------------------------------------------------
// The requests

interface Job {
  /** Repository and run: a run read for one repository keeps that repository's pictures only. */
  key: string;
  runId: string;
  repo: string;
  askers: number;
  started: boolean;
  controller: AbortController;
  promise: Promise<RunReading>;
  resolve: (reading: RunReading) => void;
  reject: (reason: unknown) => void;
}

const jobs = new Map<string, Job>();
const waiting: Job[] = [];
let active = 0;

function pump(): void {
  while (active < IN_FLIGHT_MAX) {
    const job = waiting.shift();
    if (!job) return;
    job.started = true;
    active++;
    within(CALL_TIMEOUT_MS, job.controller.signal, (signal) => api.run(job.runId, signal))
      .then((detail) => {
        const events: unknown = (detail as { events?: unknown } | null)?.events;
        // An answer with no list of events is not one the engine gives for a run: it is not taken as "no picture".
        if (!Array.isArray(events)) throw new Error('No events in the answer.');
        // Only what was extracted is kept, never the answer itself: one is 100 KB or more.
        const reading = readRun(events, job.repo);
        remember(job.repo, job.runId, reading.pictures.length > 0 ? reading : null);
        job.resolve(reading);
      })
      .catch((e: unknown) => job.reject(e))
      .finally(() => {
        active--;
        if (jobs.get(job.key) === job) jobs.delete(job.key);
        pump();
      });
  }
}

/**
 * Asks for a run's reading. Several askers of the same run share one request; `release` says this asker no longer
 * waits, and the request is dropped, or stopped if it was sent, once nobody waits for it. `urgent` puts it in front:
 * the open ticket goes before the Gallery's cards.
 */
function ask(runId: string, repo: string, urgent: boolean): { promise: Promise<RunReading>; release: () => void } {
  const key = memoryKey(repo, runId);
  let job = jobs.get(key);
  if (!job) {
    let resolve: (reading: RunReading) => void = () => {};
    let reject: (reason: unknown) => void = () => {};
    const promise = new Promise<RunReading>((ok, fail) => {
      resolve = ok;
      reject = fail;
    });
    // A request dropped with nobody left to tell must not show up as an unhandled failure.
    promise.catch(() => {});
    job = { key, runId, repo, askers: 0, started: false, controller: new AbortController(), promise, resolve, reject };
    jobs.set(key, job);
    if (urgent) waiting.unshift(job);
    else waiting.push(job);
  } else if (urgent && !job.started) {
    const i = waiting.indexOf(job);
    if (i > 0) {
      waiting.splice(i, 1);
      waiting.unshift(job);
    }
  }
  const mine = job;
  mine.askers++;
  pump();
  let released = false;
  return {
    promise: mine.promise,
    release: () => {
      if (released) return;
      released = true;
      mine.askers--;
      if (mine.askers > 0) return;
      if (jobs.get(key) === mine) jobs.delete(key);
      if (mine.started) {
        mine.controller.abort();
      } else {
        const i = waiting.indexOf(mine);
        if (i !== -1) waiting.splice(i, 1);
        mine.reject(new DOMException('Nobody waits for this run any more.', 'AbortError'));
      }
    },
  };
}

// ---------------------------------------------------------------------------------------------------------------
// A ticket

/** What the memory alone says of a ticket's runs, or undefined when a run still has to be read. */
function known(runs: readonly CheckRun[], repo: string): DeliveredRead | undefined {
  const readings: { run: CheckRun; reading: RunReading | null }[] = [];
  for (const run of readingOrder(runs, picturing)) {
    const reading = peek(repo, run.id);
    if (reading === undefined) return undefined;
    readings.push({ run, reading });
    if (reading && reading.pictures.length > 0) break;
  }
  const delivered = chooseDelivered(readings, runs);
  return delivered ? { state: 'ready', delivered } : { state: 'none' };
}

/**
 * Reads a ticket's check runs one after the other, in the model's reading order, and stops at the first that stored
 * pictures. `done` is called once with what was found, unless the returned function was called first: it stops the reading.
 */
function follow(runs: readonly CheckRun[], repo: string, urgent: boolean, done: (read: DeliveredRead) => void): () => void {
  let stopped = false;
  let release: (() => void) | null = null;
  void (async () => {
    const readings: { run: CheckRun; reading: RunReading | null }[] = [];
    for (const run of readingOrder(runs, picturing)) {
      let reading = recall(repo, run.id);
      if (reading === undefined) {
        const asked = ask(run.id, repo, urgent);
        release = asked.release;
        try {
          reading = await asked.promise;
        } catch (e) {
          release = null;
          // A failed reading is not remembered: the next asker tries again.
          if (!stopped && !isAbort(e)) done({ state: 'error' });
          return;
        }
        release = null;
      }
      if (reading && reading.pictures.length > 0) learn(run.stage);
      if (stopped) return;
      readings.push({ run, reading });
      if (reading && reading.pictures.length > 0) break;
    }
    if (stopped) return;
    const delivered = chooseDelivered(readings, runs);
    done(delivered ? { state: 'ready', delivered } : { state: 'none' });
  })();
  return () => {
    stopped = true;
    release?.();
  };
}

/** What identifies one reading: the runs to read, with their stages, and the repository their pictures must come from. */
const keyOf = (runs: readonly CheckRun[], repo: string): string => `${repo} ${runs.map((r) => `${r.id}@${r.stage}`).join(' ')}`;

/** Back from a key: the runs it names. Ids and stage names hold no space and no `@` that matters here. */
const runsOfKey = (key: string): CheckRun[] =>
  key
    .split(' ')
    .slice(1)
    .map((part) => {
      const at = part.lastIndexOf('@');
      return { id: part.slice(0, at), stage: part.slice(at + 1) };
    });

/** What the checks left for a ticket. Null when there is nothing to look for (no ticket, no repository, no completed check run). */
export function useDelivered(ticket: Ticket | null, repo: string | null): DeliveredRead | null {
  // The ticket comes anew with every reading of the factory, every 5 seconds: only its check runs matter here.
  const candidates = ticket ? checkRuns(ticket) : [];
  const key = repo && candidates.length > 0 ? keyOf(candidates, repo) : null;
  const runs = useMemo(() => (key ? runsOfKey(key) : []), [key]);
  const [found, setFound] = useState<{ key: string; read: DeliveredRead } | null>(null);

  useEffect(() => {
    if (!key || !repo) return;
    return follow(runs, repo, true, (read) => setFound({ key, read }));
  }, [key, repo, runs]);

  if (!key) return null;
  if (found?.key === key) return found.read;
  return (repo ? known(runs, repo) : undefined) ?? { state: 'loading' };
}

// ---------------------------------------------------------------------------------------------------------------
// The Gallery

/** The Gallery shows at most this many cards: past that, it says how many more there are. */
export const GALLERY_MAX = 60;

/**
 * What the checks left for each of these tickets, by uid, read only while `open` holds. A ticket with nothing to look
 * for (no repository, no completed check run) is null. Tickets that leave the list stop their reading.
 */
export function useDeliveredMany(tickets: readonly Ticket[], repos: ReadonlyMap<string, string>, open: boolean): ReadonlyMap<string, DeliveredRead | null> {
  const wanted = useMemo(() => {
    const list: { uid: string; key: string | null; runs: CheckRun[]; repo: string | null }[] = [];
    for (const t of tickets) {
      const repo = repos.get(t.codebaseId) ?? null;
      const runs = checkRuns(t);
      list.push({ uid: t.uid, key: repo && runs.length > 0 ? keyOf(runs, repo) : null, runs, repo });
    }
    return list;
  }, [tickets, repos]);
  // The tickets come anew with every reading: the readings follow only what they are made of.
  const signature = open ? wanted.map((w) => w.key ?? '').join('\n') : '';
  const latest = useRef(wanted);
  latest.current = wanted;

  const [found, setFound] = useState<ReadonlyMap<string, DeliveredRead>>(new Map());
  const following = useRef(new Map<string, () => void>());

  useEffect(() => {
    const keep = new Set(signature ? signature.split('\n').filter(Boolean) : []);
    const current = following.current;
    const dropped: string[] = [];
    for (const [key, stop] of current) {
      if (keep.has(key)) continue;
      stop();
      current.delete(key);
      dropped.push(key);
    }
    // A reading that failed or was stopped is asked again on the next opening, not shown from before.
    if (dropped.length > 0) {
      setFound((map) => {
        const next = new Map(map);
        for (const key of dropped) next.delete(key);
        return next;
      });
    }
    for (const w of latest.current) {
      const key = w.key;
      if (!key || !w.repo || !keep.has(key) || current.has(key)) continue;
      current.set(key, follow(w.runs, w.repo, false, (read) => setFound((map) => new Map(map).set(key, read))));
    }
  }, [signature]);

  // Leaving the page, or the Gallery unmounted: everything it still waited for stops.
  useEffect(() => {
    const current = following.current;
    return () => {
      for (const stop of current.values()) stop();
      current.clear();
    };
  }, []);

  return useMemo(() => {
    const out = new Map<string, DeliveredRead | null>();
    if (!open) return out;
    for (const w of wanted) out.set(w.uid, w.key ? (found.get(w.key) ?? (w.repo ? known(w.runs, w.repo) : undefined) ?? { state: 'loading' }) : null);
    return out;
  }, [open, wanted, found]);
}
