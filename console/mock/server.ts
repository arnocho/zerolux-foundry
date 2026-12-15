// A made-up factory for `npm run dev:mock`: it answers the same paths as the engine, from memory, on this machine only.
// It exists to try every screen and every action without touching a real factory. It is never part of a build.
import type { IncomingMessage, ServerResponse } from 'node:http';
import type { Plugin } from 'vite';
import type { ApiItem, ApiRun, Ask, AttentionList, Codebase, ForgeSubjects, HeldStart, Hold, Holds } from '../src/api/types.ts';
import type { GraphInput, TicketState } from '../src/model/flow.ts';
import { identitiesOf, qualityOf, rightsOf, type HistorySpec, type IdentityUse, type MergeSpec } from './foundry.ts';
import { providerEvents, rawPicture, runDetail, type RunInput } from './runs.ts';

const GROUPS: [kind: string, stages: [id: string, label: string][]][] = [
  ['intake', [['order', 'Order'], ['triage', 'Triage'], ['link', 'Link']]],
  ['build', [['plan', 'Plan'], ['stage-build', 'Build']]],
  ['check', [['stage-check', 'Review'], ['stage-host', 'Run it']]],
  ['merge', [['landgate', 'Land gate'], ['land', 'Land'], ['close', 'Drop or reshape']]],
];
const MAIN = ['order', 'triage', 'link', 'plan', 'stage-build', 'stage-check', 'stage-host', 'landgate'];

/** The made-up pack every project runs on. */
interface MockPack {
  /** As the address of its graph names it. */
  key: string;
  /** As the names of its workflows start. */
  prefix: string;
  /** Labels that differ from the ones in GROUPS, by stage. */
  labels: Record<string, string>;
}
const SOFTWARE: MockPack = { key: 'acme.software-factory', prefix: 'acme/software-factory', labels: {} };
const PACKS = [SOFTWARE];
const fullOf = (pack: MockPack, stage: string): string => `${pack.prefix}:${stage}`;
/** The stages of a pack in the order of the flow, each with its full name and its label. */
const stagesOf = (pack: MockPack): { id: string; name: string; label: string }[] =>
  GROUPS.flatMap(([, stages]) => stages.map(([id, label]) => ({ id, name: fullOf(pack, id), label: pack.labels[id] ?? label })));

/** Only what the console reads of a pack: its groups, its stages and the arrows between them. */
function graphOf(pack: MockPack): GraphInput {
  const full = (stage: string): string => fullOf(pack, stage);
  return {
    groups: GROUPS.map(([kind, stages]) => ({ kind, stages: stages.map(([id]) => id) })),
    stages: stagesOf(pack).map((stage) => ({ name: stage.name, display: { label: stage.label, short: stage.label } })),
    arrows: [
      ...MAIN.slice(0, -1).map((s, i) => ({ from: { stage: full(s) }, to: full(MAIN[i + 1] as string), active: true })),
      { from: { stage: full('landgate') }, to: full('land'), active: true },
      { from: { stage: full('stage-check') }, to: full('stage-build'), active: true },
      { from: { stage: full('land') }, to: full('stage-build'), active: true },
      { from: { stage: full('landgate') }, to: full('stage-build'), active: true },
      { from: { stage: full('close') }, to: full('link'), active: true },
    ],
  };
}

interface MockProject {
  id: string;
  name: string;
  /** False for a project added from the screen: registered, with no label watched and no ticket. */
  watched: boolean;
  branch: string | null;
  pack: MockPack;
  /** True for the project whose steps receive identities. */
  infra?: boolean;
}
const PROJECTS: MockProject[] = [
  { id: 'mock-palette', name: 'acme/palette-lab', watched: true, branch: 'main', pack: SOFTWARE },
  { id: 'mock-docs', name: 'acme/docs-site', watched: true, branch: 'main', pack: SOFTWARE },
  // A made-up infrastructure project on the same pack: its plan step reads the cloud with one identity, and its merge
  // step changes it with another, once the operator said so.
  { id: 'mock-infra', name: 'acme/cloud-landing', watched: true, branch: 'main', pack: SOFTWARE, infra: true },
];

interface Step {
  stage: string;
  at: number;
  end: number | null;
  status: ApiRun['status'];
  outcome: string | null;
}
interface MockTicket {
  project: string;
  n: number;
  title: string;
  state: TicketState;
  steps: Step[];
  ask: boolean;
  /** Something the engine holds for a person that is no question: here, a usage limit. */
  limit?: boolean;
  mergedAt: number | null;
  ended: string | null;
  /** When it was ended; a ticket ended before the made-up factory started has none. */
  endedAt?: number;
  answers: { at: number; question: string; decision: string; text: string }[];
  files: number;
}

const MIN = 60_000;
/** As on the real factory: between two runs nothing runs on a ticket for a few seconds, and the engine reads it at rest. */
const GAP_MS = 2600;
const start = Date.now();
let seq = 0;

function ticket(project: string, n: number, title: string, through: string[], state: TicketState, agoMin: number, extra: Partial<MockTicket> = {}): MockTicket {
  const t0 = start - agoMin * MIN;
  const steps = through.map((stage, i): Step => {
    const last = i === through.length - 1;
    const at = t0 + i * 3 * MIN;
    if (!last || state === 'done' || state === 'resting' || state === 'queued') return { stage, at, end: at + 2 * MIN + 14_000, status: 'completed', outcome: 'ok' };
    const status: ApiRun['status'] = state === 'failed' ? 'failed' : state === 'stopped' ? 'cancelled' : state === 'waiting' ? 'paused' : 'running';
    return { stage, at, end: status === 'failed' || status === 'cancelled' ? at + 90_000 : null, status, outcome: null };
  });
  return { project, n, title, state, steps, ask: false, mergedAt: null, ended: null, answers: [], files: through.includes('stage-build') ? 3 + (n % 9) : 0, ...extra };
}

