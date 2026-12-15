import { describe, expect, it } from 'vitest';
import type { RunEvent } from '../api/types';
import { checkRuns, chooseDelivered, mergedIn, periodBounds, pictureOf, RAW_HOST, readingOrder, readRun, repoPath, SUMMARY_MAX, type CheckRun, type RunReading } from './delivered';
import type { Stage, TicketRun } from './flow';
import { engineTime } from './runs';

describe('repoPath', () => {
  it('takes a GitHub repository address, with or without .git or a trailing slash', () => {
    expect(repoPath('https://github.com/acme/palette-lab')).toBe('acme/palette-lab');
    expect(repoPath('https://github.com/acme/palette-lab.git')).toBe('acme/palette-lab');
    expect(repoPath('https://github.com/acme/palette-lab/')).toBe('acme/palette-lab');
    expect(repoPath('https://github.com/Acme-Co/docs.site_2')).toBe('Acme-Co/docs.site_2');
  });
  it('gives null for a project with no repository', () => {
    expect(repoPath(null)).toBeNull();
    expect(repoPath(undefined)).toBeNull();
    expect(repoPath('')).toBeNull();
  });
  it('gives null for anything that is not a repository on github.com', () => {
    for (const url of [
      'http://github.com/acme/palette-lab',
      'https://www.github.com/acme/palette-lab',
      'https://github.example.com/acme/palette-lab',
      'https://gitlab.com/acme/palette-lab',
      'https://github.com.evil.test/acme/palette-lab',
      'https://user@github.com/acme/palette-lab',
      'https://github.com/acme',
      'https://github.com/acme/',
      'https://github.com/acme/palette-lab/tree/main',
      'https://github.com/acme/palette-lab?tab=readme',
      'https://github.com/acme/palette-lab#readme',
      'https://github.com/acme/..',
      'https://github.com/-acme/palette-lab',
      'git@github.com:acme/palette-lab.git',
      ' https://github.com/acme/palette-lab',
    ]) {
      expect(repoPath(url), url).toBeNull();
    }
  });
});

describe('RAW_HOST', () => {
  it("is GitHub's raw host outside the made-up factory", () => {
    expect(RAW_HOST).toBe('https://raw.githubusercontent.com');
  });
});

// ---------------------------------------------------------------------------------------------------------------
// Reading a run. Every repository, commit and file here is made up.

const REPO = 'acme/palette-lab';
const SHA = 'a'.repeat(40);
const FILE = `${'b'.repeat(64)}.png`;
const url = (repo = REPO, sha = SHA, file = FILE): string => `https://github.com/${repo}/blob/${sha}/${file}?raw=true`;

let order = 0;
const ev = (event_type: string, data: Record<string, unknown>, step_name: string | null = null, extra: Record<string, unknown> = {}): RunEvent =>
  ({
    id: `e${++order}`,
    workflow_run_id: 'run',
    event_type,
    step_index: null,
    step_name,
    data,
    created_at: `2026-12-13 20:${String(10 + Math.floor(order / 60)).padStart(2, '0')}:${String(order % 60).padStart(2, '0')}`,
    event_order: order,
    ...extra,
  }) as RunEvent;
const started = (id: string, kind: 'agent' | 'exec' = 'agent'): RunEvent => ev('node_started', { node: { id, kind } }, id);
const completed = (id: string, summary?: string): RunEvent =>
  ev('node_completed', { node: { id, kind: 'agent' }, ...(summary ? { structured_output: { outcome: 'approve', summary } } : {}) }, id);
const put = (address: unknown = url(), extra: { ok?: unknown; contentType?: unknown } = {}): RunEvent =>
  ev('integration_operation', {
    operation: 'attachment.put',
    result: {
      ok: 'ok' in extra ? extra.ok : true,
      result: { op: 'attachment.put', value: { outcome: 'applied', attachment: { url: address, digest: 'x', bytes: 1, contentType: 'contentType' in extra ? extra.contentType : 'image/png' } } },
    },
  });
