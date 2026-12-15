// The made-up factory of `npm run dev:mock`, asked the way the console asks the engine, with no server and no browser:
// what it answers for holds, rights, identities and quality goes through the console's own models.
import { capacity } from '../model/operations';
import { Readable } from 'node:stream';
import type { IncomingMessage, ServerResponse } from 'node:http';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { mockApi } from '../../mock/server.ts';
import { readPack, toTicket, type GraphInput, type Ticket } from '../model/flow';
import { holdViews, type Names } from '../model/holds';
import { qualityView } from '../model/quality';
import { identityViews, rightsHeadline, rightsView } from '../model/rights';
import type { ApiItem, Codebase, Hold, HoldLifted, Holds, Identities, Quality, Rights } from './types';

type Handler = (req: IncomingMessage, res: ServerResponse, next: () => void) => void;
/** What the made-up factory uses of a response when it answers with JSON. */
interface Answer {
  statusCode: number;
  setHeader: (name: string, value: string) => void;
  end: (text?: string) => void;
}

// The plugin is handed a stand-in for the dev server: it keeps the handler, and the way to stop the factory's clock.
let handler: Handler | undefined;
let stop: (() => void) | undefined;
const plugin = mockApi();
const configure = plugin.configureServer as unknown as (server: unknown) => void;
configure({
  httpServer: { on: (_event: string, close: () => void) => (stop = close) },
  middlewares: { use: (fn: Handler) => (handler = fn) },
});
// Back to the first state, with the factory's own clock stopped: every run of these tests reads the same factory.
beforeAll(async () => {
  expect((await call('POST', '/api/mock/freeze')).status).toBe(200);
});
afterAll(() => stop?.());

async function call<T>(method: string, url: string, body?: unknown): Promise<{ status: number; body: T }> {
  const req = Object.assign(Readable.from(body === undefined ? [] : [Buffer.from(JSON.stringify(body))]), { method, url, headers: {} }) as unknown as IncomingMessage;
  return new Promise((resolve, reject) => {
    const res: Answer = {
      statusCode: 200,
      setHeader: () => undefined,
      end: (text) => resolve({ status: res.statusCode, body: JSON.parse(text ?? 'null') as T }),
    };
    if (!handler) return reject(new Error('the made-up factory gave no handler'));
    handler(req, res as unknown as ServerResponse, () => reject(new Error(`the made-up factory did not answer ${url}`)));
  });
}
const get = async <T>(url: string): Promise<T> => {
  const answer = await call<T>('GET', url);
  expect(answer.status, url).toBe(200);
  return answer.body;
};

async function names(): Promise<{ names: Names; ids: Record<string, string> }> {
  const codebases = await get<Codebase[]>('/api/codebases');
  const graphs = await Promise.all(['acme.software-factory'].map((pack) => get<GraphInput>(`/api/packs/${pack}/graph`)));
  const stages = new Map(graphs.flatMap((graph) => [...readPack(graph).stages]));
  return {
    names: { projects: new Map(codebases.map((c) => [c.id, c.name])), pack: { stages, backs: [] } },
    ids: Object.fromEntries(codebases.map((c) => [c.name, c.id])),
  };
}

/** The tickets of a project as a live reading builds them: the item window, with the starts that wait from the holds. */
async function ticketsOf(codebaseId: string, packKey: string): Promise<Ticket[]> {
  const codebase = (await get<Codebase[]>('/api/codebases')).find((c) => c.id === codebaseId);
  if (!codebase) throw new Error(`the made-up factory has no project ${codebaseId}`);
  const pack = readPack(await get<GraphInput>(`/api/packs/${packKey}/graph`));
  const { items } = await get<{ items: ApiItem[] }>(`/api/items/window?project=${codebaseId}`);
  const { held } = await get<Holds>('/api/holds');
  const now = Date.now();
  return items.map((it) => toTicket(codebase, it, pack, undefined, [], now, held.filter((h) => h.codebaseId === codebaseId && h.item === it.item.key)));
}