const ALL = [...MAIN, 'land'];
/** The same road with one trip back from review to the builder: the replay has loops to show in the past too. */
const ALL_TWICE = [...MAIN.slice(0, 6), 'stage-build', 'stage-check', 'stage-host', 'landgate', 'land'];
/** The made-up factory as it is when it starts. */
const seed = (): MockTicket[] => {
  const list = [
  ticket('mock-palette', 23, 'Dark mode for the palette page', ['order'], 'running', 4),
  ticket('mock-palette', 22, 'Copy a colour with one click', ['order', 'triage', 'link'], 'queued', 21),
  ticket('mock-palette', 20, 'Share a palette by link', ['order', 'triage', 'link'], 'running', 16),
  ticket('mock-palette', 21, 'Export a palette as CSS variables', MAIN.slice(0, 5), 'running', 38),
  ticket('mock-palette', 19, 'Keep the last palette after a reload, even when the browser was closed in between', MAIN.slice(0, 4), 'failed', 95),
  ticket('mock-palette', 17, 'Contrast badge on each swatch', [...MAIN.slice(0, 6), 'stage-build', 'stage-check'], 'running', 70),
  ticket('mock-palette', 18, 'Sort swatches by hue', MAIN, 'waiting', 52, { ask: true }),
  ticket('mock-docs', 9, 'Announce a merge in the team channel', ALL, 'done', 60 * 5, { mergedAt: start - 60 * 4.4 * MIN }),
  ticket('mock-palette', 16, 'Rename a palette', ALL_TWICE, 'done', 60 * 26, { mergedAt: start - 60 * 25.2 * MIN }),
  ticket('mock-palette', 15, 'Undo the last colour change', ALL, 'done', 60 * 50, { mergedAt: start - 60 * 49 * MIN }),
  ticket('mock-docs', 8, 'Search box on every page', ALL, 'done', 60 * 75, { mergedAt: start - 60 * 74 * MIN }),
  ticket('mock-palette', 14, 'Keyboard shortcuts for the swatch grid', ALL, 'done', 60 * 99, { mergedAt: start - 60 * 98 * MIN }),
  ticket('mock-palette', 13, 'Import a palette from an image', ALL_TWICE, 'done', 60 * 120, { mergedAt: start - 60 * 119 * MIN }),
  ticket('mock-docs', 7, 'Old idea, dropped', ['order', 'triage', 'close'], 'done', 60 * 30, { ended: 'dropped' }),
  ticket('mock-docs', 11, 'Table of contents on long pages', MAIN.slice(0, 6), 'stopped', 180),
  ticket('mock-docs', 12, 'Link checker for the whole site', MAIN.slice(0, 5), 'waiting', 33, { limit: true }),
  // Tickets whose next start waits behind a hold (see `seedHolds`). Each had a run in progress when the hold was set:
  // the run finished, as a hold cancels nothing, and the start of the next stage has waited since.
  ticket('mock-docs', 10, 'Dark theme for code samples', ['order', 'triage', 'link'], 'resting', 28),
  ticket('mock-infra', 5, 'Private endpoint for the build cache', ['order', 'triage', 'link', 'plan'], 'resting', 58),
  ticket('mock-infra', 6, 'Rotate the key vault access policy', ['order'], 'resting', 48),
  ticket('mock-infra', 4, 'Tag every resource group with its owner', ALL, 'done', 60 * 51, { mergedAt: start - 60 * 50.4 * MIN }),
  ];
  list[6]?.answers.push({ at: start - 40 * MIN, question: 'Two ways to sort: by hue, or by hue then lightness?', decision: 'other', text: 'Hue then lightness.' });
  return list;
};
const tickets: MockTicket[] = seed();

const runId = (t: MockTicket, i: number): string => `run-${t.project}-${t.n}-${i}`;
const refOf = (t: MockTicket): string => `ask-${t.project}-${t.n}-${t.steps.length}`;
const iso = (ms: number): string => new Date(ms).toISOString();
const projectOf = (t: MockTicket): MockProject => PROJECTS.find((p) => p.id === t.project) as MockProject;
/** The full name of a stage for a ticket: its project's pack names it. */
const full = (t: MockTicket, stage: string): string => fullOf(projectOf(t).pack, stage);
const keyOf = (t: MockTicket): string => `issue-${t.n}`;

// ---------------------------------------------------------------------------------------------------------------
// Holds: what stops new starts, and the starts that wait. A hold cancels nothing: the run in progress finishes.

let holdSeq = 0;
let startSeq = 0;
/**
 * The holds the made-up factory starts with: one a person set on the infrastructure project, and the one the engine
 * set when docs-site reached the usage limit. palette-lab is under no hold, so the flow keeps moving there.
 */
const seedHolds = (): Hold[] => [
  { id: 'hold-seed-1', scope: 'project', codebaseId: 'mock-infra', item: null, kind: 'operator', reason: 'The subscription is being moved: nothing may start until the move is done', by: 'operator', setAt: iso(start - 47 * MIN), liftsAt: null },
  // The same limit that paused docs-site #12 (see `toLimit`): it lifts by itself when the provider resets it.
  { id: 'hold-seed-2', scope: 'project', codebaseId: 'mock-docs', item: null, kind: 'usage', reason: "The AI provider's usage limit is reached", by: 'engine', setAt: iso(start - 20 * MIN), liftsAt: iso(start + 95 * MIN) },
];
const holds: Hold[] = seedHolds();
const covers = (hold: Hold, codebaseId: string, item: string): boolean =>
  hold.scope === 'installation' || (hold.codebaseId === codebaseId && (hold.scope === 'project' || hold.item === item));
const covered = (codebaseId: string, item: string): boolean => holds.some((hold) => covers(hold, codebaseId, item));