const file = (n: number): string => `${String(n).repeat(64).slice(0, 64)}.png`;
const src = (repo: string, sha: string, f: string): string => `${RAW_HOST}/${repo}/${sha}/${f}`;

describe('pictureOf', () => {
  it('builds both addresses from the checked parts', () => {
    expect(pictureOf(url(), 'image/png', REPO)).toEqual({
      src: `https://raw.githubusercontent.com/${REPO}/${SHA}/${FILE}`,
      page: `https://github.com/${REPO}/blob/${SHA}/${FILE}`,
    });
  });
  it('takes the raster formats and a missing content type, and the repository written in another case', () => {
    for (const ext of ['png', 'jpg', 'jpeg', 'gif', 'webp']) expect(pictureOf(url(REPO, SHA, `${'c'.repeat(64)}.${ext}`), undefined, REPO), ext).not.toBeNull();
    expect(pictureOf(url('Acme/Palette-Lab'), null, REPO)?.page).toBe(`https://github.com/Acme/Palette-Lab/blob/${SHA}/${FILE}`);
  });
  it('drops every address that is not exactly a stored picture of this repository', () => {
    const hostile: unknown[] = [
      undefined,
      null,
      42,
      { url: url() },
      ['https://github.com'],
      '',
      url().replace('?raw=true', ''),
      `${url()}&x=1`,
      `${url()}#top`,
      url().replace('?raw=true', '?raw=false'),
      ` ${url()}`,
      `${url()} `,
      `${url()}\n`,
      url().replace('https://', 'http://'),
      url().replace('github.com', 'raw.githubusercontent.com'),
      url().replace('github.com', 'github.com.evil.test'),
      url().replace('github.com', 'github.co'),
      url().replace('github.com', 'gіthub.com'),
      url().replace('github.com', 'GITHUB.COM'),
      url().replace('https://github.com', 'https://user@github.com'),
      url().replace('https://github.com', 'https://github.com:443'),
      url().replace('https://github.com', '//github.com'),
      url('acme/palette-lab/..'),
      url('acme/..'),
      url('acme/.'),
      url('acme%2fpalette-lab'),
      url('acme/palette-lab%2f..'),
      url(REPO, SHA, `..%2f${FILE}`),
      url(REPO, SHA, `../${FILE}`),
      url(REPO, `${SHA}/..`),
      url('-acme/palette-lab'),
      url('other/palette-lab'),
      url('acme/palette-lab-2'),
      url(REPO, 'A'.repeat(40)),
      url(REPO, 'a'.repeat(39)),
      url(REPO, 'a'.repeat(41)),
      url(REPO, 'g'.repeat(40)),
      url(REPO, SHA, `${'B'.repeat(64)}.png`),
      url(REPO, SHA, `${'b'.repeat(63)}.png`),
      url(REPO, SHA, `${'b'.repeat(64)}.svg`),
      url(REPO, SHA, `${'b'.repeat(64)}.PNG`),
      url(REPO, SHA, `${'b'.repeat(64)}.png.svg`),
      url(REPO, SHA, `${'b'.repeat(64)}.html`),
      url(REPO, SHA, 'b'.repeat(64)),
      url(REPO, SHA, `x${FILE}`),
      url().replace('/blob/', '/raw/'),
      url().replace('/blob/', '/blob/main/'),
      'javascript:alert(1)//https://github.com/acme/palette-lab/blob/x',
      `data:image/png;base64,${'A'.repeat(80)}`,
    ];
    for (const address of hostile) expect(pictureOf(address, 'image/png', REPO), String(address)).toBeNull();
  });
  it('drops a picture whose content type is not an image', () => {
    for (const type of ['text/html', 'image', 'application/octet-stream', 'svg', 42, {}, ''])
      expect(pictureOf(url(), type, REPO), String(type)).toBeNull();
    expect(pictureOf(url(), 'image/webp', REPO)).not.toBeNull();
  });
});

