// The live glance on screen: a quiet line under a running ticket on the flow, and the "Now" block in the ticket panel.
// Every text an agent wrote arrives here already masked and cut by the model: these components only lay it out.
import { useEffect, useId, useState, type ReactElement } from 'react';
import type { Ticket } from '../model/flow';
import { duration, tokens } from '../model/format';
import type { Glance } from '../model/glance';
import { engineTime } from '../model/runs';

/** Past this, the block says when it was read: the agent may have moved on since. */
const STALE_MS = 20_000;

/** The last tool in a few words: `Bash: npm test`, or what the agent does when it gives its answer. */
function toolWords(tool: NonNullable<Glance['tool']>): string {
  if (tool.name === 'StructuredOutput') return 'writing its answer';
  return tool.what ? `${tool.name}: ${tool.what}` : tool.name;
}

/** One line under a running ticket's title on the flow. Renders nothing without a glance. */
export function GlanceLine(props: { glance: Glance | undefined }): ReactElement | null {
  const step = props.glance?.step;
  if (!props.glance || !step) return null;
  const { said, tool } = props.glance;
  const doing = step.kind === 'script' ? 'a script runs' : (said?.text ?? (tool ? toolWords(tool) : null));
  // Text only: the row is a button. Hidden from assistive technology: it changes every few seconds inside the button's
  // name, and the "Now" block in the panel says the same.
  return (
    <span className="glance-line" aria-hidden="true">
      {doing ? `${step.label} · ${doing}` : step.label}
    </span>
  );
}

/** The time now, once a second, for as long as the component that asks is on screen. */
function useClock(): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  return now;
}

/** The "Now" block of a running ticket in the panel. */
export function GlanceBlock(props: { ticket: Ticket; glance: Glance | undefined }): ReactElement | null {
  const { ticket, glance } = props;
  const now = useClock();
  const heading = useId();
  const runId = glance?.runId ?? ticket.runId;
  const runStart = engineTime(ticket.runs.find((r) => r.id === runId)?.startedAt);
  const step = glance?.step ?? null;

  const figures: string[] = [];
  if (runStart !== null) figures.push(`Running for ${duration(now - runStart)}`);
  if (glance) {
    // A step counts once it ends: before that, a 0 would read as "nothing spent".
    if (glance.tokensDone > 0) figures.push(step ? `${tokens(glance.tokensDone)} so far, the step in progress counts once it ends` : `${tokens(glance.tokensDone)} so far`);
    else figures.push('tokens show once an agent step ends');
  }
  const figureLine = figures.join(' · ');
  const stale = glance !== undefined && now - glance.readAt > STALE_MS;

  let stepLine: ReactElement;
  if (!glance) stepLine = <span className="quiet">Reading what the agent is doing</span>;
  else if (!step) stepLine = <span className="quiet">Between two steps</span>;
  else
    stepLine = (
      <>
        <b>{step.label}</b>
        {step.startedAt !== null && `, for ${duration(now - step.startedAt)}`}
        {glance.others > 0 && <span className="more">+ {glance.others === 1 ? '1 other step' : `${glance.others} other steps`}</span>}
      </>
    );

  let said: ReactElement | null = null;
  let tool: ReactElement | null = null;
  if (glance && step?.kind === 'script') {
    said = <p className="glance-said quiet">A script runs. No agent speaks in this step.</p>;
  } else if (glance && step) {
    said = glance.said ? <p className="glance-said">{glance.said.text}</p> : <p className="glance-said quiet">Nothing said yet in this step.</p>;
    const last = glance.tool;
    tool = last ? (
      <div className="glance-tool">
        <span className="chip outline">{last.name}</span>
        <span className={last.done && last.failed ? 'state bad' : 'state'}>{last.done ? (last.failed ? 'Failed' : 'Ended') : 'Still running'}</span>
        {last.name === 'StructuredOutput' ? <p className="what quiet">Writing its answer</p> : <code className="what">{last.what ?? 'No details given'}</code>}
      </div>
    ) : (
      <div className="glance-tool">
        <p className="what quiet">No tool used yet in this step.</p>
      </div>
    );
  }

  return (
    <section className="glance" aria-labelledby={heading}>
      <h3 id={heading} className="glance-head">
        Now
      </h3>
      <p className="glance-step">{stepLine}</p>
      {/* The lines below are reserved even when empty, so the block keeps its height from one reading to the next. */}
      {said ?? <p className="glance-said" aria-hidden="true" />}
      {tool ?? <div className="glance-tool" aria-hidden="true" />}
      <p className="glance-figures">{figureLine ? figureLine.charAt(0).toUpperCase() + figureLine.slice(1) : ' '}</p>
      <p className={stale ? 'glance-read' : 'glance-read fresh'} aria-hidden={stale ? undefined : true}>
        {stale && glance ? `Read ${duration(now - glance.readAt)} ago` : ' '}
      </p>
    </section>
  );
}
