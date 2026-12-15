import { describe, expect, it } from 'vitest';
import {
  FILM_MS,
  LEAD_MS,
  MIN_SPEED,
  MOVE_MS,
  STILL_MS,
  TAIL_MS,
  activity,
  asOf,
  beatAt,
  clockLabel,
  dayEdges,
  frameAt,
  hourEdges,
  makeFilm,
  periodLabel,
  playedAt,
  realAt,
  shotAt,
  span,
  type Film,
  type FilmSource,
} from './film';
import { readPack, type GraphInput, type ItemInput, type Pack, type Subject, type TicketState } from './flow';

// Every time is built from local date parts, so the tests read the same in any time zone.
const P = 'acme/pack';
const graph: GraphInput = {
  groups: [
    { kind: 'intake', stages: ['triage'] },
    { kind: 'build', stages: ['plan', 'stage-build'] },
    { kind: 'check', stages: ['stage-check'] },
    { kind: 'merge', stages: ['land'] },
  ],
  stages: [
    { name: `${P}:triage`, display: { label: 'Triage' } },
    { name: `${P}:plan`, display: { label: 'Plan' } },
    { name: `${P}:stage-build`, display: { label: 'Build' } },
    { name: `${P}:stage-check`, display: { label: 'Checks' } },
    { name: `${P}:land`, display: { label: 'Land' } },
  ],
  arrows: [{ from: { stage: `${P}:stage-check` }, to: `${P}:stage-build`, active: true }],
};
const pack: Pack = readPack(graph);
const codebase = { id: 'cb1', name: 'acme/palette', repository_url: 'https://github.com/acme/palette' };

/** A local moment of December 2026, in milliseconds. */
const at = (d: number, h: number, min = 0, s = 0): number => new Date(2026, 11, d, h, min, s).getTime();
const iso = (t: number): string => new Date(t).toISOString();

type Run = ItemInput['runs'][number];
let n = 0;
/** A run of `stage` from `start` to `end` (null for one still going). */
const run = (stage: string, start: number, end: number | null, extra: Partial<Run> = {}): Run => ({
  id: `r${++n}`,
  workflow: `${P}:${stage}`,
  status: end === null ? 'running' : 'completed',
  outcome: end === null ? null : 'success',
  startedAt: iso(start),
  completedAt: end === null ? null : iso(end),
  spend: end === null ? null : { inputTokens: 1000, outputTokens: 500 },
  changeSize: end === null ? null : { files: 2 },
  ...extra,
});
const item = (key: string, state: TicketState, runs: Run[], extra: Partial<ItemInput> = {}): ItemInput => ({
  item: { key, title: null },
  standing: { runId: runs.at(-1)?.id ?? null, state },
  runs,
  queued: [],
  answers: [],
  merged: null,
  ended: null,
  ...extra,
});
const source = (items: ItemInput[], subjects: Map<string, Subject> = new Map()): FilmSource => ({ codebase, pack, items, subjects });

/** A deep copy, to prove a function left its input alone. */
const snapshot = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T;

describe('span', () => {
  it('is null with no source, no item, or items that never ran', () => {
    expect(span([])).toBeNull();
    expect(span([source([])])).toBeNull();
    expect(span([source([item('issue-1', 'queued', [], { queued: [{ workflow: null, queuedAt: iso(at(13, 9)) }] })])])).toBeNull();
  });
  it('runs from the first to the last readable moment of every source', () => {
    const a = item('issue-1', 'done', [run('triage', at(12, 9), at(12, 10))], { merged: { change: null, at: iso(at(13, 15)) } });
    const b = item('issue-2', 'resting', [run('plan', at(11, 8), null)]);
    const c = item('issue-3', 'resting', [run('triage', at(12, 9), at(12, 9, 30))], { ended: { reason: 'dropped', at: iso(at(14, 1)) } });
    const d = item('issue-4', 'resting', [run('triage', at(12, 9), null, { startedAt: 'not a time' })]);
    expect(span([source([a, b]), source([c, d])])).toEqual({ from: at(11, 8), to: at(14, 1) });
  });
  it('ignores an end without a date', () => {
    const a = item('issue-1', 'resting', [run('triage', at(12, 9), at(12, 10))], { ended: { reason: 'dropped', at: null } });
    expect(span([source([a])])).toEqual({ from: at(12, 9), to: at(12, 10) });
  });
});