describe('readRun', () => {
  it('keeps the pictures the product check stored, with its summary and the time of the last one', () => {
    order = 0;
    const events = [
      started('base', 'exec'),
      completed('base'),
      started('product__product'),
      ev('integration_operation', { operation: 'pr.view', result: { ok: true, result: { op: 'pr.view', value: {} } } }),
      put(url(REPO, SHA, file(1))),
      put(url(REPO, SHA, file(2))),
      ev('integration_operation', { operation: 'workitem.comment.upsert', result: { ok: true } }),
      completed('product__product', 'Undo works on the running page.'),
    ];
    const reading = readRun(events, REPO);
    expect(reading.pictures.map((p) => p.src)).toEqual([src(REPO, SHA, file(1)), src(REPO, SHA, file(2))]);
    expect(reading.summary).toBe('Undo works on the running page.');
    expect(reading.at).toBe(engineTime(events[5]?.created_at));
  });
  it('knows no step by name: the step that stored last wins, whatever it is called', () => {
    order = 0;
    const events = [
      started('productivity-audit'),
      put(url(REPO, SHA, file(1))),
      completed('productivity-audit', 'Counted things.'),
      started('ui-check'),
      put(url(REPO, SHA, file(2))),
      put(url(REPO, SHA, file(3))),
      completed('ui-check', 'Seen on the page.'),
    ];
    const reading = readRun(events, REPO);
    expect(reading.pictures.map((p) => p.src)).toEqual([src(REPO, SHA, file(2)), src(REPO, SHA, file(3))]);
    expect(reading.summary).toBe('Seen on the page.');
  });
  it('keeps the last step that stored one, as on older runs', () => {
    order = 0;
    const events = [
      started('review__review'),
      put(url(REPO, SHA, file(1))),
      completed('review__review', 'First look.'),
      started('tests__tests'),
      put(url(REPO, SHA, file(2))),
      completed('tests__tests', 'Second look.'),
    ];
    const reading = readRun(events, REPO);
    expect(reading.pictures.map((p) => p.src)).toEqual([src(REPO, SHA, file(2))]);
    expect(reading.summary).toBe('Second look.');
  });
  it('places pictures by event order, not by time: all in the same second still fall in the right step', () => {
    order = 0;
    const same = { created_at: '2026-12-13 20:10:00' };
    const events = [
      ev('node_started', { node: { id: 'review__review', kind: 'agent' } }, 'review__review', same),
      ev('node_completed', { node: { id: 'review__review', kind: 'agent' }, structured_output: { summary: 'Review.' } }, 'review__review', same),
      ev('node_started', { node: { id: 'product__product', kind: 'agent' } }, 'product__product', same),
      ev('integration_operation', put(url(REPO, SHA, file(4))).data, null, same),
      ev('node_completed', { node: { id: 'product__product', kind: 'agent' }, structured_output: { summary: 'Product.' } }, 'product__product', same),
    ];
    expect(readRun(events, REPO).summary).toBe('Product.');
  });
  it('uses pictures stored outside any agent step only as a last resort, without a summary', () => {
    order = 0;
    const outside = [started('base', 'exec'), put(url(REPO, SHA, file(1))), completed('base')];
    expect(readRun(outside, REPO).pictures).toHaveLength(1);
    expect(readRun(outside, REPO).summary).toBeNull();
    order = 0;
    const both = [put(url(REPO, SHA, file(1))), started('review__review'), put(url(REPO, SHA, file(2))), completed('review__review', 'Looked.')];
    expect(readRun(both, REPO).pictures.map((p) => p.src)).toEqual([src(REPO, SHA, file(2))]);
  });
  it('masks a secret in the summary and bounds its length, so nothing downstream holds the raw text', () => {
    // Built in pieces: no token-shaped text sits in this file.
    const token = ['gh', 'p_', 'Zx9'.repeat(12)].join('');
    order = 0;
    const said = `I ran it with GH_TOKEN=${token} and the page held.`;
    const events = [started('ui-check'), put(url(REPO, SHA, file(1))), completed('ui-check', said)];
    const summary = readRun(events, REPO).summary ?? '';
    expect(summary).not.toContain(token);
    expect(summary).not.toContain(token.slice(4, 20));
    expect(summary).toContain('the page held');
    order = 0;
    const long = [started('ui-check'), put(url(REPO, SHA, file(1))), completed('ui-check', 'word '.repeat(400))];
    expect((readRun(long, REPO).summary ?? '').length).toBeLessThanOrEqual(SUMMARY_MAX);
  });
  it('bounds a huge summary before masking it: it reads fast and still comes out masked and cut', () => {
    const token = ['gh', 'p_', 'Qw7'.repeat(12)].join('');
    const huge = `GH_TOKEN=${token} ${'a'.repeat(200_000)}`;
    order = 0;
    const events = [started('ui-check'), put(url(REPO, SHA, file(1))), completed('ui-check', huge)];
    const from = performance.now();
    const summary = readRun(events, REPO).summary ?? '';
    expect(performance.now() - from).toBeLessThan(100);
    expect(summary).not.toContain(token.slice(4, 20));
    expect(summary.length).toBeGreaterThan(0);
    expect(summary.length).toBeLessThanOrEqual(SUMMARY_MAX);
  });
  it('keeps no file twice and four pictures at most', () => {
    order = 0;
    const events = [started('product__product'), ...[1, 1, 2, 3, 4, 5, 6].map((n) => put(url(REPO, SHA, file(n)))), completed('product__product')];
    expect(readRun(events, REPO).pictures.map((p) => p.src)).toEqual([1, 2, 3, 4].map((n) => src(REPO, SHA, file(n))));
  });
  it('drops failed operations and pictures of another repository', () => {
    order = 0;
    const events = [
      started('product__product'),
      put(url(), { ok: false }),
      put(url(), { ok: 'true' }),
      put(url('someone/else')),
      put(url(), { contentType: 'text/html' }),
      completed('product__product', 'Nothing.'),
    ];
    expect(readRun(events, REPO).pictures).toEqual([]);
  });
  it('gives nothing, without throwing, for hostile shapes', () => {
    const shapes: unknown[] = [
      null,
      undefined,
      'events',
      {},
      [null, 1, 'x', [], { event_type: 'integration_operation' }],
      [{ event_type: 'integration_operation', data: null }],
      [{ event_type: 'integration_operation', data: { operation: 'attachment.put', result: 'ok' } }],
      [{ event_type: 'integration_operation', data: { operation: 'attachment.put', result: { ok: true, result: null } } }],
      [{ event_type: 'integration_operation', data: { operation: 'attachment.put', result: { ok: true, result: { value: { attachment: [] } } } } }],
      [{ event_type: 42, data: { node: null }, step_name: {} }],
    ];
    for (const s of shapes) expect(readRun(s, REPO), JSON.stringify(s) ?? String(s)).toEqual({ pictures: [], summary: null, at: null });
  });
  it('still shows a picture when the steps cannot be read', () => {
    const events = [{ event_type: 42, data: null }, put(url())];
    expect(readRun(events, REPO).pictures).toHaveLength(1);
  });
});

