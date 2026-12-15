// Rights: what each step of each stage may do, and the identities a project declares.
// Pure functions, like flow.ts: no fetch, no clock of their own.
import type { Identity, NodeRights, Rights } from '../api/types';
import { KINDS, type Kind, type Pack, type Stage } from './flow';
import { engineTime, stepLabel } from './runs';

/** A step's kind in words: an agent runs a model, a script is a program of the pack, a shell step is a command line. */
export const KIND_LABEL: Record<NodeRights['kind'], string> = { command: 'Agent', script: 'Script', bash: 'Shell' };

/**
 * How a step's tools read:
 * `every` an agent nothing narrows but its denied list, `listed` the tools it is limited to, `none` no tool at all,
 * `program` a script or a shell step, which runs no agent, so a list of tools does not apply to it.
 */
export type Tools = 'every' | 'listed' | 'none' | 'program';

/** An identity a step receives, with what the project says of it. */
export interface StepIdentity {
  name: string;
  /** Null when the project declares no identity of that name, or when its identities were not read. */
  access: Identity['access'] | null;
  approval: Identity['approval'] | null;
}

export interface StepView {
  id: string;
  label: string;
  kind: NodeRights['kind'];
  kindLabel: string;
  /** True for a step that runs a model. */
  agent: boolean;
  model: string | null;
  tools: Tools;
  allowed: string[];
  denied: string[];
  identities: StepIdentity[];
  forge: string[];
  /** True for an agent that may use every tool. */
  everyTool: boolean;
  /** True for a step that receives an identity. */
  withIdentity: boolean;
  /** What does not fit the engine's rules, in words. */
  warnings: string[];
}

export interface StageView {
  /** The workflow's name as runs carry it. */
  name: string;
  label: string;
  /** The card of the flow the stage sits on, or null for a workflow that is no stage of the flow. */
  column: Kind | null;
  steps: StepView[];
}

export interface RightsCounts {
  stages: number;
  steps: number;
  agents: number;
  everyTool: number;
  withIdentity: number;
  warnings: number;
}

export interface RightsView {
  stages: StageView[];
  counts: RightsCounts;
}

/** The stage a workflow is on the flow: by its full name, else by its own name inside its pack. */
function stageOf(pack: Pack, name: string): Stage | null {
  const exact = pack.stages.get(name);
  if (exact) return exact;
  const id = name.slice(name.lastIndexOf(':') + 1);
  for (const stage of pack.stages.values()) if (stage.id === id) return stage;
  return null;
}

const strings = (list: readonly string[] | null | undefined): string[] => (Array.isArray(list) ? list.filter((x): x is string => typeof x === 'string' && x.length > 0) : []);

function toStep(node: NodeRights, declared: ReadonlyMap<string, Identity> | null): StepView {
  const agent = node.kind === 'command';
  const listed = Array.isArray(node.allowedTools);
  const allowed = strings(node.allowedTools);
  const tools: Tools = listed ? (allowed.length > 0 ? 'listed' : 'none') : agent ? 'every' : 'program';
  const identities = strings(node.needs).map((name): StepIdentity => {
    const identity = declared?.get(name);
    return { name, access: identity?.access ?? null, approval: identity?.approval ?? null };
  });
  const warnings: string[] = [];
  for (const identity of identities) {
    if (declared && !declared.has(identity.name)) warnings.push(`Receives ${identity.name}, which the project does not declare.`);
    // The engine gives an agent read identities only: a write one here means the pack and the project disagree.
    else if (agent && identity.access === 'write') warnings.push(`An agent receives ${identity.name}, a write identity.`);
  }
  return {
    id: node.id,
    label: stepLabel(node.id),
    kind: node.kind,
    kindLabel: KIND_LABEL[node.kind] ?? node.kind,
    agent,
    model: typeof node.model === 'string' && node.model ? node.model : null,
    tools,
    allowed,
    denied: strings(node.deniedTools),
    identities,
    forge: strings(node.forgeOperations),
    everyTool: tools === 'every',
    withIdentity: identities.length > 0,
    warnings,
  };
}