describe('asOf', () => {
  it('returns an item wholly in the past as it is', () => {
    const i = item('issue-1', 'failed', [run('triage', at(13, 9), at(13, 10), { status: 'failed' })], {
      queued: [{ workflow: `${P}:plan`, queuedAt: iso(at(13, 10, 1)) }],
      ended: { reason: 'dropped', at: null },
    });
    expect(asOf(i, at(13, 11))).toBe(i);
  });
  it('is null before the first run started, and drops runs with no readable start', () => {
    const i = item('issue-1', 'resting', [run('triage', at(13, 9), at(13, 10)), run('plan', at(13, 8), null, { startedAt: 'garbage' })]);
    expect(asOf(i, at(13, 8))).toBeNull();
    expect(asOf(i, at(13, 9, 30))?.runs.map((r) => r.workflow)).toEqual([`${P}:triage`]);
  });
  it('reads a run that was going at the moment as running, without its outcome or figures', () => {
    const r1 = run('triage', at(13, 9), at(13, 10));
    const r2 = run('plan', at(13, 10, 5), at(13, 12), { status: 'failed', outcome: 'error' });
    const past = asOf(item('issue-1', 'failed', [r1, r2]), at(13, 11));
    expect(past?.runs).toEqual([r1, { ...r2, status: 'running', outcome: null, completedAt: null, spend: null, changeSize: null }]);
    expect(past?.standing).toEqual({ state: 'running', runId: r2.id });
  });
  it('names the going run that started last when several were going', () => {
    const r1 = run('stage-build', at(13, 9), at(13, 12));
    const r2 = run('stage-check', at(13, 10), at(13, 13));
    expect(asOf(item('issue-1', 'done', [r2, r1]), at(13, 11))?.standing).toEqual({ state: 'running', runId: r2.id });
  });
  it('rests on the last run between two runs, and reads a failed last run as failed', () => {
    const r1 = run('triage', at(13, 9), at(13, 10));
    const r2 = run('plan', at(13, 10, 5), at(13, 10, 30), { status: 'failed' });
    const r3 = run('plan', at(13, 11), at(13, 12));
    const i = item('issue-1', 'resting', [r1, r2, r3]);
    expect(asOf(i, at(13, 10, 2))?.standing).toEqual({ state: 'resting', runId: r1.id });
    expect(asOf(i, at(13, 10, 45))?.standing).toEqual({ state: 'failed', runId: r2.id });
  });
  it('keeps a merge only once it happened, and is done from then on', () => {
    const r1 = run('land', at(13, 9), at(13, 10));
    const r2 = run('land', at(13, 11), null);
    const i = item('issue-1', 'running', [r1, r2], { merged: { change: 'https://github.com/acme/palette/pull/3', at: iso(at(13, 10, 30)) } });
    expect(asOf(i, at(13, 10, 10))?.merged).toBeNull();
    expect(asOf(i, at(13, 10, 10))?.standing).toEqual({ state: 'resting', runId: r1.id });
    // Still a past moment: the run of 11:00 is later. A merge kept wins over any run.
    const later = asOf(i, at(13, 10, 45));
    expect(later?.merged).toEqual(i.merged);
    expect(later?.standing).toEqual({ state: 'done', runId: null });
  });
  it('keeps a dated end once it happened, until a new run starts after it', () => {
    const r1 = run('triage', at(13, 9), at(13, 10), { status: 'failed' });
    const r2 = run('plan', at(13, 12), at(13, 13));
    const i = item('issue-1', 'resting', [r1, r2], { ended: { reason: 'closed by hand', at: iso(at(13, 11)) } });
    expect(asOf(i, at(13, 10, 30))?.ended).toBeNull();
    // Ended after a failed run: the end wins, the ticket rests.
    expect(asOf(i, at(13, 11, 30))?.ended).toEqual(i.ended);
    expect(asOf(i, at(13, 11, 30))?.standing).toEqual({ state: 'resting', runId: r1.id });
    // A new run after the end: the end no longer rules the standing.
    const after = asOf(i, at(13, 12, 30));
    expect(after?.ended).toEqual(i.ended);
    expect(after?.standing).toEqual({ state: 'running', runId: r2.id });
  });
  it('drops an end with no date when the moment is in the past', () => {
    const i = item('issue-1', 'resting', [run('triage', at(13, 9), at(13, 10)), run('plan', at(13, 11), at(13, 12))], { ended: { reason: 'dropped' } });
    expect(asOf(i, at(13, 10, 30))?.ended).toBeNull();
  });
  it('keeps only the answers given by then, and empties queue and holds but keeps links', () => {
    const early = { kind: 'ask', at: iso(at(13, 9, 30)), question: 'Which?' };
    const late = { kind: 'ask', at: iso(at(13, 11, 30)), question: 'Which?' };
    const links = [{ kind: 'part_of', direction: 'incoming', ended: null }];
    const i = item('issue-1', 'queued', [run('triage', at(13, 9), at(13, 10)), run('plan', at(13, 11), at(13, 12))], {
      answers: [early, late, 'junk', null, { at: 42 }, { at: 'not a time' }],
      queued: [{ workflow: `${P}:stage-build`, queuedAt: iso(at(13, 12, 1)) }],
      held: [{ workflow: `${P}:stage-check` }],
      links,
    });
    const past = asOf(i, at(13, 10, 30));
    expect(past?.answers).toEqual([early]);
    expect(past?.queued).toEqual([]);
    expect(past?.held).toEqual([]);
    expect(past?.links).toEqual(links);
  });
  it('treats a later queue entry as something the item holds after the moment', () => {
    const i = item('issue-1', 'queued', [run('triage', at(13, 9), at(13, 10))], { queued: [{ workflow: null, queuedAt: iso(at(13, 12)) }] });
    const past = asOf(i, at(13, 11));
    expect(past).not.toBe(i);
    expect(past?.queued).toEqual([]);
    expect(past?.standing.state).toBe('resting');
  });
  it('leaves out an answer given later, even when nothing else came after the moment', () => {
    const answer = { kind: 'gate', at: iso(at(13, 11)) };
    const i = item('issue-1', 'resting', [run('triage', at(13, 9), at(13, 10))], { answers: [answer] });
    expect(asOf(i, at(13, 10, 30))?.answers).toEqual([]);
    expect(asOf(i, at(13, 11))).toBe(i);
  });
  it('never changes the item it reads', () => {
    const i = item('issue-1', 'done', [run('triage', at(13, 9), at(13, 10)), run('land', at(13, 11), at(13, 12))], {
      merged: { change: null, at: iso(at(13, 12)) },
      answers: [{ kind: 'gate', at: iso(at(13, 11, 30)) }],
      queued: [{ workflow: null, queuedAt: iso(at(13, 12)) }],
    });
    const before = snapshot(i);
    asOf(i, at(13, 11, 15));
    asOf(i, at(13, 8));
    expect(i).toEqual(before);
  });
});