/** The stage a ticket goes to after the last one it ran. */
const nextOf = (t: MockTicket): string => MAIN[MAIN.indexOf(t.steps.at(-1)?.stage ?? 'order') + 1] ?? 'landgate';
/** A start that waits for a stage of the ticket, since the time given. */
function waitingStart(t: MockTicket, stage: string, since: number): HeldStart {
  return { id: `start-${++startSeq}`, codebaseId: t.project, item: keyOf(t), workflow: full(t, stage), binding: `${t.project}:factory`, heldSince: iso(since) };
}
/** The starts that wait when the made-up factory starts: one for each ticket at rest under a hold, since its last run ended. */
const seedStarts = (from: readonly MockTicket[]): HeldStart[] =>
  from.filter((t) => t.state === 'resting' && t.ended === null && covered(t.project, keyOf(t))).map((t) => waitingStart(t, nextOf(t), (t.steps.at(-1)?.end ?? start) + GAP_MS));
const heldStarts: HeldStart[] = seedStarts(tickets);

/** A project as GET /api/codebases lists it: `item_packs` names the pack once a ticket of the project ran on it. */
function toCodebase(p: MockProject): Record<string, unknown> {
  const now = iso(start);
  return {
    id: p.id,
    name: p.name,
    repository_url: `https://github.com/${p.name}.git`,
    default_cwd: '/workspace',
    default_branch: p.branch,
    ai_assistant_type: null,
    kind: 'repo',
    commands: {},
    created_at: now,
    updated_at: now,
    item_packs: tickets.some((t) => t.project === p.id) ? [p.pack.key] : [],
  };
}

/** The figures a run reports: none for the first stage, which runs no model. Its steps' figures add up to these. */
const spendOf = (stage: string, i: number): { input: number; output: number } | null => (stage === 'order' ? null : { input: 38_000 + i * 1700, output: 2400 });

/** What runs.ts needs to play run `i` of a ticket. */
function runInput(t: MockTicket, i: number): RunInput | null {
  const s = t.steps[i];
  if (!s) return null;
  const project = projectOf(t);
  return {
    id: runId(t, i),
    codebaseId: project.id,
    itemId: `item-${t.project}-${t.n}`,
    repo: project.name,
    ticketKey: `${t.project}#${t.n}`,
    title: t.title,
    stage: s.stage,
    workflow: full(t, s.stage),
    at: s.at,
    end: s.end,
    status: s.status,
    checkRound: s.stage === 'stage-check' ? t.steps.slice(0, i).filter((x) => x.stage === 'stage-check').length : null,
    spend: spendOf(s.stage, i),
    clockFrom: start,
  };
}

function toItem(t: MockTicket): ApiItem {
  const project = projectOf(t);
  const runs = t.steps.map(
    (s, i): ApiRun => ({
      id: runId(t, i),
      workflow: full(t, s.stage),
      pack: { key: project.pack.key, workflow: s.stage },
      status: s.status,
      outcome: s.outcome,
      startedAt: iso(s.at),
      completedAt: s.end === null ? null : iso(s.end),
      cause: null,
      // The first stage reports no figures, as on a real factory: a total of tokens is then a floor.
      spend: { usd: null, inputTokens: spendOf(s.stage, i)?.input ?? null, outputTokens: spendOf(s.stage, i)?.output ?? null },
      changeSize: { base: 'b'.repeat(40), commit: 'c'.repeat(40), files: MAIN.indexOf(s.stage) >= 4 || s.stage === 'land' ? t.files : 0, added: t.files * 12, removed: t.files * 4 },
      hasResult: s.status === 'completed',
      resultCommit: null,
      awaitingExecution: null,
      heldBehind: null,
      operatorPause: null,
      startLimit: null,
    }),
  );
  const queued = t.state === 'queued';
  const lastRun = runs.at(-1);
  // Only the fields the console reads carry made-up values; the others are empty, as the engine sends them for a plain ticket.
  return {
    item: { id: `item-${t.project}-${t.n}`, projectKey: project.name, key: `issue-${t.n}`, title: null },
    standing: { runId: queued ? null : (lastRun?.id ?? null), state: t.state, pack: project.pack.key },
    runs,
    queued: queued
      ? [{ requestId: `req-${t.n}`, workflow: full(t, nextOf(t)), resource: null, hostId: null, queuedAt: iso(start - 6 * MIN), ahead: 1, blockedBy: null, heldBehind: null, waitsForRunLimit: false }]
      : [],
    merged: t.mergedAt === null ? null : { change: `https://github.com/${project.name}/pull/${t.n + 100}`, commit: 'd'.repeat(40), at: iso(t.mergedAt), recordedAt: iso(t.mergedAt), via: 'land', fromRun: { runId: lastRun?.id ?? '', nodePath: 'land' } },
    ended: t.ended === null ? null : { kind: 'ended', id: `end-${t.n}`, reason: t.ended, at: iso(t.endedAt ?? start - 60 * 29 * MIN), via: 'console', by: null, fromRun: null },
    answers: t.answers.map((a, i) => ({
      kind: 'ask',
      ref: `answered-${t.n}-${i}`,
      at: iso(a.at),
      question: a.question,
      answer: { decision: a.decision, text: a.text },
      chosen: { id: a.decision, does: '' },
      via: 'console',
      by: null,
      withdrawn: false,
    })),
    questions: [],
    waits: [],
    links: [],
    landing: null,
    priority: { own: null, inheritedFrom: [] },
    workOrder: null,
    dependsOn: [],
    runLimit: null,
    degraded: null,
    hold: null,
    held: [],
    skipped: [],
    startLimits: [],
  } as unknown as ApiItem;
}

