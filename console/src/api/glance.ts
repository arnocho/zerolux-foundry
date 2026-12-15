// The live glance: what the agents of running tickets are doing right now, read from the engine while someone looks.
// A factory with real work stands behind the real API, so this reading costs nothing when nothing runs or when the page
// is hidden: it stops at once and drops what is in flight. The run's detail is heavy and only says the steps and the
// tokens, so it is read every 8 seconds at most; the agent's words come from the provider events, small with a cursor.
import { useEffect, useRef, useState } from 'react';
import { cursorOf, glanceOf, hear, NOTHING_HEARD, sameGlance, shownStep, type Glance, type Heard } from '../model/glance';
import { stepsOf, type Step } from '../model/runs';
import { api, ApiError, isAbort } from './client';
import { within } from './live';

export interface RunningRef {
  uid: string;
  runId: string;
}

const NONE: ReadonlyMap<string, Glance> = new Map();

/** How many runs a round reads at most: the first of the list every round, and others in turn. */
const PER_ROUND = 6;
/** The pause between the end of a round and the start of the next: rounds never overlap. */
const ROUND_GAP_MS = 4000;
/** How many runs a round reads at the same time. */
const AT_ONCE = 2;
/** The run's detail, which says the steps and their tokens, is read again only after this long. */
const DETAIL_EVERY_MS = 8000;
/** A call that lasts longer than this is given up: the run keeps its last glance and the rounds go on. */
const CALL_TIMEOUT_MS = 10_000;
/**
 * A glance read again with nothing visible changed keeps its object, its `readAt` included, so the flow is not drawn
 * again every round. It is replaced once its `readAt` is this old: the block, which says "Read 40 s ago" past 20 s,
 * then never sees a `readAt` more than about 15 s behind the last reading that went through.
 */
const READ_AT_SLACK_MS = 10_000;

/** What is remembered of one watched run between rounds: its steps and what was heard, never the events. */
interface Memory {
  runId: string;
  /** The steps as the run's detail said them, and when that was read; null until it was read once. */
  steps: Step[] | null;
  detailAt: number | null;
  /** The step heard, by id and by the order of its start: another step, or the same one started again, starts afresh. */
  step: { id: string; startOrder: number } | null;
  heard: Heard;
  /** False until the step was read once, or after the engine refused the cursor: that reading takes the whole step. */
  read: boolean;
  glance: Glance | null;
}

const blank = (runId: string): Memory => ({ runId, steps: null, detailAt: null, step: null, heard: NOTHING_HEARD, read: false, glance: null });

/** The new glance, or the one in hand when it shows the same thing and was read recently enough. */
function settle(previous: Glance | null, next: Glance): Glance {
  return previous && sameGlance(previous, next) && next.readAt - previous.readAt < READ_AT_SLACK_MS ? previous : next;
}

/** Reads what one run's agent did since the last turn, and the run's steps when they are due. Throws when a call fails. */
async function watchRun(memory: Memory, signal: AbortSignal): Promise<void> {
  const runId = memory.runId;
  let asked = false;
  if (memory.steps === null || memory.detailAt === null || Date.now() - memory.detailAt >= DETAIL_EVERY_MS) {
    const detail = await within(CALL_TIMEOUT_MS, signal, (s) => api.run(runId, s));
    memory.steps = stepsOf(detail.events);
    memory.detailAt = Date.now();
    asked = true;
  }
  const steps = memory.steps;
  const { step } = shownStep(steps);
  const moved = !step || step.id !== memory.step?.id || step.startOrder !== memory.step.startOrder;
  if (moved) {
    memory.step = step ? { id: step.id, startOrder: step.startOrder } : null;
    memory.heard = NOTHING_HEARD;
    memory.read = false;
  }

  if (step?.kind === 'agent') {
    // The first reading of a step takes it whole; later ones take only what came after the last event heard, across
    // the attempts that follow. Without an attempt id there is no cursor: the step is read whole, and folded from nothing.
    const cursor = memory.read ? cursorOf(memory.heard) : null;
    let answer;
    try {
      answer = await within(CALL_TIMEOUT_MS, signal, (s) => api.providerEvents(runId, step.id, cursor ?? undefined, s));
    } catch (e) {
      // The engine refuses a cursor it no longer knows: the next reading takes the step whole.
      if (cursor !== null && e instanceof ApiError && e.status === 400) memory.read = false;
      // The detail said a new step: the glance shows it even though its words could not be read, rather than the old
      // step's words under the old step's name.
      if (moved && !isAbort(e)) memory.glance = glanceOf(runId, steps, NOTHING_HEARD, Date.now());
      throw e;
    }
    memory.heard = cursor !== null ? hear(memory.heard, answer.events) : hear(NOTHING_HEARD, answer.events);
    memory.read = true;
    asked = true;
  }
  // A script step between two readings of the detail asks nothing: its glance is not called read again.
  if (asked) memory.glance = settle(memory.glance, glanceOf(runId, steps, step?.kind === 'agent' ? memory.heard : null, Date.now()));
}

