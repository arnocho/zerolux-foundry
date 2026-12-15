import { afterEach, describe, expect, it, vi } from 'vitest';
import { api, ApiError, segment } from './client';
import { within } from './live';

const answers = (...list: { status?: number; body: string }[]) => {
  const fetch = vi.fn(async (_path: string, _init?: RequestInit) => {
    const next = list.shift();
    if (!next) throw new Error('no more answers');
    return new Response(next.body, { status: next.status ?? 200 });
  });
  vi.stubGlobal('fetch', fetch);
  return fetch;
};
const json = (v: unknown) => JSON.stringify(v);

afterEach(() => vi.unstubAllGlobals());

describe('the API client', () => {
  it('reads the items page after page and says nothing is missing when the last page comes', async () => {
    const fetch = answers({ body: json({ items: [{ a: 1 }], next: 'c2' }) }, { body: json({ items: [{ a: 2 }], next: null }) });
    const read = await api.items('cb 1');
    expect(read.items).toHaveLength(2);
    expect(read.more).toBe(false);
    expect(fetch.mock.calls.map((c) => c[0])).toEqual(['/api/items/window?project=cb+1', '/api/items/window?project=cb+1&after=c2']);
  });
  it('says so when the engine has more pages than it reads', async () => {
    answers(...Array.from({ length: 6 }, (_, i) => ({ body: json({ items: [{ a: i }], next: `c${i}` }) })));
    const read = await api.items('cb1');
    expect(read.items).toHaveLength(6);
    expect(read.more).toBe(true);
  });
  it('takes an empty answer as a success', async () => {
    answers({ status: 201, body: '' });
    await expect(api.end({ project: 'acme/p', key: 'issue-1', reason: 'done' })).resolves.toBeNull();
  });
  it('adds a project by its address and gives the project the engine made', async () => {
    const fetch = answers({ status: 201, body: json({ id: 'cb9', name: 'acme/palette-lab' }) });
    const made = await api.addCodebase({ url: 'https://github.com/acme/palette-lab', base_branch: null });
    expect(made.id).toBe('cb9');
    const [path, init] = fetch.mock.calls[0] ?? [];
    expect(path).toBe('/api/codebases');
    expect(init?.method).toBe('POST');
    expect(init?.body).toBe(json({ url: 'https://github.com/acme/palette-lab', base_branch: null }));
  });
  it("gives the engine's own words when it refuses", async () => {
    answers({ status: 409, body: json({ error: 'A run still works on this item' }) });
    await expect(api.cancel('run-1')).rejects.toThrow('A run still works on this item');
  });
  it('says the engine does not answer when what stands in front of it fails without a word', async () => {
    answers({ status: 502, body: '' });
    await expect(api.attention()).rejects.toThrow('The engine does not answer.');
    vi.stubGlobal('fetch', vi.fn(async () => Promise.reject(new TypeError('network'))));
    await expect(api.attention()).rejects.toThrow('The engine does not answer.');
  });
  it('refuses a page served where JSON was due', async () => {
    answers({ body: '<!doctype html><html></html>' });
    await expect(api.codebases()).rejects.toBeInstanceOf(ApiError);
  });
  it('posts an answer as JSON', async () => {
    const fetch = answers({ body: json({ ref: 'a1', action: 'answer', continues: true }) });
    await api.answer({ ref: 'a1', choose: ['land'] });
    const init = fetch.mock.calls[0]?.[1];
    expect(init?.method).toBe('POST');
    expect(init?.body).toBe('{"ref":"a1","choose":["land"]}');
  });
  it('never puts in a path an id a browser would fold away or that the engine would not give', async () => {
    const fetch = answers();
    for (const id of ['.', '..', '', 'a/b', '../x', 'a b', 'a?b', 'a#b', '%2e%2e']) {
      expect(() => segment(id)).toThrow(ApiError);
      await expect(Promise.resolve().then(() => api.cancel(id))).rejects.toBeInstanceOf(ApiError);
    }
    expect(fetch).not.toHaveBeenCalled();
    expect(segment('acme.software-factory')).toBe('acme.software-factory');
    expect(segment('0f3c9a2e-11aa-4c7e-9b1d-2f6f5f3f8a10')).toBe('0f3c9a2e-11aa-4c7e-9b1d-2f6f5f3f8a10');
    expect(segment('sql:3223')).toBe('sql%3A3223');
  });
  it('reads a run and its events by its id', async () => {
    const fetch = answers({ body: json({ run: { id: 'run-1' }, events: [] }) });
    const detail = await api.run('run-1');
    expect(detail.run.id).toBe('run-1');
    const [path, init] = fetch.mock.calls[0] ?? [];
    expect(path).toBe('/api/workflows/runs/run-1');
    expect(init?.method).toBe('GET');
  });
  it("reads a step's provider events, all of them or only those after a cursor", async () => {
    const fetch = answers({ body: json({ events: [] }) }, { body: json({ events: [] }) });
    await api.providerEvents('run-1', 'product__product');
    await api.providerEvents('run-1', 'product__product', { attemptId: 'att 1', afterSeq: 12 });
    expect(fetch.mock.calls.map((c) => c[0])).toEqual([
      '/api/workflows/runs/run-1/provider-events?step=product__product',
      '/api/workflows/runs/run-1/provider-events?step=product__product&attemptId=att+1&afterSeq=12',
    ]);
    expect(fetch.mock.calls.every((c) => c[1]?.method === 'GET')).toBe(true);
  });
  it('reads the holds, sets one and lifts one by its id', async () => {
    const hold = { id: 'h-1', scope: 'project', codebaseId: 'cb1', item: null, kind: 'operator', reason: 'Upgrade', by: 'operator', setAt: '2026-03-02T10:00:00Z', liftsAt: null };
    const fetch = answers({ body: json({ holds: [hold], held: [] }) }, { body: json(hold) }, { body: json({ lifted: hold, released: 2 }) });
    expect((await api.holds()).holds).toHaveLength(1);
    expect((await api.setHold({ scope: 'project', codebaseId: 'cb1', reason: 'Upgrade' })).id).toBe('h-1');
    expect((await api.liftHold('h-1')).released).toBe(2);
    expect(fetch.mock.calls.map((c) => [c[1]?.method, c[0]])).toEqual([
      ['GET', '/api/holds'],
      ['POST', '/api/holds'],
      ['DELETE', '/api/holds/h-1'],
    ]);
    expect(fetch.mock.calls[1]?.[1]?.body).toBe('{"scope":"project","codebaseId":"cb1","reason":"Upgrade"}');
    // A lift carries no body: the id in the path says it all.
    expect(fetch.mock.calls[2]?.[1]?.body).toBeUndefined();
  });
  it('never lifts a hold whose id would change the path', async () => {
    const fetch = answers();
    await expect(Promise.resolve().then(() => api.liftHold('../holds'))).rejects.toBeInstanceOf(ApiError);
    expect(fetch).not.toHaveBeenCalled();
  });
  it('reads the rights and the identities of one project', async () => {
    const fetch = answers({ body: json({ workflows: [] }) }, { body: json({ identities: [] }) });
    await api.rights('cb 1');
    await api.identities('cb 1');
    expect(fetch.mock.calls.map((c) => c[0])).toEqual(['/api/rights?codebaseId=cb+1', '/api/identities?codebaseId=cb+1']);
    expect(fetch.mock.calls.every((c) => c[1]?.method === 'GET')).toBe(true);
  });
  it('reads the quality figures of every project, of one project, from a day on', async () => {
    const fetch = answers({ body: json({}) }, { body: json({}) }, { body: json({}) });
    await api.quality({});
    await api.quality({ codebaseId: 'cb1' });
    await api.quality({ codebaseId: 'cb1', since: '2026-02-01' });
    expect(fetch.mock.calls.map((c) => c[0])).toEqual(['/api/quality', '/api/quality?codebaseId=cb1', '/api/quality?codebaseId=cb1&since=2026-02-01']);
  });
  it('sends nothing for a run id the engine would not give', async () => {
    const fetch = answers();
    await expect(Promise.resolve().then(() => api.run('../x'))).rejects.toBeInstanceOf(ApiError);
    await expect(Promise.resolve().then(() => api.providerEvents('a/b', 'base'))).rejects.toBeInstanceOf(ApiError);
    expect(fetch).not.toHaveBeenCalled();
  });
});

