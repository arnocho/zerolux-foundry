import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import type { ReplayOn } from '../hooks/useReplay';
import {
  asksYou,
  backKey,
  crossed,
  sameStage,
  COLUMN_LABEL,
  COLUMNS,
  flowStats,
  KINDS,
  MOVED_WORD,
  ticketsOf,
  type ColumnId,
  type Kind,
  type Move,
  type Pack,
  type Stage,
  type Ticket,
} from '../model/flow';
import { ago, tokens as tokenCount } from '../model/format';
import { StateChip } from './Chip';
import { ReplayBar, ReplayClockLabel } from './ReplayBar';

const WEEK_MS = 7 * 24 * 3600 * 1000;
const SHOWN = 4;
/** How long a ticket rides its arrow live: the `ride` animation of app.css lasts this long. */
const LIVE_RIDE_MS = 1500;
/**
 * How long a ticket rides its arrow during a replay: the one figure to tune by eye. It is set on the flow as `--ride`,
 * which replay.css reads for the ride and the landing of the row, and the timers below follow it.
 */
export const REPLAY_RIDE_MS = 1500;
/** How long a token stays once it set off, and how long its row stays marked once it is on its new card. */
const tokenMs = (ride: number): number => ride + 200;
const markMs = (ride: number): number => ride + 1700;
/** Tokens that ride the same arrow at the same reading set off one after the other. */
const STAGGER_MS = 220;
const CARDS_KEY = 'foundry.cards';

/** How a row shows that its ticket just got there: after a ride along an arrow, or from outside the flow. */
type Mark = 'arriving' | 'entering';

/** Whether each card is open, for the cards whose head was clicked. The others follow their kind: open when they have steps. */
type Cards = Partial<Record<ColumnId, boolean>>;

function readCards(): Cards {
  const cards: Cards = {};
  try {
    const raw: unknown = JSON.parse(localStorage.getItem(CARDS_KEY) ?? '{}');
    if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
      for (const column of COLUMNS) {
        const open = (raw as Record<string, unknown>)[column];
        if (typeof open === 'boolean') cards[column] = open;
      }
    }
  } catch {
    // Nothing kept, or nothing readable: every card follows its kind.
  }
  return cards;
}

const still = (): boolean => typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches;

interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface Token {
  id: number;
  uid: string;
  label: string;
  from: ColumnId;
  to: ColumnId;
  /** How long it waits before it sets off, in milliseconds. */
  delay: number;
}

/** A row's mark, with the reading it came from: a later reading's mark is not taken off by an earlier one's timer. */
interface Marked {
  mark: Mark;
  batch: number;
}

interface FlowProps {
  ready: boolean;
  offline: string | null;
  /** Things the last reading could not show in full. */
  notes: string[];
  readAt: number | null;
  now: number;
  /** Tickets of the chosen project: what the heading and the counters speak of. */
  scope: Ticket[];
  /** The same after the search: what the cards list. */
  tickets: Ticket[];
  /** How many tickets hold a question for a person, and how many others need a look. */
  waiting: number;
  look: number;
  pack: Pack;
  moves: Move[];
  /** Tickets that came on the flow at the last reading. */
  arrivals: string[];
  selected: string | null;
  onSelect: (uid: string) => void;
  showProject: boolean;
  /** True when the project on screen is one the engine has but watches no label on: nothing will come on the flow. */
  unwatched: boolean;
  searching: boolean;
  /** The film on screen, when the flow plays one: `scope`, `tickets`, `moves`, `arrivals` and `now` then come from its frame. */
  replay?: ReplayOn;
  /** What sits on the right of the head in both modes: the Gallery and Replay buttons. */
  action?: ReactNode;
  /** More about a ticket, shown in its row under its title: plain text, since the row is a button. */
  rowExtra?: (ticket: Ticket) => ReactNode;
}

