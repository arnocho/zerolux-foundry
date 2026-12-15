// Quality: whether the checks and the land gate decided well, as the factory's quality program counts it.
// Pure functions: they turn the figures the engine answers into what the page shows, each figure with the list behind it.
import type { Quality } from '../api/types';
import { itemLabel, ticketUid } from './flow';
import { engineTime } from './runs';

/** A figure as the page shows it: a count, or not read. What was not read is never shown as zero. */
export type Figure = { read: true; value: number } | { read: false };

export const NOT_READ = 'not read';

/** A count the engine sent, or not read for anything that is no count: the words `not read`, a missing field, a broken number. */
export function figure(raw: unknown): Figure {
  return typeof raw === 'number' && Number.isInteger(raw) && raw >= 0 ? { read: true, value: raw } : { read: false };
}

export const figureText = (f: Figure): string => (f.read ? String(f.value) : NOT_READ);

/** `9 of 11 (82 %)`, `none yet` for a whole of zero, `not read` when either side was not read. */
export function share(part: Figure, whole: Figure): string {
  if (!part.read || !whole.read) return NOT_READ;
  if (whole.value === 0) return 'none yet';
  return `${part.value} of ${whole.value} (${Math.round((100 * part.value) / whole.value)} %)`;
}

/** One line of the list behind a figure. */
export interface Row {
  /** Its place in its list: lists can name the same ticket twice. */
  id: string;
  /** The ticket's key as the engine names it, and its label. */
  item: string;
  label: string;
  /** The repository as `owner/name`, when the row says. */
  repo: string | null;
  /** When it happened, in milliseconds, or null when the text names no moment. */
  at: number | null;
  text: string;
  /** A second line: why the program said what it said. */
  detail: string | null;
  /** The address of the change as the engine gave it: the page checks it before it links to it. */
  change: string | null;
  /** The gate run the row is about. */
  run: string | null;
}

/** `bad` marks a count of things that went wrong when it is above zero. */
export type Tone = 'plain' | 'bad';

export interface FigureView {
  key: string;
  label: string;
  /** What the tile shows large: a count, a share, or `not read`. */
  text: string;
  /** False when the figure was not read: the tile says so, and it is not a zero. */
  read: boolean;
  note: string | null;
  /** The list behind the figure; null when the figures carry none for it. */
  rows: Row[] | null;
  /** What that list holds, when it is not what the figure counts. */
  listLabel?: string;
  tone: Tone;
}

export interface AnswerCount {
  answer: string;
  count: Figure;
}

export interface LineAsks {
  line: string;
  asks: Figure;
  answeredLand: Figure;
  /** True when every ask on the line was answered `land`: a line that asks for nothing. */
  alwaysLand: boolean;
}

export interface QualityView {
  /** The project the figures are about, and the first day counted, as the engine words them. */
  project: string;
  since: string;
  /** The line the page leads with. */
  headline: string;
  approvals: { figures: FigureView[]; caveat: string | null };
  findings: { figures: FigureView[] };
  gate: { figures: FigureView[]; answers: AnswerCount[]; lines: LineAsks[] };
}

const UNREAD_NOTE = 'Not read: GitHub was left out, did not answer, or lists more than is read. This is not a zero.';

const list = <T>(value: readonly T[] | null | undefined): readonly T[] => (Array.isArray(value) ? value : []);
const text = (value: unknown): string => (typeof value === 'string' ? value : '');
const plural = (n: number, one: string, many: string): string => (n === 1 ? `1 ${one}` : `${n} ${many}`);

function counted(key: string, label: string, raw: unknown, rows: Row[] | null, note: string | null = null, against = false): FigureView {
  const f = figure(raw);
  return { key, label, text: figureText(f), read: f.read, note: f.read ? note : UNREAD_NOTE, rows: f.read ? rows : null, tone: against && f.read && f.value > 0 ? 'bad' : 'plain' };
}

type Merged = Quality['approvals']['which'][number];

