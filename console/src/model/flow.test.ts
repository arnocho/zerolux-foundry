import { inView, landingEvidence, medianLead } from './operations';
import { describe, expect, it } from 'vitest';
import type { AttentionItem } from '../api/types';
import {
  arrivalsBetween,
  asksYou,
  backKey,
  crossed,
  flowStats,
  stuck,
  issueNumber,
  matches,
  mergePacks,
  movesBetween,
  needsYou,
  progress,
  readPack,
  sameStage,
  ticketsOf,
  toTicket,
  type GraphInput,
  type ItemInput,
  type Pack,
  type TicketState,
} from './flow';
import { ago, agoAt, landing, newIssueUrl, safeUrl, tokens, took, until } from './format';

const P = 'acme/pack';
const graph: GraphInput = {
  groups: [
    { kind: 'intake', stages: ['order', 'triage'] },
    { kind: 'build', stages: ['plan', 'stage-build'] },
    { kind: 'check', stages: ['stage-check'] },
    { kind: 'merge', stages: ['landgate', 'land', 'close'] },
    { kind: 'something-new', stages: ['mystery'] },
  ],
  stages: [
    { name: `${P}:order`, display: { label: 'Order', short: 'Orders' } },
    { name: `${P}:triage`, display: { label: 'Triage' } },
    { name: `${P}:plan`, display: { label: 'Plan' } },
    { name: `${P}:stage-build`, display: { label: 'Build' } },
    { name: `${P}:stage-check`, display: { label: 'Checks' } },
    { name: `${P}:landgate`, display: { label: 'Land gate' } },
    { name: `${P}:land`, display: null },
    { name: `${P}:close`, display: { label: 'Drop or reshape' } },
    { name: `${P}:mystery`, display: { label: 'Mystery' } },
    { name: `${P}:review`, display: null },
  ],
  arrows: [
    { from: { stage: `${P}:triage` }, to: `${P}:plan`, active: true },
    { from: { stage: `${P}:stage-check` }, to: `${P}:stage-build`, active: true },
    { from: { stage: `${P}:stage-check` }, to: `${P}:plan`, active: true },
    { from: { stage: `${P}:land` }, to: `${P}:stage-build`, active: true },
    { from: { stage: `${P}:close` }, to: `${P}:triage`, active: false },
  ],
};
const pack: Pack = readPack(graph);
const codebase = { id: 'cb1', name: 'acme/palette', repository_url: 'https://github.com/acme/palette' };
/** Only what the model reads of what the engine holds for a person. */
const held = (kind: string, ref: string): AttentionItem => ({ kind, ref }) as unknown as AttentionItem;

let n = 0;
const run = (stage: string, startedAt: string, extra: Partial<ItemInput['runs'][number]> = {}): ItemInput['runs'][number] => ({
  id: `r${++n}`,
  workflow: `${P}:${stage}`,
  status: 'completed',
  outcome: null,
  startedAt,
  completedAt: startedAt,
  spend: { inputTokens: 1000, outputTokens: 500 },
  changeSize: { files: 0 },
  ...extra,
});
const item = (key: string, state: TicketState, runs: ItemInput['runs'], extra: Partial<ItemInput> = {}): ItemInput => ({
  item: { key, title: null },
  standing: { runId: runs.at(-1)?.id ?? null, state },
  runs,
  queued: [],
  answers: [],
  merged: null,
  ended: null,
  ...extra,
});
/** The time of the readings below: seconds after the runs of 2026-01-01T10:05, long after the others. */
const NOW = Date.parse('2026-01-01T10:05:20Z');
const ticket = (i: ItemInput, asks: AttentionItem[] = [], now = NOW) => toTicket(codebase, i, pack, undefined, asks, now);

describe('readPack', () => {
  it('keeps the stages of the four known groups, in their declared order', () => {
    expect([...pack.stages.values()].map((s) => `${s.column}:${s.id}:${s.order}`)).toEqual([
      'intake:order:0',
      'intake:triage:1',
      'build:plan:0',
      'build:stage-build:1',
      'check:stage-check:0',
      'merge:landgate:0',
      'merge:land:1',
      'merge:close:2',
    ]);
  });
  it('falls back to the stage name when the pack gives it no label', () => {
    expect(pack.stages.get(`${P}:land`)?.label).toBe('land');
    expect(pack.stages.get(`${P}:order`)?.hint).toBe('Orders');
  });
  it('lists each way back once, active arrows only, shortest hop first', () => {
    expect(pack.backs).toEqual([
      { from: 'check', to: 'build' },
      { from: 'merge', to: 'build' },
    ]);
  });
});

