import { useMemo, useState, type ReactNode } from 'react';
import type { Project } from '../api/live';
import { useRights } from '../api/reads';
import type { Pack } from '../model/flow';
import { agoAt } from '../model/format';
import { filterStages, identityViews, rightsHeadline, rightsView, type IdentityView, type RightsFilter, type StageView, type StepView } from '../model/rights';
import { Icon } from './Icon';

interface RightsPageProps {
  /** True once the factory was read: before that the page does not know which project is on screen. */
  ready: boolean;
  offline: string | null;
  projects: Project[];
  /** The project on screen, or `all`. */
  scope: string;
  pack: Pack;
  now: number;
}

/**
 * What each step of each stage may do, and the identities the project declares.
 * The page leads with what stands out: the agents with every tool, and the steps that receive an identity.
 */
export function RightsPage({ ready, offline, projects, scope, pack, now }: RightsPageProps) {
  // Rights belong to one project. With every project on screen, the page shows one of them and says which.
  const [own, setOwn] = useState<string | null>(null);
  const several = scope === 'all' && projects.length > 1;
  const project = scope !== 'all' ? projects.find((p) => p.id === scope) : (projects.find((p) => p.id === own) ?? projects[0]);
  const read = useRights(ready && project ? project.id : null);
  const [filter, setFilter] = useState<RightsFilter>('all');

  const view = useMemo(() => (read.data ? rightsView(read.data.rights, read.data.identities, pack) : null), [read.data, pack]);
  const identities = useMemo(() => (read.data?.identities && view ? identityViews(read.data.identities, view.stages) : null), [read.data, view]);
  const stages = view ? filterStages(view.stages, filter) : [];

  let title = 'Reading the rights';
  if (!ready) title = offline ? 'The engine does not answer' : 'Reading the factory';
  else if (!project) title = 'The engine has no project yet';
  else if (view) title = rightsHeadline(view.counts);
  else if (read.phase === 'failed') title = 'The rights could not be read';

  return (
    <section className="page" aria-labelledby="zf-rights-title">
      <div className="page-in">
        <header className="head">
          <p className="label">Rights{project ? ` · ${project.path}` : ''}</p>
          <h1 id="zf-rights-title">{title}</h1>
          {view && (
            <div className="line">
              <span>
                Stages <b>{view.counts.stages}</b>
              </span>
              <span>
                Steps <b>{view.counts.steps}</b>
              </span>
              <span>
                Agents <b>{view.counts.agents}</b>
              </span>
              {view.counts.warnings > 0 && (
                <span className="off">
                  Against the rules <b>{view.counts.warnings}</b>
                </span>
              )}
              {read.phase === 'reading' && <span>Reading again</span>}
            </div>
          )}
        </header>

        {several && (
          <div className="pg-bar" role="group" aria-label="Project whose rights show">
            <span className="pg-bar-label">Project</span>
            {projects.map((p) => (
              <button key={p.id} type="button" className="btn small secondary" aria-pressed={p.id === project?.id} title={p.path} onClick={() => setOwn(p.id)}>
                {p.name}
              </button>
            ))}
          </div>
        )}

        {read.error && (
          <p className="note bad" role="alert">
            {read.error}
          </p>
        )}
        {!view && read.phase === 'failed' && (
          <div className="pg-bar">
            <button type="button" className="btn small secondary" onClick={read.reload}>
              <Icon name="replay" />
              Read again
            </button>
          </div>
        )}
        {ready && project && !view && read.phase === 'reading' && <p className="note">Reading what each step of {project.name} may do.</p>}

        {view && (
          <>
            <div className="pg-bar" role="group" aria-label="Steps to show">
              <FilterButton filter="all" on={filter} count={view.counts.steps} onPick={setFilter}>
                All steps
              </FilterButton>
              <FilterButton filter="every-tool" on={filter} count={view.counts.everyTool} onPick={setFilter}>
                Every tool
              </FilterButton>
              <FilterButton filter="identity" on={filter} count={view.counts.withIdentity} onPick={setFilter}>
                Receives an identity
              </FilterButton>
              <span className="grow" />
              <button type="button" className="btn small ghost" disabled={read.phase === 'reading'} onClick={read.reload}>
                <Icon name="replay" />
                Read again
              </button>
            </div>

            {view.counts.steps === 0 ? (
              <p className="note">The engine lists no step for this project: no pack is set on it.</p>
            ) : stages.length === 0 ? (
              <p className="note">{filter === 'every-tool' ? 'No step has every tool.' : 'No step receives an identity.'}</p>
            ) : (
              <StepsTable stages={stages} />
            )}

            <h2 className="pg-h2" id="zf-identities-title">
              Identities
            </h2>
            {read.data?.identitiesError ? (
              <div className="note bad" role="alert">
                <p>The identities could not be read. The steps above show the names they receive and nothing more.</p>
                <p>{read.data.identitiesError}</p>
              </div>
            ) : identities && identities.length > 0 ? (
              <IdentitiesTable identities={identities} now={now} />
            ) : (
              <p className="note">This project declares no identity.</p>
            )}
            <p className="note">The console shows whether a secret is present. It never shows a value: the engine sends none.</p>
          </>
        )}
      </div>
    </section>
  );
}