describe('frameAt', () => {
  const sentBack = item('issue-1', 'resting', [
    run('triage', at(13, 9), at(13, 9, 10)),
    run('stage-build', at(13, 9, 20), at(13, 9, 40)),
    run('stage-check', at(13, 9, 50), at(13, 10)),
    // Back from Check to Build.
    run('stage-build', at(13, 10, 10), at(13, 10, 30)),
    run('stage-check', at(13, 10, 40), null),
  ]);
  const merged = item(
    'issue-2',
    'done',
    [run('land', at(13, 9), at(13, 9, 30)), run('land', at(13, 11), at(13, 11, 5), { spend: null }), run('review', at(13, 9, 5), at(13, 9, 6), { spend: { inputTokens: 0, outputTokens: 0 } })],
    { merged: { change: null, at: iso(at(13, 9, 31)) } },
  );
  const future = item('issue-3', 'running', [run('triage', at(13, 12), null)]);
  const subjects = new Map<string, Subject>([['cb1:issue-1', { title: 'Fix the palette', url: 'https://github.com/acme/palette/issues/1' }]]);
  const sources = [source([sentBack, merged, future], subjects)];

  it('shows each ticket as it stood, leaves out tickets not yet started, and passes the subject on', () => {
    const frame = frameAt(sources, { from: at(13, 0) }, at(13, 10, 20));
    expect(frame.at).toBe(at(13, 10, 20));
    expect(frame.tickets.map((t) => [t.key, t.column, t.state])).toEqual([
      ['issue-1', 'build', 'running'],
      ['issue-2', 'merged', 'done'],
    ]);
    expect(frame.tickets[0]?.title).toBe('Fix the palette');
    expect(frame.tickets[0]?.uid).toBe('cb1:issue-1');
  });
  it('counts merges, moves back and tokens from the start of the period to the moment, ends included', () => {
    const frame = frameAt(sources, { from: at(13, 0) }, at(13, 10, 10));
    expect(frame.merged).toBe(1);
    expect(frame.sentBack).toBe(1);
    // Runs completed by 10:10: triage, build, check of issue-1; land and the empty review of issue-2.
    expect(frame.tokens).toBe(4 * 1500);
    // The review workflow never comes with figures: its empty run hides nothing.
    expect(frame.tokensPartial).toBe(false);
  });
  it('counts nothing before the period and nothing after the moment', () => {
    const early = frameAt(sources, { from: at(13, 0) }, at(13, 9, 29));
    expect([early.merged, early.sentBack, early.tokens]).toEqual([0, 0, 1500]);
    // The empty review completed at 09:06, and no review ever gave figures: nothing is missing.
    expect(early.tokensPartial).toBe(false);
    const late = frameAt(sources, { from: at(13, 10, 11) }, at(13, 12));
    expect([late.merged, late.sentBack]).toEqual([0, 0]);
    // The land run of 11:00 came without its spend, and the land run of 09:00 had one: a figure is missing.
    expect(late.tokens).toBe(1500);
    expect(late.tokensPartial).toBe(true);
  });
  it('reads tokens as complete when every run counted has its figures', () => {
    const frame = frameAt([source([sentBack])], { from: at(13, 0) }, at(13, 9, 45));
    expect([frame.tokens, frame.tokensPartial]).toEqual([3000, false]);
  });
  it('holds an empty frame for no source', () => {
    expect(frameAt([], { from: 0 }, at(13, 9))).toEqual({ at: at(13, 9), tickets: [], merged: 0, sentBack: 0, tokens: 0, tokensPartial: false });
  });
  it('leaves its sources alone', () => {
    const before = snapshot(sources[0]?.items);
    frameAt(sources, { from: at(13, 0) }, at(13, 10, 20));
    expect(sources[0]?.items).toEqual(before);
  });
});

