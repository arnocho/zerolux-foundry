// The shared reading of a run's events: which steps it went through, when, and what each one cost.
// Pure functions, tested: the live glance and the pictures of what was delivered both read runs through here.
import type { RunEvent } from '../api/types';

/** `2026-12-13 20:10:03`, as the engine writes `created_at` (the format of the API, kept): UTC, a space for the T, no zone. */
const ZONELESS = /^(\d{4})-(\d{2})-(\d{2})[ T](\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?$/;
/** A full ISO time with its zone, which `Date.parse` reads as it is. */
const ZONED = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d{1,9})?)?(?:Z|[+-]\d{2}:?\d{2})$/;

/** A moment the engine wrote, in milliseconds, or null when it is not one. */
export function engineTime(text: string | null | undefined): number | null {
  if (typeof text !== 'string') return null;
  const value = text.trim();
  const m = ZONELESS.exec(value);
  if (m) {
    // `Date.parse` would take a time without a zone as local time: the engine means UTC.
    const [year, month, day, hour, minute, second] = m.slice(1, 7).map(Number) as [number, number, number, number, number, number];
    const fraction = m[7] ? Number(`0.${m[7]}`) * 1000 : 0;
    const t = Date.UTC(year, month - 1, day, hour, minute, second) + Math.floor(fraction);
    // `Date.UTC` rolls a month 13 or a day 32 over into the next one: such a text names no moment.
    const back = new Date(t);
    if (back.getUTCMonth() !== month - 1 || back.getUTCDate() !== day || hour > 23 || minute > 59 || second > 59) return null;
    return Number.isFinite(t) ? t : null;
  }
  if (!ZONED.test(value)) return null;
  const t = Date.parse(value);
  return Number.isFinite(t) ? t : null;
}

/** `product__product` reads "Product", `stage-build` reads "Stage build". */
export function stepLabel(id: string): string {
  // A step built from a pack's node is named `<node>__<node>`, or `<group>__<node>`: the node says what it does.
  const parts = id.split('__').filter((p) => p.length > 0);
  const name = parts.at(-1) ?? id;
  const words = name.replace(/[-_.]+/g, ' ').replace(/\s+/g, ' ').trim();
  if (!words) return id;
  return words.charAt(0).toUpperCase() + words.slice(1);
}

export interface Step {
  /** The node's id in the workflow, for instance `product__product`. */
  id: string;
  label: string;
  kind: 'agent' | 'script';
  state: 'running' | 'completed' | 'failed' | 'skipped';
  startedAt: number | null;
  endedAt: number | null;
  /** The `event_order` of its start, and of its end once it ended: what happened in between happened during the step. */
  startOrder: number;
  endOrder: number | null;
  /** Input plus output tokens of an agent step that ended with figures; null otherwise. */
  tokens: number | null;
  /** The `summary` of its structured output, when it gave one. */
  summary: string | null;
}

const record = (v: unknown): Record<string, unknown> => (v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : {});
const text = (v: unknown): string | null => (typeof v === 'string' && v ? v : null);
const count = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null);

/** Ends of a run as a whole: once one is written, no step of it runs any more. */
const RUN_ENDS = new Set(['workflow_completed', 'workflow_failed', 'workflow_cancelled']);
/**
 * A `node_*` event the console does not know that still reads as an end (cancelled, timed out, aborted...).
 * One that does not, a progress note for instance, leaves the step running.
 */
const LOOKS_ENDED = /^(?:cancell?ed|cancel|failed|failure|errored|error|aborted|timeout|timed|stopped|ended|killed|interrupted|lost|completed|done|finished|succeeded|expired)$/i;
const looksEnded = (type: string): boolean => type.slice('node_'.length).split('_').some((word) => LOOKS_ENDED.test(word));

