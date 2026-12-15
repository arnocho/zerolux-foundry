// The shape of what a check delivered, and the two fixed pieces both delivered features share: where a project's
// repository is on GitHub, and the host its pictures load from. Then the reading itself, pure: which pictures a check
// run stored, which run of a ticket to show, and which tickets the Gallery shows for a period.
import type { RunEvent } from '../api/types';
import type { Ticket } from './flow';
import { cut, mask } from './mask';
import { engineTime, stepsOf, type Step } from './runs';

/** A picture a check stored: where to load it from, and its page on the forge. */
export interface Picture {
  src: string;
  page: string;
}

export interface Delivered {
  /** The check run the pictures come from. */
  runId: string;
  pictures: Picture[];
  /** What the checker saw, in its own words. */
  summary: string | null;
  /** When the picture was stored, in milliseconds. */
  at: number | null;
  /** True when a later check run of the ticket left no picture: this one shows an earlier round. */
  earlier: boolean;
}

/**
 * Where pictures load from. The built page allows GitHub's raw host and no other (see the page policy in
 * vite.config.ts); `npm run dev:mock` serves made-up pictures from its own `/api/mock-raw`, so nothing leaves the machine.
 * The mode is fixed when the page is built: a production build holds the GitHub host only.
 */
export const RAW_HOST: string = import.meta.env.MODE === 'mock' ? '/api/mock-raw' : 'https://raw.githubusercontent.com';

/**
 * The project's repository as `owner/name`, when it is on github.com: the only place its pictures may come from.
 * Anything but `https://github.com/<owner>/<name>`, with or without `.git` or a trailing slash, gives null.
 */
export function repoPath(repositoryUrl: string | null | undefined): string | null {
  if (!repositoryUrl) return null;
  const m = /^https:\/\/github\.com\/([A-Za-z0-9](?:[A-Za-z0-9-]{0,38}))\/([\w.-]+?)(?:\.git)?\/?$/.exec(repositoryUrl);
  const owner = m?.[1];
  const name = m?.[2];
  if (!owner || !name || name === '.' || name === '..') return null;
  return `${owner}/${name}`;
}

// ---------------------------------------------------------------------------------------------------------------
// One run

/** What one check run left: its pictures (none when it stored none), the checker's words, and when. */
export interface RunReading {
  pictures: Picture[];
  summary: string | null;
  at: number | null;
}

/** The checker's words are cut past this length: a card shows three lines, the panel a short paragraph. */
export const SUMMARY_MAX = 600;

/** The raw words are bounded to this before they are masked: masking must cost little whatever the checker wrote. */
const SUMMARY_RAW_MAX = 2000;

/**
 * The checker's words as they may be shown: bounded first (at a space when one is near, so no secret is split in a
 * way the masking would miss), masked, then cut to what the screen shows. Null for anything but words.
 */
function wordsOf(summary: unknown): string | null {
  if (typeof summary !== 'string') return null;
  let text = summary.trim();
  if (text.length > SUMMARY_RAW_MAX) {
    const head = text.slice(0, SUMMARY_RAW_MAX);
    const space = head.lastIndexOf(' ');
    text = space > SUMMARY_RAW_MAX - 200 ? head.slice(0, space) : head;
  }
  if (!text) return null;
  return cut(mask(text), SUMMARY_MAX);
}

/** A check never shows more than this many pictures of one change. */
export const MAX_PICTURES = 4;

/**
 * The address a check gives for a stored picture, matched from start to end: the file's page on github.com, read raw.
 * Owner and repository as GitHub allows them, a full commit id, a file named by its sha-256, a raster picture format.
 * No `svg`: a picture that can hold code is never loaded.
 */
const PICTURE_URL =
  /^https:\/\/github\.com\/([A-Za-z0-9](?:[A-Za-z0-9-]{0,38}))\/([A-Za-z0-9._-]{1,100})\/blob\/([0-9a-f]{40})\/([0-9a-f]{64}\.(?:png|jpe?g|gif|webp))\?raw=true$/;

const record = (v: unknown): Record<string, unknown> | null => (v !== null && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null);

/**
 * The picture a stored attachment names, built again from its checked parts, or null.
 * Nothing the engine wrote is used as an address as it came: only the parts the pattern let through.
 */