/** What the gate asks on a ticket, in the words of its pack. */
function gateQuestion(t: MockTicket): { node: string; message: string; options: { id: string; label: string; does: string }[]; why: string } {
  const back = { id: 'send-back', label: 'Send it back', does: 'The same builder carries on with what you say.' };
  if (projectOf(t).infra) {
    return {
      node: 'Land gate',
      message: 'The dry run shows the change the ticket asks for and nothing else. Review found nothing to fix.\n\nIt changes a protected path, so applying it needs your word. May it be applied?',
      options: [
        { id: 'land', label: 'Apply it', does: 'The change is merged, then applied by the one step that receives the identity that may write.' },
        back,
        { id: 'drop', label: 'Drop it', does: 'The change is closed. Nothing is merged and nothing is applied.' },
      ],
      why: 'The dry run matches the plan and destroys nothing.',
    };
  }
  const options = [
    { id: 'land', label: 'Merge it', does: 'The change is merged into the branch everyone builds on.' },
    back,
    { id: 'drop', label: 'Drop it', does: 'The change is closed without being merged.' },
  ];
  // The ticket that asks when the made-up factory starts has its own words; the others share plainer ones.
  if (t.project === 'mock-palette' && t.n === 18) {
    return {
      node: 'Land gate',
      message: 'The change sorts swatches by hue, then by lightness. Review found nothing to fix and the app starts.\n\nIt touches the shared colour helper, which two other pages use. May it land?',
      options,
      why: 'Small change, tests green, the two other pages render the same.',
    };
  }
  return {
    node: 'Land gate',
    message: 'Review found nothing to fix and the app starts.\n\nThe change touches a file that other pages use. May it land?',
    options,
    why: 'Small change, tests green.',
  };
}

function toAsk(t: MockTicket): Ask {
  const project = projectOf(t);
  const question = gateQuestion(t);
  return {
    kind: 'attention',
    ref: refOf(t),
    project: { key: project.name, codebaseId: project.id, name: project.name },
    item: { id: `item-${t.project}-${t.n}`, projectKey: project.name, key: `issue-${t.n}`, title: null },
    priority: null,
    revision: 1,
    labels: [],
    // Since its gate run started, and for the one that asks from the start, since twelve minutes before.
    pausedAt: iso(Math.max(start - 12 * MIN, t.steps.at(-1)?.at ?? 0)),
    run: { id: runId(t, t.steps.length - 1), workflow: full(t, 'landgate'), parentRunId: null, fanOut: null, context: null, node: question.node, occurrence: 'gate-1' },
    message: question.message,
    form: 'select',
    options: question.options,
    other: true,
    recommendation: { option: 'land', why: question.why, confidence: 'high' },
  } as unknown as Ask;
}

function toLimit(t: MockTicket): AttentionList['items'][number] {
  const project = projectOf(t);
  return {
    kind: 'usage_limit',
    ref: `limit-${t.project}-${t.n}`,
    project: { key: project.name, codebaseId: project.id, name: project.name },
    item: { id: `item-${t.project}-${t.n}`, projectKey: project.name, key: `issue-${t.n}`, title: null },
    priority: null,
    revision: 1,
    labels: [],
    pausedAt: iso(start - 20 * MIN),
    run: { id: runId(t, t.steps.length - 1), workflow: full(t, t.steps.at(-1)?.stage ?? 'order'), parentRunId: null, fanOut: null, context: null },
    resetAt: iso(start + 95 * MIN),
    provider: 'made-up provider',
  } as unknown as AttentionList['items'][number];
}

// The factory at work: every few seconds one running ticket moves on, until it reaches the land gate and asks.
const listeners = new Set<ServerResponse>();
const MAX_LISTENERS = 20;
function changed(): void {
  seq++;
  for (const res of listeners) res.write(`data: ${JSON.stringify({ type: 'attention', cursor: `mock:${seq}`, needs: 'look' })}\nid: mock:${seq}\n\n`);
}
function finish(t: MockTicket, status: ApiRun['status'], outcome: string | null): void {
  const last = t.steps.at(-1);
  if (!last) return;
  last.end = Date.now();
  last.status = status;
  last.outcome = outcome;
}
function begin(t: MockTicket, next: string, state: TicketState = 'running'): void {
  t.steps.push({ stage: next, at: Date.now(), end: null, status: state === 'waiting' ? 'paused' : 'running', outcome: null });
  t.state = state;
  if (next === 'stage-build' && t.files === 0) t.files = 4;
}
/** Starts the ticket's next stage, or keeps the start waiting when a hold covers the ticket: it then leaves at the lift. */
function startStage(t: MockTicket, next: string): void {
  if (covered(t.project, keyOf(t))) {
    heldStarts.push(waitingStart(t, next, Date.now()));
    t.state = 'resting';
    return;
  }
  begin(t, next, next === 'landgate' ? 'waiting' : 'running');
  if (next === 'landgate') t.ask = true;
}
function advance(t: MockTicket, next: string): void {
  finish(t, 'completed', 'ok');
  startStage(t, next);
}
/** The starts no hold covers any more leave, in the order they came. Says how many left. */
function release(): number {
  let released = 0;
  for (const waiting of [...heldStarts]) {
    if (covered(waiting.codebaseId, waiting.item)) continue;
    heldStarts.splice(heldStarts.indexOf(waiting), 1);
    released++;
    const t = tickets.find((x) => x.project === waiting.codebaseId && keyOf(x) === waiting.item);
    // Somebody may have closed the ticket while its start waited.
    if (!t || t.state !== 'resting' || t.ended !== null) continue;
    startStage(t, waiting.workflow.slice(waiting.workflow.lastIndexOf(':') + 1));
  }
  return released;
}
/** The hold the engine set at the usage limit lifts by itself once its time has come. True when one did. */
function expire(): boolean {
  const due = holds.filter((hold) => hold.kind === 'usage' && hold.liftsAt !== null && Date.parse(hold.liftsAt) <= Date.now());
  if (due.length === 0) return false;
  for (const hold of due) holds.splice(holds.indexOf(hold), 1);
  // The limit is over: the run it paused carries on, and is no longer held for a person.
  for (const t of tickets) {
    if (!t.limit || !due.some((hold) => hold.codebaseId === null || hold.codebaseId === t.project)) continue;
    t.limit = false;
    const last = t.steps.at(-1);
    if (t.state === 'waiting' && last) {
      t.state = 'running';
      last.status = 'running';
    }
  }
  release();
  return true;
}
let turn = 0;
/** True once a check asked the made-up factory to stop moving by itself. */
let frozen = false;
/** One step of work: on the ticket given, else on the running tickets in turn. */
function work(pick?: MockTicket): void {
  const running = tickets.filter((t) => t.state === 'running');
  const t = pick ?? running[turn++ % Math.max(1, running.length)];
  if (!t || t.state !== 'running') return;
  const at = t.steps.at(-1)?.stage ?? 'order';
  if (at === 'land') {
    finish(t, 'completed', 'landed');
    t.state = 'done';
    t.mergedAt = Date.now();
  } else {
    const next = MAIN[MAIN.indexOf(at) + 1] ?? 'landgate';
    finish(t, 'completed', 'ok');
    t.state = 'resting';
    setTimeout(() => {
      // Somebody may have closed it meanwhile.
      if (t.state !== 'resting' || t.ended !== null) return;
      startStage(t, next);
      changed();
    }, GAP_MS);
  }
  changed();
}

