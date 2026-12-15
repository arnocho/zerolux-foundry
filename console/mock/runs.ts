// The made-up factory's runs, step by step: what GET /api/workflows/runs/{id} and its provider events answer, and the
// pictures its product checks "stored". Everything here is invented; only the shapes follow the API description, which the engine serves as is.
// A completed run plays its steps over its whole length. A run in progress plays one step about every 20 seconds from
// when it started, or from when the made-up factory started for an older one, so the step in progress changes while one
// watches; its agent says or does something every 2 to 3 seconds.
import { createHash } from 'node:crypto';
import type { ApiRun, ProviderEvent, ProviderEventsRead, RunDetail, RunEvent } from '../src/api/types.ts';

/** What the made-up factory knows of one run, handed over by server.ts. */
export interface RunInput {
  id: string;
  codebaseId: string;
  itemId: string;
  /** The project's repository on GitHub, as `owner/name`. */
  repo: string;
  /** The ticket, as `<codebase id>#<issue number>`: what the table of pictures goes by. */
  ticketKey: string;
  title: string;
  stage: string;
  workflow: string;
  at: number;
  end: number | null;
  status: ApiRun['status'];
  /** Which check of the ticket this run is, 0 for the first; null for a run of another stage. */
  checkRound: number | null;
  /** The figures the run reports in the items window, or null for a stage with no model. */
  spend: { input: number; output: number } | null;
  /** When the made-up factory started: a run in progress plays its steps from then at the earliest. */
  clockFrom: number;
}

export interface NodeSpec {
  id: string;
  kind: 'exec' | 'agent';
}
const exec = (id: string): NodeSpec => ({ id, kind: 'exec' });
const agent = (id: string): NodeSpec => ({ id, kind: 'agent' });

/** The steps each stage runs. `order` has no model: scripts only. */
const NODES: Record<string, NodeSpec[]> = {
  order: [exec('base'), exec('read-issue'), exec('route')],
  triage: [exec('base'), agent('triage__triage')],
  link: [exec('base'), agent('link__link')],
  plan: [exec('base'), agent('plan__plan')],
  'stage-build': [exec('base'), agent('build__build'), exec('commit')],
  'stage-check': [exec('base'), agent('review__review'), agent('tests__tests'), agent('product__product'), agent('verdict__verdict')],
  'stage-host': [exec('base'), exec('host-start'), agent('host__host')],
  landgate: [exec('base'), agent('gate__gate')],
  land: [exec('base'), exec('merge'), agent('report__report')],
  close: [exec('base'), agent('close__close')],
};
/** The steps of a stage, by the stage's own name inside its pack. The rights the made-up factory answers list the same steps. */
export const nodesOf = (stage: string): NodeSpec[] => NODES[stage] ?? [exec('base')];

/** How long a step of a run in progress lasts, and the pace of its agent. */
const STEP_MS = 20_000;
const FIRST_EVENT_MS = 1000;
const gapOf = (j: number): number => (j % 2 === 0 ? 2000 : 3000);

const hex = (algorithm: 'sha1' | 'sha256', seed: string): string => createHash(algorithm).update(seed).digest('hex');
const uuid = (seed: string): string => {
  const h = hex('sha1', seed);
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-4${h.slice(13, 16)}-a${h.slice(17, 20)}-${h.slice(20, 32)}`;
};
const iso = (ms: number): string => new Date(ms).toISOString();
/** As the engine writes `created_at` on a run's events, in the format of the API: UTC, a space for the T, whole seconds and no zone. */
const eventTime = (ms: number): string => iso(ms).replace('T', ' ').slice(0, 19);

// ---------------------------------------------------------------------------------------------------------------
// Pictures

interface PictureSpec {
  /** The checks of the ticket, counted from 0, that stored the pictures. */
  rounds: number[];
  count: number;
  /** True for a picture the forge no longer has: its file answers 404. */
  missing?: true;
}

/**
 * Which tickets the product check left pictures on. Most merged tickets have one; #15 has none; #8's file is gone;
 * #14 has two; #16 went through the check twice and only the first stored one; #18 waits at the land gate with one.
 */
const PICTURES: Record<string, PictureSpec> = {
  'mock-docs#9': { rounds: [0], count: 1 },
  'mock-palette#16': { rounds: [0], count: 1 },
  'mock-docs#8': { rounds: [0], count: 1, missing: true },
  'mock-palette#14': { rounds: [0], count: 2 },
  'mock-palette#13': { rounds: [1], count: 1 },
  'mock-palette#18': { rounds: [0], count: 1 },
};

interface StoredPicture {
  sha: string;
  digest: string;
  url: string;
  bytes: number;
  missing: boolean;
}

/** The pictures the check numbered `round` of a ticket stored, if it stored any. */
function picturesOf(ticketKey: string, round: number | null, repo: string): StoredPicture[] {
  const spec = PICTURES[ticketKey];
  if (!spec || round === null || !spec.rounds.includes(round)) return [];
  return Array.from({ length: spec.count }, (_, k) => {
    const seed = `${ticketKey}:${round}:${k}`;
    const sha = hex('sha1', `commit ${seed}`);
    const digest = hex('sha256', `picture ${seed}`);
    return { sha, digest, url: `https://github.com/${repo}/blob/${sha}/${digest}.png?raw=true`, bytes: 38_000 + (parseInt(digest.slice(0, 4), 16) % 20_000), missing: spec.missing === true };
  });
}