describe('the holds of the made-up factory', () => {
  it('starts with a hold a person set on a project, with two starts waiting behind it', async () => {
    const { names: n, ids } = await names();
    const read = await get<Holds>('/api/holds');
    const views = holdViews(read.holds, read.held, 'all', n);
    const operator = views.find((v) => !v.byEngine);
    expect(operator?.hold.scope).toBe('project');
    expect(operator?.hold.codebaseId).toBe(ids['acme/cloud-landing']);
    expect(operator?.target).toBe('cloud-landing');
    expect(operator?.hold.reason).not.toBe('');
    expect(operator?.hold.by).toBe('operator');
    expect(operator?.waiting.map((w) => [w.label, w.stage])).toEqual([
      ['#5', 'Build'],
      ['#6', 'Triage'],
    ]);
    expect(operator?.wouldRelease).toBe(2);
    // Each start waits since after the hold was set.
    for (const w of operator?.waiting ?? []) expect(w.since).toBeGreaterThan(operator?.setAt ?? Number.POSITIVE_INFINITY);
  });
  it('starts with a hold the engine set at the usage limit, which lifts by itself later', async () => {
    const { names: n } = await names();
    const read = await get<Holds>('/api/holds');
    const usage = holdViews(read.holds, read.held, 'all', n).find((v) => v.byEngine);
    expect(usage?.hold.kind).toBe('usage');
    expect(usage?.liftsAt).toBeGreaterThan(Date.now());
    expect(usage?.waiting.map((w) => [w.project, w.label, w.stage])).toEqual([['docs-site', '#10', 'Plan']]);
    for (const w of usage?.waiting ?? []) expect(w.since).toBeGreaterThan(usage?.setAt ?? Number.POSITIVE_INFINITY);
    // The engine lifts its own hold: a person cannot.
    const refused = await call<{ error: string }>('DELETE', `/api/holds/${usage?.hold.id ?? ''}`);
    expect(refused.status).toBe(409);
    expect((await get<Holds>('/api/holds')).holds).toHaveLength(2);
  });
  it('shows on a project only the holds that cover it', async () => {
    const { names: n, ids } = await names();
    const read = await get<Holds>('/api/holds');
    expect(holdViews(read.holds, read.held, ids['acme/palette-lab'] ?? '', n)).toEqual([]);
    expect(holdViews(read.holds, read.held, ids['acme/docs-site'] ?? '', n).map((v) => v.hold.kind)).toEqual(['usage']);
  });
  it('shows a ticket whose start waits as held where it last ran, never as going nowhere', async () => {
    const infra = await ticketsOf('mock-infra', 'acme.software-factory');
    expect(infra.map((t) => [t.label, t.state, t.rest, t.stage?.label])).toEqual([
      ['#5', 'resting', 'held', 'Plan'],
      ['#6', 'resting', 'held', 'Order'],
      ['#4', 'done', null, 'Land'],
    ]);
    const docs = await ticketsOf('mock-docs', 'acme.software-factory');
    expect(docs.filter((t) => t.rest === 'held').map((t) => t.label)).toEqual(['#10']);
    // Nothing is held on the project no hold covers.
    expect((await ticketsOf('mock-palette', 'acme.software-factory')).filter((t) => t.rest === 'held')).toEqual([]);
  });
  it('refuses a hold with no reason, and a hold on a project it does not have', async () => {
    expect((await call('POST', '/api/holds', { scope: 'installation', reason: '  ' })).status).toBe(400);
    expect((await call('POST', '/api/holds', { scope: 'project', codebaseId: 'nowhere', reason: 'x' })).status).toBe(404);
    expect((await call('POST', '/api/holds', { scope: 'item', codebaseId: 'mock-palette', reason: 'x' })).status).toBe(400);
  });
  it('sets a hold on one ticket, then lifts it', async () => {
    const set = await call<Hold>('POST', '/api/holds', { scope: 'item', codebaseId: 'mock-palette', item: 'issue-22', reason: 'Wait for the design review' });
    expect(set.status).toBe(200);
    expect(set.body).toMatchObject({ scope: 'item', codebaseId: 'mock-palette', item: 'issue-22', kind: 'operator', reason: 'Wait for the design review', liftsAt: null });
    expect((await get<Holds>('/api/holds')).holds.map((h) => h.id)).toContain(set.body.id);
    const lifted = await call<HoldLifted>('DELETE', `/api/holds/${set.body.id}`);
    expect(lifted.status).toBe(200);
    expect(lifted.body.lifted.id).toBe(set.body.id);
    expect(lifted.body.released).toBe(0);
    expect((await call('DELETE', `/api/holds/${set.body.id}`)).status).toBe(404);
  });
  it('releases the starts that waited when the hold on their project is lifted', async () => {
    const before = await get<Holds>('/api/holds');
    const operator = before.holds.find((h) => h.kind === 'operator' && h.codebaseId === 'mock-infra');
    const lifted = await call<HoldLifted>('DELETE', `/api/holds/${operator?.id ?? ''}`);
    expect(lifted.body.released).toBe(2);
    const after = await get<Holds>('/api/holds');
    expect(after.held.filter((s) => s.codebaseId === 'mock-infra')).toEqual([]);
    // The start of docs-site still waits: the usage hold covers it.
    expect(after.held.map((s) => s.item)).toEqual(['issue-10']);
    // The starts left: each ticket runs the stage it waited for.
    const infra = await ticketsOf('mock-infra', 'acme.software-factory');
    expect(infra.slice(0, 2).map((t) => [t.label, t.state, t.rest, t.stage?.label])).toEqual([
      ['#5', 'running', null, 'Build'],
      ['#6', 'running', null, 'Triage'],
    ]);
  });
});