export function pictureOf(url: unknown, contentType: unknown, repo: string): Picture | null {
  if (typeof url !== 'string') return null;
  const m = PICTURE_URL.exec(url);
  const owner = m?.[1];
  const name = m?.[2];
  const sha = m?.[3];
  const file = m?.[4];
  if (!owner || !name || !sha || !file || name === '.' || name === '..') return null;
  // GitHub does not tell owners or repositories apart by case: the project's repository may be written either way.
  if (`${owner}/${name}`.toLowerCase() !== repo.toLowerCase()) return null;
  if (contentType !== undefined && contentType !== null && (typeof contentType !== 'string' || !contentType.toLowerCase().startsWith('image/'))) return null;
  return { src: `${RAW_HOST}/${owner}/${name}/${sha}/${file}`, page: `https://github.com/${owner}/${name}/blob/${sha}/${file}` };
}

interface Stored {
  picture: Picture;
  /** Its place in the run's events, or null when the engine gave none. */
  order: number | null;
  at: number | null;
}

/** The picture an event stored, when it is a successful `attachment.put` for this repository. */
function storedBy(event: unknown, repo: string): Stored | null {
  const e = record(event);
  if (!e || e.event_type !== 'integration_operation') return null;
  const data = record(e.data);
  if (!data || data.operation !== 'attachment.put') return null;
  const result = record(data.result);
  if (!result || result.ok !== true) return null;
  const attachment = record(record(record(result.result)?.value)?.attachment);
  if (!attachment) return null;
  const picture = pictureOf(attachment.url, attachment.contentType, repo);
  if (!picture) return null;
  return { picture, order: orderOf(e), at: engineTime(typeof e.created_at === 'string' ? e.created_at : null) };
}

const orderOf = (event: unknown): number | null => {
  const order = record(event)?.event_order;
  return typeof order === 'number' && Number.isFinite(order) ? order : null;
};

/** The steps of a run, or none when its events cannot be read as steps: its pictures then count as stored outside any. */
function safeSteps(events: readonly RunEvent[]): Step[] {
  try {
    const steps = stepsOf(events);
    return Array.isArray(steps) ? steps : [];
  } catch {
    return [];
  }
}

/** The agent step in progress at a place in the event order, the latest started when several overlap; -1 for none. */
function stepAt(steps: readonly Step[], order: number | null): number {
  if (order === null) return -1;
  for (let i = steps.length - 1; i >= 0; i--) {
    const s = steps[i];
    if (s && s.kind === 'agent' && s.startOrder < order && (s.endOrder === null || order < s.endOrder)) return i;
  }
  return -1;
}

/**
 * What one check run stored, from its events and the ticket's repository (`owner/name`).
 * The operation rows name no step, so the pictures are grouped by the agent step in progress when they were stored:
 * the group of the step that stored last wins. Pictures stored outside any agent step
 * count only when no step stored one. Hostile or odd data gives fewer pictures, never an error.
 */
export function readRun(events: unknown, repo: string): RunReading {
  const none: RunReading = { pictures: [], summary: null, at: null };
  if (!Array.isArray(events)) return none;
  const list = events as readonly RunEvent[];
  const stored: Stored[] = [];
  for (const event of list) {
    const s = storedBy(event, repo);
    if (s) stored.push(s);
  }
  if (stored.length === 0) return none;

  // The steps count their places by `event_order` only when every event has one; otherwise a picture cannot be placed
  // against them, and all of them count as stored outside any step.
  const placed = list.every((e) => orderOf(e) !== null);
  const steps = placed ? safeSteps(list) : [];
  /** Pictures by the index of their step, -1 for those stored outside any agent step. */
  const groups = new Map<number, Stored[]>();
  for (const s of stored) {
    const i = stepAt(steps, s.order);
    const group = groups.get(i);
    if (group) group.push(s);
    else groups.set(i, [s]);
  }

  // The step that stored last: the one whose latest picture comes latest in the events. No step is known by name: on the
  // factories seen, the check that looks at the running app stores after the one that reads the change.
  const byStep = [...groups.keys()].filter((i) => i >= 0);
  const lastOrder = (i: number): number => Math.max(...(groups.get(i) ?? []).map((s) => s.order ?? -Infinity));
  const latest = byStep.reduce<number | undefined>((best, i) => (best === undefined || lastOrder(i) > lastOrder(best) ? i : best), undefined);
  const chosen = latest ?? -1;

  const kept: Stored[] = [];
  const files = new Set<string>();
  const inOrder = [...(groups.get(chosen) ?? [])].sort((a, b) => (a.order ?? 0) - (b.order ?? 0));
  for (const s of inOrder) {
    if (files.has(s.picture.src) || kept.length >= MAX_PICTURES) continue;
    files.add(s.picture.src);
    kept.push(s);
  }
  const summary = chosen >= 0 ? steps[chosen]?.summary : null;
  return {
    pictures: kept.map((s) => s.picture),
    // The checker may quote what it saw, a token included: the words are masked here, so no screen ever holds them raw.
    summary: wordsOf(summary),
    at: kept.at(-1)?.at ?? null,
  };
}

