import { needsYou, type Ticket, type TicketRun } from './flow';

export interface Capacity {
  active: number;
  queued: number;
  limit: number;
}

// A failed read must never look like an idle engine.
export function capacity(data: unknown): Capacity | null {
  if (!data || typeof data !== 'object' || !('status' in data) || data.status !== 'ok' || !('concurrency' in data)) return null;
  const c = data.concurrency;
  if (!c || typeof c !== 'object' || !('active' in c && 'queuedTotal' in c && 'maxConcurrent' in c)) return null;
  const count = (n: unknown): n is number => typeof n === 'number' && Number.isSafeInteger(n) && n >= 0;
  if (!count(c.active) || !count(c.queuedTotal) || !count(c.maxConcurrent)) return null;
  return { active: c.active, queued: c.queuedTotal, limit: c.maxConcurrent };
}

export const views = ['All', 'Needs you', 'Running', 'Waiting', 'Landing', 'Merged'] as const;
export type View = (typeof views)[number];

export function inView(ticket: Ticket, view: View): boolean {
  switch (view) {
    case 'All': return true;
    case 'Needs you': return needsYou(ticket);
    case 'Running': return ticket.state === 'running';
    case 'Waiting': return ticket.state === 'queued' || ticket.rest === 'held' || ticket.state === 'waiting';
    case 'Landing': return ticket.column === 'merge' && !ticket.mergedAt;
    case 'Merged': return !!ticket.mergedAt;
  }
}

// Show the last round, never imply that an earlier green decision authorizes a new build.
export function landingEvidence(runs: readonly TicketRun[]) {
  let review: TicketRun | undefined;
  let gate: TicketRun | undefined;
  for (const run of runs) {
    switch (run.stage?.id) {
      case 'stage-build': review = gate = undefined; break;
      case 'stage-check': review = run; gate = undefined; break;
      case 'landgate': gate = run; break;
    }
  }
  return { review, gate };
}

export function medianLead(tickets: readonly Ticket[]): number | null {
  const times = tickets.flatMap((t) => {
    const first = t.runs[0];
    if (!first || !t.mergedAt) return [];
    const ms = Date.parse(t.mergedAt) - Date.parse(first.startedAt);
    return Number.isFinite(ms) && ms >= 0 ? [ms] : [];
  }).sort((a, b) => a - b);
  const middle = Math.floor(times.length / 2);
  return times.length ? (times[middle]! + times[times.length - 1 - middle]!) / 2 : null;
}
