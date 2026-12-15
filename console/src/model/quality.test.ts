import { describe, expect, it } from 'vitest';
import type { Quality } from '../api/types';
import { figure, figureText, qualityHeadline, qualityView, share, sinceDay, ticketOfRow } from './quality';

/** Made-up figures in the shape of the quality program's JSON: two of nine merged changes have something against them. */
const quality = (over: { approvals?: Partial<Quality['approvals']>; findings?: Partial<Quality['findings']>; gate?: Partial<Quality['gate']> } = {}): Quality => ({
  project: 'acme/palette',
  since: '2026-02-01',
  approvals: {
    merged: 9,
    nothing_against: 7,
    left_the_branch_red: 1,
    defect_filed_at_landing: 1,
    landing_not_checked_yet: 1,
    reverted: 0,
    named_by_a_bug_issue: 'not read',
    which: [
      {
        item: 'issue-12',
        change: 'https://github.com/acme/palette/pull/112',
        merged: '2026-02-20 09:51:43',
        repo: 'acme/palette',
        against: [
          { kind: 'branch', what: 'the landed check ended `red`' },
          { kind: 'defect', what: 'Export drops the last swatch' },
        ],
      },
      {
        item: 'issue-15',
        change: 'https://github.com/acme/palette/pull/115',
        merged: '2026-02-22T14:00:00Z',
        repo: 'acme/palette',
        against: [{ kind: 'unchecked', what: 'its landed check has not finished' }],
      },
    ],
    ...over.approvals,
  },
  findings: {
    check_rounds: 14,
    approved: 9,
    sent_back: 5,
    followed_by_another_commit: 4,
    then_approved: 3,
    not_followed: [{ item: 'issue-19', at: '2026-02-25 16:12:00', then: 'no later round' }],
    ...over.findings,
  },
  gate: {
    decisions: 10,
    land: 6,
    ask: 4,
    answers: { 'send-back': 1, land: 2, waiting: 1 },
    asks_by_line: { tests: { asks: 1, answered_land: 0 }, 'size and reach': { asks: 2, answered_land: 2 }, 'no line named': { asks: 1, answered_land: 0 } },
    said_land_then_behind: 1,
    compared_with_the_program: 6,
    gate_passed_what_the_program_did_not: [{ line: 'tests', how: 'the gate passed a line the program did not', program: 'no test run on the last commit', item: 'issue-12', at: '2026-02-20 09:40:00', run: 'run-77' }],
    gate_failed_what_the_program_holds: [],
    program_not_followed: [{ item: 'issue-9', at: '2026-02-18 11:00:00', run: 'run-60', how: 'not run' }],
    before_the_program: 3,
    ...over.gate,
  },
});

describe('a figure', () => {
  it('is a count when the engine sent one', () => {
    expect(figure(0)).toEqual({ read: true, value: 0 });
    expect(figure(12)).toEqual({ read: true, value: 12 });
    expect(figureText(figure(12))).toBe('12');
  });
  it('is not read, never zero, for the words `not read` and for anything that is no count', () => {
    for (const raw of ['not read', undefined, null, '', '3', Number.NaN, -1, 2.5, {}, []]) {
      expect(figure(raw)).toEqual({ read: false });
      expect(figureText(figure(raw))).toBe('not read');
    }
  });
  it('says a share as the quality program does, and nothing of a side that was not read', () => {
    expect(share(figure(7), figure(9))).toBe('7 of 9 (78 %)');
    expect(share(figure(0), figure(0))).toBe('none yet');
    expect(share(figure('not read'), figure(9))).toBe('not read');
    expect(share(figure(7), figure('not read'))).toBe('not read');
  });
});

