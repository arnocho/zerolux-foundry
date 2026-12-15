import { describe, expect, it } from 'vitest';
import type { Identity, NodeRights, Rights } from '../api/types';
import { readPack, type GraphInput } from './flow';
import { filterStages, identityViews, rightsHeadline, rightsView } from './rights';

const P = 'acme/pack';
const graph: GraphInput = {
  groups: [
    { kind: 'intake', stages: ['triage'] },
    { kind: 'build', stages: ['plan', 'stage-build'] },
    { kind: 'merge', stages: ['land'] },
  ],
  stages: [
    { name: `${P}:triage`, display: { label: 'Triage' } },
    { name: `${P}:plan`, display: { label: 'Plan' } },
    { name: `${P}:stage-build`, display: { label: 'Build' } },
    { name: `${P}:land`, display: { label: 'Land' } },
  ],
  arrows: [],
};
const pack = readPack(graph);

/** A made-up step: an agent with every tool and nothing else, unless the test says otherwise. */
const node = (id: string, over: Partial<NodeRights> = {}): NodeRights => ({
  id,
  kind: 'command',
  model: 'model-large',
  allowedTools: null,
  deniedTools: [],
  needs: [],
  forgeOperations: [],
  ...over,
});
const identity = (name: string, over: Partial<Identity> = {}): Identity => ({
  name,
  kind: 'azure-service-principal',
  access: 'read',
  approval: 'none',
  secretPresent: true,
  lastUsedAt: null,
  lastUsedBy: null,
  ...over,
});

const rights: Rights = {
  workflows: [
    // Given out of order, and with one workflow that is no stage of the flow.
    {
      name: `${P}:land`,
      label: 'Land',
      nodes: [node('base', { kind: 'bash', model: null }), node('merge', { kind: 'script', model: null, needs: ['azure-apply'], forgeOperations: ['pr.merge', 'workitem.close'] })],
    },
    { name: `${P}:nightly`, label: 'Nightly sweep', nodes: [node('sweep__sweep', { deniedTools: ['Bash'] })] },
    {
      name: `${P}:plan`,
      label: 'Plan',
      nodes: [node('base', { kind: 'script', model: null }), node('plan__plan', { allowedTools: ['Read', 'Grep', 'Glob'], needs: ['azure-plan'] })],
    },
    { name: `${P}:triage`, label: 'Triage', nodes: [node('triage__triage', { allowedTools: [] })] },
    { name: `${P}:stage-build`, label: '', nodes: [node('build__build', { deniedTools: ['WebFetch'], forgeOperations: ['pr.create'] })] },
  ],
};
const identities = [identity('azure-plan'), identity('azure-apply', { access: 'write', approval: 'ask' })];

describe('the rights of a project', () => {
  const view = rightsView(rights, identities, pack);
  const step = (stage: string, id: string) => view.stages.find((s) => s.label === stage)?.steps.find((s) => s.id === id);

  it('lists the stages in the order of the flow, then the workflows that are no stage of it', () => {
    expect(view.stages.map((s) => [s.label, s.column])).toEqual([
      ['Triage', 'intake'],
      ['Plan', 'build'],
      ['Build', 'build'],
      ['Land', 'merge'],
      ['Nightly sweep', null],
    ]);
  });
  it('keeps the steps of a stage in the order of the workflow, each with its kind in words', () => {
    expect(view.stages.find((s) => s.label === 'Land')?.steps.map((s) => [s.label, s.kindLabel, s.agent])).toEqual([
      ['Base', 'Shell', false],
      ['Merge', 'Script', false],
    ]);
    expect(step('Plan', 'plan__plan')?.kindLabel).toBe('Agent');
    expect(step('Plan', 'plan__plan')?.label).toBe('Plan');
  });
  it('tells an agent with every tool from one limited to a list, one with no tool, and a program', () => {
    expect(step('Build', 'build__build')?.tools).toBe('every');
    expect(step('Build', 'build__build')?.everyTool).toBe(true);
    expect(step('Plan', 'plan__plan')?.tools).toBe('listed');
    expect(step('Plan', 'plan__plan')?.allowed).toEqual(['Read', 'Grep', 'Glob']);
    expect(step('Plan', 'plan__plan')?.everyTool).toBe(false);
    expect(step('Triage', 'triage__triage')?.tools).toBe('none');
    // A script runs no agent: no list of tools narrows it, and it is not counted as having every tool.
    expect(step('Land', 'merge')?.tools).toBe('program');
    expect(step('Land', 'merge')?.everyTool).toBe(false);
  });
  it('keeps the denied tools, the model and the forge operations as given', () => {
    expect(step('Build', 'build__build')?.denied).toEqual(['WebFetch']);
    expect(step('Build', 'build__build')?.model).toBe('model-large');
    expect(step('Land', 'merge')?.model).toBeNull();
    expect(step('Land', 'merge')?.forge).toEqual(['pr.merge', 'workitem.close']);
  });
  it('says which identity a step receives, with what the project declares of it', () => {
    expect(step('Plan', 'plan__plan')?.identities).toEqual([{ name: 'azure-plan', access: 'read', approval: 'none' }]);
    expect(step('Land', 'merge')?.identities).toEqual([{ name: 'azure-apply', access: 'write', approval: 'ask' }]);
    expect(step('Land', 'merge')?.withIdentity).toBe(true);
    expect(step('Land', 'base')?.withIdentity).toBe(false);
    expect(view.counts.warnings).toBe(0);
  });
  it('counts what stands out', () => {
    expect(view.counts).toEqual({ stages: 5, steps: 7, agents: 4, everyTool: 2, withIdentity: 2, warnings: 0 });
    expect(rightsHeadline(view.counts)).toBe('2 steps have every tool, 2 receive an identity');
  });
  it('names a stage by the flow when the engine gives it no label', () => {
    expect(view.stages[2]?.label).toBe('Build');
  });
});

