import { describe, expect, it } from 'vitest';
import type { RunEvent } from '../api/types';
import { engineTime, stepLabel, stepsOf } from './runs';

let next = 0;
/** A made-up event in the engine's shape: `created_at` without a zone, an order that counts across runs. */
function event(order: number | null, type: string, step: string | null, data: Record<string, unknown> = {}, at = '2026-03-02 10:00:00'): RunEvent {
  next += 1;
  return { id: `e${next}`, workflow_run_id: 'run-1', event_type: type, step_index: null, step_name: step, data, created_at: at, event_order: order };
}
const started = (order: number, step: string, kind: 'agent' | 'exec', at = '2026-03-02 10:00:00', invocation?: string): RunEvent =>
  event(order, 'node_started', step, { node: { id: step, kind }, type: kind === 'agent' ? 'agent' : 'bash', ...(invocation ? { invocation: { id: 'i', startedAt: invocation } } : {}) }, at);
const completed = (order: number, step: string, data: Record<string, unknown> = {}, at = '2026-03-02 10:01:00'): RunEvent => event(order, 'node_completed', step, data, at);

describe('the moments the engine writes', () => {
  it('reads a time without a zone as UTC, not as local time', () => {
    expect(engineTime('2026-03-02 10:00:03')).toBe(Date.UTC(2026, 2, 2, 10, 0, 3));
    expect(engineTime('2026-03-02T10:00:03')).toBe(Date.UTC(2026, 2, 2, 10, 0, 3));
    expect(engineTime('2026-03-02 10:00:03.250')).toBe(Date.UTC(2026, 2, 2, 10, 0, 3, 250));
  });
  it('reads a full ISO time as it is', () => {
    expect(engineTime('2026-03-02T10:00:03.875Z')).toBe(Date.UTC(2026, 2, 2, 10, 0, 3, 875));
    expect(engineTime('2026-03-02T12:00:03+02:00')).toBe(Date.UTC(2026, 2, 2, 10, 0, 3));
  });
  it('gives null for what is no moment', () => {
    for (const bad of [null, undefined, '', 'soon', '2026-13-02 10:00:00', '2026-02-30 10:00:00', '2026-03-02 25:00:00', '1700000000', '2026-03-02']) {
      expect(engineTime(bad)).toBeNull();
    }
  });
});

describe('the label of a step', () => {
  it('names a step from its node, in sentence case', () => {
    expect(stepLabel('product__product')).toBe('Product');
    expect(stepLabel('stage-build')).toBe('Stage build');
    expect(stepLabel('read-issue')).toBe('Read issue');
    expect(stepLabel('check__simplify_record')).toBe('Simplify record');
    expect(stepLabel('base')).toBe('Base');
  });
  it('keeps an id it cannot turn into words', () => {
    expect(stepLabel('__')).toBe('__');
    expect(stepLabel('-')).toBe('-');
  });
});