describe('toTicket', () => {
  it('puts a running ticket on the card of its standing run', () => {
    const t = ticket(item('issue-21', 'running', [run('order', '2026-01-01T10:00:00Z'), run('stage-build', '2026-01-01T10:05:00Z', { status: 'running', completedAt: null })]));
    expect(t.column).toBe('build');
    expect(t.stage?.label).toBe('Build');
    expect(t.label).toBe('#21');
    expect(t.project).toBe('palette');
    expect(t.uid).toBe('cb1:issue-21');
  });
  it('puts a merged ticket on the last card, even while a later check runs', () => {
    const t = ticket(
      item('issue-16', 'running', [run('land', '2026-01-01T10:00:00Z'), run('landgate', '2026-01-01T10:02:00Z', { status: 'running' })], {
        merged: { change: 'https://github.com/acme/palette/pull/17', at: '2026-01-01T10:01:00Z' },
      }),
    );
    expect(t.column).toBe('merged');
    expect(t.changeUrl).toBe('https://github.com/acme/palette/pull/17');
  });
  it('takes a ticket off the flow once it was ended, or is done with nothing merged', () => {
    expect(ticket(item('issue-7', 'done', [run('close', '2026-01-01T10:00:00Z')], { ended: { reason: 'dropped' } })).column).toBeNull();
    expect(ticket(item('issue-8', 'resting', [run('triage', '2026-01-01T10:00:00Z')], { ended: { reason: 'closed by hand' } })).column).toBeNull();
    expect(ticket(item('issue-9', 'done', [run('triage', '2026-01-01T10:00:00Z')])).column).toBeNull();
  });
  it('keeps a ticket on its card for the seconds it rests between two runs', () => {
    // What the engine answers between a run that completed and the start of the next one.
    const between = ticket(item('issue-17', 'resting', [run('order', '2026-01-01T10:00:00Z'), run('stage-build', '2026-01-01T10:05:00Z', { completedAt: '2026-01-01T10:05:10Z' })]));
    expect(between.column).toBe('build');
    expect(between.stage?.label).toBe('Build');
    expect(between.rest).toBe('between');
    expect(needsYou(between)).toBe(false);
  });
  it('takes a rest that lasts as a ticket going nowhere: it stays in sight and needs someone', () => {
    const runs = [run('order', '2026-01-01T10:00:00Z'), run('stage-build', '2026-01-01T10:05:00Z', { completedAt: '2026-01-01T10:05:10Z' })];
    const late = ticket(item('issue-17', 'resting', runs), [], Date.parse('2026-01-01T10:08:00Z'));
    expect(late.column).toBe('build');
    expect(late.rest).toBe('idle');
    expect(needsYou(late)).toBe(true);
    // A ticket the engine knows but that never ran waits at the door, and nothing will start it.
    const never = ticket(item('issue-18', 'resting', []));
    expect([never.column, never.rest]).toEqual(['intake', 'idle']);
  });
  it('reads a ticket whose run was stopped as stopped, at once: nothing follows a cancelled run', () => {
    const stopped = ticket(item('issue-19', 'resting', [run('stage-check', '2026-01-01T10:05:00Z', { status: 'cancelled', completedAt: '2026-01-01T10:05:15Z' })]));
    expect([stopped.column, stopped.rest]).toEqual(['check', 'stopped']);
    expect(needsYou(stopped)).toBe(true);
    expect(stuck(stopped)).toBe(true);
  });
  it('leaves alone a ticket whose work goes on in the tickets it was split into', () => {
    const parent = ticket(item('issue-20', 'resting', [run('triage', '2026-01-01T09:00:00Z')], { links: [{ kind: 'part_of', direction: 'incoming', ended: null }] }));
    expect([parent.column, parent.rest]).toEqual(['intake', 'parts']);
    expect(needsYou(parent)).toBe(false);
    // A part link that ended, or one that points the other way, makes no parent of it.
    const alone = ticket(item('issue-21', 'resting', [run('triage', '2026-01-01T09:00:00Z')], { links: [{ kind: 'part_of', direction: 'incoming', ended: { at: 'x' } }, { kind: 'part_of', direction: 'outgoing', ended: null }] }));
    expect(alone.rest).toBe('idle');
  });
  it('takes a ticket whose next start waits behind a hold as held, however long it rests: it needs nobody', () => {
    const runs = [run('order', '2026-01-01T09:00:00Z'), run('triage', '2026-01-01T09:05:00Z', { completedAt: '2026-01-01T09:05:10Z' })];
    // Long after its last run, with nothing queued: idle, were it not for the start that waits.
    expect(ticket(item('issue-30', 'resting', runs)).rest).toBe('idle');
    const held = toTicket(codebase, item('issue-30', 'resting', runs), pack, undefined, [], NOW, [{ workflow: `${P}:plan` }]);
    expect([held.column, held.rest]).toEqual(['intake', 'held']);
    expect(stuck(held)).toBe(false);
    expect(needsYou(held)).toBe(false);
    // The item may name its held starts itself, as the engine's item window does.
    expect(ticket(item('issue-31', 'resting', runs, { held: [{ workflow: `${P}:plan` }] })).rest).toBe('held');
    // A run that was stopped and a start that waits: the start leaves at the lift, so the ticket is held, not stopped.
    const stopped = [run('triage', '2026-01-01T09:05:00Z', { status: 'cancelled', completedAt: '2026-01-01T09:05:10Z' })];
    expect(toTicket(codebase, item('issue-32', 'resting', stopped), pack, undefined, [], NOW, [{ workflow: `${P}:plan` }]).rest).toBe('held');
    // A ticket that runs is not at rest, whatever waits behind it.
    const running = toTicket(codebase, item('issue-33', 'running', [run('plan', '2026-01-01T10:05:00Z', { status: 'running', completedAt: null })]), pack, undefined, [], NOW, [{ workflow: `${P}:stage-build` }]);
    expect(running.rest).toBeNull();
  });
  it('says nothing about rest for a ticket that does not rest, is merged or left the flow', () => {
    expect(ticket(item('issue-1', 'running', [run('plan', '2026-01-01T10:05:00Z', { status: 'running', completedAt: null })])).rest).toBeNull();
    expect(ticket(item('issue-2', 'resting', [run('land', '2026-01-01T09:00:00Z')], { merged: { change: null, at: '2026-01-01T09:01:00Z' } })).rest).toBeNull();
    expect(ticket(item('issue-3', 'resting', [run('triage', '2026-01-01T09:00:00Z')], { ended: { reason: 'closed by hand' } })).rest).toBeNull();
  });
  it('lets an end hold only until a run starts after it', () => {
    const end = { reason: 'closed by hand', at: '2026-01-01T09:30:00Z' };
    // Ended, then started again: between its new runs it must stay in sight like any other ticket.
    const again = ticket(item('issue-8', 'resting', [run('triage', '2026-01-01T09:00:00Z'), run('plan', '2026-01-01T10:05:00Z', { completedAt: '2026-01-01T10:05:10Z' })], { ended: end }));
    expect([again.column, again.rest]).toEqual(['build', 'between']);
    // Ended after its last run: off the flow.
    expect(ticket(item('issue-9', 'resting', [run('triage', '2026-01-01T09:00:00Z')], { ended: end })).column).toBeNull();
    // Anything live stays on the flow whatever end it carries.
    expect(ticket(item('issue-10', 'running', [run('triage', '2026-01-01T09:00:00Z', { status: 'running', completedAt: null })], { ended: end })).column).toBe('intake');
  });
  it('sends a ticket whose next start is held back to the card it goes to', () => {
    const held = ticket(item('issue-22', 'queued', [run('stage-build', '2026-01-01T10:00:00Z')], { held: [{ workflow: `${P}:stage-check` }] }));
    expect(held.column).toBe('check');
  });
  it('keeps a ticket on its card while its next start is held or pending', () => {
    // A start held behind the queue: the engine reads `queued` with an empty queue, the last run still the standing one.
    expect(ticket(item('issue-17', 'queued', [run('stage-check', '2026-01-01T10:00:00Z'), run('landgate', '2026-01-01T10:05:00Z')])).column).toBe('merge');
  });
  it('keeps a failed or stopped ticket on its card', () => {
    expect(ticket(item('issue-3', 'failed', [run('stage-check', '2026-01-01T10:00:00Z', { status: 'failed' })])).column).toBe('check');
    expect(ticket(item('issue-4', 'stopped', [run('plan', '2026-01-01T10:00:00Z')])).column).toBe('build');
  });
  it('places a ticket that only waits in the queue by the stage it queues for, else on the first card', () => {
    const queued = item('issue-19', 'queued', [], { queued: [{ workflow: `${P}:stage-build`, queuedAt: '2026-01-01T09:00:00Z' }] });
    expect(ticket(queued).column).toBe('build');
    expect(ticket(item('issue-20', 'queued', [], { queued: [{ workflow: null, queuedAt: '2026-01-01T09:00:00Z' }] })).column).toBe('intake');
  });
  it('ignores helper workflows when it looks for the stage, but still lists them', () => {
    const t = ticket(item('issue-5', 'running', [run('stage-check', '2026-01-01T10:00:00Z'), run('review', '2026-01-01T10:01:00Z', { status: 'running' })]));
    expect(t.column).toBe('check');
    expect(t.runs.map((r) => r.name)).toEqual(['Checks', 'review']);
  });
  it('adds up tokens and keeps the largest change size', () => {
    const t = ticket(item('issue-9', 'running', [run('plan', '2026-01-01T10:00:00Z'), run('stage-build', '2026-01-01T10:05:00Z', { changeSize: { files: 14 }, spend: null })]));
    expect(t.tokens).toBe(1500);
    expect(t.files).toBe(14);
    expect(t.lastAt).toBe(Date.parse('2026-01-01T10:05:00Z'));
  });
  it('reads runs oldest first, whatever the order they come in', () => {
    const late = run('stage-check', '2026-01-01T10:09:00Z', { status: 'running', completedAt: null });
    const t = ticket(item('issue-30', 'running', [late, run('stage-build', '2026-01-01T10:05:00.250Z'), run('plan', '2026-01-01T10:05:00Z')], { standing: { runId: late.id, state: 'running' } }));
    expect(t.runs.map((r) => r.name)).toEqual(['Plan', 'Build', 'Checks']);
    expect(t.column).toBe('check');
    expect(flowStats([t], 0).back).toEqual({});
  });
  it('follows the standing run, even when it is not the last one', () => {
    const standing = run('stage-build', '2026-01-01T10:00:00Z', { status: 'running', completedAt: null });
    const t = ticket(item('issue-31', 'running', [standing, run('stage-check', '2026-01-01T10:05:00Z')], { standing: { runId: standing.id, state: 'running' } }));
    expect(t.column).toBe('build');
  });
  it('puts a ticket that queues for its next stage on that stage, not on the last one it ran', () => {
    const t = ticket(
      item('issue-32', 'queued', [run('stage-build', '2026-01-01T10:00:00Z')], {
        standing: { runId: null, state: 'queued' },
        queued: [{ workflow: `${P}:stage-check`, queuedAt: '2026-01-01T10:10:00Z' }],
      }),
    );
    expect(t.column).toBe('check');
    expect(t.stage?.label).toBe('Checks');
    expect(t.lastAt).toBe(Date.parse('2026-01-01T10:10:00Z'));
  });
  it('keeps every question the engine holds on the ticket, in the order given', () => {
    const t = ticket(item('issue-33', 'waiting', [run('landgate', '2026-01-01T10:00:00Z')]), [held('attention', 'a1'), held('usage_limit', 'n1'), held('attention', 'a2')]);
    expect(t.asks.map((a) => a.ref)).toEqual(['a1', 'n1', 'a2']);
    expect(asksYou(t)).toBe(true);
  });
  it('names the host its links may point to', () => {
    expect(ticket(item('issue-34', 'running', [run('plan', '2026-01-01T10:00:00Z')])).forgeHost).toBe('github.com');
    expect(toTicket({ id: 'cb2', name: 'acme/x', repository_url: null }, item('issue-1', 'running', []), pack, undefined, [], NOW).forgeHost).toBeNull();
    const withLogin = { id: 'cb3', name: 'acme/x', repository_url: 'https://x-access-token:secret@git.example:8443/acme/x.git' };
    expect(toTicket(withLogin, item('issue-1', 'running', []), pack, undefined, [], NOW).forgeHost).toBe('git.example:8443');
  });
  it('keeps on the flow a ticket whose state this version does not know', () => {
    const t = ticket(item('issue-35', 'brand-new-state' as TicketState, [run('stage-check', '2026-01-01T10:00:00Z')]));
    expect(t.column).toBe('check');
    expect(ticketsOf([t], 'check')).toHaveLength(1);
  });
  it('reads the answers a person gave and skips withdrawn ones and other records', () => {
    const t = ticket(
      item('issue-6', 'running', [run('triage', '2026-01-01T10:00:00Z')], {
        answers: [
          { kind: 'ask', at: '2026-01-01T10:01:00Z', question: 'Build it?', answer: { decision: 'other', text: 'ok' }, chosen: { id: 'other' }, withdrawn: false },
          { kind: 'ask', at: '2026-01-01T10:02:00Z', question: 'Land it?', answer: { decision: 'land', text: '' }, chosen: { id: 'land' }, withdrawn: false },
          { kind: 'ask', at: '2026-01-01T10:03:00Z', question: 'Gone', answer: {}, chosen: {}, withdrawn: true },
          { kind: 'asks_settled', at: '2026-01-01T10:03:00Z' },
          { kind: 'ruling', id: 'r1', text: 'a rule', at: '2026-01-01T10:03:30Z' },
          { kind: 'gate', at: '2026-01-01T10:04:00Z', decision: 'approve', text: 'go' },
          { kind: 'attention', at: '2026-01-01T10:05:00Z', answer: { text: 'try again' } },
          { kind: 'ask', at: '2026-01-01T10:06:00Z', question: 'Which?', answer: { decisions: ['a', 'b'], text: '' }, chosen: null, withdrawn: false },
          null,
        ],
      }),
    );
    expect(t.answers).toEqual([
      { at: '2026-01-01T10:01:00Z', question: 'Build it?', text: 'ok', chose: null },
      { at: '2026-01-01T10:02:00Z', question: 'Land it?', text: null, chose: 'land' },
      { at: '2026-01-01T10:04:00Z', question: '', text: 'go', chose: 'approve' },
      { at: '2026-01-01T10:05:00Z', question: '', text: 'try again', chose: null },
      { at: '2026-01-01T10:06:00Z', question: 'Which?', text: null, chose: 'a, b' },
    ]);
  });
  it('uses the title and link the forge gave, and the raw key for anything that is no issue', () => {
    const t = toTicket(codebase, item('order-abc', 'running', [run('order', '2026-01-01T10:00:00Z')]), pack, { title: 'Sort swatches', url: 'https://github.com/acme/palette/issues/18' }, [], NOW);
    expect(t.label).toBe('order-abc');
    expect(t.url).toBe('https://github.com/acme/palette/issues/18');
    expect(t.title).toBe('Sort swatches');
  });
});

