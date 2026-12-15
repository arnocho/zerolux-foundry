import { useEffect, useRef, useState, type ReactNode } from 'react';
import { api, ApiError } from '../api/client';
import { useEscape } from '../hooks/useEscape';
import type { AnswerResult, Ask, AttentionItem, HeldStart, Hold } from '../api/types';
import { COLUMN_LABEL, COLUMNS, progress, stuck, type Rest, type Ticket } from '../model/flow';
import { ago, safeUrl, tokens, took } from '../model/format';
import type { Glance } from '../model/glance';
import type { Names } from '../model/holds';
import { StateChip } from './Chip';
import { DeliveredSection } from './Delivered';
import { GlanceBlock } from './Glance';
import { TicketHolds } from './Holds';
import { Icon } from './Icon';

interface PanelProps {
  ticket: Ticket | null;
  /** Tickets that need a person, shown while no ticket is open. */
  needs: Ticket[];
  /** What the engine holds for a person that belongs to no ticket on screen. */
  loose: AttentionItem[];
  /** Why the engine could not use the last answer to a question, by the question's ref. */
  refusals: Readonly<Record<string, string>>;
  ready: boolean;
  offline: string | null;
  /** When the tickets were last read: a new value means a newer reading. */
  readAt: number | null;
  now: number;
  /** What the open ticket's agent is doing, when it runs and was read. */
  glance: Glance | undefined;
  /** The open ticket's repository on GitHub as `owner/name`, or null when it has none there. */
  repo: string | null;
  /** The holds in force and the starts that wait behind them, as last read. */
  holds: readonly Hold[];
  held: readonly HeldStart[];
  /** The names the holds are shown with: projects by id, stages by workflow. */
  names: Names;
  onSelect: (uid: string | null) => void;
  onFold: () => void;
  refresh: () => void;
}