/** Checks every film must pass, whatever its period. */
function wellFormed(film: Film, length = FILM_MS) {
  expect(film.times).toHaveLength(film.beats.length);
  expect(film.times[0]).toBe(LEAD_MS);
  for (let i = 1; i < film.times.length; i++) {
    const gap = (film.times[i] as number) - (film.times[i - 1] as number);
    expect(gap).toBeGreaterThan(0);
    expect(gap).toBeLessThanOrEqual(STILL_MS + 1e-9);
    expect(film.beats[i] as number).toBeGreaterThan(film.beats[i - 1] as number);
  }
  expect(film.length).toBeCloseTo((film.times.at(-1) as number) + TAIL_MS, 6);
  expect(film.length).toBeLessThanOrEqual(length + 1e-6);
  expect(film.speed).toBeGreaterThanOrEqual(MIN_SPEED);
}

/** One ticket every `every` ms over the period, each with a run that lasts `lasts` ms. */
function dense(from: number, to: number, every: number, lasts: number): FilmSource {
  const items: ItemInput[] = [];
  for (let t = from, k = 0; t + lasts <= to; t += every, k++) items.push(item(`t-${k}`, 'resting', [run('stage-build', t, t + lasts)]));
  return source(items);
}

describe('makeFilm', () => {
  it('is empty when nothing happens in the period', () => {
    const p = { from: at(13, 0), to: at(14, 0) };
    expect(makeFilm([], p)).toEqual({ ...p, beats: [], times: [], length: 0, speed: 0 });
    const outside = source([item('issue-1', 'resting', [run('triage', at(12, 9), at(12, 10))])]);
    expect(makeFilm([outside], p).length).toBe(0);
  });
  it('plays one beat alone between the lead and the tail', () => {
    const one = source([item('issue-1', 'resting', [run('triage', at(13, 9), null)])]);
    const film = makeFilm([one], { from: at(13, 0), to: at(14, 0) });
    expect(film.beats).toEqual([at(13, 9)]);
    expect(film.times).toEqual([LEAD_MS]);
    expect(film.length).toBe(LEAD_MS + TAIL_MS);
    expect(film.speed).toBe(MIN_SPEED);
  });
  it('takes starts, completions, merges and dated ends within the period, ends included, each once', () => {
    const a = item('issue-1', 'done', [run('land', at(13, 9), at(13, 10))], { merged: { change: null, at: iso(at(13, 10)) } });
    const b = item('issue-2', 'resting', [run('triage', at(12, 23), at(13, 0))], { ended: { reason: 'dropped', at: iso(at(13, 11)) } });
    const c = item('issue-3', 'resting', [run('triage', at(13, 11), at(13, 12))]);
    const film = makeFilm([source([a, b]), source([c])], { from: at(13, 0), to: at(13, 11) });
    expect(film.beats).toEqual([at(13, 0), at(13, 9), at(13, 10), at(13, 11)]);
  });
  it('makes a short film of a short period, at the slowest speed', () => {
    // Three beats a second apart: 30 ms of real time per ms of film.
    const s = source([item('issue-1', 'resting', [run('triage', at(13, 9), at(13, 9, 0, 1)), run('plan', at(13, 9, 0, 2), null)])]);
    const film = makeFilm([s], { from: at(13, 9), to: at(13, 9, 0, 2) });
    wellFormed(film);
    expect(film.speed).toBe(MIN_SPEED);
    [LEAD_MS, LEAD_MS + 1000 / MIN_SPEED, LEAD_MS + 2000 / MIN_SPEED].forEach((t, i) => expect(film.times[i]).toBeCloseTo(t, 9));
    expect(film.length).toBeLessThan(LEAD_MS + TAIL_MS + 100);
  });
  it('cuts a quiet stretch down to a still', () => {
    const s = source([item('issue-1', 'resting', [run('triage', at(13, 9), at(13, 9, 0, 1)), run('plan', at(13, 15), at(13, 15, 0, 1))])]);
    const film = makeFilm([s], { from: at(13, 0), to: at(14, 0) });
    wellFormed(film);
    expect(film.speed).toBe(MIN_SPEED);
    expect((film.times[2] as number) - (film.times[1] as number)).toBe(STILL_MS);
  });
  it('fits a dense, long period into the film exactly, never longer', () => {
    // A ticket every 7 minutes for 30 days, each run 3 minutes: thousands of beats.
    const s = dense(at(1, 0), at(31, 0), 7 * 60_000, 3 * 60_000);
    const film = makeFilm([s], { from: at(1, 0), to: at(31, 0) });
    expect(film.beats.length).toBeGreaterThan(10_000);
    wellFormed(film);
    expect(film.speed).toBeGreaterThan(MIN_SPEED);
    expect(film.length).toBeGreaterThan(FILM_MS - 1);
  });
  it('makes a short film of a period in which little moved, however many runs started and ended', () => {
    // One ticket that stays on its card all day: sixty runs, one arrival and no other move.
    const runs = Array.from({ length: 60 }, (_, i) => run('plan', at(12, 0, i * 20), at(12, 0, i * 20 + 10)));
    const film = makeFilm([source([item('issue-1', 'resting', runs)])], { from: at(12, 0), to: at(12, 23, 59) });
    expect(film.beats).toHaveLength(120);
    expect(film.length).toBeGreaterThan(LEAD_MS + TAIL_MS);
    expect(film.length).toBeLessThanOrEqual(LEAD_MS + MOVE_MS + TAIL_MS + 1);
  });
  it('fits a shorter length when asked', () => {
    const s = dense(at(13, 0), at(14, 0), 10 * 60_000, 4 * 60_000);
    const film = makeFilm([s], { from: at(13, 0), to: at(14, 0) }, 20_000);
    wellFormed(film, 20_000);
    expect(film.length).toBeGreaterThan(20_000 - 1);
  });
  it('leaves its sources alone', () => {
    const s = dense(at(13, 0), at(14, 0), 10 * 60_000, 4 * 60_000);
    const before = snapshot(s.items);
    makeFilm([s], { from: at(13, 0), to: at(14, 0) });
    expect(s.items).toEqual(before);
  });
});

