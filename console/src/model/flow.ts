// What the screen shows, worked out from what the engine answers. Pure functions: no fetch, no clock of their own.
import type { AttentionItem } from '../api/types';

/** The four groups of stages a pack declares, in the order a ticket crosses them. */
export type Kind = 'intake' | 'build' | 'check' | 'merge';
/** The five cards of the flow: the four groups, then the tickets whose change is merged. */
export type ColumnId = Kind | 'merged';

export const KINDS: readonly Kind[] = ['intake', 'build', 'check', 'merge'];
export const COLUMNS: readonly ColumnId[] = ['intake', 'build', 'check', 'merge', 'merged'];
export const COLUMN_LABEL: Record<ColumnId, string> = {
  intake: 'Intake',
  build: 'Build',
  check: 'Check',
  merge: 'Merge',
  merged: 'Merged',
};
/** What a ticket has just done when it moves on to a card. */
export const MOVED_WORD: Record<Exclude<ColumnId, 'intake'>, string> = {
  build: 'placed',
  check: 'built',
  merge: 'ready',
  merged: 'merged',
};

export type TicketState = 'running' | 'waiting' | 'queued' | 'failed' | 'stopped' | 'done' | 'resting';
/**
 * Why nothing runs on a ticket that rests on the flow: it is between two runs, its last run was stopped,
 * nothing followed its last run, its work goes on in the tickets it was split into, or its next start waits behind a hold.
 */
export type Rest = 'between' | 'stopped' | 'idle' | 'parts' | 'held';
/** How long a ticket may rest after a run before it is taken as going nowhere by itself. The engine starts the next run within seconds. */
export const REST_MS = 120_000;

export interface Stage {
  /** The workflow name runs carry, pack included. */
  name: string;
  /** The stage's own name inside its pack. */
  id: string;
  label: string;
  hint: string | null;
  column: Kind;
  order: number;
}

export interface BackEdge {
  from: Kind;
  to: Kind;
}

export interface Pack {
  stages: ReadonlyMap<string, Stage>;
  /** Pairs of cards the pack can send a ticket back between, later card first. */
  backs: BackEdge[];
}

export interface GraphInput {
  groups: readonly { kind?: string; stages: readonly string[] }[];
  stages: readonly { name: string; display?: { label?: string; short?: string } | null }[];
  arrows: readonly { from: { stage: string }; to: string; active: boolean }[];
}

const isKind = (v: string): v is Kind => (KINDS as readonly string[]).includes(v);
const stageId = (name: string): string => name.slice(name.lastIndexOf(':') + 1);

export function readPack(graph: GraphInput): Pack {
  const declared = new Map(graph.stages.map((s) => [stageId(s.name), s] as const));
  const stages = new Map<string, Stage>();
  for (const group of graph.groups) {
    const kind = group.kind;
    if (!kind || !isKind(kind)) continue;
    group.stages.forEach((id, order) => {
      const s = declared.get(id);
      if (!s) return;
      stages.set(s.name, {
        name: s.name,
        id,
        label: s.display?.label ?? id,
        hint: s.display?.short ?? null,
        column: kind,
        order,
      });
    });
  }
  const seen = new Set<string>();
  const backs: BackEdge[] = [];
  for (const arrow of graph.arrows) {
    if (!arrow.active) continue;
    const from = stages.get(arrow.from.stage)?.column;
    const to = stages.get(arrow.to)?.column;
    if (!from || !to || KINDS.indexOf(to) >= KINDS.indexOf(from)) continue;
    const key = backKey(from, to);
    if (seen.has(key)) continue;
    seen.add(key);
    backs.push({ from, to });
  }
  // Short hops first, so the longest loop is drawn the deepest.
  backs.sort((a, b) => span(a) - span(b) || KINDS.indexOf(a.to) - KINDS.indexOf(b.to));
  return { stages, backs };
}

const span = (e: BackEdge): number => KINDS.indexOf(e.from) - KINDS.indexOf(e.to);
export const backKey = (from: Kind, to: Kind): string => `${from}>${to}`;

export function mergePacks(packs: readonly Pack[]): Pack {
  const stages = new Map<string, Stage>();
  const seen = new Set<string>();
  const backs: BackEdge[] = [];
  for (const pack of packs) {
    for (const [name, stage] of pack.stages) stages.set(name, stage);
    for (const edge of pack.backs) {
      const key = backKey(edge.from, edge.to);
      if (!seen.has(key)) {
        seen.add(key);
        backs.push(edge);
      }
    }
  }
  backs.sort((a, b) => span(a) - span(b) || KINDS.indexOf(a.to) - KINDS.indexOf(b.to));
  return { stages, backs };
}