// ---------------------------------------------------------------------------------------------------------------
// A ticket's check runs

const stage = (column: Stage['column'], id: string = column): Stage => ({ name: `p:${id}`, id, label: id, hint: null, column, order: 0 });
const tRun = (id: string, column: Stage['column'] | null, status = 'completed', stageId?: string): TicketRun => ({
  id,
  stage: column ? stage(column, stageId) : null,
  name: id,
  status,
  outcome: null,
  startedAt: '2026-12-13T10:00:00Z',
  completedAt: null,
  tokens: null,
});
const ids = (runs: readonly CheckRun[]): string[] => runs.map((r) => r.id);

/**
 * A ticket sent back to merge twice, as on the real factory: its Check card holds a check stage and a stage that runs
 * the app, which stores no picture and comes back after each catch-up. Made-up stage names: the console knows none.
 */
const sentBack = (): TicketRun[] => [
  tRun('build1', 'build'),
  tRun('check1', 'check', 'completed', 'look'),
  tRun('build2', 'build'),
  tRun('check2', 'check', 'completed', 'look'),
  tRun('host1', 'check', 'completed', 'run-it'),
  tRun('gate1', 'merge'),
  tRun('land1', 'merge'),
  tRun('build3', 'build'),
  tRun('catchup1', 'build'),
  tRun('host2', 'check', 'completed', 'run-it'),
  tRun('gate2', 'merge'),
  tRun('land2', 'merge'),
  tRun('build4', 'build'),
  tRun('catchup2', 'build'),
  tRun('host3', 'check', 'completed', 'run-it'),
  tRun('gate3', 'merge'),
  tRun('land3', 'merge'),
];

