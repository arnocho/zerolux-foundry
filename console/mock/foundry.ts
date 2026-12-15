// What the made-up factory answers for the engine's own additions: the rights of each step, the identities of a
// project, and the quality figures. Everything here is invented; the shapes follow api/foundry.openapi.json.
// The holds live in server.ts, beside the tickets they stop.
import type { Identity, NodeRights, Quality, Rights } from '../src/api/types.ts';
import { nodesOf } from './runs.ts';

// ---------------------------------------------------------------------------------------------------------------
// Rights

const LARGE = 'made-up-large';
const SMALL = 'made-up-small';

interface StepRights {
  model?: string;
  /** The tools the agent is limited to; left out for an agent with every tool. */
  allowed?: string[];
  denied?: string[];
  forge?: string[];
}

/** What each step of a stage may do, by `<stage>/<step>`. A step that is not listed is a script with nothing declared. */
const STEPS: Record<string, StepRights> = {
  'order/read-issue': { forge: ['workitem.view'] },
  'order/route': { forge: ['workitem.label.add', 'workitem.label.remove'] },
  'triage/triage__triage': { model: SMALL, allowed: ['Read', 'Grep', 'Glob', 'WebSearch'], forge: ['workitem.view', 'workitem.comment.upsert'] },
  'link/link__link': { model: SMALL, allowed: ['Read', 'Grep'], forge: ['workitem.search'] },
  'plan/plan__plan': { model: LARGE, allowed: ['Read', 'Grep', 'Glob', 'Write'], denied: ['Bash'], forge: ['workitem.comment.upsert'] },
  // The builder may use every tool but the two that reach outside.
  'stage-build/build__build': { model: LARGE, denied: ['WebFetch', 'WebSearch'] },
  'stage-build/commit': { forge: ['pr.create', 'pr.draft'] },
  // The reviewer reads and nothing else.
  'stage-check/review__review': { model: LARGE, allowed: ['Read', 'Grep', 'Glob'], forge: ['pr.view', 'pr.files'] },
  'stage-check/tests__tests': { model: SMALL, denied: ['WebFetch', 'WebSearch'] },
  'stage-check/product__product': { model: LARGE, allowed: ['Read', 'Bash', 'Browser'], forge: ['attachment.put'] },
  'stage-check/verdict__verdict': { model: SMALL, allowed: [], forge: ['pr.review.submit', 'workitem.comment.upsert'] },
  'stage-host/host__host': { model: SMALL, allowed: ['Read', 'Bash'] },
  'landgate/gate__gate': { model: LARGE, allowed: ['Read', 'Grep', 'Glob', 'Bash'], forge: ['pr.view', 'pr.reviews'] },
  'land/merge': { forge: ['pr.ready', 'pr.merge', 'workitem.close'] },
  'land/report__report': { model: SMALL, allowed: ['Read'], forge: ['workitem.comment.upsert'] },
  'close/close__close': { model: SMALL, allowed: ['Read'], forge: ['workitem.comment.upsert', 'workitem.close'] },
};

/** The steps that run a command line rather than a program of the pack. */
const SHELL = new Set(['base', 'host-start']);

/** The identities the steps receive in the infrastructure project, by `<stage>/<step>`. */
const INFRA_NEEDS: Record<string, string[]> = {
  'plan/plan__plan': ['azure-plan'],
  'stage-check/tests__tests': ['azure-plan'],
  'land/merge': ['azure-apply'],
};

/** What GET /api/rights answers for a project: its pack's stages in order, each with its steps. */
export function rightsOf(stages: readonly { id: string; name: string; label: string }[], infra: boolean): Rights {
  return {
    workflows: stages.map((stage) => ({
      name: stage.name,
      label: stage.label,
      nodes: nodesOf(stage.id).map((spec): NodeRights => {
        const key = `${stage.id}/${spec.id}`;
        const rights = STEPS[key] ?? {};
        const agent = spec.kind === 'agent';
        return {
          id: spec.id,
          kind: agent ? 'command' : SHELL.has(spec.id) ? 'bash' : 'script',
          model: agent ? (rights.model ?? null) : null,
          // No list: every tool for an agent, and nothing to say for a program.
          allowedTools: agent ? (rights.allowed ?? null) : null,
          deniedTools: rights.denied ?? [],
          needs: infra ? (INFRA_NEEDS[key] ?? []) : [],
          forgeOperations: rights.forge ?? [],
        };
      }),
    })),
  };
}