export interface ItemInput {
  item: { key: string; projectKey?: string; title?: string | null };
  standing: { runId: string | null; state: TicketState };
  runs: readonly {
    id: string;
    workflow: string;
    status: string;
    outcome: string | null;
    startedAt: string;
    completedAt: string | null;
    spend?: { inputTokens: number | null; outputTokens: number | null } | null;
    changeSize?: { files: number } | null;
  }[];
  queued: readonly { workflow: string | null; queuedAt: string }[];
  /** Starts the engine received and holds back for now. */
  held?: readonly { workflow: string | null }[];
  /** Links to other items; an incoming `part_of` that has not ended is a part this item was split into. */
  links?: readonly { kind: string; direction: string; ended?: unknown }[];
  answers: readonly unknown[];
  merged: { change: string | null; at: string } | null;
  ended: { reason: string | null; at?: string | null } | null;
}

export interface TicketRun {
  id: string;
  stage: Stage | null;
  /** The stage's label, or the workflow's own name when it is no stage of the flow. */
  name: string;
  status: string;
  outcome: string | null;
  startedAt: string;
  completedAt: string | null;
  tokens: number | null;
}

export interface TicketAnswer {
  at: string;
  question: string;
  text: string | null;
  chose: string | null;
}

export interface Subject {
  title: string | null;
  url: string | null;
}

export interface Ticket {
  uid: string;
  codebaseId: string;
  /** The repository's short name. */
  project: string;
  /** The name the engine knows the project by, as its API expects it. */
  projectKey: string;
  key: string;
  /** `#15` for an issue, the raw key for anything else. */
  label: string;
  title: string | null;
  url: string | null;
  changeUrl: string | null;
  /** The host of the project's repository: the only host a ticket's links may point to. */
  forgeHost: string | null;
  state: TicketState;
  /** Set for a ticket that rests on the flow, as of the reading it comes from. */
  rest: Rest | null;
  /** The card it sits on, or null once nothing more happens on it and nothing was merged. */
  column: ColumnId | null;
  stage: Stage | null;
  runId: string | null;
  mergedAt: string | null;
  endedReason: string | null;
  /** When something last happened on it, in milliseconds. */
  lastAt: number;
  files: number | null;
  tokens: number;
  runs: TicketRun[];
  answers: TicketAnswer[];
  /** What the engine holds for a person on this ticket, in the engine's order: questions and other calls for a look. */
  asks: AttentionItem[];
}

export const ticketUid = (codebaseId: string, key: string): string => `${codebaseId}:${key}`;
export const projectName = (name: string): string => name.slice(name.lastIndexOf('/') + 1);

export function issueNumber(key: string): number | null {
  // No leading zero: the number must name the same ticket when it is written back as `issue-<n>`.
  const m = /^issue-([1-9]\d*)$/.exec(key);
  return m ? Number(m[1]) : null;
}

/** `#15` for an issue, the raw key for anything else: a ticket's label wherever it is named. */
export function itemLabel(key: string): string {
  const issue = issueNumber(key);
  return issue === null ? key : `#${issue}`;
}

const text = (v: unknown): string | null => (typeof v === 'string' && v ? v : null);
const record = (v: unknown): Record<string, unknown> => (v && typeof v === 'object' ? (v as Record<string, unknown>) : {});

/** What a person answered on the ticket: to a question, to a call for a look, at a gate. */
function readAnswers(answers: readonly unknown[]): TicketAnswer[] {
  const out: TicketAnswer[] = [];
  for (const raw of answers) {
    const a = record(raw);
    if (typeof a.at !== 'string' || a.withdrawn === true) continue;
    if (a.kind !== 'ask' && a.kind !== 'attention' && a.kind !== 'gate') continue;
    // A gate carries its decision itself; a question carries it inside `answer`.
    const answer = a.kind === 'gate' ? a : record(a.answer);
    const several = Array.isArray(answer.decisions) ? answer.decisions.filter((d): d is string => typeof d === 'string') : [];
    const chose = text(record(a.chosen).id) ?? text(answer.decision) ?? (several.length > 0 ? several.join(', ') : null);
    out.push({ at: a.at, question: text(a.question) ?? '', text: text(answer.text), chose: chose === 'other' ? null : chose });
  }
  return out;
}

/** Milliseconds of an ISO time, or 0 when it cannot be read. */
const ms = (iso: string | null | undefined): number => {
  const t = iso ? Date.parse(iso) : NaN;
  return Number.isFinite(t) ? t : 0;
};

function hostOf(url: string | null | undefined): string | null {
  try {
    return url ? new URL(url).host : null;
  } catch {
    return null;
  }
}