describe('a hold over everything', () => {
  it('lets a question be answered: what the answer starts waits, then leaves at the lift', async () => {
    const set = await call<Hold>('POST', '/api/holds', { scope: 'installation', reason: 'Release freeze' });
    expect(set.body).toMatchObject({ scope: 'installation', codebaseId: null, item: null });
    const attention = await get<{ items: { kind: string; ref: string; item: { key: string } }[] }>('/api/runs/attention');
    const ask = attention.items.find((a) => a.kind === 'attention' && a.item.key === 'issue-18');
    expect((await call('POST', '/api/attention/answer', { ref: ask?.ref, choose: ['land'], text: '' })).status).toBe(200);
    const during = await get<Holds>('/api/holds');
    expect(during.held.filter((h) => h.codebaseId === 'mock-palette').map((h) => [h.item, h.workflow])).toEqual([['issue-18', 'acme/software-factory:land']]);
    const waiting = (await ticketsOf('mock-palette', 'acme.software-factory')).find((t) => t.label === '#18');
    expect([waiting?.state, waiting?.rest, waiting?.asks.length]).toEqual(['resting', 'held', 0]);
    // The hold covers every project: it shows on each of them.
    const { names: n } = await names();
    expect(holdViews(during.holds, during.held, 'mock-palette', n).map((v) => [v.hold.scope, v.waiting.length, v.elsewhere])).toEqual([['installation', 1, 1]]);
    const lifted = await call<HoldLifted>('DELETE', `/api/holds/${set.body.id}`);
    // Only the start no other hold covers leaves: the one of docs-site stays behind the usage hold.
    expect(lifted.body.released).toBe(1);
    const after = (await ticketsOf('mock-palette', 'acme.software-factory')).find((t) => t.label === '#18');
    expect([after?.state, after?.rest, after?.stage?.label]).toEqual(['running', null, 'Land']);
  });
});

describe('the rights of the made-up factory', () => {
  it('lists the stages and steps of the software pack, with one step limited to Read, Grep and Glob', async () => {
    const { names: n } = await names();
    const rights = await get<Rights>('/api/rights?codebaseId=mock-palette');
    const identities = await get<Identities>('/api/identities?codebaseId=mock-palette');
    expect(identities.identities).toEqual([]);
    const view = rightsView(rights, identities.identities, n.pack);
    expect(view.stages.map((s) => s.label)).toEqual(['Order', 'Triage', 'Link', 'Plan', 'Build', 'Review', 'Run it', 'Land gate', 'Land', 'Drop or reshape']);
    const limited = view.stages.flatMap((s) => s.steps).filter((s) => s.allowed.join() === 'Read,Grep,Glob');
    expect(limited.map((s) => s.id)).toEqual(['review__review']);
    expect(view.counts).toMatchObject({ stages: 10, steps: 27, agents: 12, withIdentity: 0, warnings: 0 });
    expect(rightsHeadline(view.counts)).toBe('2 steps have every tool, none receives an identity');
    expect(view.stages.flatMap((s) => s.steps).filter((s) => s.everyTool).map((s) => s.id)).toEqual(['build__build', 'tests__tests']);
    // Every kind of step is there: agents, scripts and shell lines.
    expect(new Set(view.stages.flatMap((s) => s.steps).map((s) => s.kindLabel))).toEqual(new Set(['Agent', 'Script', 'Shell']));
  });
  it('gives the infrastructure project two identities: one that reads, one that writes and waits for approval', async () => {
    const { names: n } = await names();
    const rights = await get<Rights>('/api/rights?codebaseId=mock-infra');
    const { identities } = await get<Identities>('/api/identities?codebaseId=mock-infra');
    const view = rightsView(rights, identities, n.pack);
    expect(view.stages.map((s) => s.label)).toEqual(['Order', 'Triage', 'Link', 'Plan', 'Build', 'Review', 'Run it', 'Land gate', 'Land', 'Drop or reshape']);
    expect(rightsHeadline(view.counts)).toBe('2 steps have every tool, 3 receive an identity');
    expect(view.counts.warnings).toBe(0);
    expect(identityViews(identities, view.stages).map((i) => [i.name, i.access, i.asks, i.secretPresent, i.receivedBy.map((by) => `${by.stage}/${by.step}`)])).toEqual([
      ['azure-plan', 'read', false, true, ['Plan/Plan', 'Review/Tests']],
      ['azure-apply', 'write', true, true, ['Land/Merge']],
    ]);
    // The last use names a run of a step that receives the identity.
    expect(identities.map((i) => [i.name, i.lastUsedBy?.runId, i.lastUsedBy?.node])).toEqual([
      ['azure-plan', 'run-mock-infra-5-3', 'plan__plan'],
      ['azure-apply', 'run-mock-infra-4-8', 'merge'],
    ]);
    for (const identity of identities) expect(Date.parse(identity.lastUsedAt ?? '')).toBeLessThan(Date.now());
    // Never a value: an identity carries its name, what it may do and whether its secret is there, and nothing else.
    for (const identity of identities) expect(Object.keys(identity).sort()).toEqual(['access', 'approval', 'kind', 'lastUsedAt', 'lastUsedBy', 'name', 'secretPresent']);
  });
  it('answers 404 for a project it does not have', async () => {
    expect((await call('GET', '/api/rights?codebaseId=nowhere')).status).toBe(404);
    expect((await call('GET', '/api/identities?codebaseId=nowhere')).status).toBe(404);
  });
});

