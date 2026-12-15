import { useId, useMemo, useState, type ReactNode } from 'react';
import type { Project } from '../api/live';
import { useQuality } from '../api/reads';
import { agoAt, safeUrl } from '../model/format';
import { figureText, qualityView, sinceDay, ticketOfRow, type FigureView, type QualityView, type Row } from '../model/quality';
import { Icon } from './Icon';

interface QualityPageProps {
  /** True once the factory was read: before that the page does not know which project is on screen. */
  ready: boolean;
  offline: string | null;
  projects: Project[];
  /** The project on screen, or `all`. */
  scope: string;
  /** The tickets on the flow, by uid: a row whose ticket is among them opens it. */
  known: ReadonlySet<string>;
  /** The ticket of each run the flow knows, by the run's id: a row that names a gate run opens that run's ticket. */
  runs: ReadonlyMap<string, string>;
  now: number;
  onOpen: (uid: string) => void;
}

/**
 * Whether the checks and the land gate decided well: approvals that held, findings acted on, and the gate.
 * Each figure opens the list behind it. A figure that was not read says so and is never shown as zero.
 */
export function QualityPage({ ready, offline, projects, scope, known, runs, now, onOpen }: QualityPageProps) {
  const [day, setDay] = useState('');
  // A day counts once it is a real one from this century to today: the years a date field passes through while it is
  // typed (0002, 0020, 0202) start no reading.
  const typed = sinceDay(day);
  const since = typed !== undefined && typed >= '2000-01-01' && typed <= new Date(now).toISOString().slice(0, 10) ? typed : undefined;
  const read = useQuality(ready, scope === 'all' ? null : scope, since);
  const view = useMemo(() => (read.data ? qualityView(read.data) : null), [read.data]);

  // A change is linked only when it points to the forge of the project it belongs to.
  const hosts = useMemo(() => {
    const map = new Map<string, string>();
    for (const p of projects) {
      try {
        if (p.repositoryUrl) map.set(p.path.toLowerCase(), new URL(p.repositoryUrl).host);
      } catch {
        // An address that cannot be read gives no host: its changes are shown as text.
      }
    }
    return map;
  }, [projects]);
  const shown = scope === 'all' ? (projects.length === 1 ? projects[0] : undefined) : projects.find((p) => p.id === scope);
  const context: RowContext = {
    now,
    hostOf: (row) => hosts.get((row.repo ?? shown?.path ?? '').toLowerCase()) ?? null,
    ticketOf: (row) => {
      const uid = ticketOfRow(row, scope, projects, known, runs);
      return uid === null ? null : () => onOpen(uid);
    },
    showRepo: scope === 'all' && projects.length > 1,
  };

  let title = 'Reading the quality figures';
  if (!ready) title = offline ? 'The engine does not answer' : 'Reading the factory';
  else if (view) title = view.headline;
  else if (read.phase === 'failed') title = 'The quality figures could not be read';

  return (
    <section className="page" aria-labelledby="zf-quality-title">
      <div className="page-in">
        <header className="head">
          <p className="label">{view ? `Quality · ${view.project} · since ${view.since}` : 'Quality'}</p>
          <h1 id="zf-quality-title">{title}</h1>
        </header>

        <div className="pg-bar">
          <label className="pg-field">
            Count from
            <input type="date" value={day} max={new Date(now).toISOString().slice(0, 10)} onChange={(e) => setDay(e.target.value)} />
          </label>
          <button type="button" className="btn small secondary" disabled={day === ''} onClick={() => setDay('')}>
            From the start
          </button>
          <span className="grow" />
          {read.readAt !== null && <span className="pg-read">{read.phase === 'reading' ? 'Reading again' : `Read ${agoAt(read.readAt, now)}`}</span>}
          <button type="button" className="btn small ghost" disabled={!ready || read.phase === 'reading'} onClick={read.reload}>
            <Icon name="replay" />
            Read again
          </button>
        </div>

        {read.error && (
          <p className="note bad" role="alert">
            {read.error}
          </p>
        )}
        {ready && !view && read.phase === 'reading' && <p className="note">Reading the figures. This can take a while: the engine may read the forge for them.</p>}

        {view && <Figures view={view} context={context} />}
      </div>
    </section>
  );
}

interface RowContext {
  now: number;
  /** The host a row's change may point to, or null when the console cannot tell. */
  hostOf: (row: Row) => string | null;
  /** Opens the ticket a row is about, or null when the flow does not have it. */
  ticketOf: (row: Row) => (() => void) | null;
  showRepo: boolean;
}