export function toTicket(
  codebase: { id: string; name: string; repository_url?: string | null },
  item: ItemInput,
  pack: Pack,
  subject: Subject | undefined,
  asks: readonly AttentionItem[],
  /** The time of the reading, in milliseconds: it tells a rest between two runs from a rest that lasts. */
  now: number,
  /** The ticket's starts that wait behind a hold, as the list of holds gives them: the item itself may not name them. */
  waiting: readonly { workflow: string | null }[] = [],
): Ticket {
  // Oldest first, whatever the order the engine sent them in.
  const runs: TicketRun[] = [...item.runs]
    .sort((a, b) => ms(a.startedAt) - ms(b.startedAt))
    .map((r) => {
      const stage = pack.stages.get(r.workflow) ?? null;
      const tokens = r.spend ? (r.spend.inputTokens ?? 0) + (r.spend.outputTokens ?? 0) : 0;
      return {
        id: r.id,
        stage,
        name: stage?.label ?? stageId(r.workflow),
        status: r.status,
        outcome: r.outcome,
        startedAt: r.startedAt,
        completedAt: r.completedAt,
        tokens: tokens > 0 ? tokens : null,
      };
    });

  const state = item.standing.state;
  const standing = runs.find((r) => r.id === item.standing.runId);
  const lastInFlow = [...runs].reverse().find((r) => r.stage);
  // A start in the queue and a start held back both say where the ticket goes next.
  const heldBack = [...(item.held ?? []), ...waiting];
  const queuedFor = [...item.queued, ...heldBack].map((q) => (q.workflow ? pack.stages.get(q.workflow) : undefined)).find((s) => s !== undefined);
  // A ticket that waits in the queue sits where it is going, not where it last ran.
  const stage = (state === 'queued' ? queuedFor : undefined) ?? standing?.stage ?? lastInFlow?.stage ?? queuedFor ?? null;

  // Off the flow: a ticket the engine calls done with nothing merged, or one at rest that somebody ended. A ticket at
  // rest that nobody ended stays on its card: the engine reads it so for the seconds between two runs, and it must not
  // vanish then. Anything live stays too, and so does a state this version does not know: better shown than lost.
  // An end holds until a run starts after it.
  const endAt = ms(item.ended?.at);
  const ended = item.ended !== null && !(endAt > 0 && item.runs.some((r) => ms(r.startedAt) > endAt));
  let column: ColumnId | null = null;
  if (item.merged) column = 'merged';
  else if (state !== 'done' && !(state === 'resting' && ended)) column = stage?.column ?? 'intake';

  const lastAt = Math.max(
    0,
    ...item.runs.flatMap((r) => [ms(r.startedAt), ms(r.completedAt)]),
    ...item.queued.map((q) => ms(q.queuedAt)),
    ms(item.merged?.at),
  );
  let rest: Rest | null = null;
  if (state === 'resting' && column !== null && column !== 'merged') {
    const parts = (item.links ?? []).some((l) => l.kind === 'part_of' && l.direction === 'incoming' && !l.ended);
    if (parts) rest = 'parts';
    // A start that waits behind a hold leaves at the lift: the ticket goes somewhere, only not now.
    else if (heldBack.length > 0) rest = 'held';
    // A run that was stopped is followed by nothing; a run that completed is followed within seconds, or not at all.
    else if (runs.at(-1)?.status === 'cancelled') rest = 'stopped';
    else rest = now - lastAt > REST_MS ? 'idle' : 'between';
  }
  const files = item.runs.reduce((max, r) => Math.max(max, r.changeSize?.files ?? 0), 0);
  return {
    uid: ticketUid(codebase.id, item.item.key),
    codebaseId: codebase.id,
    project: projectName(codebase.name),
    projectKey: item.item.projectKey ?? codebase.name,
    key: item.item.key,
    label: itemLabel(item.item.key),
    title: subject?.title ?? item.item.title ?? null,
    url: subject?.url ?? null,
    changeUrl: item.merged?.change ?? null,
    forgeHost: hostOf(codebase.repository_url),
    state,
    rest,
    column,
    stage,
    runId: item.standing.runId,
    mergedAt: item.merged?.at ?? null,
    endedReason: item.ended?.reason ?? null,
    lastAt,
    files: files > 0 ? files : null,
    tokens: runs.reduce((sum, r) => sum + (r.tokens ?? 0), 0),
    runs,
    answers: readAnswers(item.answers),
    asks: [...asks],
  };
}

/** True when the ticket holds a question only a person can answer. */
export const asksYou = (t: Pick<Ticket, 'asks'>): boolean => t.asks.some((a) => a.kind === 'attention');

/** True for a ticket on the flow on which nothing will happen by itself: a person has to decide what becomes of it. */
export const stuck = (t: Pick<Ticket, 'state' | 'rest' | 'column'>): boolean =>
  t.column !== null && t.column !== 'merged' && (t.state === 'failed' || t.state === 'stopped' || t.rest === 'stopped' || t.rest === 'idle');

