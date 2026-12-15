// The film of the factory: the flow as it was at any moment of a period, worked out from what the engine keeps of each ticket.
// Pure functions, like flow.ts: no fetch, no clock of their own. The screen plays a film by asking for one frame after another.
import { KINDS, ticketUid, toTicket, type ItemInput, type Pack, type Subject, type Ticket } from './flow';

/** What one project's reading holds, kept as it came: the film is made from it. */
export interface FilmSource {
  codebase: { id: string; name: string; repository_url?: string | null };
  pack: Pack;
  items: readonly ItemInput[];
  /** Titles and links the forge gave, by ticket uid (see `ticketUid`). */
  subjects: ReadonlyMap<string, Subject>;
}

/** A stretch of real time, in milliseconds: both ends included. */
export interface Period {
  from: number;
  to: number;
}

/** How long a film lasts at most, whatever the period. */
export const FILM_MS = 60_000;
/** The longest stretch of film in which nothing changes: a longer quiet stretch is cut down to this. */
export const STILL_MS = 1500;
/** A film never plays slower than this many real milliseconds per millisecond of film: a short period makes a short film. */
export const MIN_SPEED = 30;
/** The film gives each change of card this much time at most: a period in which little moved makes a short film. */
export const MOVE_MS = 1200;
/** What the film shows before its first beat (the flow as the period starts) and after its last one, in milliseconds. */
export const LEAD_MS = 600;
export const TAIL_MS = 1500;

export interface Film extends Period {
  /** The real moments of the period at which something changes on the flow, oldest first, each once. */
  beats: readonly number[];
  /** When each beat plays, in milliseconds from the start of the film: same length and order as `beats`. */
  times: readonly number[];
  /** How long the film lasts, in milliseconds: 0 when nothing happened in the period. */
  length: number;
  /** How many real milliseconds one millisecond of film covers, outside the stretches that are cut. 0 for an empty film. */
  speed: number;
}

/** The flow at one moment of a film. */
export interface Frame {
  /** The real moment shown, in milliseconds. */
  at: number;
  /** Every ticket as the flow held it then, ready for the cards. */
  tickets: Ticket[];
  /** Tickets merged from the start of the period to this moment. */
  merged: number;
  /** Moves back to an earlier card from the start of the period to this moment. */
  sentBack: number;
  /** Tokens of the runs that ended from the start of the period to this moment. */
  tokens: number;
  /** True when one of those runs came without its figures: `tokens` is then a floor. */
  tokensPartial: boolean;
}

type Run = ItemInput['runs'][number];

/** Milliseconds of an ISO time, or null when it cannot be read: a time that cannot be read means no date at all. */
const when = (iso: string | null | undefined): number | null => {
  const t = iso ? Date.parse(iso) : NaN;
  return Number.isFinite(t) ? t : null;
};

/** Runs oldest first, as toTicket and flowStats order them: an unreadable start counts as the oldest. */
const byStart = (runs: readonly Run[]): Run[] => [...runs].sort((a, b) => (when(a.startedAt) ?? 0) - (when(b.startedAt) ?? 0));

/** The moments that change the flow for one item: run starts and completions, the merge, a dated end. */
function moments(item: ItemInput): number[] {
  const out: number[] = [];
  const add = (t: number | null) => {
    if (t !== null) out.push(t);
  };
  for (const r of item.runs) {
    add(when(r.startedAt));
    add(when(r.completedAt));
  }
  add(when(item.merged?.at));
  add(when(item.ended?.at));
  return out;
}

/** When an answer was given, or null when it carries no date that can be read. */
function answerAt(answer: unknown): number | null {
  if (!answer || typeof answer !== 'object') return null;
  const t = (answer as Record<string, unknown>).at;
  return typeof t === 'string' ? when(t) : null;
}

/** The first and the last moment anything happened in these readings, or null when they hold no run at all. */
export function span(sources: readonly FilmSource[]): Period | null {
  let from = Infinity;
  let to = -Infinity;
  let anyRun = false;
  for (const source of sources) {
    for (const item of source.items) {
      if (item.runs.length > 0) anyRun = true;
      for (const t of moments(item)) {
        if (t < from) from = t;
        if (t > to) to = t;
      }
    }
  }
  // Runs whose times all fail to read give no moment either: there is nothing to play then.
  if (!anyRun || from === Infinity) return null;
  return { from, to };
}

/**
 * One ticket as the engine would have described it at a past moment, or null when none of its runs had started yet.
 * Runs that had not started are left out, a run still going then reads as running, and a merge, an end or an answer
 * that came later is not there yet.
 */