/** The run and the step that last received an identity, and when; null for an identity nothing has used. */
export interface IdentityUse {
  at: number;
  runId: string;
  node: string;
}

/**
 * The identities of the infrastructure project: one that reads, given without asking, and one that writes, given only
 * in a run the operator's answer started. Never a value: only whether the secret is there.
 */
export function identitiesOf(reads: IdentityUse | null, writes: IdentityUse | null): Identity[] {
  const use = (last: IdentityUse | null): Pick<Identity, 'lastUsedAt' | 'lastUsedBy'> => ({
    // The step receives the identity a moment after its run starts.
    lastUsedAt: last ? new Date(last.at + 20_000).toISOString() : null,
    lastUsedBy: last ? { runId: last.runId, node: last.node } : null,
  });
  return [
    { name: 'azure-plan', kind: 'azure-service-principal', access: 'read', approval: 'none', secretPresent: true, ...use(reads) },
    { name: 'azure-apply', kind: 'azure-service-principal', access: 'write', approval: 'ask', secretPresent: true, ...use(writes) },
  ];
}

// ---------------------------------------------------------------------------------------------------------------
// Quality

const MINUTE = 60_000;

type Against = Quality['approvals']['which'][number]['against'];
type Program = 'kept' | 'before the program' | 'not run' | 'ran, kept nothing' | 'kept by another caller';
type Difference = Pick<Quality['gate']['gate_passed_what_the_program_did_not'][number], 'line' | 'how' | 'program'>;

/** One merged ticket of a made-up history. */
export interface MergeSpec {
  number: number;
  at: number;
  /** The run of the gate that let it land, for a ticket on the flow; the id is made up here for the others. */
  gateRun?: string;
  /** How many check rounds it took before its gate: every round but the last sent the change back. */
  checks: number;
}

/** A project's made-up history: its merged tickets, and what there is to say about some tickets, by their number. */
export interface HistorySpec {
  codebaseId: string;
  /** The repository as `owner/name`. */
  repo: string;
  /** Most recent first. */
  merges: MergeSpec[];
  /** What stands against a merged ticket. */
  against: Record<number, Against>;
  /**
   * The merged tickets whose gate asked: the line it named, if it named one, and what the operator answered
   * (nothing: the gate decided to ask and no ask is on record). After any answer but `land` the change went back to
   * the builder, and a second gate run let it land.
   */
  asks: Record<number, { line: string | null; answer: string }>;
  /** Merged tickets whose gate said land a first time, after which the change was found behind its branch. */
  behind: number[];
  /** Tickets that never merged: the gate asked, and the operator dropped the change. */
  dropped: { number: number; at: number; line: string }[];
  /** Check rounds that sent a change back and that no round on another commit followed. */
  notFollowed: { number: number; at: number }[];
  /** Where the gate and its program said different things, by merged ticket. */
  differs: Record<number, Difference[]>;
  /** The gate runs that did not follow the rule to run the program, by merged ticket. */
  missed: Record<number, Exclude<Program, 'kept' | 'before the program'>>;
  /** Since when the gate has a program to be compared with. */
  programFrom: number;
  /** False when the forge was not read for reverts, or for bug issues: the figure is then `not read`. */
  revertsRead: boolean;
  bugsRead: boolean;
}