/** True when the ticket needs a person: something the engine holds for them, or a ticket that goes nowhere by itself. */
export const needsYou = (t: Ticket): boolean => t.asks.length > 0 || stuck(t);

const STATE_RANK: Record<TicketState, number> = {
  failed: 1,
  stopped: 2,
  waiting: 3,
  running: 4,
  queued: 5,
  done: 6,
  resting: 7,
};

/** Tickets of one card: what needs someone first, then the most recently active. */
export function ticketsOf(tickets: readonly Ticket[], column: ColumnId): Ticket[] {
  // A state this version does not know goes last rather than breaking the list.
  // A ticket between two runs keeps the place of a running one, so it does not jump for those seconds.
  const rank = (t: Ticket): number => {
    if (asksYou(t)) return 0;
    if (t.rest === 'stopped' || t.rest === 'idle') return STATE_RANK.stopped;
    // A ticket whose start waits behind a hold stands with those that wait in the queue.
    if (t.rest === 'held') return STATE_RANK.queued;
    if (t.rest) return STATE_RANK.running;
    return (STATE_RANK as Record<string, number | undefined>)[t.state] ?? 9;
  };
  return tickets
    .filter((t) => t.column === column)
    .sort((a, b) => {
      if (column === 'merged') return ms(b.mergedAt) - ms(a.mergedAt);
      return rank(a) - rank(b) || b.lastAt - a.lastAt;
    });
}

export interface FlowStats {
  /** Moves on to each card since the given time. */
  moved: Record<Exclude<ColumnId, 'intake'>, number>;
  /** Moves back, keyed by `backKey(from, to)`. */
  back: Record<string, number>;
}

export function flowStats(tickets: readonly Ticket[], since: number): FlowStats {
  const stats: FlowStats = { moved: { build: 0, check: 0, merge: 0, merged: 0 }, back: {} };
  for (const t of tickets) {
    let prev = -1;
    for (const r of t.runs) {
      if (!r.stage) continue;
      const at = Date.parse(r.startedAt);
      const i = KINDS.indexOf(r.stage.column);
      const recent = at >= since;
      if (prev !== -1 && recent && i === prev + 1) {
        stats.moved[KINDS[i] as 'build' | 'check' | 'merge']++;
      } else if (prev !== -1 && recent && i < prev) {
        const key = backKey(KINDS[prev] as Kind, KINDS[i] as Kind);
        stats.back[key] = (stats.back[key] ?? 0) + 1;
      }
      prev = i;
    }
    if (t.mergedAt && Date.parse(t.mergedAt) >= since) stats.moved.merged++;
  }
  return stats;
}

export function matches(t: Ticket, search: string): boolean {
  const q = search.trim().toLowerCase();
  if (!q) return true;
  return [t.label, t.key, t.title ?? '', t.project].some((s) => s.toLowerCase().includes(q));
}

/** True for the same stage of the same pack, whichever project's copy of the pack it was read from. */
export const sameStage = (a: Stage | null, b: Stage | null): boolean => a !== null && b !== null && a.name === b.name;

/** Where a ticket stands on the five cards: index of its card, or of the last card it reached. */
export function progress(t: Ticket): number {
  if (t.column) return COLUMNS.indexOf(t.column);
  const last = [...t.runs].reverse().find((r) => r.stage);
  return last?.stage ? KINDS.indexOf(last.stage.column) : 0;
}

/** A change of card between two readings, for the token that travels along the arrow. */
export interface Move {
  uid: string;
  label: string;
  from: ColumnId;
  to: ColumnId;
}

export function movesBetween(before: ReadonlyMap<string, ColumnId | null>, after: readonly Ticket[]): Move[] {
  const moves: Move[] = [];
  for (const t of after) {
    const from = before.get(t.uid);
    if (from && t.column && from !== t.column) moves.push({ uid: t.uid, label: t.label, from, to: t.column });
  }
  return moves;
}

/** Tickets on the flow now that were not on it at the reading before: new ones, and ones that came back. */
export function arrivalsBetween(before: ReadonlyMap<string, ColumnId | null>, after: readonly Ticket[]): string[] {
  return after.filter((t) => t.column !== null && !before.get(t.uid)).map((t) => t.uid);
}

/** The cards a move crosses, one pair per arrow, for a move that goes on along the flow. Empty for a move back. */
export function crossed(from: ColumnId, to: ColumnId): [ColumnId, ColumnId][] {
  const a = COLUMNS.indexOf(from);
  const b = COLUMNS.indexOf(to);
  const pairs: [ColumnId, ColumnId][] = [];
  for (let i = a; i < b; i++) pairs.push([COLUMNS[i] as ColumnId, COLUMNS[i + 1] as ColumnId]);
  return pairs;
}