describe('the quality figures of the made-up factory', () => {
  const tile = (figures: { key: string; text: string; rows: unknown[] | null }[], key: string) => figures.find((f) => f.key === key);

  it('counts one figure as not read, and never shows it as zero', async () => {
    const view = qualityView(await get<Quality>('/api/quality?codebaseId=mock-palette'));
    expect(view.project).toBe('acme/palette-lab');
    expect(view.since).toBe('the start');
    expect(view.headline).toBe('10 of 14 merged changes had nothing against them later');
    expect(tile(view.approvals.figures, 'bug')?.text).toBe('not read');
    expect(tile(view.approvals.figures, 'bug')?.rows).toBeNull();
    expect(tile(view.approvals.figures, 'revert')?.text).toBe('1');
    expect(view.approvals.caveat).toBe('Bug issues were not read: a change with nothing against it here may still have one.');
    expect(tile(view.approvals.figures, 'held')?.rows).toHaveLength(4);
  });
  it('gives the gate its asks by line, the answers, and where the gate and its program differed', async () => {
    const quality = await get<Quality>('/api/quality?codebaseId=mock-palette');
    const view = qualityView(quality);
    expect(quality.gate.decisions).toBe(quality.gate.land + quality.gate.ask);
    expect(Object.values(quality.gate.answers).reduce((a, b) => a + b, 0)).toBe(quality.gate.ask);
    expect(view.gate.lines[0]).toMatchObject({ line: 'size and reach', alwaysLand: true });
    expect(tile(view.gate.figures, 'passed')?.rows).toHaveLength(1);
    expect(tile(view.gate.figures, 'failed')?.rows).toHaveLength(1);
    expect(tile(view.gate.figures, 'missed')?.rows).toHaveLength(1);
    expect(quality.gate.decisions).toBe(quality.gate.compared_with_the_program + quality.gate.before_the_program + quality.gate.program_not_followed.length);
    expect(tile(view.findings.figures, 'not-followed')?.rows).toHaveLength(2);
  });
  it('reads every project when none is named: a figure one repository did not give is not read for all', async () => {
    const all = await get<Quality>('/api/quality');
    expect(all.project).toBe('every project');
    expect(all.approvals.merged).toBe(14 + 8 + 4);
    expect(all.approvals.named_by_a_bug_issue).toBe('not read');
    expect((await get<Quality>('/api/quality?codebaseId=mock-docs')).approvals.named_by_a_bug_issue).toBe(0);
  });
  it('counts from a day on when one is given', async () => {
    const day = new Date(Date.now() - 7 * 24 * 3_600_000).toISOString().slice(0, 10);
    const recent = await get<Quality>(`/api/quality?codebaseId=mock-palette&since=${day}`);
    expect(recent.since).toBe(day);
    // The four merged tickets on the flow are from the last five days; the older ones are from before.
    expect(recent.approvals.merged).toBe(4);
    expect(recent.gate.before_the_program).toBe(0);
    expect((await call('GET', '/api/quality?since=yesterday')).status).toBe(400);
  });
});

it('reads engine-wide capacity for the queue', async () => {
  const { status, body } = await call('GET', '/api/health');
  expect(status).toBe(200);
  expect(capacity(body)).toMatchObject({ active: expect.any(Number), queued: expect.any(Number), limit: 8 });
});
it('does not turn a failed or incomplete reading into free slots', () => {
  for (const bad of [null, {}, { status: 'ok' }, { status: 'ok', concurrency: { active: -1, maxConcurrent: 2, queuedTotal: 0 } }]) {
    expect(capacity(bad)).toBeNull();
  }
});