/** What GET /api/mock-raw/<owner>/<repo>/<sha>/<file> answers: a small app page drawn in SVG, or nothing. */
export function rawPicture(repo: string, sha: string, file: string, tickets: readonly { ticketKey: string; repo: string; title: string }[]): { status: 200 | 404; svg: string | null } {
  for (const t of tickets) {
    if (t.repo !== repo) continue;
    for (const round of PICTURES[t.ticketKey]?.rounds ?? []) {
      const found = picturesOf(t.ticketKey, round, t.repo).find((p) => p.sha === sha && `${p.digest}.png` === file);
      if (found) return found.missing ? { status: 404, svg: null } : { status: 200, svg: drawPage(t.title, found.digest) };
    }
  }
  return { status: 404, svg: null };
}

const escapeXml = (text: string): string => text.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

function drawPage(title: string, digest: string): string {
  const hue = parseInt(digest.slice(0, 4), 16) % 360;
  const accent = `hsl(${hue} 62% 48%)`;
  const soft = `hsl(${hue} 60% 94%)`;
  const line = title.length > 46 ? `${title.slice(0, 45)}…` : title;
  const swatches = [0, 1, 2, 3, 4].map((i) => `<rect x="${40 + i * 112}" y="200" width="100" height="120" rx="10" fill="hsl(${(hue + i * 28) % 360} 58% ${44 + i * 7}%)"/>`).join('');
  return [
    '<svg xmlns="http://www.w3.org/2000/svg" width="640" height="400" viewBox="0 0 640 400">',
    '<rect width="640" height="400" fill="#ffffff"/>',
    '<rect width="640" height="36" fill="#f1f1f3"/>',
    '<circle cx="20" cy="18" r="6" fill="#ec6a5e"/><circle cx="40" cy="18" r="6" fill="#f4bf4f"/><circle cx="60" cy="18" r="6" fill="#61c554"/>',
    '<rect x="96" y="10" width="448" height="16" rx="8" fill="#ffffff"/>',
    `<rect x="0" y="36" width="640" height="56" fill="${soft}"/>`,
    `<text x="40" y="71" font-family="system-ui, sans-serif" font-size="20" font-weight="600" fill="#1d1d22">${escapeXml(line)}</text>`,
    `<rect x="40" y="116" width="220" height="14" rx="7" fill="#d9d9de"/><rect x="40" y="144" width="340" height="14" rx="7" fill="#e6e6ea"/>`,
    `<rect x="480" y="112" width="120" height="36" rx="8" fill="${accent}"/>`,
    swatches,
    '<rect x="40" y="344" width="560" height="20" rx="6" fill="#f1f1f3"/>',
    '</svg>',
  ].join('');
}

// ---------------------------------------------------------------------------------------------------------------
// Steps in time

interface Played {
  spec: NodeSpec;
  start: number;
  /** When it ended, or null while it runs. */
  end: number | null;
  failed: boolean;
}

