import { useEffect, useId, useRef, useState, type RefObject } from 'react';
import { api, ApiError } from '../api/client';
import type { Project } from '../api/live';
import type { HeldStart, Hold } from '../api/types';
import { useEscape } from '../hooks/useEscape';
import type { Ticket } from '../model/flow';
import { agoAt, until } from '../model/format';
import { holdRequest, holdsOnTicket, liftEffect, waitingOnTicket, waitLine, type HoldView, type Names, type Waiting } from '../model/holds';
import { engineTime } from '../model/runs';
import { Icon } from './Icon';

/** A moment as a clock time, with its day when it is not today. */
function clock(at: number, now: number): string {
  const sameDay = new Date(at).toDateString() === new Date(now).toDateString();
  return sameDay ? new Date(at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : new Date(at).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
}

/** Who set a hold and when, and when it lifts by itself if it does. */
function setWords(hold: Hold, setAt: number | null, liftsAt: number | null, now: number): string {
  const who = hold.kind === 'usage' ? 'set by the engine' : `set by ${hold.by || 'somebody'}`;
  const when = agoAt(setAt, now);
  let lifts: string | null = null;
  if (liftsAt !== null) lifts = `lifts by itself at ${clock(liftsAt, now)}, ${until(liftsAt, now)}`;
  else if (hold.kind === 'usage') lifts = 'lifts by itself';
  return [who, when, lifts].filter(Boolean).join(' · ');
}

const sinceWords = (since: number | null, now: number): string => (since === null ? 'time not read' : `${clock(since, now)}, ${agoAt(since, now)}`);

interface LiftState {
  asking: boolean;
  busy: boolean;
  failed: string | null;
  opener: RefObject<HTMLButtonElement | null>;
  toggle: () => void;
  cancel: () => void;
  lift: () => void;
}

/** Lifting a hold, in two steps: ask, then lift. What the engine answers goes to `onLifted`; the next reading shows the rest. */
function useLift(hold: Hold, refresh: () => void, onLifted?: (released: number) => void): LiftState {
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const opener = useRef<HTMLButtonElement>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const cancel = () => {
    setAsking(false);
    opener.current?.focus();
  };
  // Escape closes the question and nothing behind it.
  useEscape(asking && !busy, cancel);

  const lift = () => {
    if (busy) return;
    setBusy(true);
    setFailed(null);
    // Inside a promise: an id the console will not send is refused there, and the refusal is shown like any other.
    Promise.resolve()
      .then(() => api.liftHold(hold.id))
      .then(
        (result) => {
          onLifted?.(typeof result?.released === 'number' ? result.released : 0);
          if (alive.current) setAsking(false);
        },
        (e: unknown) => {
          if (alive.current) setFailed(e instanceof ApiError ? e.message : 'That did not go through.');
        },
      )
      .finally(() => {
        if (alive.current) setBusy(false);
        // Lifted or not, the holds are read again: somebody else may have lifted it meanwhile.
        refresh();
      });
  };
  return { asking, busy, failed, opener, toggle: () => setAsking((a) => !a), cancel, lift };
}

/** The question asked before a lift: how many starts leave, and the two answers. */
function LiftQuestion({ state, wouldRelease, behind }: { state: LiftState; wouldRelease: number; behind: number }) {
  const stay = behind - wouldRelease;
  let leaves = 'No start waits behind it.';
  if (wouldRelease > 0) leaves = wouldRelease === 1 ? '1 start leaves at once.' : `${wouldRelease} starts leave at once.`;
  else if (stay > 0) leaves = 'No start leaves.';
  if (stay > 0) leaves += stay === 1 ? ' 1 stays under another hold.' : ` ${stay} stay under another hold.`;
  return (
    <div className="hold-ask">
      <span>Lift this hold? {leaves}</span>
      <button type="button" className="btn small" disabled={state.busy} onClick={state.lift}>
        {state.busy ? 'Lifting' : 'Lift the hold'}
      </button>
      <button type="button" className="btn small secondary" autoFocus disabled={state.busy} onClick={state.cancel}>
        Keep it
      </button>
    </div>
  );
}

interface HoldBarProps {
  views: HoldView[];
  /**
   * `never` when the holds were never read, `stale` when the last reading did not get them and an older one shows,
   * `fresh` otherwise.
   */
  reading: 'fresh' | 'stale' | 'never';
  now: number;
  /** The tickets on the flow, by uid: a waiting start whose ticket is among them opens it. */
  known: ReadonlySet<string>;
  /** True when several projects are on screen: a waiting start then names its project. */
  showProject: boolean;
  onOpen: (uid: string) => void;
  refresh: () => void;
  /** The bar's own element: the flow asks its height. */
  barRef: RefObject<HTMLDivElement | null>;
}

/**
 * The bar under the top bar: one row per hold that covers what is on screen. It takes no room when nothing is held.
 * It shows on every page: a hold is the state of the factory, not of one screen.
 */
export function HoldBar({ views, reading, now, known, showProject, onOpen, refresh, barRef }: HoldBarProps) {
  const [said, setSaid] = useState<string | null>(null);
  // What a lift did is said once, then goes away: the bar never describes an older state.
  useEffect(() => {
    if (!said) return;
    const timer = setTimeout(() => setSaid(null), 8000);
    return () => clearTimeout(timer);
  }, [said]);
  const lifted = (released: number) => setSaid(released === 0 ? 'Hold lifted. No start was released.' : released === 1 ? 'Hold lifted. 1 start was released.' : `Hold lifted. ${released} starts were released.`);

  return (
    <div className="holdbar" ref={barRef}>
      {views.length > 0 && (
        <section aria-label="Holds in force">
          {views.map((view) => (
            <HoldRow key={view.hold.id} view={view} now={now} known={known} showProject={showProject} onOpen={onOpen} refresh={refresh} onLifted={lifted} />
          ))}
        </section>
      )}
      {reading === 'never' && (
        <p className="hold-said" role="status">
          The holds could not be read. One may be in force without showing here.
        </p>
      )}
      {reading === 'stale' && (
        <p className="hold-said" role="status">
          The last reading did not get the holds. {views.length > 0 ? 'These are from an earlier reading.' : 'None was in force at the earlier reading that got them.'}
        </p>
      )}
      {said && (
        <p className="hold-said" role="status">
          {said}
        </p>
      )}
    </div>
  );
}

interface HoldRowProps extends Omit<HoldBarProps, 'views' | 'barRef' | 'reading'> {
  view: HoldView;
  onLifted: (released: number) => void;
}

function HoldRow({ view, now, known, showProject, onOpen, refresh, onLifted }: HoldRowProps) {
  const [open, setOpen] = useState(false);
  const listId = useId();
  const { hold } = view;
  const lift = useLift(hold, refresh, onLifted);
  const here = view.waiting.length;

  return (
    <div className="hold" role="group" aria-label={`Hold on ${view.target}`}>
      <div className="hold-what">
        <span className="chip wait lg">Held</span>
        <b title={view.target}>{view.target}</b>
      </div>
      <div className="hold-why">
        <span className="reason" title={hold.reason}>
          {hold.reason || 'No reason given'}
        </span>
        <span className="meta">{setWords(hold, view.setAt, view.liftsAt, now)}</span>
      </div>
      <div className="hold-acts">
        {here > 0 ? (
          <button type="button" className="btn small ghost" aria-expanded={open} aria-controls={open ? listId : undefined} onClick={() => setOpen((o) => !o)}>
            {waitLine(here)}
            <span className="twist" aria-hidden="true" />
          </button>
        ) : (
          <span className="hold-count">{waitLine(0)}</span>
        )}
        {view.elsewhere > 0 && <span className="hold-count">{view.elsewhere === 1 ? '1 more in another project' : `${view.elsewhere} more in other projects`}</span>}
        {!view.byEngine && (
          <button ref={lift.opener} type="button" className="btn small secondary" aria-expanded={lift.asking} disabled={lift.busy} onClick={lift.toggle}>
            Lift
          </button>
        )}
      </div>
      {lift.asking && <LiftQuestion state={lift} wouldRelease={view.wouldRelease} behind={here + view.elsewhere} />}
      {lift.failed && (
        <p className="note bad hold-wide" role="alert">
          {lift.failed}
        </p>
      )}
      {open && here > 0 && <WaitingList id={listId} waiting={view.waiting} now={now} known={known} showProject={showProject} onOpen={onOpen} />}
    </div>
  );
}

interface WaitingListProps {
  id: string;
  waiting: Waiting[];
  now: number;
  known: ReadonlySet<string>;
  showProject: boolean;
  onOpen: (uid: string) => void;
}

/** The starts that wait behind a hold: the ticket, the stage it is for, since when. */
function WaitingList({ id, waiting, now, known, showProject, onOpen }: WaitingListProps) {
  return (
    <div className="hold-list" id={id}>
      <table>
        <caption className="sr">Starts that wait behind this hold</caption>
        <thead>
          <tr>
            <th scope="col">Ticket</th>
            <th scope="col">Stage</th>
            <th scope="col">Held since</th>
          </tr>
        </thead>
        <tbody>
          {waiting.map((w) => (
            <tr key={w.id}>
              <td>
                {known.has(w.uid) ? (
                  <button type="button" className="hold-ticket" onClick={() => onOpen(w.uid)} title="Open the ticket">
                    {w.label}
                  </button>
                ) : (
                  <span className="hold-ticket">{w.label}</span>
                )}
                {showProject && <span className="hold-project">{w.project}</span>}
              </td>
              <td>
                {w.stage}
                {w.holds > 1 && (
                  <span className="chip outline" title="Lifting one hold does not release this start: another hold covers it too.">
                    under {w.holds} holds
                  </span>
                )}
              </td>
              <td>{sinceWords(w.since, now)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

interface HoldControlProps {
  /** Every project the engine has. */
  projects: Project[];
  /** The project on screen, or `all`. */
  project: string;
  /** The open ticket, when there is one: it can be held by itself. */
  ticket: Ticket | null;
  refresh: () => void;
}

/**
 * Sets a hold from the top bar: on everything, on a project, or on the open ticket, always with a reason.
 * New starts then wait. Runs in progress finish: a hold cancels nothing.
 */
export function HoldControl({ projects, project, ticket, refresh }: HoldControlProps) {
  const [open, setOpen] = useState(false);
  const [scope, setScope] = useState<Hold['scope'] | null>(null);
  const [target, setTarget] = useState('');
  const [reason, setReason] = useState('');
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const wrap = useRef<HTMLDivElement>(null);
  const opener = useRef<HTMLButtonElement>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  // Closing the box forgets a scope that was picked and not sent: the next time it opens on what the screen shows.
  const close = () => {
    setOpen(false);
    setScope(null);
    setTarget('');
  };
  // While a hold is being sent the box stays open: what the engine answers must be seen.
  useEffect(() => {
    if (!open || busy) return;
    const away = (e: PointerEvent) => {
      if (wrap.current && e.target instanceof Node && !wrap.current.contains(e.target)) close();
    };
    document.addEventListener('pointerdown', away);
    return () => document.removeEventListener('pointerdown', away);
  }, [open, busy]);
  // Escape closes this box and nothing behind it, and hands the focus back to the button that opened it.
  useEscape(open && !busy, () => {
    close();
    opener.current?.focus();
  });

  // The project a hold on a project is for: the one picked in the box, else the one on screen, else the open ticket's.
  const chosen = projects.find((p) => p.id === target) ?? projects.find((p) => p.id === project) ?? projects.find((p) => p.id === ticket?.codebaseId) ?? projects[0];
  // Until the operator picks, the scope the screen names: the project on screen, else everything.
  let picked: Hold['scope'] = scope ?? (projects.some((p) => p.id === project) ? 'project' : 'installation');
  if ((picked === 'item' && !ticket) || (picked === 'project' && !chosen)) picked = 'installation';
  const request = holdRequest({
    scope: picked,
    codebaseId: picked === 'item' ? (ticket?.codebaseId ?? null) : (chosen?.id ?? null),
    item: picked === 'item' ? (ticket?.key ?? null) : null,
    reason,
  });
  // The button names what it holds: nobody sets a hold wider than meant.
  let what = 'everything';
  if (picked === 'project' && chosen) what = chosen.name;
  else if (picked === 'item' && ticket) what = `${ticket.project} ${ticket.label}`;

  const send = () => {
    if (busy || 'missing' in request) return;
    setBusy(true);
    setFailed(null);
    api
      .setHold(request.body)
      .then(
        () => {
          if (!alive.current) return;
          close();
          setReason('');
          opener.current?.focus();
        },
        (e: unknown) => {
          if (alive.current) setFailed(e instanceof ApiError ? e.message : 'That did not go through.');
        },
      )
      .finally(() => {
        if (alive.current) setBusy(false);
        refresh();
      });
  };

  return (
    <div className="pop-wrap" ref={wrap}>
      <button ref={opener} type="button" className="btn secondary" aria-expanded={open} aria-haspopup="dialog" onClick={() => (open ? !busy && close() : setOpen(true))}>
        <Icon name="pause" />
        Hold
      </button>
      {open && (
        <form
          className="pop hold-form"
          role="dialog"
          aria-label="Set a hold"
          onSubmit={(e) => {
            e.preventDefault();
            send();
          }}
        >
          <fieldset>
            <legend>Hold new starts on</legend>
            <label className="hold-scope">
              <input type="radio" name="hold-scope" checked={picked === 'installation'} onChange={() => setScope('installation')} />
              <span>Everything</span>
              <span className="note">Every project of this installation.</span>
            </label>
            <label className="hold-scope">
              <input type="radio" name="hold-scope" checked={picked === 'project'} disabled={!chosen} onChange={() => setScope('project')} />
              <span>{projects.length > 1 ? 'A project' : 'This project'}</span>
              <span className="note">{chosen ? chosen.path : 'The engine has no project yet.'}</span>
            </label>
            {picked === 'project' && projects.length > 1 && chosen && (
              <label className="hold-pick">
                <span className="sr">Project to hold</span>
                <select value={chosen.id} onChange={(e) => setTarget(e.target.value)}>
                  {projects.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.path}
                    </option>
                  ))}
                </select>
              </label>
            )}
            <label className="hold-scope">
              <input type="radio" name="hold-scope" checked={picked === 'item'} disabled={!ticket} onChange={() => setScope('item')} />
              <span>The open ticket</span>
              <span className="note">{ticket ? `${ticket.project} ${ticket.label}${ticket.title ? `: ${ticket.title}` : ''}` : 'No ticket is open.'}</span>
            </label>
          </fieldset>
          <label>
            Reason (required)
            <textarea value={reason} onChange={(e) => setReason(e.target.value)} placeholder="Why new starts must wait" rows={2} autoFocus required aria-required="true" maxLength={500} />
          </label>
          <p className="note">New starts wait until the hold is lifted. Runs in progress finish, and questions can still be answered. Nothing is cancelled.</p>
          {failed && (
            <p className="note bad" role="alert">
              {failed}
            </p>
          )}
          <div className="row">
            <button type="submit" className="btn small" disabled={busy || 'missing' in request}>
              <Icon name="pause" />
              {busy ? 'Setting the hold' : `Hold ${what}`}
            </button>
            {'missing' in request && <span className="note">{request.missing}</span>}
          </div>
        </form>
      )}
    </div>
  );
}

interface TicketHoldsProps {
  ticket: Ticket;
  holds: readonly Hold[];
  held: readonly HeldStart[];
  names: Names;
  now: number;
  refresh: () => void;
}

/** In the ticket panel: the holds that cover the open ticket, and its starts that wait. Nothing when it is not held. */
export function TicketHolds({ ticket, holds, held, names, now, refresh }: TicketHoldsProps) {
  const on = holdsOnTicket(holds, ticket.codebaseId, ticket.key);
  const waiting = waitingOnTicket(held, holds, ticket.codebaseId, ticket.key, names);
  if (on.length === 0 && waiting.length === 0) return null;
  return (
    <section className="box held-box" aria-label="Holds on this ticket">
      <div className="held-head">
        <span className="chip wait">Held</span>
        <span>{waiting.length > 0 ? `${waitLine(waiting.length)} on this ticket` : 'New starts on this ticket wait. None waits yet.'}</span>
      </div>
      {on.map((hold) => (
        <TicketHold key={hold.id} hold={hold} holds={holds} held={held} now={now} refresh={refresh} />
      ))}
      {waiting.length > 0 && (
        <ul className="held-starts" aria-label="Starts of this ticket that wait">
          {waiting.map((w) => (
            <li key={w.id}>
              <b>{w.stage}</b>
              <span>held since {sinceWords(w.since, now)}</span>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

const SCOPE_WORDS: Record<Hold['scope'], string> = { installation: 'On everything', project: 'On its project', item: 'On this ticket' };

function TicketHold({ hold, holds, held, now, refresh }: { hold: Hold; holds: readonly Hold[]; held: readonly HeldStart[]; now: number; refresh: () => void }) {
  const lift = useLift(hold, refresh);
  // What a lift of this hold would do, counted over everything it covers, not this ticket alone.
  const effect = liftEffect(hold, holds, held);
  return (
    <div className="held-one">
      <p className="said">{hold.reason || 'No reason given'}</p>
      <p className="why">
        {SCOPE_WORDS[hold.scope] ?? 'A hold'} · {setWords(hold, engineTime(hold.setAt), engineTime(hold.liftsAt), now)}
      </p>
      {hold.kind !== 'usage' && (
        <div className="row">
          <button ref={lift.opener} type="button" className="btn small secondary" aria-expanded={lift.asking} disabled={lift.busy} onClick={lift.toggle}>
            Lift this hold
          </button>
        </div>
      )}
      {lift.asking && <LiftQuestion state={lift} wouldRelease={effect.wouldRelease} behind={effect.behind} />}
      {lift.failed && (
        <p className="note bad" role="alert">
          {lift.failed}
        </p>
      )}
    </div>
  );
}

/** On a row of the flow: the ticket has a start that waits behind a hold. Plain text, since the row is a button. */
export function HeldLine({ waiting }: { waiting: readonly Waiting[] }) {
  const first = waiting[0];
  if (!first) return null;
  return (
    <span className="held-line" title="A start of this ticket waits behind a hold">
      Held · {first.stage} waits{waiting.length > 1 ? ` · ${waiting.length - 1} more` : ''}
    </span>
  );
}