describe('beatAt', () => {
  const s = source([item('issue-1', 'resting', [run('triage', at(13, 9), at(13, 10)), run('plan', at(13, 11), null)])]);
  const film = makeFilm([s], { from: at(13, 8), to: at(13, 12) });
  it('finds the last beat played, -1 before the first', () => {
    expect(film.times).toHaveLength(3);
    expect(beatAt(film, -5)).toBe(-1);
    expect(beatAt(film, LEAD_MS - 1)).toBe(-1);
    expect(beatAt(film, LEAD_MS)).toBe(0);
    expect(beatAt(film, film.times[1] as number)).toBe(1);
    expect(beatAt(film, (film.times[1] as number) + 1)).toBe(1);
    expect(beatAt(film, film.length + 1000)).toBe(2);
  });
  it('is -1 for an empty film', () => {
    expect(beatAt(makeFilm([], { from: 0, to: 1 }), 100)).toBe(-1);
  });
});

describe('shotAt', () => {
  const lone = item('issue-1', 'resting', [run('triage', at(13, 9), at(13, 10))]);
  const busy = item('issue-2', 'running', [run('triage', at(13, 9, 30), at(13, 10, 1)), run('plan', at(13, 10, 2), null)]);
  const sources = [source([lone, busy])];
  const film = makeFilm(sources, { from: at(13, 8), to: at(13, 14) });
  it('takes the picture of a beat at the end of its still, and the last one at the end of the period', () => {
    expect(film.beats).toEqual([at(13, 9), at(13, 9, 30), at(13, 10), at(13, 10, 1), at(13, 10, 2)]);
    expect(shotAt(film, -1)).toBe(at(13, 9) - 1);
    expect(shotAt(film, 0)).toBe(at(13, 9, 30) - 1);
    expect(shotAt(film, 3)).toBe(at(13, 10, 2) - 1);
    expect(shotAt(film, 4)).toBe(at(13, 14));
    expect(shotAt(makeFilm([], { from: 5, to: 9 }), -1)).toBe(9);
  });
  it('shows a ticket left alone as idle at the end of the film, and not in the second after its run', () => {
    const rest = (beat: number) => frameAt(sources, film, shotAt(film, beat)).tickets.find((t) => t.key === 'issue-1')?.rest;
    expect(rest(2)).toBe('between');
    expect(rest(4)).toBe('idle');
  });
  it('shows nothing of a ticket before its first run', () => {
    expect(frameAt(sources, film, shotAt(film, -1)).tickets).toEqual([]);
  });
});