describe('mergePacks', () => {
  it('treats the same stage as one, whichever project read the pack', () => {
    const other = readPack(graph);
    const merged = mergePacks([pack, other]);
    const mine = ticket(item('issue-40', 'running', [run('stage-build', '2026-01-01T10:00:00Z')]));
    const shown = merged.stages.get(`${P}:stage-build`) ?? null;
    expect(shown).not.toBe(mine.stage);
    expect(sameStage(shown, mine.stage)).toBe(true);
    expect(sameStage(merged.stages.get(`${P}:plan`) ?? null, mine.stage)).toBe(false);
    expect(sameStage(null, null)).toBe(false);
    expect(merged.backs).toEqual(pack.backs);
  });
});

describe('needsYou', () => {
  it('holds for a failed or stopped ticket on the flow, and for anything the engine holds for a person', () => {
    expect(needsYou(ticket(item('issue-41', 'failed', [run('plan', '2026-01-01T10:00:00Z')])))).toBe(true);
    expect(needsYou(ticket(item('issue-42', 'running', [run('plan', '2026-01-01T10:00:00Z')])))).toBe(false);
    expect(needsYou(ticket(item('issue-43', 'running', [run('plan', '2026-01-01T10:00:00Z')]), [held('usage_limit', 'n1')]))).toBe(true);
  });
  it('holds for a merged ticket that still asks a question', () => {
    const merged = item('issue-44', 'waiting', [run('land', '2026-01-01T10:00:00Z')], { merged: { change: null, at: '2026-01-01T10:01:00Z' } });
    expect(needsYou(ticket(merged, [held('attention', 'a1')]))).toBe(true);
    expect(needsYou(ticket(merged))).toBe(false);
  });
});

