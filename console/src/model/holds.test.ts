import { describe, expect, it } from 'vitest';
import type { HeldStart, Hold } from '../api/types';
import { readPack, type GraphInput } from './flow';
import {
  coversProject,
  coversTicket,
  holdRequest,
  holdsOnScreen,
  holdsOnTicket,
  holdViews,
  liftEffect,
  stageLabel,
  targetOf,
  touchesProject,
  waitingOnTicket,
  waitingStarts,
  waitLine,
  type Names,
} from './holds';

const P = 'acme/pack';
const graph: GraphInput = {
  groups: [
    { kind: 'intake', stages: ['triage'] },
    { kind: 'build', stages: ['plan', 'stage-build'] },
  ],
  stages: [
    { name: `${P}:triage`, display: { label: 'Triage' } },
    { name: `${P}:plan`, display: { label: 'Plan' } },
    { name: `${P}:stage-build`, display: { label: 'Build' } },
  ],
  arrows: [],
};
const names: Names = {
  projects: new Map([
    ['cb1', 'acme/palette'],
    ['cb2', 'acme/docs'],
  ]),
  pack: readPack(graph),
};

/** A made-up hold: on everything, set by a person, unless the test says otherwise. */
const hold = (over: Partial<Hold> = {}): Hold => ({
  id: 'h1',
  scope: 'installation',
  codebaseId: null,
  item: null,
  kind: 'operator',
  reason: 'Upgrade of the engine',
  by: 'operator',
  setAt: '2026-03-02T10:00:00Z',
  liftsAt: null,
  ...over,
});
/** A made-up start that waits: for the Plan stage of ticket 42 of the first project. */
const start = (over: Partial<HeldStart> = {}): HeldStart => ({
  id: 's1',
  codebaseId: 'cb1',
  item: 'issue-42',
  workflow: `${P}:plan`,
  binding: 'b1',
  heldSince: '2026-03-02T10:05:00Z',
  ...over,
});

const everything = hold({ id: 'all' });
const onProject = hold({ id: 'proj', scope: 'project', codebaseId: 'cb1', setAt: '2026-03-02T09:00:00Z' });
const onTicket = hold({ id: 'item', scope: 'item', codebaseId: 'cb1', item: 'issue-42', setAt: '2026-03-02T08:00:00Z' });
const onOtherProject = hold({ id: 'other', scope: 'project', codebaseId: 'cb2' });

describe('what a hold covers', () => {
  it('covers a project when it is on everything or on that project', () => {
    expect(coversProject(everything, 'cb1')).toBe(true);
    expect(coversProject(everything, 'cb2')).toBe(true);
    expect(coversProject(onProject, 'cb1')).toBe(true);
    expect(coversProject(onProject, 'cb2')).toBe(false);
  });
  it('does not cover a project when it is on one of its tickets, yet it belongs on that project screen', () => {
    expect(coversProject(onTicket, 'cb1')).toBe(false);
    expect(touchesProject(onTicket, 'cb1')).toBe(true);
    expect(touchesProject(onTicket, 'cb2')).toBe(false);
    expect(touchesProject(everything, 'cb2')).toBe(true);
    expect(touchesProject(onProject, 'cb2')).toBe(false);
  });
  it('covers a ticket when it is on everything, on its project, or on the ticket itself', () => {
    expect(coversTicket(everything, 'cb1', 'issue-42')).toBe(true);
    expect(coversTicket(onProject, 'cb1', 'issue-42')).toBe(true);
    expect(coversTicket(onProject, 'cb1', 'issue-7')).toBe(true);
    expect(coversTicket(onTicket, 'cb1', 'issue-42')).toBe(true);
  });
  it('leaves the other tickets of the project, and the same key in another project, alone', () => {
    expect(coversTicket(onTicket, 'cb1', 'issue-7')).toBe(false);
    expect(coversTicket(onTicket, 'cb2', 'issue-42')).toBe(false);
    expect(coversTicket(onProject, 'cb2', 'issue-42')).toBe(false);
  });
  it('shows a hold of a scope it does not know everywhere, without saying it covers a ticket', () => {
    const odd = hold({ scope: 'region' as Hold['scope'] });
    expect(touchesProject(odd, 'cb1')).toBe(true);
    expect(coversTicket(odd, 'cb1', 'issue-42')).toBe(false);
    expect(targetOf(odd, names)).toBe('Everything');
  });
});