describe('checkRuns', () => {
  it('takes every completed run of the Check card with its stage, latest first', () => {
    const runs = [tRun('c1', 'check'), tRun('b1', 'build'), tRun('c2', 'check'), tRun('c3', 'check', 'failed'), tRun('x', null), tRun('m1', 'merge')];
    expect(checkRuns({ runs })).toEqual([
      { id: 'c2', stage: 'check' },
      { id: 'c1', stage: 'check' },
    ]);
    expect(checkRuns({ runs: [tRun('c1', 'check', 'running'), tRun('b1', 'build')] })).toEqual([]);
    expect(ids(checkRuns({ runs: sentBack() }))).toEqual(['host3', 'host2', 'host1', 'check2', 'check1']);
  });
});

describe('readingOrder', () => {
  it('reads the stages by turns before anything is learned: the check comes second, not after every host run', () => {
    expect(ids(readingOrder(checkRuns({ runs: sentBack() }), new Set()))).toEqual(['host3', 'check2', 'host2', 'check1', 'host1']);
  });
  it('reads first the runs of a stage seen to store pictures, latest first', () => {
    expect(ids(readingOrder(checkRuns({ runs: sentBack() }), new Set(['look'])))).toEqual(['check2', 'check1', 'host3', 'host2', 'host1']);
  });
  it('reads six runs at most', () => {
    const runs = Array.from({ length: 10 }, (_, i) => tRun(`c${i}`, 'check'));
    expect(ids(readingOrder(checkRuns({ runs }), new Set()))).toEqual(['c9', 'c8', 'c7', 'c6', 'c5', 'c4']);
    const mixed = [...Array.from({ length: 5 }, (_, i) => tRun(`a${i}`, 'check', 'completed', 'a')), ...Array.from({ length: 5 }, (_, i) => tRun(`b${i}`, 'check', 'completed', 'b'))];
    expect(ids(readingOrder(checkRuns({ runs: mixed }), new Set(['a'])))).toEqual(['a4', 'a3', 'a2', 'a1', 'a0', 'b4']);
  });
  it('reads a ticket with a single stage latest first', () => {
    const runs = [tRun('c1', 'check'), tRun('b1', 'build'), tRun('c2', 'check'), tRun('c3', 'check')];
    expect(ids(readingOrder(checkRuns({ runs }), new Set()))).toEqual(['c3', 'c2', 'c1']);
    expect(readingOrder([], new Set(['check']))).toEqual([]);
  });
});

describe('chooseDelivered', () => {
  const pic = (n: number): RunReading => ({ pictures: [{ src: `s${n}`, page: `p${n}` }], summary: `said ${n}`, at: n });
  const empty: RunReading = { pictures: [], summary: 'nothing', at: null };
  const all = checkRuns({ runs: sentBack() });
  const run = (id: string): CheckRun => all.find((r) => r.id === id) ?? { id, stage: 'none' };
  it('takes the first run read that has pictures', () => {
    expect(chooseDelivered([{ run: run('host3'), reading: empty }, { run: run('check2'), reading: pic(2) }, { run: run('check1'), reading: pic(1) }], all)).toEqual({
      runId: 'check2',
      pictures: pic(2).pictures,
      summary: 'said 2',
      at: 2,
      earlier: false,
    });
  });
  it('is earlier only when a later run of the same stage left no picture', () => {
    // Host runs after the check do not make the check earlier.
    expect(chooseDelivered([{ run: run('host3'), reading: null }, { run: run('check2'), reading: pic(2) }], all)?.earlier).toBe(false);
    expect(chooseDelivered([{ run: run('check2'), reading: empty }, { run: run('check1'), reading: pic(1) }], all)).toMatchObject({ runId: 'check1', earlier: true });
    expect(chooseDelivered([{ run: run('host2'), reading: pic(5) }], all)?.earlier).toBe(true);
  });
  it('gives null when no run stored any', () => {
    expect(chooseDelivered([], all)).toBeNull();
    expect(chooseDelivered([{ run: run('host3'), reading: empty }, { run: run('check2'), reading: null }], all)).toBeNull();
  });
});