describe('realAt and playedAt', () => {
  const s = dense(at(13, 0, 30), at(13, 23), 47 * 60_000, 13 * 60_000);
  const film = makeFilm([s], { from: at(13, 0), to: at(14, 0) });

  it('read an empty film as its start', () => {
    const empty = makeFilm([], { from: at(13, 0), to: at(14, 0) });
    expect(realAt(empty, 500)).toBe(at(13, 0));
    expect(playedAt(empty, at(13, 12))).toBe(0);
    expect(playedAt(empty, at(14, 0))).toBe(0);
  });
  it('run from the start of the period to its end, through every beat, clamped outside', () => {
    expect(realAt(film, -10)).toBe(film.from);
    expect(realAt(film, 0)).toBe(film.from);
    expect(realAt(film, LEAD_MS / 2)).toBeCloseTo((film.from + (film.beats[0] as number)) / 2, 3);
    film.times.forEach((t, i) => expect(realAt(film, t)).toBeCloseTo(film.beats[i] as number, 3));
    expect(realAt(film, film.length)).toBe(film.to);
    expect(realAt(film, film.length + 1)).toBe(film.to);
    expect(playedAt(film, film.from - 1)).toBe(0);
    expect(playedAt(film, film.to)).toBe(film.length);
    expect(playedAt(film, film.to + 1)).toBe(film.length);
    film.beats.forEach((b, i) => expect(playedAt(film, b)).toBeCloseTo(film.times[i] as number, 6));
  });
  it('never go back, and undo each other within a millisecond', () => {
    let lastReal = -Infinity;
    for (let p = -100; p <= film.length + 100; p += 37) {
      const real = realAt(film, p);
      expect(real).toBeGreaterThanOrEqual(lastReal);
      lastReal = real;
      if (p > 0 && p < film.length) expect(Math.abs(playedAt(film, real) - p)).toBeLessThan(1);
    }
    let lastPlayed = -Infinity;
    for (let t = film.from - 60_000; t <= film.to + 60_000; t += 61_000) {
      const played = playedAt(film, t);
      expect(played).toBeGreaterThanOrEqual(lastPlayed);
      lastPlayed = played;
      if (t >= film.from && t <= film.to) expect(Math.abs(realAt(film, played) - t)).toBeLessThan(1);
    }
  });
  it('give the start of a flat piece, where the first beat is the start of the period', () => {
    const one = source([item('issue-1', 'resting', [run('triage', at(13, 0), at(13, 1))])]);
    const f = makeFilm([one], { from: at(13, 0), to: at(13, 2) });
    expect(playedAt(f, at(13, 0))).toBe(0);
    expect(realAt(f, LEAD_MS / 2)).toBe(at(13, 0));
    expect(playedAt(f, at(13, 1, 30))).toBeGreaterThan(f.times[1] as number);
  });
});