/** True while the page is visible: a hidden tab reads nothing. */
function usePageVisible(): boolean {
  const [visible, setVisible] = useState(() => document.visibilityState === 'visible');
  useEffect(() => {
    const onChange = () => setVisible(document.visibilityState === 'visible');
    document.addEventListener('visibilitychange', onChange);
    return () => document.removeEventListener('visibilitychange', onChange);
  }, []);
  return visible;
}

/** The runs watched as `[uid, runId]` pairs: the first as it comes, the others in an order of their own. */
function keyOf(running: readonly RunningRef[]): string {
  const pairs = running.map((r) => [r.uid, r.runId]);
  return JSON.stringify([...pairs.slice(0, 1), ...pairs.slice(1).sort()]);
}

/**
 * The glance of each running ticket, by ticket uid. The list comes in priority order: its first ticket (the open one
 * when it runs) is read every round; when more than six run, the others take turns, five per round, and each keeps its
 * last glance between its turns.
 */
export function useGlances(running: readonly RunningRef[]): ReadonlyMap<string, Glance> {
  const [glances, setGlances] = useState<ReadonlyMap<string, Glance>>(NONE);
  // Kept across renders without drawing anything: what each watched ticket's run told so far.
  const [memories] = useState(() => new Map<string, Memory>());
  // Whose turn it is among the runs past the first: kept across renders, so a list that changes does not restart the
  // turns and leave the same runs unread.
  const turn = useRef(0);
  const visible = usePageVisible();
  const key = keyOf(running);
  const active = visible && key !== '[]';

  useEffect(() => {
    const refs = (JSON.parse(key) as [string, string][]).map(([uid, runId]) => ({ uid, runId }));
    // A ticket that leaves the list loses its glance and its memory; one that comes back starts from nothing.
    const watched = new Map(refs.map((r) => [r.uid, r.runId]));
    for (const [uid, memory] of memories) if (watched.get(uid) !== memory.runId) memories.delete(uid);
    setGlances((previous) => {
      if ([...previous.keys()].every((uid) => memories.has(uid))) return previous;
      const kept = new Map<string, Glance>();
      for (const [uid, glance] of previous) if (memories.has(uid)) kept.set(uid, glance);
      return kept.size === 0 ? NONE : kept;
    });
    if (!active) return;

    const abort = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const [first, ...rest] = refs;

    /** This round's runs: all of them when they fit, else the first and the next five in turn. */
    function roundRefs(): RunningRef[] {
      if (!first) return [];
      if (refs.length <= PER_ROUND) return refs;
      const start = turn.current % rest.length;
      const others = Array.from({ length: PER_ROUND - 1 }, (_, i) => rest[(start + i) % rest.length]).filter((r): r is RunningRef => r !== undefined);
      turn.current = (start + PER_ROUND - 1) % rest.length;
      return [first, ...others];
    }

    async function round(): Promise<void> {
      const now = roundRefs();
      let next = 0;
      const worker = async (): Promise<void> => {
        for (let ref = now[next++]; ref; ref = now[next++]) {
          let memory = memories.get(ref.uid);
          if (!memory || memory.runId !== ref.runId) {
            memory = blank(ref.runId);
            memories.set(ref.uid, memory);
          }
          try {
            await watchRun(memory, abort.signal);
          } catch (e) {
            if (isAbort(e) || abort.signal.aborted) throw e;
            // A run that could not be read keeps its last glance; its `readAt` grows old and the block says so.
          }
        }
      };
      await Promise.all(Array.from({ length: Math.min(AT_ONCE, now.length) }, worker));
      setGlances((previous) => {
        const next = new Map<string, Glance>();
        for (const { uid } of refs) {
          const glance = memories.get(uid)?.glance;
          if (glance) next.set(uid, glance);
        }
        // The map changes only when a glance did: the flow is not drawn again for nothing.
        const same = next.size === previous.size && [...next].every(([uid, glance]) => previous.get(uid) === glance);
        return same ? previous : next;
      });
    }

    async function loop(): Promise<void> {
      try {
        await round();
      } catch {
        return;
      }
      if (!abort.signal.aborted) timer = setTimeout(() => void loop(), ROUND_GAP_MS);
    }
    void loop();
    return () => {
      abort.abort();
      clearTimeout(timer);
    };
  }, [active, key, memories]);

  return glances;
}
