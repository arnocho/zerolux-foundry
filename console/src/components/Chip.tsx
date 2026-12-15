import { asksYou, type Rest, type Ticket } from '../model/flow';

const SAYS: Record<Ticket['state'], [className: string, text: string]> = {
  running: ['chip run', 'running'],
  waiting: ['chip', 'waiting'],
  queued: ['chip outline', 'queued'],
  failed: ['chip bad', 'failed'],
  stopped: ['chip bad', 'stopped'],
  done: ['chip', 'closed'],
  resting: ['chip', 'idle'],
};
/** A ticket that rests on the flow says why. */
const RESTS: Record<Rest, [className: string, text: string]> = {
  between: ['chip outline', 'next step'],
  stopped: ['chip bad', 'stopped'],
  idle: ['chip', 'idle'],
  parts: ['chip', 'in parts'],
  held: ['chip wait', 'held'],
};

/** One word on where a ticket stands. A merged change and a question for a person come before the run's own state. */
export function StateChip({ ticket, large }: { ticket: Ticket; large?: boolean }) {
  // A state this version does not know is shown as the engine names it.
  let [className, text] = (SAYS as Record<string, [string, string] | undefined>)[ticket.state] ?? ['chip', String(ticket.state)];
  if (asksYou(ticket)) [className, text] = ['chip wait', 'waiting on you'];
  else if (ticket.column === 'merged') [className, text] = ['chip ok', 'merged'];
  // Off the flow, a ticket at rest is one somebody ended.
  else if (ticket.column === null) [className, text] = ['chip', 'closed'];
  else if (ticket.rest) [className, text] = RESTS[ticket.rest];
  return <span className={large ? `${className} lg` : className}>{text}</span>;
}