describe('ticketsOf', () => {
  it('lists what needs someone first, then the most recently active', () => {
    const running = ticket(item('issue-1', 'running', [run('plan', '2026-01-01T10:00:00Z')]));
    const failed = ticket(item('issue-2', 'failed', [run('plan', '2026-01-01T09:00:00Z')]));
    const queued = ticket(item('issue-3', 'queued', [run('plan', '2026-01-01T11:00:00Z')]));
    const newer = ticket(item('issue-4', 'running', [run('plan', '2026-01-01T12:00:00Z')]));
    expect(ticketsOf([running, failed, queued, newer], 'build').map((t) => t.label)).toEqual(['#2', '#4', '#1', '#3']);
  });
  it('lists a ticket that asks a question before a failed one', () => {
    const failed = ticket(item('issue-2', 'failed', [run('plan', '2026-01-01T12:00:00Z')]));
    const asking = ticket(item('issue-5', 'waiting', [run('plan', '2026-01-01T08:00:00Z')]), [held('attention', 'a1')]);
    expect(ticketsOf([failed, asking], 'build').map((t) => t.label)).toEqual(['#5', '#2']);
  });
  it('orders times by the instant, not by how they are written', () => {
    const a = ticket(item('issue-6', 'running', [run('plan', '2026-01-01T12:00:00.500Z')]));
    const b = ticket(item('issue-7', 'running', [run('plan', '2026-01-01T12:00:00Z')]));
    const c = ticket(item('issue-8', 'running', [run('plan', '2026-01-01T13:30:00+02:00')]));
    expect(ticketsOf([b, c, a], 'build').map((t) => t.label)).toEqual(['#6', '#7', '#8']);
  });
  it('lists merged tickets by merge time, newest first', () => {
    const a = ticket(item('issue-1', 'done', [run('land', '2026-01-01T10:00:00Z')], { merged: { change: null, at: '2026-01-01T10:00:00Z' } }));
    const b = ticket(item('issue-2', 'done', [run('land', '2026-01-01T09:00:00Z')], { merged: { change: null, at: '2026-01-02T10:00:00Z' } }));
    expect(ticketsOf([a, b], 'merged').map((t) => t.label)).toEqual(['#2', '#1']);
  });
});