export function Flow(props: FlowProps) {
  const { scope, tickets, pack, moves, arrivals, selected, onSelect, now, replay, rowExtra } = props;
  const rideMs = replay ? REPLAY_RIDE_MS : LIVE_RIDE_MS;
  // Live, or which stretch of which film: a change drops what was in flight, and the next picture just shows.
  const era = replay ? `film ${replay.cut}` : 'live';
  const [cards, setCards] = useState(readCards);
  const sheet = useRef<HTMLDivElement>(null);
  const nodes = useRef<(HTMLElement | null)[]>([]);
  const [boxes, setBoxes] = useState<Box[]>([]);
  const [tokens, setTokens] = useState<Token[]>([]);
  const [marks, setMarks] = useState<ReadonlyMap<string, Marked>>(new Map());
  const nextToken = useRef(1);
  const timers = useRef(new Set<ReturnType<typeof setTimeout>>());
  // The row that holds the keyboard focus while the cards are drawn again: a card gives it the focus back when
  // moving the row took it away.
  const focused = useRef<string | null>(null);
  focused.current = null;

  const setOpen = (column: ColumnId, open: boolean) =>
    setCards((was) => {
      const next = { ...was, [column]: open };
      try {
        localStorage.setItem(CARDS_KEY, JSON.stringify(next));
      } catch {
        // A browser that keeps nothing still opens and closes the cards.
      }
      return next;
    });

  // Where the five cards sit, so the arrows can be drawn between them.
  useLayoutEffect(() => {
    const el = sheet.current;
    if (!el) return;
    const measure = () => {
      const origin = el.getBoundingClientRect();
      const next = nodes.current.slice(0, COLUMNS.length).map((n) => {
        const r = n?.getBoundingClientRect();
        return r
          ? { x: Math.round(r.left - origin.left), y: Math.round(r.top - origin.top), w: Math.round(r.width), h: Math.round(r.height) }
          : { x: 0, y: 0, w: 0, h: 0 };
      });
      setBoxes((prev) => (JSON.stringify(prev) === JSON.stringify(next) ? prev : next));
    };
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    for (const n of nodes.current) if (n) observer.observe(n);
    measure();
    return () => observer.disconnect();
  }, []);

  // A ticket on screen that changed card since the last reading rides the arrow to its new card, where its row
  // shows up as the token lands. A ticket that came on the flow gets its row marked, with no ride.
  // Each batch has its own timers: the next reading must not cancel the departure of this one's tokens.
  const visible = useRef(new Set<string>());
  visible.current = new Set(tickets.map((t) => t.uid));
  const later = (ms: number, run: () => void) => {
    const timer = setTimeout(() => {
      timers.current.delete(timer);
      run();
    }, ms);
    timers.current.add(timer);
  };
  // Before the screen is painted: a row must not flash on its new card before its token sets off.
  const lastEra = useRef(era);
  useLayoutEffect(() => {
    // Going in or out of a film, or jumping in one, is no move: the moves in hand belong to the picture before.
    if (lastEra.current !== era) {
      lastEra.current = era;
      setTokens([]);
      setMarks(new Map());
      return;
    }
    const moved = moves.filter((m) => visible.current.has(m.uid));
    const came = arrivals.filter((uid) => visible.current.has(uid));
    if (moved.length === 0 && came.length === 0) return;
    // Six tokens at most ride at once, and none without motion: the other rows are simply there, marked like a
    // ticket that came in.
    const sameArrow = new Map<string, number>();
    const ride: Token[] = (still() ? [] : moved.slice(0, 6)).map((m) => {
      const arrow = `${m.from}>${m.to}`;
      const ahead = sameArrow.get(arrow) ?? 0;
      sameArrow.set(arrow, ahead + 1);
      return { id: nextToken.current++, uid: m.uid, label: m.label, from: m.from, to: m.to, delay: ahead * STAGGER_MS };
    });
    const batch = nextToken.current++;
    const marked = new Map<string, Mark>([...came, ...moved.map((m) => m.uid)].map((uid) => [uid, 'entering']));
    for (const t of ride) marked.set(t.uid, 'arriving');
    setMarks((m) => {
      const next = new Map(m);
      for (const [uid, mark] of marked) next.set(uid, { mark, batch });
      return next;
    });
    const longest = Math.max(0, ...ride.map((t) => t.delay));
    later(markMs(rideMs) + longest, () =>
      setMarks((m) => {
        const next = new Map(m);
        for (const uid of marked.keys()) if (next.get(uid)?.batch === batch) next.delete(uid);
        return next;
      }),
    );
    if (ride.length === 0) return;
    setTokens((t) => [...t, ...ride]);
    const ids = new Set(ride.map((t) => t.id));
    later(tokenMs(rideMs) + longest, () => setTokens((t) => t.filter((x) => !ids.has(x.id))));
    // One batch per reading: `moves` and `arrivals` change together, so `moves` alone says when to run.
  }, [moves, era]);
  useEffect(() => {
    const all = timers.current;
    return () => {
      for (const timer of all) clearTimeout(timer);
    };
  }, []);

  // During a replay the arrows count from the start of the period, so the figures climb as the film plays.
  const since = replay ? replay.film.from : now - WEEK_MS;
  const stats = useMemo(() => flowStats(scope, since), [scope, since]);
  const byColumn = useMemo(() => COLUMNS.map((c) => ticketsOf(tickets, c)), [tickets]);
  const inFlow = scope.filter((t) => t.column && t.column !== 'merged');
  // A ticket between two runs still counts as running: the figure does not dip for those seconds.
  const count = (state: Ticket['state']) => inFlow.filter((t) => (t.state === state || (state === 'running' && t.rest === 'between')) && !asksYou(t)).length;
  // Tickets whose next start waits behind a hold: counted only when there are some, so the line stays as it was.
  const held = inFlow.filter((t) => t.rest === 'held').length;
  const matching = tickets.filter((t) => t.column !== null).length;

  const measured = boxes.length === COLUMNS.length && boxes.every((b) => b.w > 0);
  const backs = pack.backs.filter((e) => (stats.back[backKey(e.from, e.to)] ?? 0) > 0);
  // Each loop dips just under the cards it passes, and under the loop drawn before it.
  const depths: number[] = [];
  if (measured) {
    for (const e of backs) {
      const under = Math.max(...boxes.slice(KINDS.indexOf(e.to), KINDS.indexOf(e.from) + 1).map((b) => b.y + b.h));
      depths.push(Math.max(under + 40, (depths.at(-1) ?? 0) + 40));
    }
  }
  const depth = (k: number): number => depths[k] ?? 0;
  // The arrows a token rides right now: every arrow between its two cards, or the loop that sends it back.
  const liveEdges = new Set(tokens.flatMap((t) => [`${t.from}>${t.to}`, ...crossed(t.from, t.to).map(([a, b]) => `${a}>${b}`)]));
  const loop = (k: number): string => {
    const e = backs[k] as (typeof backs)[number];
    const from = boxes[KINDS.indexOf(e.from)] as Box;
    const to = boxes[KINDS.indexOf(e.to)] as Box;
    const x1 = from.x + from.w / 2 - 16;
    const x2 = to.x + to.w / 2 + 16;
    const y1 = from.y + from.h + 2;
    const y2 = to.y + to.h + 5;
    const dep = bend(y1, y2, depth(k));
    return `M${x1},${y1} C${x1},${dep} ${x2},${dep} ${x2},${y2}`;
  };
  /** The line a token follows: the loop that sends it back when the flow draws one, else straight between its cards. */
  const route = (t: Token): { d: string; loop: boolean } | null => {
    const a = boxes[COLUMNS.indexOf(t.from)];
    const b = boxes[COLUMNS.indexOf(t.to)];
    if (!a || !b) return null;
    const k = backs.findIndex((e) => e.from === t.from && e.to === t.to);
    if (k !== -1) return { d: loop(k), loop: true };
    const y = a.y + 20;
    return { d: COLUMNS.indexOf(t.to) > COLUMNS.indexOf(t.from) ? `M${a.x + a.w},${y} L${b.x},${y}` : `M${a.x},${y} L${b.x + b.w},${y}`, loop: false };
  };

  const { waiting, look } = props;
  let title = 'Nothing waits on you';
  if (replay) title = replay.title;
  else if (!props.ready) title = props.offline ? 'The engine does not answer' : 'Reading the factory';
  else if (waiting > 0) title = `${waiting} ${waiting === 1 ? 'question is' : 'questions are'} waiting on you`;
  else if (look > 0) title = `${look} ${look === 1 ? 'ticket needs' : 'tickets need'} a look`;
  else if (props.unwatched) title = 'The factory does not watch this project yet';
  const lastReading = props.readAt ? ago(new Date(props.readAt).toISOString(), now) : null;
  let label = 'Factory · live';
  if (props.offline) label = lastReading ? `Factory · last reading ${lastReading}` : 'Factory · no answer';

  return (
    <div className={replay ? 'canvas replaying' : 'canvas'} style={replay ? ({ '--ride': `${REPLAY_RIDE_MS}ms` } as React.CSSProperties) : undefined}>
      {/* The banner speaks of the live reading on screen: during a replay the screen shows the film, not that reading. */}
      {!replay && (props.offline || props.notes.length > 0) && (
        <div className="banner" role="status">
          {props.offline && <span>{props.offline}{lastReading ? ` What is on screen is the reading of ${lastReading}.` : ''}</span>}
          {props.notes.map((n) => (
            <span key={n}>{n}</span>
          ))}
        </div>
      )}
      <div className="sheet" ref={sheet} style={depths.length > 0 ? ({ '--need': `${Math.max(...depths) + 96}px` } as React.CSSProperties) : undefined}>
        <div className="head">
          {props.action && <div className="head-action">{props.action}</div>}
          {replay ? <ReplayClockLabel replay={replay} /> : <p className={props.offline ? 'label off' : 'label'}>{label}</p>}
          <h1>{title}</h1>
          {!replay && props.ready && props.unwatched && (
            <p className="hint">The engine has the repository but watches no label on it, so its issues are not picked up. That part is set up outside the console.</p>
          )}
          {replay ? (
            <div className="line">
              <span>
                <i className="dot" style={{ background: 'var(--running-solid)' }} />
                Running <b>{count('running')}</b>
              </span>
              <span>
                <i className="dot" style={{ background: 'var(--success-solid)' }} />
                Merged <b>{replay.frame.merged}</b>
              </span>
              <span>
                <i className="dot" style={{ background: 'var(--mauve-9)' }} />
                Sent back <b>{replay.frame.sentBack}</b>
              </span>
              <span title={replay.frame.tokensPartial ? 'Some runs came without their figures: the real count is higher.' : undefined}>
                Tokens <b>{tokenCount(replay.frame.tokens).replace(/ tokens$/, '')}</b>
                {replay.frame.tokensPartial && <span className="partial">at least</span>}
              </span>
              {props.searching && <span>{matching === 1 ? '1 ticket matches' : `${matching} tickets match`}</span>}
            </div>
          ) : (
          <div className="line">
            <span>
              <i className="dot" style={{ background: 'var(--running-solid)' }} />
              Running <b>{count('running')}</b>
            </span>
            <span>
              <i className="dot" style={{ background: 'var(--mauve-9)' }} />
              Queued <b>{count('queued')}</b>
            </span>
            <span>
              <i className="dot" style={{ background: 'var(--warn-solid)' }} />
              Waiting <b>{count('waiting')}</b>
            </span>
            {held > 0 && (
              <span title="Tickets whose next start waits behind a hold">
                <i className="dot" style={{ background: 'var(--amber-8)' }} />
                Held <b>{held}</b>
              </span>
            )}
            <span>
              <i className="dot" style={{ background: 'var(--success-solid)' }} />
              Merged, 7 days <b>{stats.moved.merged}</b>
            </span>
            {props.searching && <span>{matching === 1 ? '1 ticket matches' : `${matching} tickets match`}</span>}
          </div>
          )}
        </div>

        <div className="nodes">
          {COLUMNS.map((column, i) => {
            const stages = column === 'merged' ? [] : stagesOf(pack, column);
            const open = cards[column] ?? stages.length > 0;
            return (
            <StageCard
              key={column}
              index={i}
              column={column}
              tickets={byColumn[i] ?? []}
              stages={stages}
              ready={props.ready}
              open={open}
              onToggle={() => setOpen(column, !open)}
              marks={marks}
              focused={focused}
              selected={selected}
              onSelect={onSelect}
              showProject={props.showProject}
              rowExtra={rowExtra}
              era={era}
              setRef={(el) => {
                nodes.current[i] = el;
              }}
            />
            );
          })}
        </div>

        {measured && (
          <>
            <svg className="edges" aria-hidden="true">
              <defs>
                {(['', 'live', 'back'] as const).map((kind) => (
                  <marker key={kind} id={`zf-arrow${kind && `-${kind}`}`} viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
                    <path d="M0.5,0.8 L7.2,4 L0.5,7.2 z" className={`mk ${kind}`} />
                  </marker>
                ))}
              </defs>
              {boxes.slice(0, -1).map((b, i) => {
                const next = boxes[i + 1] as Box;
                const live = liveEdges.has(`${COLUMNS[i]}>${COLUMNS[i + 1]}`);
                const y = b.y + 20;
                return (
                  <path
                    key={i}
                    className={live ? 'edge live' : 'edge'}
                    d={`M${b.x + b.w + 2},${y} L${next.x - 3},${y}`}
                    markerEnd={`url(#zf-arrow${live ? '-live' : ''})`}
                  />
                );
              })}
              {backs.map((e, k) => {
                const live = liveEdges.has(`${e.from}>${e.to}`);
                return <path key={backKey(e.from, e.to)} className={live ? 'edge back live' : 'edge back'} d={loop(k)} markerEnd={`url(#zf-arrow-${live ? 'live' : 'back'})`} />;
              })}
            </svg>
            {boxes.slice(0, -1).map((b, i) => {
              const next = boxes[i + 1] as Box;
              const to = COLUMNS[i + 1] as Exclude<ColumnId, 'intake'>;
              const n = stats.moved[to];
              return (
                <span key={to} className={n === 0 ? 'elabel zero' : 'elabel'} style={{ left: (b.x + b.w + next.x) / 2, top: b.y - 20 }}>
                  {n} {MOVED_WORD[to]}
                </span>
              );
            })}
            {backs.map((e, k) => {
              const from = boxes[KINDS.indexOf(e.from)] as Box;
              const to = boxes[KINDS.indexOf(e.to)] as Box;
              const x1 = from.x + from.w / 2 - 16;
              const x2 = to.x + to.w / 2 + 16;
              return (
                <span key={backKey(e.from, e.to)} className="elabel" style={{ left: (x1 + x2) / 2, top: depth(k) }}>
                  sent back · {stats.back[backKey(e.from, e.to)]}
                </span>
              );
            })}
            {tokens.map((t) => {
              const line = route(t);
              if (!line) return null;
              // A token on a loop runs in the open, over the loop's label; one between two cards slips under them.
              return (
                <span key={t.id} className={line.loop ? 'token moving over' : 'token moving'} style={{ offsetPath: `path("${line.d}")`, animationDelay: `${t.delay}ms` }}>
                  {t.label}
                </span>
              );
            })}
          </>
        )}
      </div>
      {replay ? (
        <ReplayBar replay={replay} />
      ) : (
      <div className="legend">
        <span>
          <i className="l" />
          moves on
        </span>
        <span>
          <i className="l b" />
          goes back
        </span>
        <span>
          <span className="token">#1</span>
          moving right now
        </span>
        <span>
          <i className="st" />
          step in progress
        </span>
        <span>counts over the last 7 days</span>
      </div>
      )}
    </div>
  );
}