describe('the holds on a screen', () => {
  const holds = [onTicket, onOtherProject, onProject, everything];
  it('keeps every hold when every project is on screen, the widest first', () => {
    expect(holdsOnScreen(holds, 'all').map((h) => h.id)).toEqual(['all', 'proj', 'other', 'item']);
  });
  it('keeps the holds on everything, on the project and on its tickets for one project', () => {
    expect(holdsOnScreen(holds, 'cb1').map((h) => h.id)).toEqual(['all', 'proj', 'item']);
    expect(holdsOnScreen(holds, 'cb2').map((h) => h.id)).toEqual(['all', 'other']);
  });
  it('puts the oldest first among holds as wide as each other', () => {
    const older = hold({ id: 'older', setAt: '2026-03-01T10:00:00Z' });
    expect(holdsOnScreen([everything, older], 'all').map((h) => h.id)).toEqual(['older', 'all']);
  });
  it('lists the holds on one ticket, the narrowest first', () => {
    expect(holdsOnTicket(holds, 'cb1', 'issue-42').map((h) => h.id)).toEqual(['item', 'proj', 'all']);
    expect(holdsOnTicket(holds, 'cb1', 'issue-7').map((h) => h.id)).toEqual(['proj', 'all']);
    expect(holdsOnTicket(holds, 'cb2', 'issue-42').map((h) => h.id)).toEqual(['other', 'all']);
    expect(holdsOnTicket([onTicket], 'cb1', 'issue-7')).toEqual([]);
  });
  it('names what a hold covers', () => {
    expect(targetOf(everything, names)).toBe('Everything');
    expect(targetOf(onProject, names)).toBe('palette');
    expect(targetOf(onTicket, names)).toBe('palette #42');
    expect(targetOf(hold({ scope: 'project', codebaseId: 'gone' }), names)).toBe('gone');
  });
});

describe('the starts that wait', () => {
  const held = [
    start({ id: 's2', item: 'issue-7', workflow: `${P}:stage-build`, heldSince: '2026-03-02T10:09:00Z' }),
    start({ id: 's1' }),
    start({ id: 's3', codebaseId: 'cb2', item: 'issue-3', workflow: 'other/pack:plan', heldSince: '2026-03-02T10:01:00Z' }),
  ];
  it('lists them for the project on screen, the oldest first, with the ticket, the stage and since when', () => {
    const list = waitingStarts(held, [onProject], 'cb1', names);
    expect(list.map((w) => [w.label, w.stage, w.since])).toEqual([
      ['#42', 'Plan', Date.UTC(2026, 2, 2, 10, 5)],
      ['#7', 'Build', Date.UTC(2026, 2, 2, 10, 9)],
    ]);
    expect(list[0]?.uid).toBe('cb1:issue-42');
    expect(list[0]?.project).toBe('palette');
  });
  it('lists them all when every project is on screen', () => {
    expect(waitingStarts(held, [everything], 'all', names).map((w) => w.id)).toEqual(['s3', 's1', 's2']);
  });
  it('names a stage by its own name inside the pack when the workflow comes under another pack name, and keeps a name it does not know', () => {
    expect(stageLabel(names.pack, 'other/pack:plan')).toBe('Plan');
    expect(stageLabel(names.pack, `${P}:mystery`)).toBe('mystery');
    expect(stageLabel(names.pack, 'plain')).toBe('plain');
  });
  it('lists the starts of one ticket', () => {
    expect(waitingOnTicket(held, [onProject], 'cb1', 'issue-7', names).map((w) => w.id)).toEqual(['s2']);
    expect(waitingOnTicket(held, [onProject], 'cb1', 'issue-99', names)).toEqual([]);
  });
  it('counts the holds that cover each start', () => {
    const list = waitingStarts(held, [everything, onProject, onTicket], 'cb1', names);
    expect(list.map((w) => [w.label, w.holds])).toEqual([
      ['#42', 3],
      ['#7', 2],
    ]);
  });
  it('says how many wait in plain words', () => {
    expect(waitLine(0)).toBe('No start waits');
    expect(waitLine(1)).toBe('1 start waits');
    expect(waitLine(4)).toBe('4 starts wait');
  });
});