describe('flowStats', () => {
  const since = Date.parse('2026-01-02T00:00:00Z');
  it('counts moves on to the next card, moves back and merges, since the given time only', () => {
    const t = ticket(
      item(
        'issue-1',
        'done',
        [
          run('order', '2026-01-01T23:00:00Z'),
          run('triage', '2026-01-01T23:10:00Z'),
          run('plan', '2026-01-01T23:50:00Z'),
          run('stage-build', '2026-01-02T01:00:00Z'),
          run('stage-check', '2026-01-02T02:00:00Z'),
          run('stage-build', '2026-01-02T03:00:00Z'),
          run('stage-check', '2026-01-02T04:00:00Z'),
          run('landgate', '2026-01-02T05:00:00Z'),
          run('land', '2026-01-02T05:10:00Z'),
        ],
        { merged: { change: null, at: '2026-01-02T05:11:00Z' } },
      ),
    );
    const fresh = ticket(item('issue-2', 'running', [run('order', '2026-01-02T06:00:00Z')]));
    const stats = flowStats([t, fresh], since);
    expect(stats.moved).toEqual({ build: 0, check: 2, merge: 1, merged: 1 });
    expect(stats.back).toEqual({ [backKey('check', 'build')]: 1 });
  });
  it('counts a move back across more than one card under its own pair', () => {
    const sentBack = ticket(item('issue-4', 'running', [run('landgate', '2026-01-02T01:00:00Z'), run('plan', '2026-01-02T02:00:00Z')]));
    expect(flowStats([sentBack], since).back).toEqual({ [backKey('merge', 'build')]: 1 });
  });
  it('does not count a ticket that skips cards as having passed the ones between', () => {
    const dropped = ticket(item('issue-3', 'done', [run('triage', '2026-01-02T01:00:00Z'), run('close', '2026-01-02T01:05:00Z')]));
    expect(flowStats([dropped], since).moved).toEqual({ build: 0, check: 0, merge: 0, merged: 0 });
  });
});