/** The control depth that makes a loop's lowest point sit at `lowest`, whatever the two ends. */
function bend(y1: number, y2: number, lowest: number): number {
  return (lowest - 0.125 * y1 - 0.125 * y2) / 0.75;
}

function stagesOf(pack: Pack, column: Kind): Stage[] {
  return [...pack.stages.values()].filter((s) => s.column === column).sort((a, b) => a.order - b.order);
}

interface StageCardProps {
  index: number;
  column: ColumnId;
  tickets: Ticket[];
  stages: Stage[];
  ready: boolean;
  open: boolean;
  onToggle: () => void;
  marks: ReadonlyMap<string, Marked>;
  /** The row that held the keyboard focus when the cards were last drawn, shared by the five cards. */
  focused: { current: string | null };
  selected: string | null;
  onSelect: (uid: string) => void;
  showProject: boolean;
  rowExtra: ((ticket: Ticket) => ReactNode) | undefined;
  /** Changes when the picture jumps (into a film, out of it, or within it): rows then take their place without sliding. */
  era: string;
  setRef: (el: HTMLElement | null) => void;
}

function StageCard({ index, column, tickets, stages, ready, open, onToggle, marks, focused, selected, onSelect, showProject, rowExtra, era, setRef }: StageCardProps) {
  const rows = useRef(new Map<string, HTMLElement>());
  // Before the rows are moved: which one holds the focus, if it is one of this card's.
  for (const [uid, el] of rows.current) if (el === document.activeElement) focused.current = uid;
  const row = (t: Ticket) => (
    <TicketRow
      key={t.uid}
      ticket={t}
      mark={marks.get(t.uid)?.mark}
      selected={t.uid === selected}
      onSelect={onSelect}
      showProject={showProject}
      extra={rowExtra?.(t)}
      setRef={(el) => {
        if (el) rows.current.set(t.uid, el);
        else rows.current.delete(t.uid);
      }}
    />
  );
  // The selected ticket stays in sight even when the card shows its first few only.
  const first = tickets.slice(0, SHOWN);
  const picked = tickets.find((t) => t.uid === selected);
  const shown = picked && !first.includes(picked) ? [...first.slice(0, SHOWN - 1), picked] : first;
  const hidden = tickets.length - shown.length;
  const unplaced = tickets.filter((t) => !stages.some((s) => sameStage(s, t.stage)));

  // A ticket that goes on to another step of the same card slides from where its row was to where it is now.
  const seen = useRef(new Map<string, { top: number; stage: string | null }>());
  const seenEra = useRef(era);
  useLayoutEffect(() => {
    if (seenEra.current !== era) {
      seenEra.current = era;
      seen.current.clear();
    }
    const next = new Map<string, { top: number; stage: string | null }>();
    for (const t of tickets) {
      const el = rows.current.get(t.uid);
      if (!el) continue;
      const now = { top: el.offsetTop, stage: t.stage?.name ?? null };
      next.set(t.uid, now);
      const was = seen.current.get(t.uid);
      if (was && was.stage !== now.stage && Math.abs(was.top - now.top) > 1 && !still() && typeof el.animate === 'function') {
        el.animate([{ transform: `translateY(${was.top - now.top}px)` }, { transform: 'translateY(0)' }], { duration: 560, easing: 'cubic-bezier(0.2, 0.7, 0.2, 1)' });
      }
    }
    seen.current = next;
    // A row that was moved to another step, or came from another card, lost the focus on the way: it gets it back.
    const el = focused.current ? rows.current.get(focused.current) : undefined;
    if (el && document.activeElement !== el && (document.activeElement === null || document.activeElement === document.body)) el.focus({ preventScroll: true });
  });

  return (
    <section className={open ? 'node open' : 'node'} ref={setRef} aria-label={`${COLUMN_LABEL[column]}, ${tickets.length === 1 ? '1 ticket' : `${tickets.length} tickets`}`}>
      <button type="button" className="node-head" aria-expanded={open} onClick={onToggle}>
        <span className="n">{String(index + 1).padStart(2, '0')}</span>
        <span className="t">{COLUMN_LABEL[column]}</span>
        <span className="count">{tickets.length}</span>
        <i className="chev" aria-hidden="true" />
      </button>
      <div className="node-body">
        {open && stages.length > 0 ? (
          // One flat list, steps and rows side by side: a row that changes step is moved, not made again.
          [
            ...unplaced.map(row),
            ...stages.flatMap((s) => {
              const here = tickets.filter((t) => sameStage(s, t.stage));
              return [
                <div key={`step ${s.name}`} className={here.length > 0 ? 'b-step on' : 'b-step'} title={s.hint ?? undefined}>
                  <i />
                  <span>{s.label}</span>
                </div>,
                ...here.map(row),
              ];
            }),
          ]
        ) : (
          <>
            {(open ? tickets : shown).map(row)}
            {tickets.length === 0 && ready && <div className="more">No ticket</div>}
            {!open && hidden > 0 && (
              <button type="button" className="more" onClick={onToggle}>
                +{hidden} more
              </button>
            )}
          </>
        )}
      </div>
    </section>
  );
}

interface TicketRowProps {
  ticket: Ticket;
  mark: Mark | undefined;
  selected: boolean;
  onSelect: (uid: string) => void;
  showProject: boolean;
  /** What `rowExtra` gave for this ticket, if anything. */
  extra: ReactNode;
  setRef: (el: HTMLElement | null) => void;
}

function TicketRow({ ticket, mark, selected, onSelect, showProject, extra, setRef }: TicketRowProps) {
  const className = ['t-row', selected && 'sel', mark].filter(Boolean).join(' ');
  return (
    <button type="button" ref={setRef} className={className} aria-current={selected ? 'true' : undefined} onClick={() => onSelect(ticket.uid)}>
      <span className="id">{ticket.label}</span>
      <StateChip ticket={ticket} />
      <span className={ticket.title ? 'ti' : 'ti none'}>{ticket.title ?? 'No title yet'}</span>
      {extra !== undefined && extra !== null && extra !== false && <span className="ex">{extra}</span>}
      {showProject && <span className="pj">{ticket.project}</span>}
    </button>
  );
}