export function asOf(item: ItemInput, at: number): ItemInput | null {
  const later = (t: number | null): boolean => t !== null && t > at;
  const anyLater =
    moments(item).some(later) || item.queued.some((q) => later(when(q.queuedAt))) || item.answers.some((a) => later(answerAt(a)));
  // Nothing happened after `at`: what the engine says now is what it would have said then, queue and holds included.
  if (!anyLater) return item;

  const started = (r: Run): number | null => when(r.startedAt);
  const runs: Run[] = item.runs
    .filter((r) => {
      const t = started(r);
      return t !== null && t <= at;
    })
    .map((r) => {
      const done = when(r.completedAt);
      if (r.completedAt !== null && done !== null && done <= at) return r;
      // Still going at `at`: its outcome and figures came later.
      return { ...r, status: 'running', outcome: null, completedAt: null, spend: null, changeSize: null };
    });
  if (runs.length === 0) return null;

  const mergeAt = when(item.merged?.at);
  const merged = item.merged && mergeAt !== null && mergeAt <= at ? item.merged : null;
  const endAt = when(item.ended?.at);
  // An end with no date cannot be placed in the past, so the film leaves it out until the present holds.
  const ended = item.ended && endAt !== null && endAt <= at ? item.ended : null;
  const answers = item.answers.filter((a) => {
    const t = answerAt(a);
    return t !== null && t <= at;
  });

  // Oldest first by start; kept runs all have a readable start.
  const ordered = [...runs].sort((a, b) => (started(a) ?? 0) - (started(b) ?? 0));
  const last = ordered.at(-1) as Run;
  const going = ordered.filter((r) => r.completedAt === null);
  let standing: ItemInput['standing'];
  if (merged) standing = { state: 'done', runId: null };
  else if (going.length > 0) standing = { state: 'running', runId: (going.at(-1) as Run).id };
  else if (ended && endAt !== null && !ordered.some((r) => (started(r) ?? 0) > endAt)) standing = { state: 'resting', runId: last.id };
  else if (last.status === 'failed') standing = { state: 'failed', runId: last.id };
  else standing = { state: 'resting', runId: last.id };

  // Queue and holds describe the present only, so the past has none. Links carry no date: they stay as they are now,
  // which reads a ticket that was split later as waiting on its parts a little early.
  return { ...item, standing, runs, queued: [], held: [], answers, merged, ended };
}

/** The card index of each in-flow run of an item, oldest first, with its start. */
function flowRuns(item: ItemInput, pack: Pack): { at: number | null; card: number }[] {
  const out: { at: number | null; card: number }[] = [];
  for (const r of byStart(item.runs)) {
    const stage = pack.stages.get(r.workflow);
    if (stage) out.push({ at: when(r.startedAt), card: KINDS.indexOf(stage.column) });
  }
  return out;
}

/** The flow at a real moment, and the counters from the start of the period to that moment. */
export function frameAt(sources: readonly FilmSource[], period: Pick<Period, 'from'>, at: number): Frame {
  const inWindow = (t: number | null): t is number => t !== null && t >= period.from && t <= at;
  const tickets: Ticket[] = [];
  let merged = 0;
  let sentBack = 0;
  let tokens = 0;
  let tokensPartial = false;
  // A stage with no model in it (putting tickets in order, sizing one) never comes with figures and hides nothing.
  // A figure is missing only where the same workflow gave one for another run.
  const tokensOf = (r: Run): number => (r.spend ? (r.spend.inputTokens ?? 0) + (r.spend.outputTokens ?? 0) : 0);
  const counted = new Set<string>();
  for (const source of sources) for (const item of source.items) for (const r of item.runs) if (tokensOf(r) > 0) counted.add(r.workflow);
  for (const source of sources) {
    for (const item of source.items) {
      const past = asOf(item, at);
      if (past) {
        const subject = source.subjects.get(ticketUid(source.codebase.id, item.item.key));
        tickets.push(toTicket(source.codebase, past, source.pack, subject, [], at));
      }
      if (inWindow(when(item.merged?.at))) merged++;
      // Same rule as the "back" count of flowStats: a start in the window on an earlier card than the run before it.
      let prev = -1;
      for (const r of flowRuns(item, source.pack)) {
        if (prev !== -1 && inWindow(r.at) && r.card < prev) sentBack++;
        prev = r.card;
      }
      for (const r of item.runs) {
        if (!inWindow(when(r.completedAt))) continue;
        const sum = tokensOf(r);
        tokens += sum;
        if (sum === 0 && counted.has(r.workflow)) tokensPartial = true;
      }
    }
  }
  return { at, tickets, merged, sentBack, tokens, tokensPartial };
}