describe('a hold with what waits behind it', () => {
  const held = [start({ id: 's1' }), start({ id: 's2', item: 'issue-7', heldSince: '2026-03-02T10:02:00Z' }), start({ id: 's3', codebaseId: 'cb2', item: 'issue-3' })];
  it('puts behind a hold on a project the starts of that project only', () => {
    const [view] = holdViews([onProject], held, 'cb1', names);
    expect(view?.target).toBe('palette');
    expect(view?.waiting.map((w) => w.id)).toEqual(['s2', 's1']);
    expect(view?.elsewhere).toBe(0);
    expect(view?.wouldRelease).toBe(2);
    expect(view?.byEngine).toBe(false);
    expect(view?.liftsAt).toBeNull();
  });
  it('puts behind a hold on a ticket the starts of that ticket only', () => {
    const [view] = holdViews([onTicket], held, 'cb1', names);
    expect(view?.waiting.map((w) => w.id)).toEqual(['s1']);
  });
  it('counts apart the starts that wait behind a hold on everything in the projects that are not on screen', () => {
    const [view] = holdViews([everything], held, 'cb1', names);
    expect(view?.waiting.map((w) => w.id)).toEqual(['s2', 's1']);
    expect(view?.elsewhere).toBe(1);
    expect(holdViews([everything], held, 'all', names)[0]?.elsewhere).toBe(0);
  });
  it('says a lift releases only the starts no other hold covers', () => {
    const views = holdViews([everything, onTicket], held, 'all', names);
    // Ticket 42 is under both holds: lifting either one leaves it held by the other.
    expect(views.find((v) => v.hold.id === 'all')?.wouldRelease).toBe(2);
    expect(views.find((v) => v.hold.id === 'item')?.wouldRelease).toBe(0);
  });
  it('counts what a lift would do over everything the hold covers, whatever the screen', () => {
    const everything = hold({ id: 'all' });
    const project = hold({ id: 'proj', scope: 'project', codebaseId: 'cb1' });
    const held = [start({ id: 'a' }), start({ id: 'b', item: 'issue-7' }), start({ id: 'c', codebaseId: 'cb2', item: 'issue-3' })];
    // Three starts wait behind the hold on everything; the two of the first project stay under their project's hold.
    expect(liftEffect(everything, [everything, project], held)).toEqual({ behind: 3, wouldRelease: 1 });
    expect(liftEffect(project, [everything, project], held)).toEqual({ behind: 2, wouldRelease: 0 });
    expect(liftEffect(project, [project], held)).toEqual({ behind: 2, wouldRelease: 2 });
    expect(liftEffect(project, [project], [])).toEqual({ behind: 0, wouldRelease: 0 });
  });
  it('reads the hold the engine set at the usage limit: it lifts by itself', () => {
    const usage = hold({ id: 'u', kind: 'usage', by: 'engine', reason: 'Usage limit reached', liftsAt: '2026-03-02T12:30:00Z' });
    const [view] = holdViews([usage], [], 'cb1', names);
    expect(view?.byEngine).toBe(true);
    expect(view?.liftsAt).toBe(Date.UTC(2026, 2, 2, 12, 30));
    expect(view?.setAt).toBe(Date.UTC(2026, 2, 2, 10, 0));
    expect(view?.waiting).toEqual([]);
  });
  it('leaves out the holds that do not belong on the screen', () => {
    expect(holdViews([onOtherProject], held, 'cb1', names)).toEqual([]);
  });
});

describe('the request that sets a hold', () => {
  it('asks for a reason, whatever the scope', () => {
    expect(holdRequest({ scope: 'installation', codebaseId: null, item: null, reason: '' })).toEqual({ missing: 'A reason is required.' });
    expect(holdRequest({ scope: 'project', codebaseId: 'cb1', item: null, reason: '   ' })).toEqual({ missing: 'A reason is required.' });
  });
  it('holds everything with the reason alone', () => {
    expect(holdRequest({ scope: 'installation', codebaseId: 'cb1', item: 'issue-42', reason: ' Upgrade ' })).toEqual({ body: { scope: 'installation', reason: 'Upgrade' } });
  });
  it('holds a project by its id', () => {
    expect(holdRequest({ scope: 'project', codebaseId: 'cb1', item: 'issue-42', reason: 'Decision pending' })).toEqual({ body: { scope: 'project', codebaseId: 'cb1', reason: 'Decision pending' } });
    expect(holdRequest({ scope: 'project', codebaseId: null, item: null, reason: 'x' })).toEqual({ missing: 'Pick the project to hold.' });
  });
  it('holds a ticket by its project and its key', () => {
    expect(holdRequest({ scope: 'item', codebaseId: 'cb1', item: 'issue-42', reason: 'Wait for the design' })).toEqual({
      body: { scope: 'item', codebaseId: 'cb1', item: 'issue-42', reason: 'Wait for the design' },
    });
    expect(holdRequest({ scope: 'item', codebaseId: 'cb1', item: null, reason: 'x' })).toEqual({ missing: 'Open the ticket to hold first.' });
  });
});