interface Round {
  item: string;
  at: number;
  /** `approve`, or what followed a round that sent the change back. */
  then: 'approve' | 'approved' | 'sent back again' | 'no later round';
}
interface Gate {
  item: string;
  at: number;
  run: string;
  decided: 'land' | 'ask';
  /** The lines the gate named when it asked. */
  failed: string[];
  answer: string;
  thenBehind: boolean;
  program: Program;
  differs: Difference[];
}

/** The check rounds and the gate runs a history is made of. */
function eventsOf(spec: HistorySpec): { rounds: Round[]; gates: Gate[] } {
  const rounds: Round[] = [];
  const gates: Gate[] = [];
  const timed = (at: number): Program => (at < spec.programFrom ? 'before the program' : 'kept');
  for (const merge of spec.merges) {
    const item = `issue-${merge.number}`;
    const runOf = (index: number): string => `run-${spec.codebaseId}-${merge.number}-${index}`;
    const ask = spec.asks[merge.number];
    const asked: Pick<Gate, 'decided' | 'failed' | 'answer'> = ask ? { decided: 'ask', failed: ask.line ? [ask.line] : [], answer: ask.answer } : { decided: 'land', failed: [], answer: '' };
    // Two ways a ticket goes through its gate twice: the operator did not answer land and the change went back to the
    // builder, or the gate said land and the change was then behind its branch. Either way one more check round follows.
    const sentBack = ask !== undefined && ask.answer !== 'land';
    const behind = !sentBack && spec.behind.includes(merge.number);
    const twice = sentBack || behind;

    // The check rounds are 45 minutes apart, and the last one ends 20 minutes before the merge.
    const total = merge.checks + (twice ? 1 : 0);
    const roundAt = (i: number): number => merge.at - (20 + (total - 1 - i) * 45) * MINUTE;
    for (let i = 0; i < merge.checks; i++) rounds.push({ item, at: roundAt(i), then: i === merge.checks - 1 ? 'approve' : i === merge.checks - 2 ? 'approved' : 'sent back again' });
    if (twice) rounds.push({ item, at: roundAt(merge.checks), then: 'approve' });

    // The gate run that let the change land is the one the program's words are kept for.
    const last = merge.at - 8 * MINUTE;
    const landing: Pick<Gate, 'item' | 'at' | 'thenBehind' | 'program' | 'differs'> = {
      item,
      at: last,
      thenBehind: false,
      program: spec.missed[merge.number] ?? timed(last),
      differs: last < spec.programFrom ? [] : (spec.differs[merge.number] ?? []),
    };
    if (twice) {
      const first = last - 50 * MINUTE;
      gates.push({ item, at: first, run: runOf(7), ...(sentBack ? asked : { decided: 'land', failed: [], answer: '' }), thenBehind: behind, program: timed(first), differs: [] });
      gates.push({ ...landing, run: merge.gateRun ?? runOf(sentBack ? 11 : 12), ...(sentBack ? { decided: 'land', failed: [], answer: '' } : asked) });
    } else {
      gates.push({ ...landing, run: merge.gateRun ?? runOf(7), ...asked });
    }
  }
  for (const drop of spec.dropped) {
    const item = `issue-${drop.number}`;
    rounds.push({ item, at: drop.at - 20 * MINUTE, then: 'approve' });
    gates.push({ item, at: drop.at, run: `run-${spec.codebaseId}-${drop.number}-7`, decided: 'ask', failed: [drop.line], answer: 'drop', thenBehind: false, program: timed(drop.at), differs: [] });
  }
  for (const round of spec.notFollowed) rounds.push({ item: `issue-${round.number}`, at: round.at, then: 'no later round' });
  return { rounds, gates };
}

/** A time as the quality program writes it: UTC, a space for the T, whole seconds and no zone. */
const stamp = (ms: number): string => new Date(ms).toISOString().replace('T', ' ').slice(0, 19);

/**
 * What GET /api/quality answers: the figures of the factory's quality program over the made-up histories given,
 * counted from the day `since` on when there is one. The counting follows the program's own.
 */