/** Which steps the run went through by `now`, and when. */
function play(input: RunInput, now: number): Played[] {
  const specs = nodesOf(input.stage);
  const live = input.status === 'running' || input.status === 'paused' || input.status === 'pending';
  if (input.status === 'completed' && input.end !== null) {
    // Scripts take a moment, agents the rest of the run.
    const weights = specs.map((s) => (s.kind === 'agent' ? 6 : 1));
    const total = weights.reduce((a, b) => a + b, 0);
    const span = Math.max(input.end - input.at - 2000, specs.length * 1000);
    let at = input.at + 1000;
    return specs.map((spec, i) => {
      const length = Math.round((span * (weights[i] ?? 1)) / total);
      const out = { spec, start: at, end: at + length, failed: false };
      at += length;
      return out;
    });
  }
  // In progress, failed or stopped: one step every STEP_MS from the anchor, the last one open until the run ends.
  // A run older than the made-up factory is already into its second step when the console first reads it.
  const anchor = live ? Math.max(input.at, input.clockFrom - STEP_MS * 1.5) : input.at;
  const until = live ? now : (input.end ?? now);
  const out: Played[] = [];
  for (let i = 0; i < specs.length; i++) {
    const start = anchor + 1000 + i * STEP_MS;
    if (start > until) break;
    const next = start + STEP_MS;
    const last = i === specs.length - 1;
    const ended = !last && next <= until;
    out.push({ spec: specs[i] as NodeSpec, start, end: ended ? next : null, failed: false });
  }
  const open = out.at(-1);
  if (!live && open && open.end === null && input.end !== null) {
    open.end = input.end;
    open.failed = input.status === 'failed';
  }
  return out;
}

/** The figures of each agent step of a completed stage, adding up to the run's own. */
function tokensOf(input: RunInput, spec: NodeSpec): { input: number; output: number; cacheRead: number; cacheWrite: number } | null {
  if (spec.kind !== 'agent' || !input.spend) return null;
  const agents = nodesOf(input.stage).filter((s) => s.kind === 'agent');
  const k = agents.findIndex((s) => s.id === spec.id);
  const share = (whole: number): number => {
    const part = Math.floor(whole / agents.length);
    return k === agents.length - 1 ? whole - part * (agents.length - 1) : part;
  };
  const tokensIn = share(input.spend.input);
  return { input: tokensIn, output: share(input.spend.output), cacheRead: Math.round(tokensIn * 0.85), cacheWrite: Math.round(tokensIn * 0.04) };
}

const ROLE: Record<string, { outcome: string; summary: (title: string, pictures: number) => string }> = {
  triage__triage: { outcome: 'ok', summary: (t) => `The issue "${t}" is clear and small enough for one change.` },
  link__link: { outcome: 'ok', summary: () => 'No other open ticket touches the same pages.' },
  plan__plan: { outcome: 'ok', summary: () => 'Three steps: change the screen, add its test, update the notes.' },
  build__build: { outcome: 'ok', summary: (t) => `The change does what "${t}" asks, with a test for it.` },
  review__review: { outcome: 'approve', summary: () => 'I read the whole change. It is small, clear and does what the issue asks.' },
  tests__tests: { outcome: 'approve', summary: () => 'The new tests fail without the change and pass with it.' },
  product__product: {
    outcome: 'approve',
    summary: (t, pictures) =>
      pictures > 0
        ? `I opened the running page and tried "${t}". It works as the issue asks, and the layout holds at every size I tried.`
        : 'Nothing on screen changed in this round, so I stored no picture.',
  },
  verdict__verdict: { outcome: 'approve', summary: () => 'All three checks approve. Nothing is left to fix.' },
  host__host: { outcome: 'ok', summary: () => 'The app starts and its first page answers.' },
  gate__gate: { outcome: 'ask', summary: () => 'The change is ready. A person decides whether it lands.' },
  report__report: { outcome: 'ok', summary: () => 'Merged, and the issue is closed with a note.' },
  close__close: { outcome: 'ok', summary: () => 'The ticket is dropped and the issue says why.' },
};

// ---------------------------------------------------------------------------------------------------------------
// GET /api/workflows/runs/{id}