describe('what does not fit the rules', () => {
  it('warns of an identity the project does not declare', () => {
    const view = rightsView(rights, [identity('azure-plan')], pack);
    const merge = view.stages.find((s) => s.label === 'Land')?.steps.find((s) => s.id === 'merge');
    expect(merge?.identities).toEqual([{ name: 'azure-apply', access: null, approval: null }]);
    expect(merge?.warnings).toEqual(['Receives azure-apply, which the project does not declare.']);
    expect(view.counts.warnings).toBe(1);
  });
  it('warns of an agent that receives a write identity', () => {
    const view = rightsView({ workflows: [{ name: `${P}:plan`, label: 'Plan', nodes: [node('plan__plan', { needs: ['azure-apply'] })] }] }, identities, pack);
    expect(view.stages[0]?.steps[0]?.warnings).toEqual(['An agent receives azure-apply, a write identity.']);
  });
  it('warns of nothing when the identities could not be read', () => {
    const view = rightsView(rights, null, pack);
    expect(view.counts.warnings).toBe(0);
    expect(view.stages.find((s) => s.label === 'Plan')?.steps[1]?.identities).toEqual([{ name: 'azure-plan', access: null, approval: null }]);
  });
});

describe('the headline and the filters', () => {
  const view = rightsView(rights, identities, pack);
  it('says so when nothing stands out', () => {
    expect(rightsHeadline({ stages: 1, steps: 3, agents: 1, everyTool: 0, withIdentity: 0, warnings: 0 })).toBe('No step has every tool, none receives an identity');
    expect(rightsHeadline({ stages: 1, steps: 3, agents: 1, everyTool: 1, withIdentity: 1, warnings: 0 })).toBe('1 step has every tool, 1 receives an identity');
    expect(rightsHeadline({ stages: 0, steps: 0, agents: 0, everyTool: 0, withIdentity: 0, warnings: 0 })).toBe('No step to show');
  });
  it('keeps only the agents with every tool', () => {
    expect(filterStages(view.stages, 'every-tool').map((s) => [s.label, s.steps.map((x) => x.id)])).toEqual([
      ['Build', ['build__build']],
      ['Nightly sweep', ['sweep__sweep']],
    ]);
  });
  it('keeps only the steps that receive an identity', () => {
    expect(filterStages(view.stages, 'identity').map((s) => [s.label, s.steps.map((x) => x.id)])).toEqual([
      ['Plan', ['plan__plan']],
      ['Land', ['merge']],
    ]);
  });
  it('keeps everything otherwise', () => {
    expect(filterStages(view.stages, 'all')).toHaveLength(5);
  });
});

describe('the identities of a project', () => {
  const view = rightsView(rights, identities, pack);
  it('shows each one with what the engine says of it and the steps that receive it, never a value', () => {
    const list = identityViews(
      [
        identity('azure-plan', { lastUsedAt: '2026-03-02T10:00:00Z', lastUsedBy: { runId: 'run-9', node: 'plan__plan' } }),
        identity('azure-apply', { access: 'write', approval: 'ask', secretPresent: false }),
      ],
      view.stages,
    );
    expect(list).toEqual([
      {
        name: 'azure-plan',
        kind: 'azure-service-principal',
        access: 'read',
        asks: false,
        secretPresent: true,
        lastUsedAt: Date.UTC(2026, 2, 2, 10),
        lastUsedBy: { step: 'Plan', runId: 'run-9' },
        receivedBy: [{ stage: 'Plan', step: 'Plan', agent: true }],
      },
      {
        name: 'azure-apply',
        kind: 'azure-service-principal',
        access: 'write',
        asks: true,
        secretPresent: false,
        lastUsedAt: null,
        lastUsedBy: null,
        receivedBy: [{ stage: 'Land', step: 'Merge', agent: false }],
      },
    ]);
    // Nothing in a row is a secret: the engine sends whether one is there, and that is all the row holds.
    expect(Object.keys(list[0] ?? {})).not.toContain('value');
    expect(Object.keys(list[0] ?? {})).not.toContain('secret');
  });
  it('shows an identity no step receives with an empty list', () => {
    expect(identityViews([identity('spare')], view.stages)[0]?.receivedBy).toEqual([]);
  });
});