describe('the steps of a run', () => {
  it('reads starts, ends, kinds, times, tokens and summaries, whatever order the events come in', () => {
    const events = [
      completed(1043, 'review__review', { tokens: { input: 1000, output: 50, cacheRead: 900, cacheWrite: 40 }, structured_output: { outcome: 'approve', summary: 'All good.' } }, '2026-03-02 10:02:00'),
      started(1001, 'base', 'exec', '2026-03-02 10:00:00', '2026-03-02T10:00:00.120Z'),
      started(1040, 'review__review', 'agent', '2026-03-02 10:00:01'),
      completed(1002, 'base', {}, '2026-03-02 10:00:01'),
      started(1050, 'tests__tests', 'agent', '2026-03-02 10:02:00', '2026-03-02T10:02:00.500Z'),
    ];
    const steps = stepsOf(events);
    expect(steps.map((s) => [s.id, s.kind, s.state])).toEqual([
      ['base', 'script', 'completed'],
      ['review__review', 'agent', 'completed'],
      ['tests__tests', 'agent', 'running'],
    ]);
    const [base, review, tests] = steps;
    expect(base?.startedAt).toBe(Date.UTC(2026, 2, 2, 10, 0, 0, 120));
    expect(base?.tokens).toBeNull();
    expect(review?.startedAt).toBe(Date.UTC(2026, 2, 2, 10, 0, 1));
    expect(review?.endedAt).toBe(Date.UTC(2026, 2, 2, 10, 2, 0));
    expect([review?.startOrder, review?.endOrder]).toEqual([1040, 1043]);
    expect(review?.tokens).toBe(1050);
    expect(review?.summary).toBe('All good.');
    expect(review?.label).toBe('Review');
    expect(tests?.endOrder).toBeNull();
    expect(tests?.startedAt).toBe(Date.UTC(2026, 2, 2, 10, 2, 0, 500));
  });

  it('gives a script step no tokens and an agent step without figures null', () => {
    const steps = stepsOf([started(1, 's', 'exec'), completed(2, 's', { tokens: { input: 5, output: 5 } }), started(3, 'a__a', 'agent'), completed(4, 'a__a')]);
    expect(steps.map((s) => s.tokens)).toEqual([null, null]);
  });

  it('takes anything that is not an agent for a script', () => {
    const steps = stepsOf([event(1, 'node_started', 'x', { node: { id: 'x', kind: 'loop' } }), event(2, 'node_started', 'y', {})]);
    expect(steps.map((s) => s.kind)).toEqual(['script', 'script']);
  });

  it('shows a skipped node where it was decided, with no start', () => {
    const steps = stepsOf([started(1, 'a', 'exec'), completed(2, 'a'), event(3, 'node_skipped', 'simplify__simplify', { node: { id: 'simplify__simplify', kind: 'agent' } })]);
    expect(steps[1]).toMatchObject({ id: 'simplify__simplify', state: 'skipped', kind: 'agent', startedAt: null, startOrder: 3, endOrder: 3 });
  });

  it('lists a step started twice once per start, and closes the right one', () => {
    const steps = stepsOf([started(10, 'build__build', 'agent'), event(11, 'node_failed', 'build__build'), started(12, 'build__build', 'agent'), completed(13, 'build__build', { tokens: { input: 10, output: 2 } })]);
    expect(steps.map((s) => [s.state, s.startOrder, s.endOrder, s.tokens])).toEqual([
      ['failed', 10, 11, null],
      ['completed', 12, 13, 12],
    ]);
  });

  it('treats a start without an end before the next start as over', () => {
    const steps = stepsOf([started(1, 'a', 'agent'), started(2, 'a', 'agent')]);
    expect(steps.map((s) => s.state)).toEqual(['failed', 'running']);
  });

  it('reads an unknown end as a failure, and an unknown note as nothing', () => {
    const steps = stepsOf([started(1, 'a', 'agent'), event(2, 'node_progress', 'a'), event(3, 'node_pending', 'a')]);
    expect(steps[0]?.state).toBe('running');
    const ended = stepsOf([started(1, 'a', 'agent'), event(2, 'node_timed_out', 'a')]);
    expect(ended[0]?.state).toBe('failed');
    const cancelled = stepsOf([started(1, 'a', 'agent'), event(2, 'node_cancelled', 'a')]);
    expect(cancelled[0]?.state).toBe('failed');
  });

  it('runs no step once the run itself has ended', () => {
    const done = stepsOf([started(1, 'a', 'agent'), started(2, 'b', 'exec'), event(3, 'workflow_completed', null, {}, '2026-03-02 10:05:00')]);
    expect(done.map((s) => s.state)).toEqual(['completed', 'completed']);
    expect(done[0]?.endedAt).toBe(Date.UTC(2026, 2, 2, 10, 5, 0));
    for (const end of ['workflow_failed', 'workflow_cancelled']) {
      expect(stepsOf([started(1, 'a', 'agent'), event(2, end, null)])[0]?.state).toBe('failed');
    }
  });

  it('ignores events that are no step, and node events that name none', () => {
    const steps = stepsOf([event(1, 'workflow_started', null), event(2, 'integration_operation', null), event(3, 'node_started', null, {}), started(4, 'a', 'exec')]);
    expect(steps.map((s) => s.id)).toEqual(['a']);
  });

  it('falls back on the times when an event carries no order', () => {
    const steps = stepsOf([started(Number.NaN, 'b', 'exec', '2026-03-02 10:00:05'), event(null, 'node_started', 'a', { node: { kind: 'agent' } }, '2026-03-02 10:00:01')]);
    expect(steps.map((s) => s.id)).toEqual(['a', 'b']);
  });
});
