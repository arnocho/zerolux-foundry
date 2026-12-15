import { useEffect, useMemo, useState } from 'react';
import { api } from '../api/client';
import { asksYou, needsYou, type Ticket, type TicketRun } from '../model/flow';
import { agoAt, duration } from '../model/format';
import { capacity, inView, landingEvidence, medianLead, views, type Capacity, type View } from '../model/operations';

interface Props {
  tickets: Ticket[];
  loose: number;
  ready: boolean;
  stale: boolean;
  selected: string | null;
  now: number;
  readAt: number | null;
  onOpen: (uid: string) => void;
  refresh: () => void;
}

function result(run: TicketRun | undefined) {
  return run?.status === 'completed' ? run.outcome || 'completed' : run?.status ?? '—';
}

function summary(t: Ticket) {
  if (asksYou(t)) return 'Decision needed';
  if (needsYou(t)) return 'Needs attention';
  if (t.rest === 'held') return 'On hold';
  if (t.state === 'running') return t.stage?.label ?? 'Running';
  if (t.mergedAt) return 'Merged';
  return t.state === 'resting' ? 'Between stages' : t.state;
}

export function Operations({ tickets, loose, ready, stale, selected, now, readAt, onOpen, refresh }: Props) {
  const [view, setView] = useState<View>('All');
  const [slots, setSlots] = useState<Capacity | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    const timeout = setTimeout(() => { controller.abort(); setSlots(null); }, 4500);
    api.health(controller.signal).then(
      (v) => { if (!controller.signal.aborted) setSlots(capacity(v)); },
      () => { if (!controller.signal.aborted) setSlots(null); },
    ).finally(() => clearTimeout(timeout));
    return () => { controller.abort(); clearTimeout(timeout); };
  }, [readAt, stale]);
  const lead = useMemo(() => medianLead(tickets), [tickets]);
  const rows = useMemo(() => tickets.filter((t) => inView(t, view)).sort((a, b) =>
    Number(needsYou(b)) - Number(needsYou(a)) || b.lastAt - a.lastAt), [tickets, view]);
  const decisions = tickets.filter(asksYou).length;
  return (
    <section className="page" aria-labelledby="operations-heading">
      <div className="page-in">
        <header className="head">
          <div className="pg-bar">
            <p className="label">Operations</p>
            <span className="pg-read">{ready ? `Tickets read ${agoAt(readAt, now)}` : 'Reading tickets…'}</span>
            <button type="button" className="btn small secondary" onClick={refresh}>Refresh</button>
          </div>
          <h1 id="operations-heading">Delivery queue</h1>
          {stale && <p className="off" role="status">Some ticket data is missing or out of date.</p>}
          {loose > 0 && <p className="hint">{loose} other alerts in the ticket panel</p>}
        </header>
        <div className="ops-metrics">
          <div><span>Engine slots</span><strong>{slots ? `${slots.active} / ${slots.limit}` : 'Unavailable'}</strong>
            <small>{slots ? `${slots.queued} queued across all projects` : 'No capacity reading'}</small></div>
          <div><span>Awaiting a decision</span><strong>{ready ? decisions : '—'}</strong>
            <small>Tickets in this selection</small></div>
          <div><span>Median time to merge</span><strong>{lead !== null ? duration(lead) : '—'}</strong>
            <small>First run to recorded merge</small></div>
        </div>
        <div role="group" aria-label="Filter tickets" className="pg-bar">
          {views.map((v) => (
            <button className="btn secondary small" type="button" aria-pressed={v === view} key={v} onClick={() => setView(v)}>
              {v} <span className="n">{tickets.filter((t) => inView(t, v)).length}</span>
            </button>
          ))}
        </div>
        {rows.length ? (
          <div className="pg-table ops-list">
            <div className="ops-line ops-labels" aria-hidden="true">
              <span>Ticket</span><span>Status</span><span>Review</span><span>Land gate</span>
            </div>
            {rows.map((t) => {
              const { review, gate } = landingEvidence(t.runs);
              return (
                <button className="ops-line" key={t.uid} type="button" aria-pressed={selected === t.uid} onClick={() => onOpen(t.uid)}>
                  <span><span className="id">{t.project} {t.label} · {agoAt(t.lastAt, now)}</span>
                    <span className="t">{t.title || t.key}</span></span>
                  <span className={needsYou(t) ? 'ops-warn' : t.mergedAt ? 'ops-done' : undefined}>{summary(t)}</span>
                  <span><small>Review </small>{result(review)}</span>
                  <span><small>Land gate </small>{result(gate)}</span>
                </button>
              );
            })}
          </div>
        ) : ready && <p className="quiet">No tickets match this view.</p>}
        <p className="pg-read">Review and gate show the latest round. A policy pass still needs current checks on the reviewed commit.</p>
      </div>
    </section>
  );
}
