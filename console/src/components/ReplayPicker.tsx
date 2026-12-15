import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { activity, dayEdges, hourEdges, makeFilm, periodLabel, span, type FilmSource, type Period } from '../model/film';
import { useEscape } from '../hooks/useEscape';
import { Icon } from './Icon';

export interface ReplayPickerProps {
  /** What a film is made from: the readings in hand, narrowed to the project on screen. */
  sources: readonly FilmSource[];
  /** The time of the last reading, in milliseconds: where "today" ends. */
  now: number;
  /** False before the first reading: the button is there and opens nothing yet. */
  ready: boolean;
  /** Called with the chosen period when Play is pressed; the picker closes itself. */
  onPlay: (period: Period) => void;
}

type Preset = 'today' | 'week' | 'all' | 'custom';

/** A period chosen on the strips: whole days from one day to another, or a run of hours inside one day. Both hold slice starts. */
interface Custom {
  dayFrom: number;
  dayTo: number;
  hours: { from: number; to: number } | null;
}

/** The strip shows a month at most: beyond that the bars get too thin to click. */
const MAX_DAYS = 30;
const HOUR_MS = 3_600_000;
const PRESETS: { id: Preset; name: string }[] = [
  { id: 'today', name: 'Today' },
  { id: 'week', name: '7 days' },
  { id: 'all', name: 'All' },
  { id: 'custom', name: 'Custom' },
];

/** The local midnight that starts the day of `at`. */
function startOfDay(at: number): number {
  const d = new Date(at);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

/** The local midnight `n` days after the one that starts `dayStart`: calendar days, so a change of clock is not an error of an hour. */
function addDays(dayStart: number, n: number): number {
  const d = new Date(dayStart);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + n).getTime();
}

function dayName(at: number): string {
  return new Date(at).toLocaleDateString('en-GB', { day: 'numeric', month: 'short' });
}

function hourName(at: number): string {
  return `${String(new Date(at).getHours()).padStart(2, '0')}:00`;
}

function moves(n: number): string {
  return n === 1 ? '1 move' : `${n} moves`;
}

/** The model is a separate piece: anything it throws reads as "nothing to replay", never as a broken page. */
function attempt<T>(work: () => T): T | null {
  try {
    return work();
  } catch {
    return null;
  }
}

/** True when a list of slice bounds can be drawn: finite numbers, at least one slice. */
function usable(edges: unknown): edges is number[] {
  return Array.isArray(edges) && edges.length >= 2 && edges.every((e) => typeof e === 'number' && Number.isFinite(e));
}

/** The "Replay" button of the flow's head, and the box it opens to choose the period to play. */
/** The box's width when the window has room for it, and the gap it keeps to the window's edges. */
const BOX_W = 440;
const EDGE = 16;

/** Before the box is measured: not seen, yet there, so that the focus can go to Play at once. */
const UNPLACED = { opacity: 0, pointerEvents: 'none' } as const;