export function qualityOf(specs: readonly HistorySpec[], project: string | null, since: string | null): Quality {
  const from = since ? Date.parse(`${since}T00:00:00Z`) : Number.NEGATIVE_INFINITY;
  const events = specs.map(eventsOf);
  const merged = specs.flatMap((spec) => spec.merges.filter((m) => m.at >= from).map((m) => ({ ...m, repo: spec.repo, against: spec.against[m.number] ?? [] })));
  const rounds = events.flatMap((e) => e.rounds.filter((r) => r.at >= from));
  const gates = events.flatMap((e) => e.gates.filter((g) => g.at >= from));
  const count = (kind: Against[number]['kind']): number => merged.filter((m) => m.against.some((a) => a.kind === kind)).length;
  // As the program does: a figure is read only when it was read for every repository that has a merge.
  const readAll = (pick: (spec: HistorySpec) => boolean): boolean => merged.length > 0 && specs.filter((spec) => merged.some((m) => m.repo === spec.repo)).every(pick);
  const sentBack = rounds.filter((r) => r.then !== 'approve');
  const answers: Record<string, number> = {};
  const lines: Record<string, { asks: number; answered_land: number }> = {};
  for (const gate of gates) {
    if (gate.decided !== 'ask') continue;
    const answer = gate.answer || 'no ask recorded';
    answers[answer] = (answers[answer] ?? 0) + 1;
    for (const name of gate.failed.length > 0 ? gate.failed : ['no line named']) {
      const slot = (lines[name] ??= { asks: 0, answered_land: 0 });
      slot.asks += 1;
      if (gate.answer === 'land') slot.answered_land += 1;
    }
  }
  const compared = gates.filter((g) => g.program === 'kept');
  const differences = (word: string) => compared.flatMap((g) => g.differs.filter((d) => d.how.includes(word)).map((d) => ({ ...d, item: g.item, at: stamp(g.at), run: g.run })));
  return {
    project: project ?? 'every project',
    since: since ?? 'the start',
    approvals: {
      merged: merged.length,
      nothing_against: merged.filter((m) => m.against.length === 0).length,
      left_the_branch_red: count('branch'),
      defect_filed_at_landing: count('defect'),
      landing_not_checked_yet: count('unchecked'),
      reverted: readAll((spec) => spec.revertsRead) ? count('revert') : 'not read',
      named_by_a_bug_issue: readAll((spec) => spec.bugsRead) ? count('bug') : 'not read',
      which: merged
        .filter((m) => m.against.length > 0)
        .map((m) => ({ item: `issue-${m.number}`, change: `https://github.com/${m.repo}/pull/${m.number + 100}`, merged: stamp(m.at), repo: m.repo, against: m.against })),
    },
    findings: {
      check_rounds: rounds.length,
      approved: rounds.filter((r) => r.then === 'approve').length,
      sent_back: sentBack.length,
      followed_by_another_commit: sentBack.filter((r) => r.then !== 'no later round').length,
      then_approved: sentBack.filter((r) => r.then === 'approved').length,
      not_followed: sentBack.filter((r) => r.then === 'no later round').map((r) => ({ item: r.item, at: stamp(r.at), then: r.then })),
    },
    gate: {
      decisions: gates.length,
      land: gates.filter((g) => g.decided === 'land').length,
      ask: gates.filter((g) => g.decided === 'ask').length,
      answers,
      asks_by_line: Object.fromEntries(Object.entries(lines).sort((a, b) => b[1].asks - a[1].asks)),
      said_land_then_behind: gates.filter((g) => g.thenBehind).length,
      compared_with_the_program: compared.length,
      gate_passed_what_the_program_did_not: differences('passed'),
      gate_failed_what_the_program_holds: differences('failed'),
      program_not_followed: gates.flatMap((g) => (g.program === 'kept' || g.program === 'before the program' ? [] : [{ item: g.item, at: stamp(g.at), run: g.run, how: g.program }])),
      before_the_program: gates.filter((g) => g.program === 'before the program').length,
    },
  };
}