describe('activity', () => {
  it('counts arrivals, changes of card and merges in each slice', () => {
    const a = item(
      'issue-1',
      'done',
      [
        run('triage', at(13, 9), at(13, 9, 10)),
        // Same card again: no event.
        run('triage', at(13, 9, 20), at(13, 9, 30)),
        // A helper workflow is no stage: it neither counts nor breaks the chain.
        run('review', at(13, 9, 40), at(13, 9, 45)),
        run('stage-build', at(13, 10, 5), at(13, 10, 20)),
        run('stage-check', at(13, 10, 30), at(13, 10, 40)),
        // Sent back to Build: a change of card.
        run('stage-build', at(13, 11, 5), at(13, 11, 20)),
        run('plan', at(13, 11, 30), at(13, 11, 40)),
      ],
      { merged: { change: null, at: iso(at(13, 12, 59)) } },
    );
    const b = item('issue-2', 'resting', [run('stage-check', at(13, 12), at(13, 12, 5))]);
    const edges = [at(13, 9), at(13, 10), at(13, 11), at(13, 12), at(13, 13)];
    expect(activity([source([a]), source([b])], edges)).toEqual([1, 2, 1, 2]);
  });
  it('counts a slice from its first bound, included, to its last, excluded', () => {
    const a = item('issue-1', 'resting', [run('triage', at(13, 10), null)]);
    expect(activity([source([a])], [at(13, 9), at(13, 10), at(13, 11)])).toEqual([0, 1]);
    expect(activity([source([a])], [at(13, 9), at(13, 10)])).toEqual([0]);
  });
  it('is empty with fewer than two bounds', () => {
    expect(activity([], [])).toEqual([]);
    expect(activity([], [at(13, 9)])).toEqual([]);
    expect(activity([], [at(13, 9), at(13, 10)])).toEqual([0]);
  });
});