export function TicketPanel({ ticket, needs, loose, refusals, ready, offline, readAt, now, glance, repo, holds, held, names, onSelect, onFold, refresh }: PanelProps) {
  let empty = 'Nothing waits on you. Pick a ticket on the flow to open it here.';
  if (!ready) empty = offline ? 'The engine does not answer, so there is nothing to show yet.' : 'Reading the factory.';
  else if (offline) empty = 'Nothing waited on you at the last reading.';

  return (
    <>
      <div className="side-head">
        <span className="what">{ticket ? `${ticket.project} · ${ticket.label}` : 'Needs you'}</span>
        {ticket && (
          <button type="button" className="btn ghost icon" onClick={() => onSelect(null)} title="Close the ticket (Esc)" aria-label="Close the ticket">
            <Icon name="close" />
          </button>
        )}
        <button type="button" className="btn ghost icon" onClick={onFold} title="Fold the panel" aria-label="Fold the panel">
          <Icon name="foldRight" />
        </button>
      </div>
      {ticket ? (
        <TicketView key={ticket.uid} ticket={ticket} refusals={refusals} readAt={readAt} now={now} glance={glance} repo={repo} holds={holds} held={held} names={names} refresh={refresh} />
      ) : (
        <div className="side-body">
          {needs.length + loose.length === 0 ? (
            <p className="note">{empty}</p>
          ) : (
            <div className="list">
              {needs.map((t) => (
                <button key={t.uid} type="button" className="pick" onClick={() => onSelect(t.uid)}>
                  <span className="top">
                    {t.label}
                    <StateChip ticket={t} />
                  </span>
                  <span className="txt">{t.title ?? 'No title yet'}</span>
                </button>
              ))}
              {loose.map((a) => (
                <div key={a.ref} className="pick">
                  <span className="top">
                    {a.item?.key ?? a.project?.name ?? 'No ticket'}
                    <span className="chip wait">{a.kind === 'attention' ? 'waiting on you' : 'needs a look'}</span>
                  </span>
                  <span className="txt">{a.kind === 'attention' ? a.message : SAYS[a.kind]}</span>
                  <span className="txt">Its ticket is not among those the console reads, so it cannot be opened here.</span>
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </>
  );
}

type Doing = 'answer' | 'resume' | 'stop' | 'close';
type Confirm = { kind: 'stop'; runId: string } | { kind: 'close' } | null;
type Said = { ok: string } | { fail: string };

/** What to tell the person once the engine took an answer, from what the engine says it did with it. */
function answered(r: AnswerResult): Said {
  if (r.unchanged) return { ok: 'This answer was already recorded. Nothing changed.' };
  if (r.nothingStarted) return { ok: 'Answer recorded. Nothing started from it.' };
  if (r.cancelled) return { ok: 'Answer recorded. The run was cancelled.' };
  if (r.continues) return { ok: 'Answer sent. The run carries on.' };
  return { ok: 'Answer recorded.' };
}

/** Tickets with a request in flight, and results not shown yet: both outlive a switch to another ticket. */
const inFlight = new Set<string>();
const unseen = new Map<string, Said>();

interface ViewProps {
  ticket: Ticket;
  refusals: Readonly<Record<string, string>>;
  readAt: number | null;
  now: number;
  glance: Glance | undefined;
  repo: string | null;
  holds: readonly Hold[];
  held: readonly HeldStart[];
  names: Names;
  refresh: () => void;
}

function TicketView({ ticket, refusals, readAt, now, glance, repo, holds, held, names, refresh }: ViewProps) {
  const uid = ticket.uid;
  const [doing, setDoing] = useState<Doing | null>(null);
  // What an action started here answered while another ticket was open is shown on coming back.
  const [failed, setFailed] = useState<string | null>(() => {
    const o = unseen.get(uid);
    return o && 'fail' in o ? o.fail : null;
  });
  const [said, setSaid] = useState<string | null>(() => {
    const o = unseen.get(uid);
    return o && 'ok' in o ? o.ok : null;
  });
  const [confirm, setConfirm] = useState<Confirm>(null);
  const [reason, setReason] = useState('');
  const [all, setAll] = useState(false);
  /**
   * Questions answered from here, with the reading they were answered on: hidden until a newer reading comes.
   * If that newer reading still lists one, the engine still holds it and it shows again.
   */
  const [sent, setSent] = useState<ReadonlyMap<string, number | null>>(new Map());
  const heading = useRef<HTMLHeadingElement>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    unseen.delete(uid);
    return () => {
      alive.current = false;
    };
  }, [uid]);
  const locked = doing !== null || inFlight.has(uid);
  // The reading on screen when an answer comes back, which may be newer than the one it was sent on.
  const latestRead = useRef(readAt);
  latestRead.current = readAt;

  const runId = ticket.runId;
  const questions = ticket.asks.filter((a): a is Ask => a.kind === 'attention' && !(sent.has(a.ref) && sent.get(a.ref) === readAt));
  const notices = ticket.asks.filter((a): a is Exclude<AttentionItem, Ask> => a.kind !== 'attention');
  const live = ticket.state === 'running' || ticket.state === 'waiting' || ticket.state === 'queued';
  const canStop = live && runId !== null;
  const canResume = ticket.state === 'failed' && runId !== null;
  // The engine refuses to close a ticket while a run, a queued start or an open question holds it.
  // A ticket that goes nowhere by itself can be closed: a failed or stopped one, one whose run was stopped, one that rests for good.
  const canClose = stuck(ticket) && !ticket.asks.some((a) => a.kind === 'attention');
  const stopping = confirm?.kind === 'stop' && canStop && confirm.runId === runId ? confirm : null;
  const closing = confirm?.kind === 'close' && canClose;

  // A confirmation that no longer fits the ticket is dropped, so it cannot come back later and take the focus.
  useEffect(() => {
    if (confirm && !stopping && !closing) setConfirm(null);
  }, [confirm, stopping, closing]);

  // A success line says what just happened: it goes away by itself, so it never describes an older state.
  useEffect(() => {
    if (!said) return;
    const timer = setTimeout(() => setSaid(null), 8000);
    return () => clearTimeout(timer);
  }, [said]);

  // Escape closes an open confirmation first, and only then the ticket.
  useEscape(stopping !== null || closing, () => setConfirm(null));

  async function act<R>(what: Doing, call: () => Promise<R>, say: (result: R) => Said, after?: () => void): Promise<void> {
    if (locked) return;
    inFlight.add(uid);
    setDoing(what);
    setFailed(null);
    setSaid(null);
    let told: Said;
    try {
      told = say(await call());
    } catch (e) {
      told = { fail: e instanceof ApiError ? e.message : 'That did not go through.' };
    }
    inFlight.delete(uid);
    if (!alive.current) {
      // Another ticket is open by now: the result waits here until this one is opened again.
      unseen.set(uid, told);
    } else if ('fail' in told) {
      setFailed(told.fail);
    } else {
      setSaid(told.ok);
      setConfirm(null);
      after?.();
      // The control that was pressed is gone: the ticket's title takes the focus.
      heading.current?.focus();
    }
    setDoing(null);
    refresh();
  }
  // The engine answers a run action with `success` and its own words; an answer with no body at all went through.
  const ran = (done: string, refusal: string) => (r: { success: boolean; message: string } | null): Said =>
    !r || r.success ? { ok: done } : { fail: r.message || refusal };

  const at = progress(ticket);
  const issueUrl = safeUrl(ticket.url, ticket.forgeHost);
  const changeUrl = safeUrl(ticket.changeUrl, ticket.forgeHost);

  const history = [
    ...ticket.runs.map((r) => ({ at: Date.parse(r.startedAt), run: r, answer: null })),
    ...ticket.answers.map((a) => ({ at: Date.parse(a.at), run: null, answer: a })),
  ].sort((a, b) => b.at - a.at);
  const shown = all ? history : history.slice(0, 8);

  return (
    <>
      <div className="side-body">
        <h2 ref={heading} tabIndex={-1} data-ticket-heading>
          {ticket.title ?? ticket.label}
        </h2>
        <div className="chips">
          <StateChip ticket={ticket} large />
          {ticket.stage && ticket.column && ticket.column !== 'merged' && <span className="chip lg outline">{ticket.stage.label}</span>}
          {ticket.endedReason && <span className="chip lg outline">{ticket.endedReason}</span>}
          {ticket.files !== null && <span className="chip lg outline">{ticket.files === 1 ? '1 file' : `${ticket.files} files`}</span>}
          {issueUrl && (
            <a className="chip lg outline" href={issueUrl} target="_blank" rel="noopener noreferrer">
              Issue <Icon name="out" />
            </a>
          )}
          {changeUrl && (
            <a className="chip lg outline" href={changeUrl} target="_blank" rel="noopener noreferrer">
              Pull request <Icon name="out" />
            </a>
          )}
        </div>

        {ticket.state === 'running' && <GlanceBlock ticket={ticket} glance={glance} />}

        <div className="path" role="list" aria-label="Where the ticket stands">
          {COLUMNS.map((c, i) => (
            <div key={c} role="listitem" className={i < at ? 'done' : i === at && ticket.column ? 'now' : undefined} aria-current={i === at && ticket.column ? 'step' : undefined}>
              {COLUMN_LABEL[c]}
            </div>
          ))}
        </div>

        {questions.map((ask) => (
          <AskBox
            key={ask.ref}
            ask={ask}
            now={now}
            refusal={refusals[ask.ref] ?? null}
            busy={locked}
            sending={doing === 'answer'}
            onSend={(body) => void act('answer', () => api.answer(body), answered, () => setSent((s) => new Map(s).set(ask.ref, latestRead.current)))}
          />
        ))}
        {notices.map((item) => (
          <Notice key={item.ref} item={item} now={now} />
        ))}
        {/* After what waits on a person: what holds this ticket's starts, and the starts that wait. */}
        <TicketHolds ticket={ticket} holds={holds} held={held} names={names} now={now} refresh={refresh} />

        {/* A ticket whose start is held says so in the box above: the hold, who set it, what waits. */}
        {ticket.rest && ticket.rest !== 'between' && ticket.rest !== 'held' && <p className="note">{RESTS[ticket.rest]}</p>}

        {said && (
          <p className="note" role="status">
            {said}
          </p>
        )}
        {failed && (
          <p className="note bad" role="alert">
            {failed}
          </p>
        )}

        {stopping && (
          <div className="box">
            <p>Stop the run in progress? The ticket stays where it is.</p>
            <div className="row">
              <button
                type="button"
                className="btn small danger"
                disabled={locked}
                onClick={() => void act('stop', () => api.cancel(stopping.runId), ran('Run stopped.', 'The engine did not stop the run.'))}
              >
                Stop the run
              </button>
              <button type="button" className="btn small secondary" autoFocus onClick={() => setConfirm(null)}>
                Keep it running
              </button>
            </div>
          </div>
        )}
        {closing && (
          <form
            className="box answer"
            onSubmit={(e) => {
              e.preventDefault();
              void act(
                'close',
                () => api.end({ project: ticket.projectKey, key: ticket.key, reason: reason.trim() || 'closed from the console' }),
                () => ({ ok: 'Ticket closed. Nothing more will happen on it.' }),
              );
            }}
          >
            <p>Close this ticket? Nothing more will happen on it.</p>
            <label className="sr" htmlFor="zf-reason">
              Why
            </label>
            <textarea id="zf-reason" rows={1} placeholder="Why (optional)" value={reason} autoFocus onChange={(e) => setReason(e.target.value)} />
            <div className="row">
              <button type="submit" className="btn small danger" disabled={locked}>
                Close the ticket
              </button>
              <button type="button" className="btn small secondary" onClick={() => setConfirm(null)}>
                Keep it open
              </button>
            </div>
          </form>
        )}

        {/* After what waits on a person, before the history: what the checks saw of the change. */}
        <DeliveredSection ticket={ticket} repo={repo} />

        <div>
          {shown.map((h, i) =>
            h.run ? (
              <Entry key={`r${h.run.id}`} who={h.run.name} alt>
                <div className="bubble-head">
                  <b>{h.run.name}</b>
                  {h.run.outcome && <span>{h.run.outcome.replaceAll('_', ' ')}</span>}
                  {h.run.status !== 'completed' && <span className={h.run.status === 'failed' ? 'chip bad' : h.run.status === 'running' ? 'chip run' : 'chip'}>{h.run.status}</span>}
                  <span>
                    {took(h.run.startedAt, h.run.completedAt, now)} · {ago(h.run.startedAt, now)}
                  </span>
                </div>
              </Entry>
            ) : (
              <Entry key={`a${i}`} who="you">
                <div className="bubble-head">
                  <b>You</b>
                  <span>{h.answer.chose ? `chose ${h.answer.chose.replaceAll('-', ' ')}` : 'answered'}</span>
                  <span>{ago(h.answer.at, now)}</span>
                </div>
                {h.answer.question && <div className="asked">{h.answer.question}</div>}
                {h.answer.text && <p>{h.answer.text}</p>}
              </Entry>
            ),
          )}
          {history.length > shown.length && (
            <button type="button" className="btn small ghost" onClick={() => setAll(true)}>
              Show the {history.length - shown.length} earlier steps
            </button>
          )}
          {history.length === 0 && <p className="note">Nothing has run on this ticket yet.</p>}
        </div>
      </div>

      <div className="side-foot">
        {canResume && runId && (
          <button
            type="button"
            className="btn small"
            disabled={locked}
            onClick={() => void act('resume', () => api.resume(runId), ran('Run started again.', 'The engine did not start the run again.'))}
          >
            <Icon name="play" />
            Run again
          </button>
        )}
        {canStop && runId && (
          <button type="button" className="btn small secondary" disabled={locked} aria-expanded={stopping !== null} onClick={() => setConfirm(stopping ? null : { kind: 'stop', runId })}>
            <Icon name="stop" />
            Stop
          </button>
        )}
        {canClose && (
          <button type="button" className="btn small secondary" disabled={locked} aria-expanded={closing} onClick={() => setConfirm(closing ? null : { kind: 'close' })}>
            Close ticket
          </button>
        )}
        <span className="meta">{ticket.tokens > 0 ? tokens(ticket.tokens) : ''}</span>
      </div>
    </>
  );
}

function Entry({ who, alt, children }: { who: string; alt?: boolean; children: ReactNode }) {
  return (
    <div className="msg">
      <span className={alt ? 'av alt' : 'av'} aria-hidden="true">
        {who.slice(0, 1)}
      </span>
      <div className="bubble">{children}</div>
    </div>
  );
}

/** Why nothing happens on a ticket that rests on the flow, in words. */
const RESTS: Record<Exclude<Rest, 'between' | 'held'>, string> = {
  stopped: 'Its last run was stopped and nothing is queued. Nothing more happens on it by itself.',
  idle: 'Nothing runs on this ticket and nothing is queued. Nothing more happens on it by itself.',
  parts: 'Its work goes on in the tickets it was split into.',
};

const SAYS: Record<Exclude<AttentionItem['kind'], 'attention'>, string> = {
  awaiting_response: 'The agent waits for a reply.',
  usage_limit: "The AI provider's usage limit is reached.",
  unreadable: 'The engine cannot read where this run stands.',
  owner_lost: 'The process that ran this ticket went away without a word.',
  overdue_wait: 'This ticket waits for something that is late.',
  stopped: 'This ticket stopped and needs a look.',
  refused_start: 'A run was refused when it started.',
  preparation_lost: 'The preparation of a run was lost.',
  unreadable_start: 'The engine cannot read a request to start a run.',
  no_waker: 'Nothing is set to wake this ticket up again.',
};

/** The detail the engine gives with a call for a look, in words. */
function detailOf(item: Exclude<AttentionItem, Ask>, now: number): string | null {
  switch (item.kind) {
    case 'awaiting_response':
      return item.message;
    case 'usage_limit': {
      const at = Date.parse(item.resetAt);
      if (!Number.isFinite(at)) return null;
      return `The limit lifts ${new Date(at).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' })}.`;
    }
    case 'unreadable':
      return [item.reason, item.detail].filter(Boolean).join(' · ') || null;
    case 'owner_lost':
      return `The engine last saw the run as ${item.observedStatus}.`;
    case 'overdue_wait':
      return `It was due ${ago(item.deadline, now)}.`;
    case 'stopped':
      return item.summary;
    default:
      return null;
  }
}

/** What the engine says about a ticket that needs a look but holds no question the console can answer. */
function Notice({ item, now }: { item: Exclude<AttentionItem, Ask>; now: number }) {
  const more = detailOf(item, now);
  return (
    <div className="ask">
      <div className="ask-head">
        <b>Needs a look</b>
        <span>{ago(item.pausedAt, now)}</span>
      </div>
      <p className="said">{SAYS[item.kind] ?? 'The engine holds this ticket for a person.'}</p>
      {more && <p className="why">{more}</p>}
    </div>
  );
}

interface AskBoxProps {
  ask: Ask;
  /** Why the engine could not use the last answer given to this question, when it said so. */
  refusal: string | null;
  now: number;
  /** Something is being sent for this ticket: nothing else may go until it is back. */
  busy: boolean;
  sending: boolean;
  onSend: (body: { ref: string; choose?: string[]; text?: string }) => void;
}

/** A question from an agent: choose among its answers, add words, then send. Nothing leaves before Send. */
function AskBox({ ask, refusal, now, busy, sending, onSend }: AskBoxProps) {
  const [chosen, setChosen] = useState<string[]>([]);
  const [text, setText] = useState('');
  const options = ask.options ?? [];
  const many = ask.form === 'multi_select';
  const wordsAlone = ask.form === 'message' || ask.other === true || options.length === 0;
  const words = text.trim();
  const ready = chosen.length > 0
    ? !chosen.includes('other') || words.length > 0
    : wordsAlone && words.length > 0;
  const recommended = ask.recommendation?.option;

  const pick = (id: string) =>
    setChosen((c) => (many ? (c.includes(id) ? c.filter((x) => x !== id) : [...c, id]) : c.includes(id) ? [] : [id]));

  return (
    <form
      className="ask"
      onSubmit={(e) => {
        e.preventDefault();
        if (!ready || busy) return;
        const choices = chosen.length === 0 && ask.other && ask.form !== 'message' ? ['other'] : chosen;
        onSend({ ref: ask.ref, ...(choices.length > 0 ? { choose: choices } : {}), ...(words ? { text: words } : {}) });
      }}
    >
      <div className="ask-head">
        <b>{ask.run?.node ?? 'The agent'}</b>
        <span>asks you · {ago(ask.pausedAt, now)}</span>
      </div>
      <p className="said">{ask.message}</p>
      {ask.recommendation?.why && <p className="why">Its advice: {ask.recommendation.why}</p>}
      {refusal && (
        <p className="note bad" role="alert">
          The engine could not use the last answer: {refusal}
        </p>
      )}
      {options.length > 0 && (
        <div className="opts" role="group" aria-label={many ? 'Choose one or more answers' : 'Choose an answer'}>
          {options.map((o) => (
            <button key={o.id} type="button" className="opt" aria-pressed={chosen.includes(o.id)} disabled={busy} onClick={() => pick(o.id)}>
              <span className="name">
                {o.label ?? o.id}
                {/* The agent writes the label; the id is what the engine acts on. Both are shown when they differ. */}
                {o.label && o.label !== o.id && <span className="oid">{o.id}</span>}
                {o.id === recommended && <span className="chip">advised</span>}
              </span>
              {o.does && <span className="does">{o.does}</span>}
              {o.cost && <span className="does">{o.cost}</span>}
            </button>
          ))}
        </div>
      )}
      <div className="answer">
        <label className="sr" htmlFor={`zf-answer-${ask.ref}`}>
          Your words
        </label>
        <textarea
          id={`zf-answer-${ask.ref}`}
          rows={2}
          placeholder={options.length > 0 ? (wordsAlone ? 'Or answer in your own words' : 'Add a note (optional)') : 'Answer the agent'}
          value={text}
          disabled={busy}
          onChange={(e) => setText(e.target.value)}
        />
        <div className="row">
          <button type="submit" className="btn small" disabled={!ready || busy}>
            <Icon name="send" />
            {sending ? 'Sending' : 'Send answer'}
          </button>
        </div>
      </div>
    </form>
  );
}