function send(res: ServerResponse, status: number, body: unknown): void {
  res.statusCode = status;
  res.setHeader('content-type', 'application/json');
  res.end(JSON.stringify(body));
}
function readBody(req: IncomingMessage): Promise<Record<string, unknown>> {
  return new Promise((resolve) => {
    let raw = '';
    req.on('data', (chunk: Buffer) => {
      raw += chunk.toString('utf8');
      if (raw.length > 100_000) req.destroy();
    });
    req.on('end', () => {
      try {
        const data: unknown = JSON.parse(raw || '{}');
        resolve(data && typeof data === 'object' ? (data as Record<string, unknown>) : {});
      } catch {
        resolve({});
      }
    });
    // A request cut short (too long, or dropped) still gets an answer to its handler.
    req.on('close', () => resolve({}));
    req.on('error', () => resolve({}));
  });
}
const asked = new Set<number>();
/** Why the made-up factory could not use an answer it first took, by the question's ref. */
const refusals: Record<string, string> = {};
const byRun = (id: string): MockTicket | undefined => tickets.find((t) => t.steps.some((_, i) => runId(t, i) === id));

const DAY = 24 * 60 * MIN;

/** What the quality figures of a project are made of beyond the merged tickets on the flow: see HistorySpec in foundry.ts. */
interface Story extends Omit<HistorySpec, 'merges'> {
  /** The tickets merged before the ones on the flow, most recent first: each is older than anything the flow shows. */
  older: number[];
  /** The line the gate names when it asks on a ticket of this project. */
  gateLine: string;
}
const STORIES: Story[] = [
  {
    codebaseId: 'mock-palette',
    repo: 'acme/palette-lab',
    older: [12, 11, 10, 9, 8, 6, 5, 4, 2, 1],
    gateLine: 'size and reach',
    against: {
      16: [{ kind: 'unchecked', what: 'its landed check has not finished' }],
      15: [
        { kind: 'defect', what: 'Undo forgets a colour changed by dragging' },
        { kind: 'revert', what: 'reverted by 4f2a9c1' },
      ],
      14: [{ kind: 'defect', what: 'Arrow keys skip the last swatch of a row' }],
      9: [{ kind: 'branch', what: 'the landed check ended `red`' }],
    },
    // Every ask on `size and reach` was answered land: the page marks such a line.
    asks: {
      12: { line: 'tests', answer: 'send-back' },
      10: { line: 'size and reach', answer: 'land' },
      8: { line: 'tests', answer: 'land' },
      5: { line: 'size and reach', answer: 'land' },
      4: { line: null, answer: '' },
      2: { line: 'protected paths', answer: 'land' },
      1: { line: 'size and reach', answer: 'land' },
    },
    behind: [11, 6],
    dropped: [{ number: 7, at: start - 34 * DAY, line: 'protected paths' }],
    notFollowed: [
      // The first review of #17 sent its change back, and its second review is still running.
      { number: 17, at: start - 55 * MIN + 134_000 },
      { number: 3, at: start - 48 * DAY },
    ],
    differs: {
      14: [{ line: 'tests', how: 'the gate passed a line the program did not', program: 'no test ran on the last commit of the change' }],
      10: [{ line: 'size and reach', how: 'the gate failed a line the program holds', program: '6 files changed, all under src/swatches' }],
    },
    missed: { 13: 'ran, kept nothing' },
    programFrom: start - 30 * DAY,
    revertsRead: true,
    // GitHub lists more bug issues on this repository than the program reads: the figure is `not read`, not zero.
    bugsRead: false,
  },
  {
    codebaseId: 'mock-docs',
    repo: 'acme/docs-site',
    older: [6, 5, 4, 3, 2, 1],
    gateLine: 'size and reach',
    against: { 8: [{ kind: 'branch', what: 'the landed check ended `red`' }] },
    asks: {
      6: { line: 'tests', answer: 'send-back' },
      3: { line: 'it can be undone', answer: 'land' },
    },
    behind: [2],
    dropped: [],
    notFollowed: [],
    differs: {},
    missed: {},
    programFrom: start - 30 * DAY,
    revertsRead: true,
    bugsRead: true,
  },
  {
    codebaseId: 'mock-infra',
    repo: 'acme/cloud-landing',
    older: [3, 2, 1],
    gateLine: 'protected paths',
    against: {},
    // Every change to the infrastructure touches a protected path: the gate asks each time.
    asks: {
      4: { line: 'protected paths', answer: 'land' },
      3: { line: 'protected paths', answer: 'land' },
      2: { line: 'protected paths', answer: 'land' },
      1: { line: 'protected paths', answer: 'land' },
    },
    behind: [],
    dropped: [],
    notFollowed: [],
    differs: {},
    missed: {},
    programFrom: start - 30 * DAY,
    revertsRead: true,
    bugsRead: true,
  },
];