/**
 * The rights of a project, stage by stage in the order of the flow, step by step in the order of the workflow.
 * `identities` is null when they could not be read: a step's identity then shows by its name only, with no warning.
 */
export function rightsView(rights: Rights, identities: readonly Identity[] | null, pack: Pack): RightsView {
  const declared = identities ? new Map(identities.map((identity) => [identity.name, identity] as const)) : null;
  const stages = rights.workflows
    .map((workflow, index) => {
      const stage = stageOf(pack, workflow.name);
      const view: StageView = {
        name: workflow.name,
        label: workflow.label || stage?.label || workflow.name.slice(workflow.name.lastIndexOf(':') + 1),
        column: stage?.column ?? null,
        steps: workflow.nodes.map((node) => toStep(node, declared)),
      };
      // A workflow that is no stage of the flow comes after the stages, in the order the engine gave.
      return { view, index, card: stage ? KINDS.indexOf(stage.column) : KINDS.length, order: stage?.order ?? 0 };
    })
    .sort((a, b) => a.card - b.card || a.order - b.order || a.index - b.index)
    .map((entry) => entry.view);
  const steps = stages.flatMap((stage) => stage.steps);
  return {
    stages,
    counts: {
      stages: stages.length,
      steps: steps.length,
      agents: steps.filter((step) => step.agent).length,
      everyTool: steps.filter((step) => step.everyTool).length,
      withIdentity: steps.filter((step) => step.withIdentity).length,
      warnings: steps.reduce((sum, step) => sum + step.warnings.length, 0),
    },
  };
}

/** Which steps the page shows: all of them, the agents with every tool, or the steps that receive an identity. */
export type RightsFilter = 'all' | 'every-tool' | 'identity';

/** The stages with only the steps the filter keeps; a stage left with no step is dropped. */
export function filterStages(stages: readonly StageView[], filter: RightsFilter): StageView[] {
  if (filter === 'all') return [...stages];
  const keep = (step: StepView): boolean => (filter === 'every-tool' ? step.everyTool : step.withIdentity);
  return stages.map((stage) => ({ ...stage, steps: stage.steps.filter(keep) })).filter((stage) => stage.steps.length > 0);
}

/** The line the page leads with: what stands out, before any detail. */
export function rightsHeadline(counts: RightsCounts): string {
  if (counts.steps === 0) return 'No step to show';
  const every = counts.everyTool === 0 ? 'No step has every tool' : counts.everyTool === 1 ? '1 step has every tool' : `${counts.everyTool} steps have every tool`;
  const identity = counts.withIdentity === 0 ? 'none receives an identity' : counts.withIdentity === 1 ? '1 receives an identity' : `${counts.withIdentity} receive an identity`;
  return `${every}, ${identity}`;
}

/** An identity as its row shows it. Never a value: the engine sends none. */
export interface IdentityView {
  name: string;
  kind: string;
  access: Identity['access'];
  /** True when a step receives it only in a run the operator's answer started. */
  asks: boolean;
  secretPresent: boolean;
  /** When a step last received it, in milliseconds, or null when it was never used. */
  lastUsedAt: number | null;
  /** The step that last received it and its run, or null when the engine does not say. */
  lastUsedBy: { step: string; runId: string } | null;
  /** The steps that receive it, as the rights say: the stage's label and the step's. */
  receivedBy: { stage: string; step: string; agent: boolean }[];
}

/** The project's identities, in the order the engine gave, each with the steps that receive it. */
export function identityViews(identities: readonly Identity[], stages: readonly StageView[]): IdentityView[] {
  return identities.map((identity) => ({
    name: identity.name,
    kind: identity.kind,
    access: identity.access,
    asks: identity.approval === 'ask',
    secretPresent: identity.secretPresent === true,
    lastUsedAt: engineTime(identity.lastUsedAt),
    lastUsedBy: identity.lastUsedBy ? { step: stepLabel(identity.lastUsedBy.node), runId: identity.lastUsedBy.runId } : null,
    receivedBy: stages.flatMap((stage) =>
      stage.steps.filter((step) => step.identities.some((x) => x.name === identity.name)).map((step) => ({ stage: stage.label, step: step.label, agent: step.agent })),
    ),
  }));
}