// ---------------------------------------------------------------------------------------------------------------
// A ticket's check runs

/** A completed run on the Check card, and the stage it ran: a card can hold stages that store pictures and stages that do not. */
export interface CheckRun {
  id: string;
  /** The stage's own name inside its pack (`Stage.id`). */
  stage: string;
}

/** At most this many runs of one ticket are read before it is taken as having no picture. */
export const MAX_RUNS_READ = 6;

/** A ticket's completed runs on the Check card, latest first. A completed run never changes. */
export function checkRuns(ticket: Pick<Ticket, 'runs'>): CheckRun[] {
  const out: CheckRun[] = [];
  // A ticket's runs are kept oldest first.
  for (let i = ticket.runs.length - 1; i >= 0; i--) {
    const r = ticket.runs[i];
    if (r?.stage && r.stage.column === 'check' && r.status === 'completed') out.push({ id: r.id, stage: r.stage.id });
  }
  return out;
}

/**
 * The order to read a ticket's check runs in (given latest first), six at most. First the runs of stages already seen
 * to store pictures, latest first. Then the others by turns across stages: the latest run of each stage, then the second
 * latest of each, and so on. The console knows no stage by name: a stage that runs the app after the check, several times
 * on a ticket sent back to merge, must not hide the one check that stored the pictures.
 */
export function readingOrder(runs: readonly CheckRun[], learned: ReadonlySet<string>): CheckRun[] {
  const first = runs.filter((r) => learned.has(r.stage));
  // The other stages, in the order of their latest run, each with its runs latest first.
  const byStage = new Map<string, CheckRun[]>();
  for (const r of runs) {
    if (learned.has(r.stage)) continue;
    const list = byStage.get(r.stage);
    if (list) list.push(r);
    else byStage.set(r.stage, [r]);
  }
  const turns: CheckRun[] = [];
  const lists = [...byStage.values()];
  const longest = Math.max(0, ...lists.map((l) => l.length));
  for (let k = 0; k < longest; k++) {
    for (const list of lists) {
      const r = list[k];
      if (r) turns.push(r);
    }
  }
  return [...first, ...turns].slice(0, MAX_RUNS_READ);
}

/**
 * What to show for a ticket, from the readings of its check runs in the order they were read: the first run that stored
 * pictures. `runs` are all the ticket's check runs, latest first: `earlier` says a later run of the same stage stored
 * none. Runs of other stages in between do not count. Null when no run read so far stored any.
 */
export function chooseDelivered(readings: readonly { run: CheckRun; reading: RunReading | null }[], runs: readonly CheckRun[]): Delivered | null {
  const found = readings.find((r) => r.reading !== null && r.reading.pictures.length > 0);
  if (!found?.reading) return null;
  const latestOfStage = runs.find((r) => r.stage === found.run.stage);
  return {
    runId: found.run.id,
    pictures: found.reading.pictures,
    summary: found.reading.summary,
    at: found.reading.at,
    earlier: latestOfStage !== undefined && latestOfStage.id !== found.run.id,
  };
}

// ---------------------------------------------------------------------------------------------------------------
// The Gallery's periods

export type GalleryPeriod = 'today' | 'yesterday' | 'week';

export const GALLERY_PERIODS: readonly { id: GalleryPeriod; name: string }[] = [
  { id: 'today', name: 'Today' },
  { id: 'yesterday', name: 'Yesterday' },
  { id: 'week', name: 'Last 7 days' },
];

/** The local midnight that starts the day `days` after the one of `at`: calendar days, so a change of clock costs no hour. */
function dayStart(at: number, days = 0): number {
  const d = new Date(at);
  d.setHours(0, 0, 0, 0);
  d.setDate(d.getDate() + days);
  return d.getTime();
}

/** A period in local time, its end excluded. Today and the week run to the end of today. */
export function periodBounds(period: GalleryPeriod, now: number): { from: number; to: number } {
  if (period === 'yesterday') return { from: dayStart(now, -1), to: dayStart(now) };
  if (period === 'week') return { from: dayStart(now, -6), to: dayStart(now, 1) };
  return { from: dayStart(now), to: dayStart(now, 1) };
}

/** The tickets merged in a period, latest merge first. */
export function mergedIn<T extends Pick<Ticket, 'mergedAt'>>(tickets: readonly T[], period: GalleryPeriod, now: number): T[] {
  const { from, to } = periodBounds(period, now);
  const at = (t: T): number => (t.mergedAt ? Date.parse(t.mergedAt) : NaN);
  return tickets
    .filter((t) => {
      const m = at(t);
      return Number.isFinite(m) && m >= from && m < to;
    })
    .sort((a, b) => at(b) - at(a));
}