/** The run and its events as the engine gives them, as of `now`. */
export function runDetail(input: RunInput, now: number): RunDetail {
  const played = play(input, now);
  const pictures = input.status === 'completed' ? picturesOf(input.ticketKey, input.checkRound, input.repo) : [];
  const pull = 100 + Number(input.ticketKey.split('#')[1]);
  const timed: { at: number; type: string; step: string | null; data: Record<string, unknown> }[] = [];
  const [owner, name] = input.repo.split('/');
  const target = { host: 'github.com', path: input.repo };

  timed.push({ at: input.at, type: 'workflow_started', step: null, data: { workflowName: input.workflow, provider: 'claude', model: 'sonnet', isolationMode: 'in-place', baseBranch: 'main', userMessage: '', origin: 'cli' } });
  for (const p of played) {
    const invocation = { id: uuid(`${input.id}:${p.spec.id}:invocation`), startedAt: iso(p.start), loopPath: [], fanOutPath: [] };
    const attempt = { id: attemptOf(input.id, p.spec.id), startedAt: iso(p.start) };
    const unavailable = { source: 'unavailable', reason: p.spec.kind === 'agent' ? 'not_reported' : 'not_applicable' };
    const node = p.spec.kind === 'agent' ? { id: p.spec.id, kind: 'agent' } : { id: p.spec.id, kind: 'exec', runtime: 'sh' };
    const common = {
      node,
      invocation,
      attempt,
      binding: p.spec.kind === 'agent' ? { provider: 'claude', model: { requested: 'sonnet' } } : {},
      accounting: 'node',
      type: p.spec.kind === 'agent' ? 'agent' : 'bash',
      ...(p.spec.kind === 'agent' ? { command: null, provider: 'claude', model: 'sonnet' } : {}),
    };
    timed.push({ at: p.start, type: 'node_started', step: p.spec.id, data: { ...common, timing: { startedAt: iso(p.start) }, spend: { tokens: unavailable, costUsd: unavailable } } });

    if (p.spec.id === 'product__product' && pictures.length > 0 && p.end !== null) {
      // As on the real factory: the check looks at the pull request, stores its pictures, then comments, all while
      // its step runs. These rows carry no step name.
      const span = p.end - p.start;
      timed.push({ at: p.start + span * 0.55, type: 'integration_operation', step: null, data: operation('pr.view', target, { pr: { repo: target, number: pull, state: 'open', url: `https://github.com/${input.repo}/pull/${pull}` } }, `${input.id}:pr`) });
      pictures.forEach((picture, k) => {
        timed.push({
          at: p.start + span * (0.7 + k * 0.05),
          type: 'integration_operation',
          step: null,
          data: operation('attachment.put', target, { target, outcome: 'applied', changed: true, attachment: { url: picture.url, digest: picture.digest, bytes: picture.bytes, contentType: 'image/png' } }, `${input.id}:picture:${k}`),
        });
      });
      timed.push({ at: p.start + span * 0.9, type: 'integration_operation', step: null, data: operation('workitem.comment.upsert', { repo: target, number: pull }, { target: { repo: target, number: pull }, outcome: 'applied', changed: true }, `${input.id}:comment`) });
    }

    if (p.end === null) continue;
    const durationMs = p.end - p.start;
    if (p.failed) {
      timed.push({ at: p.end, type: 'node_failed', step: p.spec.id, data: { ...common, timing: { startedAt: iso(p.start), durationMs }, duration_ms: durationMs, error: 'The made-up step failed, as planned.' } });
      continue;
    }
    if (input.status === 'cancelled' && p === played.at(-1)) continue;
    const tokens = tokensOf(input, p.spec);
    const role = ROLE[p.spec.id];
    const structured = role ? { outcome: role.outcome, summary: role.summary(input.title, pictures.length) } : undefined;
    timed.push({
      at: p.end,
      type: 'node_completed',
      step: p.spec.id,
      data: {
        ...common,
        timing: { startedAt: iso(p.start), durationMs },
        spend: tokens ? { tokens: { source: 'provider', value: tokens }, costUsd: { source: 'provider', value: Math.round(tokens.output * 0.00006 * 1000) / 1000 } } : { tokens: unavailable, costUsd: unavailable },
        duration_ms: durationMs,
        ...(tokens ? { tokens, num_turns: 6 + (tokens.output % 9) } : {}),
        node_output: structured ? JSON.stringify(structured) : hex('sha1', `${input.id}:${p.spec.id}:output`),
        ...(structured ? { structured_output: structured, declared_fields: ['outcome', 'summary'] } : {}),
      },
    });
  }
  if (input.end !== null && input.status !== 'running' && input.status !== 'paused') {
    const type = input.status === 'completed' ? 'workflow_completed' : input.status === 'failed' ? 'workflow_failed' : 'workflow_cancelled';
    timed.push({ at: input.end, type, step: null, data: { duration_ms: input.end - input.at } });
  }
  timed.sort((a, b) => a.at - b.at);
  // The engine numbers events across all runs: a run's numbers rise but neither start at 1 nor follow each other.
  const base = 10_000 + (parseInt(hex('sha1', input.id).slice(0, 4), 16) % 50_000);
  const events: RunEvent[] = timed.map((e, i) => ({
    id: uuid(`${input.id}:event:${i}`),
    workflow_run_id: input.id,
    event_order: base + i * 3,
    event_type: e.type,
    step_index: null,
    step_name: e.step,
    data: e.data,
    created_at: eventTime(e.at),
  }));

  const states = nodesOf(input.stage).map((spec) => {
    const p = played.find((x) => x.spec.id === spec.id);
    let state = 'pending';
    if (p) state = p.failed ? 'failed' : p.end === null || (input.status === 'cancelled' && p === played.at(-1)) ? 'running' : 'completed';
    return { node_id: spec.id, state };
  });
  const ended = input.status === 'completed' || input.status === 'failed' || input.status === 'cancelled';
  const run = {
    id: input.id,
    workflow_name: input.workflow,
    conversation_id: null,
    parent_conversation_id: null,
    codebase_id: input.codebaseId,
    item_id: input.itemId,
    status: input.status,
    outcome: null,
    completed_outcome: input.status === 'completed' ? 'approve' : null,
    user_message: '',
    started_at: iso(input.at),
    active_phase_started_at: null,
    completed_at: input.end === null ? null : iso(input.end),
    last_activity_at: iso(Math.min(now, input.end ?? now)),
    working_path: `/workspace/${name ?? ''}`,
    output_root: `/workspace/${owner ?? ''}`,
    parent_run_id: null,
    adopted_from_run_id: null,
    platform_type: null,
    conversation_platform_id: null,
    owner_observation: ended ? null : 'reachable',
    terminal_record: ended ? { run_id: input.id, status: input.status, outcome: null, completed_outcome: input.status === 'completed' ? 'approve' : null, error: null, first_failed_node: null, nodes: states } : null,
    nodes: states,
  };
  return { run, events } as unknown as RunDetail;
}