function Figures({ view, context }: { view: QualityView; context: RowContext }) {
  return (
    <>
      <FigureSection title="Approvals that held" figures={view.approvals.figures} context={context}>
        {view.approvals.caveat && <p className="note">{view.approvals.caveat}</p>}
      </FigureSection>
      <FigureSection title="Findings acted on" figures={view.findings.figures} context={context} />
      <FigureSection title="The gate" figures={view.gate.figures} context={context}>
        <div className="q-tables">
          <div className="pg-table">
            <table className="qt">
              <caption>What was answered</caption>
              <thead>
                <tr>
                  <th scope="col">Answer</th>
                  <th scope="col" className="num">
                    Asks
                  </th>
                </tr>
              </thead>
              <tbody>
                {view.gate.answers.length === 0 && (
                  <tr>
                    <td colSpan={2} className="quiet">
                      The gate asked nothing.
                    </td>
                  </tr>
                )}
                {view.gate.answers.map((a) => (
                  <tr key={a.answer}>
                    <th scope="row">{a.answer}</th>
                    <td className={a.count.read ? 'num' : 'num unread'}>{figureText(a.count)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <div className="pg-table">
            <table className="qt">
              <caption>Asks by line</caption>
              <thead>
                <tr>
                  <th scope="col">Line</th>
                  <th scope="col" className="num">
                    Asks
                  </th>
                  <th scope="col" className="num">
                    Answered land
                  </th>
                </tr>
              </thead>
              <tbody>
                {view.gate.lines.length === 0 && (
                  <tr>
                    <td colSpan={3} className="quiet">
                      The gate asked on no line.
                    </td>
                  </tr>
                )}
                {view.gate.lines.map((l) => (
                  <tr key={l.line}>
                    <th scope="row">
                      {l.line}
                      {l.alwaysLand && (
                        <span className="chip wait" title="Every ask on this line was answered land: the line asks for nothing.">
                          asks for nothing
                        </span>
                      )}
                    </th>
                    <td className={l.asks.read ? 'num' : 'num unread'}>{figureText(l.asks)}</td>
                    <td className={l.answeredLand.read ? 'num' : 'num unread'}>{figureText(l.answeredLand)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      </FigureSection>
    </>
  );
}

interface FigureSectionProps {
  title: string;
  figures: FigureView[];
  context: RowContext;
  children?: ReactNode;
}

/** One group of figures. A figure with a list behind it is a button: its list opens under the group, one at a time. */
function FigureSection({ title, figures, context, children }: FigureSectionProps) {
  const [open, setOpen] = useState<string | null>(null);
  const headingId = useId();
  const listId = useId();
  const opened = figures.find((f) => f.key === open && f.rows !== null && f.rows.length > 0);

  return (
    <section className="q-section" aria-labelledby={headingId}>
      <h2 className="pg-h2" id={headingId}>
        {title}
      </h2>
      <div className="q-tiles">
        {figures.map((f) => {
          const className = ['q-tile', !f.read && 'unread', f.tone === 'bad' && 'bad'].filter(Boolean).join(' ');
          const body = (
            <>
              <span className="q-label">{f.label}</span>
              <span className="q-figure">{f.text}</span>
              {f.note && <span className="q-note">{f.note}</span>}
            </>
          );
          if (f.rows === null || f.rows.length === 0) {
            return (
              <div key={f.key} className={className}>
                {body}
              </div>
            );
          }
          const isOpen = opened?.key === f.key;
          return (
            <button key={f.key} type="button" className={className} aria-expanded={isOpen} aria-controls={isOpen ? listId : undefined} onClick={() => setOpen(isOpen ? null : f.key)}>
              {body}
              <span className="q-more">
                {isOpen ? 'Hide the list' : f.rows.length === 1 ? 'Show the 1 behind it' : `Show the ${f.rows.length} behind it`}
                <span className="twist" aria-hidden="true" />
              </span>
            </button>
          );
        })}
      </div>
      {opened?.rows && <Rows id={listId} label={opened.listLabel ?? opened.label} rows={opened.rows} context={context} />}
      {children}
    </section>
  );
}

/** The list behind a figure: the ticket, when it happened, what stands against it, and where to look. */
function Rows({ id, label, rows, context }: { id: string; label: string; rows: Row[]; context: RowContext }) {
  return (
    <div className="pg-table" id={id}>
      <table className="qr">
        <caption>{label}</caption>
        <colgroup>
          <col className="qr-ticket" />
          <col className="qr-when" />
          <col className="qr-what" />
          <col className="qr-where" />
        </colgroup>
        <thead>
          <tr>
            <th scope="col">Ticket</th>
            <th scope="col">When</th>
            <th scope="col">What</th>
            <th scope="col">Where</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => {
            const open = context.ticketOf(row);
            const change = safeUrl(row.change, context.hostOf(row));
            return (
              <tr key={row.id}>
                <th scope="row">
                  {open ? (
                    <button type="button" className="q-ticket" onClick={open} title="Open the ticket">
                      {row.label || 'No ticket'}
                    </button>
                  ) : (
                    <span className="q-ticket">{row.label || 'No ticket'}</span>
                  )}
                  {context.showRepo && row.repo && (
                    <span className="id" title={row.repo}>
                      {row.repo}
                    </span>
                  )}
                </th>
                <td data-label="When">
                  <div className="c">{row.at === null ? <span className="quiet">Time not read</span> : <span title={new Date(row.at).toLocaleString()}>{agoAt(row.at, context.now)}</span>}</div>
                </td>
                <td data-label="What">
                  <div className="c">
                    <span className="q-what">{row.text || 'Nothing said'}</span>
                    {row.detail && <span className="q-detail">{row.detail}</span>}
                  </div>
                </td>
                <td data-label="Where">
                  <div className="c">
                    {change && (
                      <a className="chip outline" href={change} target="_blank" rel="noopener noreferrer">
                        Change <Icon name="out" />
                      </a>
                    )}
                    {!change && row.change && (
                      <span className="id" title={row.change}>
                        {row.change}
                      </span>
                    )}
                    {row.run && (
                      <span className="id" title={`Gate run ${row.run}`}>
                        run {row.run}
                      </span>
                    )}
                    {!row.change && !row.run && <span className="sr">Nothing more</span>}
                  </div>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