describe('order inside a card', () => {
  it('keeps a ticket between two runs where a running one sits, and puts a stuck one with the stopped', () => {
    const queued = ticket(item('issue-1', 'queued', [run('order', '2026-01-01T10:04:00Z')], { queued: [{ workflow: `${P}:plan`, queuedAt: '2026-01-01T10:05:19Z' }] }));
    const between = ticket(item('issue-2', 'resting', [run('plan', '2026-01-01T10:05:00Z', { completedAt: '2026-01-01T10:05:10Z' })]));
    const running = ticket(item('issue-3', 'running', [run('plan', '2026-01-01T10:04:00Z', { status: 'running', completedAt: null })]));
    const stopped = ticket(item('issue-4', 'resting', [run('plan', '2026-01-01T10:03:00Z', { status: 'cancelled', completedAt: '2026-01-01T10:03:30Z' })]));
    expect(ticketsOf([queued, between, running, stopped], 'build').map((t) => t.label)).toEqual(['#4', '#2', '#3', '#1']);
  });
});

describe('search, progress and moves', () => {
  const t = toTicket(codebase, item('issue-18', 'waiting', [run('order', '2026-01-01T10:00:00Z'), run('landgate', '2026-01-01T11:00:00Z')]), pack, { title: 'Sort swatches by hue', url: null }, [], NOW);
  it('finds a ticket by number, title or project, whatever the case', () => {
    expect(matches(t, '')).toBe(true);
    expect(matches(t, '#18')).toBe(true);
    expect(matches(t, 'SWATCH')).toBe(true);
    expect(matches(t, 'palette')).toBe(true);
    expect(matches(t, 'export')).toBe(false);
  });
  it('says how far a ticket went, off the flow included', () => {
    expect(progress(t)).toBe(3);
    expect(progress(ticket(item('issue-7', 'done', [run('triage', '2026-01-01T10:00:00Z'), run('plan', '2026-01-01T10:05:00Z')])))).toBe(1);
  });
  it('reports a change of card, and nothing for a ticket it sees for the first time', () => {
    const before = new Map([[t.uid, 'check' as const]]);
    expect(movesBetween(before, [t])).toEqual([{ uid: t.uid, label: '#18', from: 'check', to: 'merge' }]);
    expect(movesBetween(new Map(), [t])).toEqual([]);
    expect(movesBetween(new Map([[t.uid, 'merge' as const]]), [t])).toEqual([]);
  });
  it('tells a rest between two runs from a move: the card does not change, so nothing is reported', () => {
    const running = ticket(item('issue-17', 'running', [run('plan', '2026-01-01T10:00:00Z', { status: 'running', completedAt: null })]));
    const resting = ticket(item('issue-17', 'resting', [run('plan', '2026-01-01T10:00:00Z')]));
    const next = ticket(item('issue-17', 'running', [run('plan', '2026-01-01T10:00:00Z'), run('stage-check', '2026-01-01T10:05:00Z', { status: 'running', completedAt: null })]));
    const seen = (t: typeof running) => new Map([[t.uid, t.column]]);
    expect(movesBetween(seen(running), [resting])).toEqual([]);
    expect(movesBetween(seen(resting), [next])).toEqual([{ uid: next.uid, label: '#17', from: 'build', to: 'check' }]);
  });
  it('names the tickets that came on the flow since the reading before', () => {
    const gone = ticket(item('issue-19', 'done', [run('close', '2026-01-01T10:00:00Z')]));
    expect(arrivalsBetween(new Map(), [t, gone])).toEqual([t.uid]);
    expect(arrivalsBetween(new Map([[t.uid, null]]), [t])).toEqual([t.uid]);
    expect(arrivalsBetween(new Map([[t.uid, 'check' as const]]), [t])).toEqual([]);
  });
  it('lists the arrows a move goes along, and none for a move back', () => {
    expect(crossed('build', 'check')).toEqual([['build', 'check']]);
    expect(crossed('intake', 'check')).toEqual([
      ['intake', 'build'],
      ['build', 'check'],
    ]);
    expect(crossed('merge', 'merged')).toEqual([['merge', 'merged']]);
    expect(crossed('check', 'build')).toEqual([]);
    expect(crossed('build', 'build')).toEqual([]);
  });
  it('reports nothing for a ticket that enters or leaves the flow', () => {
    const gone = ticket(item('issue-18', 'done', [run('close', '2026-01-01T10:00:00Z')]));
    expect(movesBetween(new Map([[gone.uid, 'merge' as const]]), [gone])).toEqual([]);
    expect(movesBetween(new Map([[t.uid, null]]), [t])).toEqual([]);
  });
  it('reads an issue number only from an issue key', () => {
    expect(issueNumber('issue-15')).toBe(15);
    expect(issueNumber('issue-15x')).toBeNull();
    expect(issueNumber('issue-007')).toBeNull();
    expect(issueNumber('issue-0')).toBeNull();
    expect(issueNumber('pr-3')).toBeNull();
  });
});