// ---------------------------------------------------------------------------------------------------------------
// The Gallery's periods. Every moment is built from local date parts, so the expectations hold in any time zone;
// the zones below are then set one after the other to make sure of it, daylight-saving changes included.

const local = (y: number, m: number, d: number, h = 0, min = 0): number => new Date(y, m, d, h, min).getTime();
const merged = (uid: string, at: number | null) => ({ uid, mergedAt: at === null ? null : new Date(at).toISOString() });

function periodChecks(): void {
  // A Monday in December.
  const now = local(2026, 11, 14, 9, 30);
  expect(periodBounds('today', now)).toEqual({ from: local(2026, 11, 14), to: local(2026, 11, 15) });
  expect(periodBounds('yesterday', now)).toEqual({ from: local(2026, 11, 13), to: local(2026, 11, 14) });
  expect(periodBounds('week', now)).toEqual({ from: local(2026, 11, 8), to: local(2026, 11, 15) });
  // Across the turn of the year.
  expect(periodBounds('week', local(2027, 0, 2, 0, 1))).toEqual({ from: local(2026, 11, 27), to: local(2027, 0, 3) });
  // The day after the spring change in Europe (29 March 2026) and in the United States (8 March 2026), and after the
  // autumn ones (25 October and 1 November): yesterday is then 23 or 25 hours long where the clock changed.
  for (const [m, d] of [[2, 30], [2, 9], [9, 26], [10, 2]] as const) {
    const after = local(2026, m, d, 0, 30);
    expect(periodBounds('yesterday', after)).toEqual({ from: local(2026, m, d - 1), to: local(2026, m, d) });
    expect(periodBounds('week', after).from).toBe(local(2026, m, d - 6));
  }
  const tickets = [
    merged('old', local(2026, 11, 7, 23, 59)),
    merged('week', local(2026, 11, 8, 0, 0)),
    merged('yesterday-late', local(2026, 11, 13, 23, 59)),
    merged('today-early', local(2026, 11, 14, 0, 0)),
    merged('today', local(2026, 11, 14, 9, 0)),
    merged('never', null),
    { uid: 'odd', mergedAt: 'not a time' },
  ];
  expect(mergedIn(tickets, 'today', now).map((t) => t.uid)).toEqual(['today', 'today-early']);
  expect(mergedIn(tickets, 'yesterday', now).map((t) => t.uid)).toEqual(['yesterday-late']);
  expect(mergedIn(tickets, 'week', now).map((t) => t.uid)).toEqual(['today', 'today-early', 'yesterday-late', 'week']);
}

describe('the Gallery periods', () => {
  it('count calendar days in local time', () => {
    periodChecks();
  });
  it('hold in several time zones, across daylight-saving changes', () => {
    const before = process.env.TZ;
    try {
      for (const zone of ['Europe/Paris', 'America/New_York', 'Australia/Lord_Howe', 'Asia/Kolkata', 'Pacific/Chatham', 'UTC']) {
        process.env.TZ = zone;
        periodChecks();
      }
      // Where the clock went forward on 29 March 2026, yesterday was 23 hours long; where it went back, 25.
      process.env.TZ = 'Europe/Paris';
      const spring = periodBounds('yesterday', local(2026, 2, 30, 12));
      expect(spring.to - spring.from).toBe(23 * 3_600_000);
      const autumn = periodBounds('yesterday', local(2026, 9, 26, 12));
      expect(autumn.to - autumn.from).toBe(25 * 3_600_000);
    } finally {
      if (before === undefined) delete process.env.TZ;
      else process.env.TZ = before;
    }
  });
});