interface FilterButtonProps {
  filter: RightsFilter;
  on: RightsFilter;
  count: number;
  onPick: (filter: RightsFilter) => void;
  children: string;
}

function FilterButton({ filter, on, count, onPick, children }: FilterButtonProps) {
  return (
    <button type="button" className="btn small secondary" aria-pressed={filter === on} onClick={() => onPick(filter)}>
      {children}
      <span className="n">{count}</span>
    </button>
  );
}

/** One table for every stage: the stages are its groups, the steps its rows. */
function StepsTable({ stages }: { stages: StageView[] }) {
  return (
    <div className="pg-table">
      <table className="rt">
        <caption className="sr">What each step may do, stage by stage</caption>
        <colgroup>
          <col className="rt-step" />
          <col className="rt-kind" />
          <col className="rt-model" />
          <col className="rt-allowed" />
          <col className="rt-denied" />
          <col className="rt-ids" />
          <col className="rt-forge" />
        </colgroup>
        <thead>
          <tr>
            <th scope="col">Step</th>
            <th scope="col">Kind</th>
            <th scope="col">Model</th>
            <th scope="col">Tools allowed</th>
            <th scope="col">Tools denied</th>
            <th scope="col">Identities</th>
            <th scope="col">Forge operations</th>
          </tr>
        </thead>
        {stages.map((stage) => (
          <tbody key={stage.name}>
            <tr className="rt-stage">
              <th scope="rowgroup" colSpan={7}>
                <span className="t">{stage.label}</span>
                <span className="id" title={stage.name}>
                  {stage.name}
                </span>
                {stage.column === null && (
                  <span className="chip outline" title="This workflow is no stage of the flow">
                    off the flow
                  </span>
                )}
              </th>
            </tr>
            {stage.steps.map((step) => (
              <StepRow key={step.id} step={step} />
            ))}
          </tbody>
        ))}
      </table>
    </div>
  );
}

/** A name in a chip that never widens its cell: cut by an ellipsis, whole in its title. */
function Name({ text, className = 'chip outline mono' }: { text: string; className?: string }) {
  return (
    <span className={className} title={text}>
      <span className="cut">{text}</span>
    </span>
  );
}

/** A cell of a table: its column's name goes with it, for the narrow layout where each cell is a line of its own. */
function Cell({ label, children }: { label: string; children: ReactNode }) {
  return (
    <td data-label={label}>
      <div className="c">{children}</div>
    </td>
  );
}

const none = <span className="sr">None</span>;