export function ReplayPicker({ sources, now, ready, onPlay }: ReplayPickerProps) {
  const [open, setOpen] = useState(false);
  const [preset, setPreset] = useState<Preset>('today');
  const [custom, setCustom] = useState<Custom | null>(null);
  /** The day or hour a plain click set: a Shift click extends the choice from there. */
  const [dayAnchor, setDayAnchor] = useState<number | null>(null);
  const [hourAnchor, setHourAnchor] = useState<number | null>(null);
  const wrap = useRef<HTMLDivElement>(null);
  const opener = useRef<HTMLButtonElement>(null);
  const play = useRef<HTMLButtonElement>(null);
  /** Where the box sits in the window, once the button was measured. */
  const [place, setPlace] = useState<{ top: number; left: number; width: number; maxHeight: number } | null>(null);

  const close = (focus: boolean) => {
    setOpen(false);
    if (focus) opener.current?.focus();
  };
  const latest = useRef(close);
  latest.current = close;

  // Every opening starts afresh on today: the last choice belonged to the last film.
  const show = () => {
    setPreset('today');
    setCustom(null);
    setDayAnchor(null);
    setHourAnchor(null);
    setOpen(true);
  };

  useEffect(() => {
    if (!open) return;
    const away = (e: PointerEvent) => {
      if (wrap.current && e.target instanceof Node && !wrap.current.contains(e.target)) latest.current(false);
    };
    document.addEventListener('pointerdown', away);
    return () => document.removeEventListener('pointerdown', away);
  }, [open]);
  useEscape(open, () => close(true));

  // The box is placed against the window, not against the flow: the flow scrolls sideways and clips what it holds,
  // and on a narrow window the button sits close to the panel. So the box is measured from the button, kept inside
  // the window, and follows a resize or a scroll.
  useLayoutEffect(() => {
    if (!open) return;
    const put = () => {
      const r = opener.current?.getBoundingClientRect();
      if (!r) return;
      // The flow scrolled the button out of view: a box with no button to hang from goes too.
      const view = opener.current?.closest('.canvas')?.getBoundingClientRect();
      if (view && (r.bottom <= view.top || r.top >= view.bottom)) {
        latest.current(false);
        return;
      }
      const width = Math.min(BOX_W, window.innerWidth - 2 * EDGE);
      const left = Math.max(EDGE, Math.min(r.right - width, window.innerWidth - width - EDGE));
      const top = r.bottom + 6;
      setPlace({ top, left, width, maxHeight: Math.max(160, window.innerHeight - top - EDGE) });
    };
    put();
    window.addEventListener('resize', put);
    document.addEventListener('scroll', put, true);
    return () => {
      window.removeEventListener('resize', put);
      document.removeEventListener('scroll', put, true);
    };
  }, [open]);

  // The box opens on Play, so that Enter plays the period it offers first.
  useEffect(() => {
    if (open) play.current?.focus();
  }, [open]);

  // The days, worked out only while the box is open: the sources change at every reading, every 5 seconds.
  const days = useMemo(() => {
    if (!open || !ready) return null;
    return attempt(() => {
      const whole = span(sources);
      if (!whole || !Number.isFinite(whole.from)) return null;
      const all: unknown = dayEdges(whole.from, now);
      if (!usable(all)) return null;
      // The most recent days are the ones kept: today is always on the strip.
      const edges = all.length > MAX_DAYS + 1 ? all.slice(-(MAX_DAYS + 1)) : all;
      const counts: unknown = activity(sources, edges);
      if (!Array.isArray(counts)) return null;
      return { first: whole.from, edges, counts: counts as unknown[] };
    });
  }, [open, ready, sources, now]);

  const first = days?.first ?? null;
  const today = startOfDay(now);

  const period = useMemo((): Period | null => {
    if (first === null) return null;
    if (preset === 'today') return { from: today, to: now };
    if (preset === 'week') return { from: addDays(today, -6), to: now };
    // From the start of the first day that holds anything: whole days read better than the minute of the first run.
    if (preset === 'all') return { from: Math.min(startOfDay(first), now), to: now };
    if (!custom) return { from: today, to: now };
    const from = custom.hours ? custom.hours.from : custom.dayFrom;
    const end = custom.hours ? custom.hours.to + HOUR_MS : addDays(custom.dayTo, 1);
    // Both ends are included, and a period never runs past the last reading.
    return { from, to: Math.max(from, Math.min(end - 1, now)) };
  }, [preset, custom, first, today, now]);

  /** The day whose hours are offered: only when the period sits inside one day. */
  const oneDay = period && startOfDay(period.from) === startOfDay(period.to) ? startOfDay(period.from) : null;

  const hours = useMemo(() => {
    if (!open || oneDay === null) return null;
    return attempt(() => {
      const edges: unknown = hourEdges(oneDay);
      if (!usable(edges)) return null;
      const counts: unknown = activity(sources, edges);
      if (!Array.isArray(counts)) return null;
      return { edges, counts: counts as unknown[] };
    });
  }, [open, sources, oneDay]);

  const summary = useMemo(() => {
    if (!open || !period) return null;
    return attempt(() => {
      // One slice over the whole period counts exactly what the chosen bars add up to, days beyond the strip included.
      const counted: unknown = activity(sources, [period.from, period.to + 1]);
      const n = Array.isArray(counted) ? count(counted[0]) : 0;
      const length = makeFilm(sources, period).length;
      const label = periodLabel(period, now);
      if (typeof label !== 'string' || label === '') return null;
      return { moves: n, length: Number.isFinite(length) ? length : 0, label };
    });
  }, [open, sources, period, now]);

  const broken = !days || !period || !summary || (oneDay !== null && !hours);
  const empty = broken || summary.moves === 0 || summary.length <= 0;

  const chooseDay = (start: number, extend: boolean) => {
    const anchor = extend && dayAnchor !== null ? dayAnchor : start;
    setCustom({ dayFrom: Math.min(anchor, start), dayTo: Math.max(anchor, start), hours: null });
    setPreset('custom');
    if (anchor === start) setDayAnchor(start);
    setHourAnchor(null);
  };

  const chooseHour = (start: number, extend: boolean) => {
    if (oneDay === null) return;
    const anchor = extend && hourAnchor !== null ? hourAnchor : start;
    setCustom({ dayFrom: oneDay, dayTo: oneDay, hours: { from: Math.min(anchor, start), to: Math.max(anchor, start) } });
    setPreset('custom');
    if (anchor === start) setHourAnchor(start);
  };

  const wholeDay = () => {
    if (oneDay === null) return;
    setCustom({ dayFrom: oneDay, dayTo: oneDay, hours: null });
    setPreset('custom');
    setHourAnchor(null);
  };

  const choosePreset = (id: Preset) => {
    setPreset(id);
    setDayAnchor(null);
    setHourAnchor(null);
    // Custom with nothing picked yet starts on today, so that it always names a period.
    if (id === 'custom' && !custom) setCustom({ dayFrom: today, dayTo: today, hours: null });
  };

  const go = () => {
    if (empty || !period) return;
    onPlay(period);
    close(true);
  };

  // Enter plays from anywhere in the box but its own controls: on a control, Enter does what that control does.
  const onBoxKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'Enter' || e.repeat || e.nativeEvent.isComposing) return;
    if (e.target instanceof HTMLButtonElement) return;
    e.preventDefault();
    go();
  };

  const overlaps = (from: number, to: number) => period !== null && from <= period.to && to > period.from;

  let dayBars: BarData[] = [];
  if (days) {
    const n = days.edges.length - 1;
    // Labels every few days, counted back from today, so that "13 Dec" never runs into its neighbour.
    const step = n <= 10 ? 1 : Math.ceil(n / 7);
    dayBars = days.edges.slice(0, -1).map((start, i) => {
      const labelled = (n - 1 - i) % step === 0;
      return {
        start,
        count: count(days.counts[i]),
        label: dayName(start),
        chosen: overlaps(start, days.edges[i + 1] ?? start),
        off: false,
        showLabel: labelled,
        // Past two weeks the counts would run into each other: the labelled days keep theirs, the others say it on hover.
        showCount: n <= 14 || labelled,
      };
    });
  }

  let hourBars: BarData[] = [];
  if (hours) {
    hourBars = hours.edges.slice(0, -1).map((start, i) => {
      // Hours still to come are drawn empty and cannot be chosen.
      const off = start > now;
      const n = off ? 0 : count(hours.counts[i]);
      return {
        start,
        count: n,
        label: hourName(start),
        chosen: !off && overlaps(start, hours.edges[i + 1] ?? start),
        off,
        showLabel: i % 3 === 0,
        // Twenty-four zeros would be noise: an hour shows its count only when something moved in it.
        showCount: n > 0,
      };
    });
  }

  return (
    <div className={open ? 'pop-wrap rp-wrap open' : 'pop-wrap rp-wrap'} ref={wrap}>
      <button
        ref={opener}
        type="button"
        className="btn secondary small"
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => (open ? close(false) : show())}
      >
        <Icon name="replay" />
        Replay
      </button>
      {open && (
        <div className="pop rp" role="dialog" aria-label="Replay a period" tabIndex={-1} onKeyDown={onBoxKey} style={place ?? UNPLACED}>
          <div className="pop-head">Replay a period</div>
          {broken ? (
            <p className="note">There is nothing to replay yet: no ticket has run here so far.</p>
          ) : (
            <>
              <div className="rp-presets" role="group" aria-label="Period">
                {PRESETS.map((p) => (
                  <button key={p.id} type="button" className="btn secondary small" aria-pressed={preset === p.id} onClick={() => choosePreset(p.id)}>
                    {p.name}
                  </button>
                ))}
              </div>
              <Strip label="Days" kind="days" bars={dayBars} onChoose={chooseDay} />
              {oneDay !== null && (
                <>
                  <div className="rp-sub">
                    <span className="note">Hours of {dayName(oneDay)}</span>
                    {preset === 'custom' && custom?.hours && (
                      <button type="button" className="btn ghost small" onClick={wholeDay}>
                        Whole day
                      </button>
                    )}
                  </div>
                  <Strip label={`Hours of ${dayName(oneDay)}`} kind="hours" bars={hourBars} onChoose={chooseHour} />
                </>
              )}
              <p className="rp-sum" aria-live="polite">
                {empty ? (
                  'Nothing moved in this period.'
                ) : (
                  <>
                    {summary.label} · <span className="rp-num">{summary.moves}</span> {summary.moves === 1 ? 'move' : 'moves'} · plays in about{' '}
                    <span className="rp-num">{Math.max(1, Math.round(summary.length / 1000))}</span> s
                  </>
                )}
              </p>
            </>
          )}
          <div className="rp-foot">
            <button ref={play} type="button" className="btn" aria-disabled={empty} onClick={go}>
              <Icon name="play" />
              Play
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

/** A count from the model, read defensively: a missing or odd value counts as nothing. */
function count(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0;
}

interface BarData {
  /** The start of the slice, in milliseconds: what a click chooses. */
  start: number;
  count: number;
  /** "13 Dec" or "09:00": under the bar, and what a screen reader says before the count. */
  label: string;
  chosen: boolean;
  /** A slice still to come: drawn empty, not choosable. */
  off: boolean;
  showLabel: boolean;
  showCount: boolean;
}

interface StripProps {
  label: string;
  kind: 'days' | 'hours';
  bars: BarData[];
  onChoose: (start: number, extend: boolean) => void;
}

/** A row of bars, one per slice, each a button. Tab reaches one bar; the arrows walk the others. */
function Strip({ label, kind, bars, onChoose }: StripProps) {
  const row = useRef<HTMLDivElement>(null);
  const top = Math.max(1, ...bars.map((b) => b.count));
  // The bar Tab lands on: the first chosen one, else the most recent one that can be chosen.
  let stop = bars.findIndex((b) => b.chosen && !b.off);
  if (stop === -1) stop = bars.map((b) => !b.off).lastIndexOf(true);

  const walk = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight' && e.key !== 'Home' && e.key !== 'End') return;
    const all = [...(row.current?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)') ?? [])];
    const at = all.indexOf(document.activeElement as HTMLButtonElement);
    let next: HTMLButtonElement | undefined;
    if (e.key === 'Home') next = all[0];
    else if (e.key === 'End') next = all.at(-1);
    else if (at !== -1) next = all[Math.min(all.length - 1, Math.max(0, at + (e.key === 'ArrowRight' ? 1 : -1)))];
    if (!next) return;
    e.preventDefault();
    next.focus();
  };

  return (
    <div ref={row} className={`rp-strip ${kind}`} role="group" aria-label={label} onKeyDown={walk}>
      {bars.map((b, i) => (
        <button
          key={b.start}
          type="button"
          className="rp-bar"
          aria-pressed={b.chosen}
          aria-label={b.off ? `${b.label}, still to come` : `${b.label}, ${moves(b.count)}`}
          title={b.off ? undefined : `${b.label}, ${moves(b.count)}`}
          disabled={b.off}
          tabIndex={i === stop ? 0 : -1}
          onClick={(e) => onChoose(b.start, e.shiftKey)}
        >
          <span className="rp-n">{b.showCount && !b.off ? b.count : ''}</span>
          <span className="rp-track">
            <span className="rp-fill" style={{ height: `${(b.count / top) * 100}%` }} />
          </span>
          <span className="rp-d">{b.showLabel ? b.label : ''}</span>
        </button>
      ))}
    </div>
  );
}