describe('format', () => {
  const now = Date.parse('2026-01-02T12:00:00Z');
  it('says how long ago', () => {
    expect(ago('2026-01-02T11:59:40Z', now)).toBe('just now');
    expect(ago('2026-01-02T11:56:00Z', now)).toBe('4 min ago');
    expect(ago('2026-01-02T09:00:00Z', now)).toBe('3 h ago');
    expect(ago('2025-12-29T12:00:00Z', now)).toBe('4 d ago');
    expect(ago(null, now)).toBe('');
  });
  it('says the same of a moment in milliseconds, and nothing when there is none', () => {
    expect(agoAt(now - 4 * 60_000, now)).toBe('4 min ago');
    expect(agoAt(now + 60_000, now)).toBe('just now');
    expect(agoAt(null, now)).toBe('');
    expect(agoAt(Number.NaN, now)).toBe('');
  });
  it('says how long until a moment', () => {
    expect(until(now + 4 * 60_000, now)).toBe('in 4 min');
    expect(until(now + 30_000, now)).toBe('in 1 min');
    expect(until(now + 95 * 60_000, now)).toBe('in 1 h 35 min');
    expect(until(now + 120 * 60_000, now)).toBe('in 2 h');
    expect(until(now + 72 * 3_600_000, now)).toBe('in 3 d');
    expect(until(now - 1000, now)).toBe('any moment now');
    expect(until(Number.NaN, now)).toBe('');
  });
  it('says how long a run took, to now when it has not ended', () => {
    expect(took('2026-01-02T11:57:46Z', '2026-01-02T12:00:00Z', now)).toBe('2m14s');
    expect(took('2026-01-02T11:59:22Z', null, now)).toBe('38s');
    expect(took('2026-01-02T10:55:00Z', null, now)).toBe('1h05m');
  });
  it('rounds token counts', () => {
    expect(tokens(41_300)).toBe('41k tokens');
    expect(tokens(2_843_553)).toBe('2.8M tokens');
    expect(tokens(950)).toBe('950 tokens');
  });
  it('lets only http and https links through', () => {
    expect(safeUrl('https://github.com/acme/palette/pull/1')).toBe('https://github.com/acme/palette/pull/1');
    expect(safeUrl('javascript:alert(1)')).toBeNull();
    expect(safeUrl('data:text/html,x')).toBeNull();
    expect(safeUrl('not a url')).toBeNull();
    expect(safeUrl(null)).toBeNull();
  });
  it('lets a ticket link through only to the host of its project, and never with a login in it', () => {
    expect(safeUrl('https://github.com/acme/palette/pull/1', 'github.com')).toBe('https://github.com/acme/palette/pull/1');
    expect(safeUrl('https://evil.example/acme/palette/pull/1', 'github.com')).toBeNull();
    expect(safeUrl('https://github.com.evil.example/a', 'github.com')).toBeNull();
    expect(safeUrl('https://github.com@evil.example/a/b', 'github.com')).toBeNull();
    expect(safeUrl('https://user:pw@github.com/a/b', 'github.com')).toBeNull();
    expect(safeUrl('https://user@github.com/a/b')).toBeNull();
    expect(safeUrl('https://github.com/a/b', null)).toBeNull();
    expect(safeUrl('https://github.com:8443/a/b', 'github.com')).toBeNull();
    expect(safeUrl('https://git.example:8443/a/b', 'git.example:8443')).toBe('https://git.example:8443/a/b');
  });
  it('reads the project and the wish to open what needs someone from a Slack link', () => {
    expect(landing('/console/p/cb-123/needs-you')).toEqual({ project: 'cb-123', needsYou: true });
    expect(landing('/console/p/cb%20x')).toEqual({ project: 'cb x', needsYou: false });
    expect(landing('/console/p/cb-123/needs-you/')).toEqual({ project: 'cb-123', needsYou: true });
    expect(landing('/console/p/%E0%A4%A/needs-you')).toEqual({ project: 'all', needsYou: false });
    expect(landing('/')).toEqual({ project: 'all', needsYou: false });
    expect(landing('/console/p/')).toEqual({ project: 'all', needsYou: false });
  });
  it('builds the new-issue page for a GitHub repository only, with every field encoded', () => {
    expect(newIssueUrl('https://github.com/acme/palette.git', 'Dark mode & more', 'a=b\n#2', 'factory')).toBe(
      'https://github.com/acme/palette/issues/new?title=Dark+mode+%26+more&body=a%3Db%0A%232&labels=factory',
    );
    expect(newIssueUrl('https://x-access-token:secret@github.com/acme/palette.git', 't', 'b', 'factory')).toBe('https://github.com/acme/palette/issues/new?title=t&body=b&labels=factory');
    expect(newIssueUrl('https://github.com:8443/acme/palette', 't', 'b', 'factory')).toBeNull();
    expect(newIssueUrl('ssh://github.com/acme/palette', 't', 'b', 'factory')).toBeNull();
    expect(newIssueUrl('https://gitlab.com/acme/palette', 't', 'b', 'factory')).toBeNull();
    expect(newIssueUrl('https://github.com/acme/palette/../../evil', 't', 'b', 'factory')).toBeNull();
    expect(newIssueUrl('https://github.com/acme', 't', 'b', 'factory')).toBeNull();
    expect(newIssueUrl(null, 't', 'b', 'factory')).toBeNull();
  });
});