describe('dayEdges', () => {
  it('bounds every day from the day of the start to the day of the end', () => {
    expect(dayEdges(at(9, 14), at(13, 9))).toEqual([at(9, 0), at(10, 0), at(11, 0), at(12, 0), at(13, 0), at(14, 0)]);
  });
  it('gives one day for a moment, and puts an end at midnight in the day it opens', () => {
    expect(dayEdges(at(13, 9), at(13, 9))).toEqual([at(13, 0), at(14, 0)]);
    expect(dayEdges(at(13, 0), at(14, 0))).toEqual([at(13, 0), at(14, 0), at(15, 0)]);
  });
  it('reads an end before the start as the start', () => {
    expect(dayEdges(at(13, 9), at(10, 9))).toEqual([at(13, 0), at(14, 0)]);
  });
  it('builds each bound from the date, so every bound starts its local day, daylight-saving days included', () => {
    const edges = dayEdges(new Date(2026, 0, 1).getTime(), new Date(2026, 11, 31).getTime());
    expect(edges).toHaveLength(366);
    // Where midnight does not exist on the day clocks go forward, that day starts at 01:00: compare with the date itself.
    edges.forEach((e, i) => expect(e).toBe(new Date(2026, 0, 1 + i).getTime()));
  });
});

describe('hourEdges', () => {
  it('cuts a day into its hours, up to the next midnight', () => {
    const edges = hourEdges(at(13, 0));
    expect(edges[0]).toBe(at(13, 0));
    expect(edges.at(-1)).toBe(at(14, 0));
    expect(edges).toHaveLength(25);
    expect(edges[10]).toBe(at(13, 10));
  });
  it('stays strictly increasing and on whole local hours across a whole year, daylight-saving days included', () => {
    for (let d = 0; d < 365; d++) {
      const start = new Date(2026, 0, 1 + d).getTime();
      const edges = hourEdges(start);
      expect(edges.length).toBeGreaterThanOrEqual(23);
      expect(edges.length).toBeLessThanOrEqual(26);
      for (let i = 1; i < edges.length; i++) expect(edges[i] as number).toBeGreaterThan(edges[i - 1] as number);
      expect(edges.at(-1)).toBe(new Date(2026, 0, 2 + d).getTime());
    }
  });
});

describe('periodLabel', () => {
  const now = at(13, 14, 32);
  it('reads one whole day as that day', () => {
    expect(periodLabel({ from: at(13, 0), to: at(14, 0) }, now)).toBe('13 Dec');
    expect(periodLabel({ from: at(13, 0), to: at(13, 23, 59, 30) }, now)).toBe('13 Dec');
    // The day still going, up to now.
    expect(periodLabel({ from: at(13, 0), to: now }, now)).toBe('13 Dec');
  });
  it('reads several whole days as a range, the end at midnight belonging to the day before', () => {
    expect(periodLabel({ from: at(9, 0), to: at(14, 0) }, now)).toBe('9 Dec to 13 Dec');
    expect(periodLabel({ from: at(9, 0), to: now }, now)).toBe('9 Dec to 13 Dec');
    expect(periodLabel({ from: new Date(2026, 10, 30).getTime(), to: at(2, 0) }, now)).toBe('30 Nov to 1 Dec');
  });
  it('reads a slice of hours with its hours', () => {
    expect(periodLabel({ from: at(13, 9), to: at(13, 14) }, now)).toBe('13 Dec, 09:00 to 14:00');
    // From midnight, but ending before now and away from a midnight: a slice of hours too.
    expect(periodLabel({ from: at(13, 0), to: at(13, 6) }, now)).toBe('13 Dec, 00:00 to 06:00');
    expect(periodLabel({ from: at(12, 18), to: at(13, 2) }, now)).toBe('12 Dec 18:00 to 13 Dec 02:00');
    // An end that is included stops a millisecond short of its hour, and reads as that hour.
    expect(periodLabel({ from: at(12, 16), to: at(12, 22) - 1 }, now)).toBe('12 Dec, 16:00 to 22:00');
    expect(periodLabel({ from: at(12, 16), to: at(13, 0) - 1 }, now)).toBe('12 Dec, 16:00 to 24:00');
  });
  it('reads an end before the start as the start', () => {
    expect(periodLabel({ from: at(13, 9), to: at(12, 9) }, now)).toBe('13 Dec, 09:00 to 09:00');
  });
});

describe('clockLabel', () => {
  it('shows day, short month and a 24-hour time, zero-padded', () => {
    expect(clockLabel(at(13, 14, 32))).toBe('13 Dec 14:32');
    expect(clockLabel(new Date(2026, 0, 5, 7, 3).getTime())).toBe('5 Jan 07:03');
  });
});