/** The events in the order the engine wrote them: by `event_order` when every event carries one, by their time otherwise. */
function inOrder(events: readonly RunEvent[]): { event: RunEvent; order: number }[] {
  const numbered = events.every((e) => typeof e.event_order === 'number' && Number.isFinite(e.event_order));
  const keyed = events.map((event, index) => ({ event, index, time: engineTime(event.created_at) }));
  keyed.sort((a, b) => {
    if (numbered) return (a.event.event_order ?? 0) - (b.event.event_order ?? 0);
    // Without numbers the time decides, and events of the same second keep the order they came in.
    const byTime = (a.time ?? 0) - (b.time ?? 0);
    return byTime !== 0 ? byTime : a.index - b.index;
  });
  return keyed.map((k, i) => ({ event: k.event, order: numbered ? (k.event.event_order ?? i) : i }));
}

/** The node an event speaks of: its step name, else the node id it carries. */
function nodeOf(event: RunEvent): string | null {
  return text(event.step_name) ?? text(record(event.data.node).id) ?? text(event.data.node_id);
}

/** Tokens of an agent step from what its end carries: input already includes the cache figures, as for a run's spend. */
function tokensOf(data: Record<string, unknown>): number | null {
  const t = record(data.tokens);
  const input = count(t.input);
  const output = count(t.output);
  return input === null && output === null ? null : (input ?? 0) + (output ?? 0);
}

/** The steps of a run in the order they started, read from its events. A step started twice appears once per start. */
export function stepsOf(events: readonly RunEvent[]): Step[] {
  const steps: Step[] = [];
  /** The step of each node that started and has not ended yet: its end closes that one, not an earlier start. */
  const open = new Map<string, Step>();

  const close = (step: Step, state: Step['state'], at: number | null, order: number): void => {
    step.state = state;
    step.endedAt = at;
    step.endOrder = order;
    open.delete(step.id);
  };

  for (const { event, order } of inOrder(events)) {
    const type = event.event_type;
    const at = engineTime(event.created_at);

    if (RUN_ENDS.has(type)) {
      // The run is over: whatever its steps last said, none of them runs now.
      for (const step of [...open.values()]) close(step, type === 'workflow_completed' ? 'completed' : 'failed', at, order);
      continue;
    }
    if (!type.startsWith('node_')) continue;
    const id = nodeOf(event);
    if (!id) continue;
    const data = event.data;

    if (type === 'node_started') {
      const earlier = open.get(id);
      // A node started again before its end was written: the first start is over, whatever became of it.
      if (earlier) close(earlier, 'failed', at, order);
      const step: Step = {
        id,
        label: stepLabel(id),
        kind: record(data.node).kind === 'agent' ? 'agent' : 'script',
        state: 'running',
        // The invocation's time has milliseconds and a zone; `created_at` is the whole second it was written in.
        startedAt: engineTime(text(record(data.invocation).startedAt)) ?? engineTime(text(record(data.timing).startedAt)) ?? at,
        endedAt: null,
        startOrder: order,
        endOrder: null,
        tokens: null,
        summary: null,
      };
      steps.push(step);
      open.set(id, step);
      continue;
    }

    if (type === 'node_skipped') {
      // A skipped node never started: it shows where it was decided, already over.
      const kind = record(data.node).kind === 'agent' ? 'agent' : 'script';
      steps.push({ id, label: stepLabel(id), kind, state: 'skipped', startedAt: null, endedAt: at, startOrder: order, endOrder: order, tokens: null, summary: null });
      continue;
    }

    const step = open.get(id);
    if (!step) continue;
    if (type === 'node_completed') {
      close(step, 'completed', at, order);
      if (step.kind === 'agent') step.tokens = tokensOf(data);
      step.summary = text(record(data.structured_output).summary);
    } else if (type === 'node_failed' || looksEnded(type)) {
      close(step, 'failed', at, order);
      // A failed agent step may still report what it spent before it failed.
      if (step.kind === 'agent') step.tokens = tokensOf(data);
    }
  }
  return steps;
}