describe('delivery queue', () => {
  const start = '2026-01-01T10:00:00Z';
  const review = run('stage-check', start, { outcome: 'approve' });
  const gate = run('landgate', '2026-01-01T10:01:00Z', { outcome: 'land' });
  const passed = ticket(item('a', 'running', [review, gate]));
  const merged = (at: string) => ticket(item('b', 'done', [review, gate], { merged: { change: null, at } }));
  it('distinguishes a gate result from a recorded merge', () => {
    expect(inView(passed, 'Merged')).toBe(false);
    expect(inView(passed, 'Landing')).toBe(true);
    expect(inView(merged('2026-01-01T10:02:00Z'), 'Merged')).toBe(true);
    expect(landingEvidence(passed.runs).gate?.outcome).toBe('land');
  });
  it('drops both decisions when the builder returns', () => {
    const changed = ticket(item('a', 'running', [review, gate, run('stage-build', '2026-01-01T10:02:00Z')]));
    expect(landingEvidence(changed.runs)).toEqual({ review: undefined, gate: undefined });
  });
  it('a fresh review invalidates the previous land decision', () => {
    const changed = ticket(item('a', 'running', [review, gate, run('stage-check', '2026-01-01T10:02:00Z', { outcome: 'fix' })]));
    expect(landingEvidence(changed.runs).review?.outcome).toBe('fix');
    expect(landingEvidence(changed.runs).gate).toBeUndefined();
  });
  it('separates decisions and holds', () => {
    const ask = ticket(item('a', 'waiting', [review]), [held('attention', 'ask')]);
    expect(inView(ask, 'Needs you')).toBe(true);
    expect(inView({ ...passed, rest: 'held', state: 'resting' }, 'Waiting')).toBe(true);
    expect(inView(passed, 'Running')).toBe(true);
  });
  it('takes the median over valid recorded durations only', () => {
    expect(medianLead([passed, merged('bad'), merged('2026-01-01T09:00:00Z')])).toBeNull();
    const pair = [merged('2026-01-01T10:04:00Z'), merged('2026-01-01T10:02:00Z')];
    expect(medianLead([...pair, passed])).toBe(180000);
    expect(medianLead([...pair, merged('2026-01-01T12:00:00Z')])).toBe(240000);
  });
});