describe('within', () => {
  const never = (signal: AbortSignal) =>
    new Promise<never>((_, reject) => signal.addEventListener('abort', () => reject(new DOMException('stopped', 'AbortError'))));

  it('hands back what the call answers in time', async () => {
    await expect(within(1000, new AbortController().signal, async () => 'read')).resolves.toBe('read');
  });
  it('gives up a call that lasts too long, as an unanswered one', async () => {
    const outer = new AbortController();
    const failure = await within(20, outer.signal, never).catch((e: unknown) => e);
    expect(failure).toBeInstanceOf(ApiError);
    expect((failure as ApiError).message).toBe('The engine takes too long to answer.');
  });
  it('lets a stop from outside stay a stop', async () => {
    const outer = new AbortController();
    const pending = within(1000, outer.signal, never).catch((e: unknown) => e);
    outer.abort();
    const failure = await pending;
    expect(failure).toBeInstanceOf(DOMException);
    expect((failure as DOMException).name).toBe('AbortError');
  });
  it('does not start waiting on a call when the page is already gone', async () => {
    const outer = new AbortController();
    outer.abort();
    const failure = await within(1000, outer.signal, async (signal) => {
      if (signal.aborted) throw new DOMException('stopped', 'AbortError');
      return 'read';
    }).catch((e: unknown) => e);
    expect((failure as DOMException).name).toBe('AbortError');
  });
});