describe('approvals that held', () => {
  const view = qualityView(quality());
  const tile = (key: string) => view.approvals.figures.find((f) => f.key === key);

  it('leads with how many merged changes had nothing against them', () => {
    expect(view.headline).toBe('7 of 9 merged changes had nothing against them later');
    expect(tile('held')?.text).toBe('7 of 9 (78 %)');
    expect(tile('held')?.note).toBe('of 9 merged changes');
    expect(view.project).toBe('acme/palette');
    expect(view.since).toBe('2026-02-01');
  });
  it('puts behind the share the changes with something against them, each with all that stands against it', () => {
    expect(tile('held')?.rows?.map((r) => [r.label, r.text])).toEqual([
      ['#12', 'the landed check ended `red`; Export drops the last swatch'],
      ['#15', 'its landed check has not finished'],
    ]);
    expect(tile('held')?.rows?.[0]?.change).toBe('https://github.com/acme/palette/pull/112');
    expect(tile('held')?.rows?.[0]?.repo).toBe('acme/palette');
  });
  it('puts behind each figure only the changes it counts, with what it counts against them', () => {
    expect(tile('branch')?.text).toBe('1');
    expect(tile('branch')?.rows?.map((r) => [r.label, r.text])).toEqual([['#12', 'the landed check ended `red`']]);
    expect(tile('defect')?.rows?.map((r) => [r.label, r.text])).toEqual([['#12', 'Export drops the last swatch']]);
    expect(tile('unchecked')?.rows?.map((r) => r.label)).toEqual(['#15']);
    expect(tile('revert')?.text).toBe('0');
    expect(tile('revert')?.rows).toEqual([]);
  });
  it('shows a figure that was not read as not read, with no list and no zero', () => {
    const bug = tile('bug');
    expect(bug?.text).toBe('not read');
    expect(bug?.read).toBe(false);
    expect(bug?.rows).toBeNull();
    expect(bug?.note).toContain('This is not a zero.');
    expect(view.approvals.caveat).toBe('Bug issues were not read: a change with nothing against it here may still have one.');
  });
  it('names both when neither reverts nor bug issues were read, and says nothing when both were', () => {
    expect(qualityView(quality({ approvals: { reverted: 'not read' } })).approvals.caveat).toBe('Reverts and bug issues were not read: a change with nothing against it here may still have one.');
    expect(qualityView(quality({ approvals: { named_by_a_bug_issue: 2 } })).approvals.caveat).toBeNull();
  });
  it('marks a count of things that went wrong only when it is above zero', () => {
    expect(tile('branch')?.tone).toBe('bad');
    expect(tile('revert')?.tone).toBe('plain');
    expect(tile('bug')?.tone).toBe('plain');
  });
  it('reads a time the quality program wrote without a zone as UTC, and a full one as it is', () => {
    expect(tile('held')?.rows?.[0]?.at).toBe(Date.UTC(2026, 1, 20, 9, 51, 43));
    expect(tile('held')?.rows?.[1]?.at).toBe(Date.UTC(2026, 1, 22, 14));
  });
  it('words the headline for none, one, and what was not read', () => {
    const a = quality().approvals;
    expect(qualityHeadline({ ...a, merged: 0, nothing_against: 0 })).toBe('No merged change to count yet');
    expect(qualityHeadline({ ...a, merged: 1, nothing_against: 1 })).toBe('The 1 merged change had nothing against it later');
    expect(qualityHeadline({ ...a, merged: 1, nothing_against: 0 })).toBe('The 1 merged change has something against it');
    expect(qualityHeadline({ ...a, merged: 'not read' as unknown as number })).toBe('The merged changes were not read');
  });
});

describe('findings acted on', () => {
  const view = qualityView(quality());
  const tile = (key: string) => view.findings.figures.find((f) => f.key === key);
  it('counts the rounds, and how many sent-back changes were read again on another commit', () => {
    expect(tile('rounds')?.text).toBe('14');
    expect(tile('rounds')?.note).toBe('9 approved, 5 sent the change back');
    expect(tile('followed')?.text).toBe('4 of 5 (80 %)');
    expect(tile('followed')?.note).toBe('3 approved on that next round');
  });
  it('lists the rounds nothing followed', () => {
    expect(tile('not-followed')?.text).toBe('1');
    expect(tile('not-followed')?.rows?.map((r) => [r.label, r.text, r.at])).toEqual([['#19', 'Sent back, no later round', Date.UTC(2026, 1, 25, 16, 12)]]);
  });
});