function approvalsOf(a: Quality['approvals']): QualityView['approvals'] {
  const which = list(a.which);
  const rowsOf = (kind: Merged['against'][number]['kind'] | null): Row[] =>
    which.flatMap((merge, index): Row[] => {
      const against = list(merge.against).filter((entry) => kind === null || entry.kind === kind);
      if (against.length === 0) return [];
      return [
        {
          id: `${kind ?? 'all'}-${index}`,
          item: text(merge.item),
          label: itemLabel(text(merge.item)),
          repo: text(merge.repo) || null,
          at: engineTime(merge.merged),
          text: against.map((entry) => text(entry.what)).filter(Boolean).join('; '),
          detail: null,
          change: text(merge.change) || null,
          run: null,
        },
      ];
    });
  const merged = figure(a.merged);
  const held = figure(a.nothing_against);
  const unread = [figure(a.reverted).read ? null : 'reverts', figure(a.named_by_a_bug_issue).read ? null : 'bug issues'].filter((x): x is string => x !== null);
  const caveat = unread.length === 0 ? null : `${unread.join(' and ').replace(/^./, (c) => c.toUpperCase())} were not read: a change with nothing against it here may still have one.`;
  return {
    figures: [
      {
        key: 'held',
        label: 'Nothing against them later',
        text: share(held, merged),
        read: held.read && merged.read,
        note: merged.read ? `of ${plural(merged.value, 'merged change', 'merged changes')}` : null,
        rows: rowsOf(null),
        // The figure counts the changes that held; the list names the others.
        listLabel: 'Something against them, or not checked yet',
        tone: 'plain',
      },
      counted('branch', 'Left the landing branch red', a.left_the_branch_red, rowsOf('branch'), null, true),
      counted('revert', 'Reverted', a.reverted, rowsOf('revert'), null, true),
      counted('bug', 'Named by a bug issue', a.named_by_a_bug_issue, rowsOf('bug'), null, true),
      counted('defect', 'A defect filed at landing', a.defect_filed_at_landing, rowsOf('defect'), null, true),
      counted('unchecked', 'Landed check not finished', a.landing_not_checked_yet, rowsOf('unchecked'), 'Counted apart: neither held nor against.'),
    ],
    caveat,
  };
}

function findingsOf(f: Quality['findings']): QualityView['findings'] {
  const approved = figure(f.approved);
  const sentBack = figure(f.sent_back);
  const thenApproved = figure(f.then_approved);
  const notFollowed = list(f.not_followed).map(
    (round, index): Row => ({
      id: `round-${index}`,
      item: text(round.item),
      label: itemLabel(text(round.item)),
      repo: null,
      at: engineTime(round.at),
      text: `Sent back, ${text(round.then) || 'no later round'}`,
      detail: null,
      change: null,
      run: null,
    }),
  );
  return {
    figures: [
      counted('rounds', 'Check rounds', f.check_rounds, null, `${figureText(approved)} approved, ${figureText(sentBack)} sent the change back`),
      {
        key: 'followed',
        label: 'Sent back, then read again on another commit',
        text: share(figure(f.followed_by_another_commit), sentBack),
        read: figure(f.followed_by_another_commit).read && sentBack.read,
        note: `${figureText(thenApproved)} approved on that next round`,
        rows: null,
        tone: 'plain',
      },
      counted('not-followed', 'Sent back, no later round', Array.isArray(f.not_followed) ? notFollowed.length : undefined, notFollowed, null, true),
    ],
  };
}

type Difference = Quality['gate']['gate_passed_what_the_program_did_not'][number];