function operation(op: string, target: unknown, value: unknown, seed: string): Record<string, unknown> {
  const operationId = uuid(seed);
  return { integration: 'forge', operationId, operation: op, target, plugin: { name: 'github', version: '1' }, result: { operationId, ok: true, result: { op, value } }, retries: 0, durationMs: 1800 };
}

const attemptOf = (runId: string, step: string): string => uuid(`${runId}:${step}:attempt`);

// ---------------------------------------------------------------------------------------------------------------
// GET /api/workflows/runs/{id}/provider-events

/**
 * Looks like a GitHub token so that masking can be tried, and is none: made up, and put together here so that the
 * source itself holds nothing a secret scanner would stop.
 */
const FAKE_TOKEN = ['ghp', 'foundryMockTokenNotReal'.padEnd(36, '0')].join('_');

type Said = ProviderEvent['event'];

/** What the agent of a step does, in order. */
function scriptOf(spec: NodeSpec, title: string): Said[] {
  const call = (id: string, name: string, title: string | undefined, rawInput: Record<string, unknown>): Said =>
    title === undefined ? { type: 'tool_call', toolCallId: id, name, rawInput } : { type: 'tool_call', toolCallId: id, name, title, rawInput };
  const done = (id: string, output: string, status: 'completed' | 'failed' = 'completed'): Said => ({ type: 'tool_call_update', toolCallId: id, status, output });
  const say = (text: string, continuesPreviousBlock?: true): Said => (continuesPreviousBlock ? { type: 'agent_message_chunk', text, continuesPreviousBlock } : { type: 'agent_message_chunk', text });
  const bash = (id: string, command: string): Said => call(id, 'Bash', command, { command, description: 'Run a command' });
  const id = (k: number): string => `toolu_mock_${spec.id.replace(/\W/g, '')}_${k}`;
  const product = spec.id === 'product__product';
  return [
    { type: 'state_update', state: 'running' },
    say(`I'm starting with the issue: "${title}".`),
    bash(id(1), 'cd /workspace/app && git diff --stat main...HEAD'),
    done(id(1), JSON.stringify({ stdout: ' src/components/palette.tsx      | 24 ++++++--\n src/components/palette.test.tsx | 31 ++++++++++\n 2 files changed' })),
    say('The change touches two files: the screen and its test.'),
    call(id(2), 'Read', undefined, { file_path: '/workspace/app/src/components/palette.tsx' }),
    done(id(2), 'export function Palette() { … }'),
    { type: 'heartbeat' },
    { type: 'agent_thought_chunk', text: 'The test covers the new path; I should still try it by hand.' },
    product
      ? bash(id(3), `GH_TOKEN=${FAKE_TOKEN} gh pr view --json headRefOid,url`)
      : bash(id(3), 'npm test -- --run src/components/palette.test.tsx'),
    done(id(3), product ? JSON.stringify({ stdout: '{"headRefOid":"…","url":"…"}' }) : JSON.stringify({ stdout: 'Tests  12 passed (12)' })),
    say(product ? 'The pull request is open and its head is this commit.' : 'Twelve tests pass.'),
    say(product ? ' Next I open the page and take its picture.' : ' Next I read the rest of the change.', true),
    bash(id(4), product ? 'npx playwright screenshot --viewport-size=1440,900 http://127.0.0.1:4173 shot.png' : 'npm run lint'),
    done(id(4), product ? 'exit 1: port 4173 is taken' : 'exit 1: 1 warning', 'failed'),
    say(product ? 'That port was taken by something else; I will use another one and leave it alone.' : 'Lint found one warning in the test; I am fixing it.'),
    { type: 'subtask', taskId: `task_${spec.id.replace(/\W/g, '')}`, status: 'started', description: product ? 'Start the app on a free port' : 'Fix the lint warning', taskType: 'local_bash', parentToolCallId: id(5) },
    { type: 'subtask', taskId: `task_${spec.id.replace(/\W/g, '')}`, status: 'completed', taskType: 'local_bash', parentToolCallId: id(5) },
    bash(id(6), product ? 'npx playwright screenshot --viewport-size=1440,900 http://127.0.0.1:4174 shot.png' : 'npm run lint -- --max-warnings 0'),
    done(id(6), JSON.stringify({ stdout: product ? 'Screenshot saved' : 'No warnings' })),
    call(id(7), 'StructuredOutput', undefined, { outcome: ROLE[spec.id]?.outcome ?? 'ok', summary: ROLE[spec.id]?.summary(title, 1) ?? 'Done.' }),
    done(id(7), 'Structured output accepted.'),
    say('Done. I wrote down what I saw.'),
  ];
}