/** The film of a period: its beats, and when each one plays once the quiet stretches are cut. */
export function makeFilm(sources: readonly FilmSource[], period: Period, length: number = FILM_MS): Film {
  const set = new Set<number>();
  for (const source of sources) {
    for (const item of source.items) {
      for (const t of moments(item)) if (t >= period.from && t <= period.to) set.add(t);
    }
  }
  const beats = [...set].sort((a, b) => a - b);
  if (beats.length === 0) return { ...period, beats: [], times: [], length: 0, speed: 0 };

  const gaps: number[] = [];
  for (let i = 1; i < beats.length; i++) gaps.push((beats[i] as number) - (beats[i - 1] as number));
  const total = (s: number): number => gaps.reduce((sum, g) => sum + Math.min(g / s, STILL_MS), 0);
  // Runs that start and end are beats too, and most change nothing one can see: what is worth the time is a ticket
  // that changes card. The film is as long as its moves need, within the length asked for.
  const moves = activity(sources, [period.from, period.to + 1])[0] ?? 0;
  const room = Math.min(length - LEAD_MS - TAIL_MS, Math.max(1, moves) * MOVE_MS);

  let speed = MIN_SPEED;
  if (total(MIN_SPEED) > room) {
    const all = gaps.reduce((sum, g) => sum + g, 0);
    // total(s) <= all / s, so at all / room the film fits for sure. A length too short for the lead and tail
    // cannot fit at all: squeeze the beats into about a millisecond rather than loop for ever.
    let hi = room > 0 ? Math.max(MIN_SPEED, all / room) : Math.max(MIN_SPEED, all);
    let lo = MIN_SPEED;
    if (room > 0) {
      // Bisection on a non-increasing function: keep `hi` on the side that fits, so the film never runs long.
      for (let i = 0; i < 200 && total(lo) - total(hi) > 1e-4; i++) {
        const mid = (lo + hi) / 2;
        if (total(mid) > room) lo = mid;
        else hi = mid;
      }
    }
    speed = hi;
  }

  const times: number[] = [LEAD_MS];
  for (const g of gaps) times.push((times.at(-1) as number) + Math.min(g / speed, STILL_MS));
  return { ...period, beats, times, length: (times.at(-1) as number) + TAIL_MS, speed };
}

/**
 * The real moment whose picture stands for a beat (-1 for the opening, before the first one): the end of its still,
 * just before the next beat, and the end of the period for the last one. A ticket left alone turns idle during a
 * still, with no beat of its own: taken at the end of the still the picture shows it, and the film ends on the
 * period's last state.
 */
export function shotAt(film: Film, beat: number): number {
  const next = film.beats[beat + 1];
  if (next === undefined) return film.to;
  return Math.max(film.beats[beat] ?? film.from, next - 1);
}

/** The index of the last beat played once `played` milliseconds of film have run, or -1 before the first one. */
export function beatAt(film: Film, played: number): number {
  let lo = 0;
  let hi = film.times.length - 1;
  let found = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if ((film.times[mid] as number) <= played) {
      found = mid;
      lo = mid + 1;
    } else hi = mid - 1;
  }
  return found;
}

/** The bends of the film's clock: film time against real time, from the start of the film to its end. */
function bends(film: Film): { played: number[]; real: number[] } {
  return {
    played: [0, ...film.times, film.length],
    real: [film.from, ...film.beats, film.to],
  };
}

/** A point between two bounds, the same share of the way along: a flat piece gives its start. */
const between = (x: number, x0: number, x1: number, y0: number, y1: number): number =>
  x1 === x0 ? y0 : y0 + ((x - x0) / (x1 - x0)) * (y1 - y0);

/** The real moment the film shows once `played` milliseconds of it have run: the clock on screen. */
export function realAt(film: Film, played: number): number {
  if (film.beats.length === 0 || played <= 0) return film.from;
  if (played >= film.length) return film.to;
  const { played: p, real: r } = bends(film);
  // The piece that holds `played`: the last bend at or before it, `p` being non-decreasing.
  const k = Math.min(beatAt(film, played) + 1, p.length - 2);
  return between(played, p[k] as number, p[k + 1] as number, r[k] as number, r[k + 1] as number);
}

/** How long into the film a real moment plays: the reverse of `realAt`, for a jump to a chosen moment. */
export function playedAt(film: Film, at: number): number {
  if (at <= film.from) return 0;
  if (at >= film.to) return film.length;
  if (film.beats.length === 0) return 0;
  const { played: p, real: r } = bends(film);
  // The first piece whose end reaches `at`, so a flat piece gives the earliest film moment that shows it.
  let lo = 0;
  let hi = r.length - 2;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if ((r[mid + 1] as number) >= at) hi = mid;
    else lo = mid + 1;
  }
  return between(at, r[lo] as number, r[lo + 1] as number, p[lo] as number, p[lo + 1] as number);
}