/** A project's history as of now: its merged tickets on the flow, then the older ones its story names. */
function historyOf(story: Story): HistorySpec {
  const merged = tickets.filter((t) => t.project === story.codebaseId && t.mergedAt !== null).sort((x, y) => (y.mergedAt ?? 0) - (x.mergedAt ?? 0));
  const against = { ...story.against };
  const asks = { ...story.asks };
  for (const t of merged) {
    // Merged since the made-up factory started: the operator said land at its gate, and its landed check has not finished.
    if ((t.mergedAt ?? 0) <= start) continue;
    against[t.n] = [{ kind: 'unchecked', what: 'its landed check has not finished' }];
    asks[t.n] = { line: story.gateLine, answer: 'land' };
  }
  const onFlow = merged.map((t): MergeSpec => {
    const stages = t.steps.map((step) => step.stage);
    return { number: t.n, at: t.mergedAt ?? start, gateRun: runId(t, stages.lastIndexOf('landgate')), checks: Math.max(1, stages.filter((stage) => stage === 'stage-check').length) };
  });
  // The older merges are spread over the fifty days before the flow's own, and one in three went through the check twice.
  const older = story.older.map((number, i): MergeSpec => ({ number, at: start - (8 + ((i + 0.5) * 50) / story.older.length) * DAY, checks: number % 3 === 1 ? 2 : 1 }));
  return { ...story, against, asks, merges: [...onFlow, ...older] };
}

const HOLD_SCOPES = new Set<Hold['scope']>(['installation', 'project', 'item']);

/** The most recent run of a project on one of the stages given, with the step of that stage that received the identity. */
function lastUse(project: string, steps: Record<string, string>): IdentityUse | null {
  let last: IdentityUse | null = null;
  for (const t of tickets) {
    if (t.project !== project) continue;
    t.steps.forEach((s, i) => {
      const node = steps[s.stage];
      if (node && (!last || s.at > last.at)) last = { at: s.at, runId: runId(t, i), node };
    });
  }
  return last;
}