describe('the gate', () => {
  const view = qualityView(quality());
  const tile = (key: string) => view.gate.figures.find((f) => f.key === key);
  it('counts its decisions and what was answered, the most frequent answer first', () => {
    expect(tile('decisions')?.text).toBe('10');
    expect(tile('decisions')?.note).toBe('6 land, 4 ask');
    expect(view.gate.answers.map((a) => [a.answer, figureText(a.count)])).toEqual([
      ['land', '2'],
      ['send-back', '1'],
      ['waiting', '1'],
    ]);
  });
  it('lists the lines it asked on, the most asked first, and marks a line whose asks were all answered land', () => {
    expect(view.gate.lines.map((l) => [l.line, figureText(l.asks), figureText(l.answeredLand), l.alwaysLand])).toEqual([
      ['size and reach', '2', '2', true],
      ['tests', '1', '0', false],
      ['no line named', '1', '0', false],
    ]);
  });
  it('lists where the gate and its program differed, with the line, the reason and the run', () => {
    expect(tile('passed')?.text).toBe('1');
    expect(tile('passed')?.tone).toBe('bad');
    expect(tile('passed')?.rows?.map((r) => [r.label, r.text, r.detail, r.run])).toEqual([['#12', 'tests', 'no test run on the last commit', 'run-77']]);
    expect(tile('failed')?.text).toBe('0');
    expect(tile('failed')?.rows).toEqual([]);
  });
  it('lists the gate runs that did not follow the rule of the program', () => {
    expect(tile('missed')?.rows?.map((r) => [r.label, r.text, r.run])).toEqual([['#9', 'The program: not run', 'run-60']]);
  });
  it('says how many gate runs were compared, and how many came before the program', () => {
    expect(tile('compared')?.text).toBe('6');
    expect(tile('compared')?.note).toBe('3 gate runs came before the program');
    expect(tile('behind')?.text).toBe('1');
    expect(tile('behind')?.rows).toBeNull();
  });
  it('shows a gate figure the engine could not give as not read', () => {
    const odd = qualityView(quality({ gate: { said_land_then_behind: 'not read' as unknown as number } }));
    expect(odd.gate.figures.find((f) => f.key === 'behind')?.text).toBe('not read');
  });
});

describe('the ticket a row is about', () => {
  const projects = [
    { id: 'cb1', path: 'acme/palette' },
    { id: 'cb2', path: 'acme/docs' },
  ];
  const uids = new Set(['cb1:issue-12', 'cb2:issue-12', 'cb1:issue-19']);
  const runs = new Map([['run-gate-7', 'cb2:issue-12']]);
  it('is the ticket of the project on screen, when the flow has it', () => {
    expect(ticketOfRow({ item: 'issue-12', repo: null, run: null }, 'cb1', projects, uids)).toBe('cb1:issue-12');
    expect(ticketOfRow({ item: 'issue-99', repo: null, run: null }, 'cb1', projects, uids)).toBeNull();
  });
  it('is found by the repository when every project is on screen', () => {
    expect(ticketOfRow({ item: 'issue-12', repo: 'Acme/Docs', run: null }, 'all', projects, uids)).toBe('cb2:issue-12');
    expect(ticketOfRow({ item: 'issue-12', repo: 'acme/elsewhere', run: null }, 'all', projects, uids)).toBeNull();
  });
  it('is not guessed when every project is on screen and the row names no repository', () => {
    // Two projects have a ticket of that key.
    expect(ticketOfRow({ item: 'issue-12', repo: null, run: null }, 'all', projects, uids)).toBeNull();
    // One project has it on the flow, and the row may still be about the other project's ticket, which the flow lost.
    expect(ticketOfRow({ item: 'issue-19', repo: null, run: null }, 'all', projects, uids)).toBeNull();
    expect(ticketOfRow({ item: '', repo: null, run: null }, 'all', projects, uids)).toBeNull();
  });
  it('is the ticket of the gate run the row names, when the flow has that run', () => {
    expect(ticketOfRow({ item: 'issue-12', repo: null, run: 'run-gate-7' }, 'all', projects, uids, runs)).toBe('cb2:issue-12');
    // A run the flow does not have says nothing: the other rules apply.
    expect(ticketOfRow({ item: 'issue-12', repo: null, run: 'run-gone' }, 'all', projects, uids, runs)).toBeNull();
    expect(ticketOfRow({ item: 'issue-12', repo: null, run: 'run-gone' }, 'cb1', projects, uids, runs)).toBe('cb1:issue-12');
  });
  it('is the ticket of the only project, when the engine has one', () => {
    expect(ticketOfRow({ item: 'issue-19', repo: null, run: null }, 'all', projects.slice(0, 1), uids)).toBe('cb1:issue-19');
  });
});

describe('the day to count from', () => {
  it('takes a real day as YYYY-MM-DD and nothing else', () => {
    expect(sinceDay('2026-02-01')).toBe('2026-02-01');
    expect(sinceDay(' 2026-02-01 ')).toBe('2026-02-01');
    expect(sinceDay('')).toBeUndefined();
    expect(sinceDay('2026-02-30')).toBeUndefined();
    expect(sinceDay('2026-13-01')).toBeUndefined();
    expect(sinceDay('01/02/2026')).toBeUndefined();
  });
});