function gateOf(g: Quality['gate']): QualityView['gate'] {
  const differences = (key: string, entries: readonly Difference[] | null | undefined): Row[] =>
    list(entries).map(
      (entry, index): Row => ({
        id: `${key}-${index}`,
        item: text(entry.item),
        label: itemLabel(text(entry.item)),
        repo: null,
        at: engineTime(entry.at),
        text: text(entry.line),
        detail: text(entry.program) || null,
        change: null,
        run: text(entry.run) || null,
      }),
    );
  const passed = differences('passed', g.gate_passed_what_the_program_did_not);
  const failed = differences('failed', g.gate_failed_what_the_program_holds);
  const missed = list(g.program_not_followed).map(
    (entry, index): Row => ({
      id: `missed-${index}`,
      item: text(entry.item),
      label: itemLabel(text(entry.item)),
      repo: null,
      at: engineTime(entry.at),
      text: `The program: ${text(entry.how)}`,
      detail: null,
      change: null,
      run: text(entry.run) || null,
    }),
  );
  const before = figure(g.before_the_program);
  const answers = Object.entries(g.answers ?? {})
    .map(([answer, count], index) => ({ answer, count: figure(count), index }))
    .sort((a, b) => (b.count.read ? b.count.value : -1) - (a.count.read ? a.count.value : -1) || a.index - b.index)
    .map(({ answer, count }): AnswerCount => ({ answer, count }));
  const lines = Object.entries(g.asks_by_line ?? {})
    .map(([line, slot], index) => ({ line, asks: figure(slot?.asks), answeredLand: figure(slot?.answered_land), index }))
    .sort((a, b) => (b.asks.read ? b.asks.value : -1) - (a.asks.read ? a.asks.value : -1) || a.index - b.index)
    .map(({ line, asks, answeredLand }): LineAsks => ({ line, asks, answeredLand, alwaysLand: asks.read && answeredLand.read && asks.value > 0 && answeredLand.value === asks.value }));
  return {
    figures: [
      counted('decisions', 'Decisions', g.decisions, null, `${figureText(figure(g.land))} land, ${figureText(figure(g.ask))} ask`),
      counted('behind', 'Said land, then the change was behind', g.said_land_then_behind, null, null, true),
      counted('compared', 'Gate runs compared with the program', g.compared_with_the_program, null, before.read && before.value > 0 ? `${plural(before.value, 'gate run', 'gate runs')} came before the program` : null),
      // A list the engine left out was not read: its length is no zero.
      counted('passed', 'The gate passed a line the program did not', Array.isArray(g.gate_passed_what_the_program_did_not) ? passed.length : undefined, passed, null, true),
      counted('failed', 'The gate failed a line the program holds', Array.isArray(g.gate_failed_what_the_program_holds) ? failed.length : undefined, failed, null, true),
      counted('missed', "Gate runs that did not follow the program's rule", Array.isArray(g.program_not_followed) ? missed.length : undefined, missed, null, true),
    ],
    answers,
    lines,
  };
}

/** The line the page leads with: how many approvals held. */
export function qualityHeadline(a: Quality['approvals']): string {
  const merged = figure(a.merged);
  const held = figure(a.nothing_against);
  if (!merged.read || !held.read) return 'The merged changes were not read';
  if (merged.value === 0) return 'No merged change to count yet';
  if (merged.value === 1) return held.value === 1 ? 'The 1 merged change had nothing against it later' : 'The 1 merged change has something against it';
  return `${held.value} of ${merged.value} merged changes had nothing against them later`;
}

/** What the Quality page shows, from the figures as the engine answered them. */
export function qualityView(quality: Quality): QualityView {
  return {
    project: text(quality.project) || 'every project',
    since: text(quality.since) || 'the start',
    headline: qualityHeadline(quality.approvals),
    approvals: approvalsOf(quality.approvals),
    findings: findingsOf(quality.findings),
    gate: gateOf(quality.gate),
  };
}

/**
 * The ticket a row is about, as the flow keys it, or null when the page cannot tell for sure.
 * The figures name a ticket by its key, which two projects can share. So, in this order: the ticket of the gate run the
 * row names, when the flow has that run; the ticket of that key in the row's repository; the ticket of that key in the
 * one project on screen. With every project on screen and neither a run nor a repository, nothing is guessed: a ticket
 * of the same key on the flow may belong to another project than the row's.
 */
export function ticketOfRow(
  row: Pick<Row, 'item' | 'repo' | 'run'>,
  screen: string,
  projects: readonly { id: string; path: string }[],
  uids: ReadonlySet<string>,
  /** The ticket of each run the flow knows, by the run's id. */
  runs: ReadonlyMap<string, string> = new Map(),
): string | null {
  const ofRun = row.run ? runs.get(row.run) : undefined;
  if (ofRun !== undefined) return ofRun;
  if (!row.item) return null;
  let project: string | undefined;
  if (screen !== 'all') project = screen;
  else if (row.repo) project = projects.find((p) => p.path.toLowerCase() === row.repo?.toLowerCase())?.id;
  else if (projects.length === 1) project = projects[0]?.id;
  if (project === undefined) return null;
  const uid = ticketUid(project, row.item);
  return uids.has(uid) ? uid : null;
}

/** The day to count from, as the engine takes it (`YYYY-MM-DD`), or undefined for anything that is no real day. */
export function sinceDay(value: string): string | undefined {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value.trim());
  if (!m) return undefined;
  const [year, month, day] = m.slice(1).map(Number) as [number, number, number];
  const date = new Date(Date.UTC(year, month - 1, day));
  // `Date.UTC` rolls a day 31 of a short month over into the next one: such a text names no day.
  return date.getUTCFullYear() === year && date.getUTCMonth() === month - 1 && date.getUTCDate() === day ? m[0] : undefined;
}