export type ProviderAnswer = { status: 200; body: ProviderEventsRead } | { status: 400 | 404; body: { error: string } };

/** What the provider events answer for a run, one step or all of them, after a cursor or from the start. */
export function providerEvents(input: RunInput, query: { step: string | null; attemptId: string | null; afterSeq: string | null }, now: number): ProviderAnswer {
  const { step, attemptId, afterSeq } = query;
  if ((attemptId !== null || afterSeq !== null) && (step === null || attemptId === null || afterSeq === null || !/^\d+$/.test(afterSeq))) {
    return { status: 400, body: { error: 'A cursor needs step, attemptId and afterSeq together.' } };
  }
  const played = play(input, now).filter((p) => p.spec.kind === 'agent' && (step === null || p.spec.id === step));
  const events: ProviderEvent[] = [];
  for (const p of played) {
    const attempt = attemptOf(input.id, p.spec.id);
    if (attemptId !== null && attemptId !== attempt) return { status: 400, body: { error: 'Unknown cursor attempt for this step.' } };
    const script = scriptOf(p.spec, input.title);
    // A step that ended plays its whole script within its length; one in progress plays it at the agent's pace.
    const nominal = script.reduce((total, _, j) => total + (j === 0 ? FIRST_EVENT_MS : gapOf(j)), 0);
    const scale = p.end === null ? 1 : Math.min(1, (p.end - p.start) / (nominal + FIRST_EVENT_MS));
    let at = p.start;
    script.forEach((event, seq) => {
      at += (seq === 0 ? FIRST_EVENT_MS : gapOf(seq)) * scale;
      if (p.end === null && at > now) return;
      if (afterSeq !== null && seq <= Number(afterSeq)) return;
      events.push({ runId: input.id, stepName: p.spec.id, attemptId: attempt, seq, observedAt: iso(Math.round(at)), event });
    });
  }
  return { status: 200, body: { events } };
}