async function handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
  const url = new URL(req.url ?? '/', 'http://mock');
  const path = url.pathname;
  const get = req.method === 'GET';
  const post = req.method === 'POST';

  // ---- What the engine adds: holds, rights, identities, quality ----
  if (get && path === '/api/holds') {
    if (expire()) changed();
    const answer: Holds = { holds, held: heldStarts };
    return send(res, 200, answer);
  }
  if (post && path === '/api/holds') {
    const body = await readBody(req);
    const scope = body.scope as Hold['scope'];
    const reason = typeof body.reason === 'string' ? body.reason.trim() : '';
    if (!HOLD_SCOPES.has(scope)) return send(res, 400, { error: 'A hold covers the installation, a project or an item.' });
    if (!reason) return send(res, 400, { error: 'A hold needs a reason.' });
    const project = scope === 'installation' ? null : PROJECTS.find((p) => p.id === body.codebaseId);
    if (scope !== 'installation' && !project) return send(res, 404, { error: 'The made-up factory has no such project.' });
    const item = scope === 'item' && typeof body.item === 'string' ? body.item : null;
    if (scope === 'item' && !item) return send(res, 400, { error: 'A hold on an item names the item.' });
    const hold: Hold = { id: `hold-${++holdSeq}`, scope, codebaseId: project?.id ?? null, item, kind: 'operator', reason: reason.slice(0, 500), by: 'operator', setAt: iso(Date.now()), liftsAt: null };
    holds.push(hold);
    changed();
    return send(res, 200, hold);
  }
  const holdPath = /^\/api\/holds\/([^/]+)$/.exec(path);
  if (req.method === 'DELETE' && holdPath) {
    const id = decodeURIComponent(holdPath[1] as string);
    const hold = holds.find((h) => h.id === id);
    if (!hold) return send(res, 404, { error: 'No such hold: it may have been lifted already.' });
    if (hold.kind === 'usage') return send(res, 409, { error: 'The engine set this hold at the usage limit. It lifts by itself.' });
    holds.splice(holds.indexOf(hold), 1);
    const released = release();
    changed();
    return send(res, 200, { lifted: hold, released });
  }
  if (get && (path === '/api/rights' || path === '/api/identities')) {
    const project = PROJECTS.find((p) => p.id === url.searchParams.get('codebaseId'));
    if (!project) return send(res, 404, { error: 'The made-up factory has no such project.' });
    // A project added from the screen has no pack yet: nothing is declared for it.
    const onPack = tickets.some((t) => t.project === project.id);
    if (path === '/api/rights') return send(res, 200, onPack ? rightsOf(stagesOf(project.pack), project.infra === true) : { workflows: [] });
    if (!onPack || !project.infra) return send(res, 200, { identities: [] });
    // The last use of each identity is the last run of a step that receives it (see INFRA_NEEDS in foundry.ts).
    const reads = lastUse(project.id, { plan: 'plan__plan', 'stage-check': 'tests__tests' });
    const writes = lastUse(project.id, { land: 'merge' });
    return send(res, 200, { identities: identitiesOf(reads, writes) });
  }
  if (get && path === '/api/quality') {
    const id = url.searchParams.get('codebaseId');
    const project = id === null ? null : PROJECTS.find((p) => p.id === id);
    if (id !== null && !project) return send(res, 404, { error: 'The made-up factory has no such project.' });
    const since = url.searchParams.get('since');
    if (since !== null && !/^\d{4}-\d{2}-\d{2}$/.test(since)) return send(res, 400, { error: 'The first day to count is written YYYY-MM-DD.' });
    // The real figures take a moment: the program behind them reads the engine's records and the forge.
    await new Promise((done) => setTimeout(done, 500));
    const stories = project ? STORIES.filter((story) => story.codebaseId === project.id) : STORIES;
    return send(res, 200, qualityOf(stories.map(historyOf), project?.name ?? null, since));
  }

  if (get && path === '/api/health') {
    const active = tickets.filter((t) => t.state === 'running').length;
    const queuedTotal = tickets.filter((t) => t.state === 'queued').length;
    return send(res, 200, { status: 'ok', version: 'demo', concurrency: { active, queuedTotal, maxConcurrent: 8 } });
  }
  if (get && path === '/api/codebases') {
    return send(res, 200, PROJECTS.map(toCodebase) as unknown as Codebase[]);
  }
  if (post && path === '/api/codebases') {
    // Adding a project: the made-up engine "clones" for a moment, then lists it with no label watched and no ticket.
    // An owner named `nobody` stands for a repository GitHub does not have, one named `slow` for a clone that drags on.
    const body = await readBody(req);
    const m = typeof body.url === 'string' ? /^https:\/\/github\.com\/([\w.-]+\/[\w.-]+)$/.exec(body.url) : null;
    if (!m?.[1]) return send(res, 400, { error: 'The made-up factory takes https://github.com/owner/repo and nothing else.' });
    const name = m[1];
    const known = PROJECTS.find((p) => p.name.toLowerCase() === name.toLowerCase());
    if (known) return send(res, 200, toCodebase(known));
    await new Promise((done) => setTimeout(done, name.startsWith('slow/') ? 30_000 : 1200));
    if (name.startsWith('nobody/')) return send(res, 400, { error: `Could not clone https://github.com/${name}: the repository was not found.` });
    const added: MockProject = { id: `mock-${PROJECTS.length + 1}`, name, watched: false, branch: typeof body.base_branch === 'string' ? body.base_branch : null, pack: SOFTWARE };
    PROJECTS.push(added);
    return send(res, 201, toCodebase(added));
  }
  if (get && path === '/api/observing') {
    return send(res, 200, {
      sources: [{ source: 'github-mock', everySeconds: 60, labels: PROJECTS.filter((p) => p.watched).map((p) => ({ bindingId: p.id, label: 'factory', repo: { host: 'github.com', path: p.name } })), unserved: [] }],
      lastPass: null,
      lastPassUnreadable: null,
    });
  }
  const graphPath = /^\/api\/packs\/([^/]+)\/graph$/.exec(path);
  if (get && graphPath) {
    const pack = PACKS.find((p) => p.key === decodeURIComponent(graphPath[1] as string));
    return pack ? send(res, 200, graphOf(pack)) : send(res, 404, { error: 'The made-up factory has no such pack.' });
  }
  if (get && path === '/api/items/window') {
    const project = url.searchParams.get('project');
    return send(res, 200, { window: { since: iso(start - 30 * 24 * 60 * MIN), until: iso(Date.now()) }, items: tickets.filter((t) => t.project === project).map(toItem), next: null, totals: null });
  }
  if (get && path === '/api/forge/subjects') {
    const project = PROJECTS.find((p) => p.id === url.searchParams.get('codebaseId'));
    const wanted = new Set(url.searchParams.getAll('issue').map(Number));
    const subjects: ForgeSubjects = {
      issues: tickets
        .filter((t) => t.project === project?.id && wanted.has(t.n))
        .map((t) => {
          // The forge is slow for one issue: its title comes at the second asking.
          const pending = t.n === 23 && !asked.has(t.n);
          asked.add(t.n);
          return { number: t.n, title: pending ? null : t.title, state: t.mergedAt ? ('closed' as const) : ('open' as const), url: `https://github.com/${project?.name}/issues/${t.n}`, pending };
        }),
      changes: [],
    };
    return send(res, 200, subjects);
  }
  if (get && path === '/api/runs/attention') {
    const items = [...tickets.filter((t) => t.ask).map(toAsk), ...tickets.filter((t) => t.limit).map(toLimit)];
    const list = { runs: [], items, answerRefusals: refusals } as unknown as AttentionList;
    return send(res, 200, list);
  }
  if (get && path === '/api/runs/attention/stream') {
    if (listeners.size >= MAX_LISTENERS) return send(res, 503, { error: 'The made-up factory has too many listeners.' });
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
    res.write(`data: ${JSON.stringify({ type: 'ready', cursor: `mock:${seq}`, needs: 'nothing' })}\nid: mock:${seq}\n\n`);
    listeners.add(res);
    req.on('close', () => listeners.delete(res));
    return;
  }

  if (post && path === '/api/attention/answer') {
    const body = await readBody(req);
    const t = tickets.find((x) => x.ask && refOf(x) === body.ref);
    if (!t) return send(res, 409, { error: 'This question is no longer open.' });
    const text = typeof body.text === 'string' ? body.text : '';
    // To see how a refusal looks: the made-up factory refuses any answer whose words are exactly "refuse".
    if (text === 'refuse') return send(res, 409, { error: 'The made-up factory refused this answer, as asked.' });
    // And to see an answer that is taken, then cannot be used: the words "later". The question stays open, with the reason.
    if (text === 'later') {
      refusals[refOf(t)] = 'the made-up factory could not use it, as asked.';
      changed();
      return send(res, 200, { ref: body.ref, action: 'answer', nothingStarted: true });
    }
    delete refusals[refOf(t)];
    const first: unknown = Array.isArray(body.choose) ? body.choose[0] : undefined;
    const choose = typeof first === 'string' ? first : 'other';
    t.answers.push({ at: Date.now(), question: projectOf(t).infra ? 'May it be applied?' : 'May it land?', decision: choose, text });
    t.ask = false;
    if (choose === 'land') advance(t, 'land');
    else if (choose === 'drop') {
      finish(t, 'completed', 'dropped');
      t.state = 'done';
      t.ended = 'dropped';
      t.endedAt = Date.now();
    } else advance(t, 'stage-build');
    changed();
    return send(res, 200, { ref: body.ref, action: 'answer', continues: choose !== 'drop' });
  }
  const runAction = /^\/api\/workflows\/runs\/([^/]+)\/(resume|cancel)$/.exec(path);
  if (post && runAction) {
    const t = byRun(decodeURIComponent(runAction[1] as string));
    const last = t?.steps.at(-1);
    if (!t || !last) return send(res, 404, { error: 'No such run.' });
    if (runAction[2] === 'resume') {
      if (t.state !== 'failed') return send(res, 409, { error: 'Only a failed run can be run again.' });
      t.steps.push({ stage: last.stage, at: Date.now(), end: null, status: 'running', outcome: null });
      t.state = 'running';
    } else {
      if (t.state !== 'running' && t.state !== 'waiting') return send(res, 409, { error: 'No live owner answered; the run was not changed.' });
      finish(t, 'cancelled', null);
      // As the engine reads it: a run that was cancelled leaves the ticket at rest, not stopped by the engine.
      t.state = 'resting';
      t.ask = false;
      t.limit = false;
    }
    changed();
    return send(res, 200, { success: true, message: 'ok' });
  }
  if (post && path === '/api/items/ends') {
    const body = await readBody(req);
    const t = tickets.find((x) => projectOf(x).name === body.project && `issue-${x.n}` === body.key);
    if (!t) return send(res, 404, { error: 'No such item.' });
    // As the engine does: nothing ends while a run, a queued start or an open question holds the item.
    if (t.ask) return send(res, 409, { error: 'An open question holds this item. Answer it first.', blocker: { kind: 'open_ask', ref: refOf(t) } });
    if (t.state === 'running' || t.state === 'waiting') return send(res, 409, { error: 'A run is in progress on this item. Stop it first.', blocker: { kind: 'run', runId: runId(t, t.steps.length - 1), status: t.state === 'running' ? 'running' : 'paused' } });
    if (t.state === 'queued') return send(res, 409, { error: 'A start waits in the queue for this item.', blocker: { kind: 'queued_start', requestId: `req-${t.n}` } });
    t.state = 'resting';
    t.ask = false;
    t.ended = typeof body.reason === 'string' ? body.reason : 'closed';
    t.endedAt = Date.now();
    // A start that waited behind a hold for a ticket that is now closed has nothing left to start.
    for (const waiting of heldStarts.filter((s) => s.codebaseId === t.project && s.item === keyOf(t))) heldStarts.splice(heldStarts.indexOf(waiting), 1);
    changed();
    return send(res, 201, { kind: 'ended', id: `end-${t.n}`, reason: t.ended, at: iso(Date.now()), via: 'console', by: null, fromRun: null });
  }
  const runPath = /^\/api\/workflows\/runs\/([^/]+)(\/provider-events)?$/.exec(path);
  if (get && runPath) {
    const id = decodeURIComponent(runPath[1] as string);
    const t = byRun(id);
    const input = t ? runInput(t, t.steps.findIndex((_, i) => runId(t, i) === id)) : null;
    if (!input) return send(res, 404, { error: 'Workflow run not found' });
    if (!runPath[2]) return send(res, 200, runDetail(input, Date.now()));
    const answer = providerEvents(input, { step: url.searchParams.get('step'), attemptId: url.searchParams.get('attemptId'), afterSeq: url.searchParams.get('afterSeq') }, Date.now());
    return send(res, answer.status, answer.body);
  }
  // The pictures the made-up checks "stored", served where the console looks for them in this mode (RAW_HOST).
  const raw = /^\/api\/mock-raw\/([\w.-]+)\/([\w.-]+)\/([0-9a-f]{40})\/([0-9a-f]{64}\.png)$/.exec(path);
  if (get && raw) {
    const known = tickets.map((t) => ({ ticketKey: `${t.project}#${t.n}`, repo: projectOf(t).name, title: t.title }));
    const picture = rawPicture(`${raw[1] ?? ''}/${raw[2] ?? ''}`, raw[3] ?? '', raw[4] ?? '', known);
    if (!picture.svg) return send(res, 404, { error: 'Not Found' });
    res.statusCode = 200;
    res.setHeader('content-type', 'image/svg+xml');
    // Drawn here with no script in it; opened on its own, it may still run none.
    res.setHeader('content-security-policy', "default-src 'none'; style-src 'unsafe-inline'");
    res.setHeader('x-content-type-options', 'nosniff');
    res.end(picture.svg);
    return;
  }
  // Hooks of the made-up factory only, for the checks: back to the start with its clock stopped, the clock on again,
  // one step of work right now, a new ticket. They are named apart from the engine's holds, which are something else.
  if (post && path === '/api/mock/freeze') {
    // Back to the first state, and no move of its own from now on: a check then starts from the same factory each time.
    tickets.splice(0, tickets.length, ...seed());
    holdSeq = 0;
    startSeq = 0;
    holds.splice(0, holds.length, ...seedHolds());
    heldStarts.splice(0, heldStarts.length, ...seedStarts(tickets));
    asked.clear();
    for (const ref of Object.keys(refusals)) delete refusals[ref];
    turn = 0;
    frozen = true;
    changed();
    return send(res, 200, { ok: true });
  }
  if (post && path === '/api/mock/thaw') {
    frozen = false;
    return send(res, 200, { ok: true });
  }
  if (post && path === '/api/mock/work') {
    const n = Number(url.searchParams.get('n'));
    const t = tickets.find((x) => x.n === n);
    if (!t || t.state !== 'running') return send(res, 409, { error: 'No running ticket has this number.' });
    work(t);
    return send(res, 200, { ok: true, at: t.steps.at(-1)?.stage });
  }
  if (post && path === '/api/mock/new') {
    const n = Math.max(...tickets.map((t) => t.n)) + 1;
    tickets.unshift(ticket('mock-palette', n, 'A ticket that just came in', ['order'], 'running', (start - Date.now()) / MIN));
    changed();
    return send(res, 200, { ok: true, n });
  }
  return send(res, 404, { error: `The made-up factory has no ${req.method ?? ''} ${path}.` });
}

export function mockApi(): Plugin {
  return {
    name: 'foundry-mock-api',
    configureServer(server) {
      const timer = setInterval(() => {
        if (expire()) changed();
        if (!frozen) work();
      }, 9000);
      server.httpServer?.on('close', () => clearInterval(timer));
      server.middlewares.use((req, res, next) => {
        if (!req.url?.startsWith('/api')) return next();
        handle(req, res).catch(() => send(res, 500, { error: 'The made-up factory tripped.' }));
      });
    },
  };
}