/**
 * How many times a ticket came on the flow, changed card or was merged in each slice of time.
 * `edges` holds the slices' bounds, oldest first: slice i runs from edges[i] (included) to edges[i + 1] (excluded).
 */
export function activity(sources: readonly FilmSource[], edges: readonly number[]): number[] {
  if (edges.length < 2) return [];
  const counts: number[] = new Array<number>(edges.length - 1).fill(0);
  const first = edges[0] as number;
  const end = edges.at(-1) as number;
  const count = (t: number | null) => {
    if (t === null || t < first || t >= end) return;
    // The last edge at or before t opens the slice that holds it.
    let lo = 0;
    let hi = edges.length - 2;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if ((edges[mid] as number) <= t) lo = mid;
      else hi = mid - 1;
    }
    counts[lo] = (counts[lo] as number) + 1;
  };
  for (const source of sources) {
    for (const item of source.items) {
      let prev = -1;
      for (const r of flowRuns(item, source.pack)) {
        // The first run is the ticket coming on the flow; a later one counts when it changes card.
        if (prev === -1 || r.card !== prev) count(r.at);
        prev = r.card;
      }
      count(when(item.merged?.at));
    }
  }
  return counts;
}

/** The local midnight that starts the day holding `t`. */
const dayStartOf = (t: number): number => {
  const d = new Date(t);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
};
/** The local midnight that starts the day after the one holding `t`, built from the date so a 23 or 25 hour day is right. */
const nextDayStartOf = (t: number): number => {
  const d = new Date(t);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + 1).getTime();
};

/** The local midnights that bound the days from the day of `from` to the day of `to`: one more bound than days. */
export function dayEdges(from: number, to: number): number[] {
  const last = Math.max(from, to);
  const edges = [dayStartOf(from)];
  while ((edges.at(-1) as number) <= last) edges.push(nextDayStartOf(edges.at(-1) as number));
  return edges;
}

/** The bounds of the hours of the local day that starts at `dayStart`: one more bound than hours. */
export function hourEdges(dayStart: number): number[] {
  const end = nextDayStartOf(dayStart);
  const edges = [dayStart];
  for (;;) {
    const t = edges.at(-1) as number;
    // An hour on, then back to the start of that local hour: right on a daylight-saving day and in odd offsets.
    const c = new Date(t + 3_600_000);
    const snapped = new Date(c.getFullYear(), c.getMonth(), c.getDate(), c.getHours()).getTime();
    const next = snapped > t ? snapped : c.getTime();
    if (next >= end) break;
    edges.push(next);
  }
  edges.push(end);
  return edges;
}

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'] as const;
const two = (n: number): string => String(n).padStart(2, '0');
const dayLabel = (t: number): string => {
  const d = new Date(t);
  return `${d.getDate()} ${MONTHS[d.getMonth()] ?? ''}`;
};
const hourLabel = (t: number): string => {
  const d = new Date(t);
  return `${two(d.getHours())}:${two(d.getMinutes())}`;
};

/**
 * A period in a few words, in local time: "13 Dec", "9 Dec to 13 Dec", "13 Dec, 09:00 to 14:00".
 * `now` tells a day that is still going from a slice of hours: a period that runs up to now reads as whole days.
 */
export function periodLabel(period: Period, now: number): string {
  const from = period.from;
  const to = Math.max(period.from, period.to);
  const fromIsMidnight = from === dayStartOf(from);
  const toIsMidnight = to === dayStartOf(to);
  const toNearMidnight = nextDayStartOf(to) - to <= 60_000;
  if (fromIsMidnight && (to >= now || toIsMidnight || toNearMidnight)) {
    // An end exactly at midnight closes the day before it.
    const lastDay = toIsMidnight && to > from ? to - 1 : to;
    const a = dayLabel(from);
    return dayStartOf(lastDay) === dayStartOf(from) ? a : `${a} to ${dayLabel(lastDay)}`;
  }
  // A period whose end is included stops one millisecond before the minute it runs up to: it reads as that minute.
  const end = (to + 1) % 60_000 === 0 ? to + 1 : to;
  if (dayStartOf(from) === dayStartOf(to)) return `${dayLabel(from)}, ${hourLabel(from)} to ${end === nextDayStartOf(from) ? '24:00' : hourLabel(end)}`;
  return `${dayLabel(from)} ${hourLabel(from)} to ${dayLabel(end)} ${hourLabel(end)}`;
}

/** A moment as the film's clock shows it, in local time: "13 Dec 14:32". */
export function clockLabel(at: number): string {
  return `${dayLabel(at)} ${hourLabel(at)}`;
}