function StepRow({ step }: { step: StepView }) {
  const out = step.everyTool || step.withIdentity;
  return (
    <tr className={out ? 'out' : undefined}>
      <th scope="row">
        <span className="t">{step.label}</span>
        <span className="id" title={step.id}>
          {step.id}
        </span>
      </th>
      <Cell label="Kind">
        <span className={step.agent ? 'chip' : 'chip outline'}>{step.kindLabel}</span>
      </Cell>
      <Cell label="Model">
        {step.model ? (
          <span className="mono" title={step.model}>
            {step.model}
          </span>
        ) : step.agent ? (
          <span className="quiet" title="The pack names no model for this step: the engine's default applies.">
            default
          </span>
        ) : (
          none
        )}
      </Cell>
      <Cell label="Tools allowed">
        {step.tools === 'every' && (
          <span className="chip wait" title="Nothing limits this agent to a list of tools. Only its denied tools are kept from it.">
            Every tool
          </span>
        )}
        {step.tools === 'listed' && (
          <span className="chips">
            {step.allowed.map((tool) => (
              <Name key={tool} text={tool} />
            ))}
          </span>
        )}
        {step.tools === 'none' && <span className="chip outline">No tool</span>}
        {step.tools === 'program' && (
          <span className="quiet" title="A script or a shell step runs no agent: a list of tools does not apply to it.">
            Runs the pack's code
          </span>
        )}
      </Cell>
      <Cell label="Tools denied">
        {step.denied.length > 0 ? (
          <span className="chips">
            {step.denied.map((tool) => (
              <Name key={tool} text={tool} />
            ))}
          </span>
        ) : (
          none
        )}
      </Cell>
      <Cell label="Identities">
        {step.identities.length === 0 && none}
        {step.identities.map((identity) => (
          <span key={identity.name} className="rt-id" title={identityTitle(identity)}>
            <span className={identity.access === 'write' ? 'chip id write' : 'chip id'}>
              <span className="cut">{identity.name}</span>
            </span>
            {identity.access && <span className="how">{identity.approval === 'ask' ? `${identity.access}, waits for your approval` : identity.access}</span>}
          </span>
        ))}
        {step.warnings.map((warning) => (
          <p key={warning} className="note bad">
            {warning}
          </p>
        ))}
      </Cell>
      <Cell label="Forge operations">
        {step.forge.length > 0 ? (
          <span className="chips">
            {step.forge.map((operation) => (
              <Name key={operation} text={operation} />
            ))}
          </span>
        ) : (
          none
        )}
      </Cell>
    </tr>
  );
}

function identityTitle(identity: StepView['identities'][number]): string {
  if (identity.access === null) return `${identity.name}: the project's identities say nothing of it here.`;
  const approval = identity.approval === 'ask' ? 'given only in a run your answer started' : 'given without asking';
  return `${identity.name}: ${identity.access} access, ${approval}.`;
}

function IdentitiesTable({ identities, now }: { identities: IdentityView[]; now: number }) {
  return (
    <div className="pg-table">
      <table className="it" aria-labelledby="zf-identities-title">
        <colgroup>
          <col className="it-name" />
          <col className="it-access" />
          <col className="it-approval" />
          <col className="it-secret" />
          <col className="it-used" />
          <col className="it-by" />
        </colgroup>
        <thead>
          <tr>
            <th scope="col">Identity</th>
            <th scope="col">Access</th>
            <th scope="col">Approval</th>
            <th scope="col">Secret</th>
            <th scope="col">Last use</th>
            <th scope="col">Received by</th>
          </tr>
        </thead>
        <tbody>
          {identities.map((identity) => (
            <tr key={identity.name}>
              <th scope="row">
                <span className="t mono" title={identity.name}>
                  {identity.name}
                </span>
                <span className="id" title={identity.kind}>
                  {identity.kind}
                </span>
              </th>
              <Cell label="Access">
                <span className={identity.access === 'read' ? 'chip outline' : 'chip wait'}>{identity.access === 'write' ? 'Write' : identity.access === 'read' ? 'Read' : String(identity.access)}</span>
              </Cell>
              <Cell label="Approval">
                {identity.asks ? (
                  <span className="chip wait" title="A step receives it only in a run started by your answer.">
                    <span className="cut">Waits for your approval</span>
                  </span>
                ) : (
                  <span className="quiet">Given without asking</span>
                )}
              </Cell>
              <Cell label="Secret">
                <span className={identity.secretPresent ? 'chip ok' : 'chip bad'}>{identity.secretPresent ? 'Present' : 'Missing'}</span>
              </Cell>
              <Cell label="Last use">
                {identity.lastUsedAt === null ? (
                  <span className="quiet">Never used</span>
                ) : (
                  <span title={new Date(identity.lastUsedAt).toLocaleString()}>{agoAt(identity.lastUsedAt, now)}</span>
                )}
                {identity.lastUsedBy && (
                  <span className="id" title={`Run ${identity.lastUsedBy.runId}`}>
                    {identity.lastUsedBy.step} · run {identity.lastUsedBy.runId}
                  </span>
                )}
              </Cell>
              <Cell label="Received by">
                {identity.receivedBy.length > 0 ? (
                  <span className="chips">
                    {identity.receivedBy.map((by, index) => (
                      <span key={index} className="chip outline" title={by.agent ? 'An agent' : 'A script or a shell step'}>
                        <span className="cut">
                          {by.stage} · {by.step}
                        </span>
                      </span>
                    ))}
                  </span>
                ) : (
                  <span className="quiet">No step</span>
                )}
              </Cell>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
