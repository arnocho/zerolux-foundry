import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';
import { clockLabel, realAt } from '../model/film';
import { KEY_STEP_MS, type ReplayClock, type ReplayOn } from '../hooks/useReplay';
import { Icon } from './Icon';

/** `0:23`: a stretch of film, in minutes and seconds. */
function filmTime(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

/** Where the film is, read from its clock: this component draws itself again about 10 times a second, the flow does not. */
export function usePlayed(clock: ReplayClock): number {
  const [played, setPlayed] = useState(clock.played);
  useEffect(() => {
    setPlayed(clock.played());
    return clock.subscribe(() => setPlayed(clock.played()));
  }, [clock]);
  return played;
}

/** The small label above the title during a replay: the real moment the film shows, so nobody takes it for live. */
export function ReplayClockLabel({ replay }: { replay: ReplayOn }) {
  const played = usePlayed(replay.clock);
  return <p className="label replay-clock">Replay · {clockLabel(realAt(replay.film, played))}</p>;
}

/** The film's bar, where the legend sits when the flow is live. */
export function ReplayBar({ replay }: { replay: ReplayOn }) {
  const { film, seek } = replay;
  const played = usePlayed(replay.clock);
  const track = useRef<HTMLDivElement>(null);
  const dragging = useRef(false);
  const length = film.length;
  const share = length > 0 ? Math.min(1, played / length) : 0;
  const ended = played >= length;
  const clock = clockLabel(realAt(film, played));

  const seekTo = (clientX: number) => {
    const r = track.current?.getBoundingClientRect();
    if (!r || r.width === 0) return;
    seek(Math.min(1, Math.max(0, (clientX - r.left) / r.width)) * length);
  };
  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    dragging.current = true;
    e.currentTarget.setPointerCapture(e.pointerId);
    seekTo(e.clientX);
  };
  // A drag sends many more moves than the screen draws: one jump per drawn frame is all the flow needs.
  const wanted = useRef<number | null>(null);
  const due = useRef(0);
  const latestSeekTo = useRef(seekTo);
  latestSeekTo.current = seekTo;
  useEffect(() => () => cancelAnimationFrame(due.current), []);
  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    if (!dragging.current) return;
    wanted.current = e.clientX;
    if (due.current !== 0) return;
    due.current = requestAnimationFrame(() => {
      due.current = 0;
      if (wanted.current !== null) latestSeekTo.current(wanted.current);
      wanted.current = null;
    });
  };
  const onPointerUp = () => {
    dragging.current = false;
  };
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const to: Record<string, number> = {
      ArrowLeft: played - KEY_STEP_MS,
      ArrowDown: played - KEY_STEP_MS,
      ArrowRight: played + KEY_STEP_MS,
      ArrowUp: played + KEY_STEP_MS,
      PageDown: played - 5 * KEY_STEP_MS,
      PageUp: played + 5 * KEY_STEP_MS,
      Home: 0,
      End: length,
    };
    const at = to[e.key];
    if (at === undefined) return;
    e.preventDefault();
    seek(at);
  };

  return (
    <div className="rbar" role="group" aria-label="Replay">
      <button
        type="button"
        className="btn ghost icon"
        onClick={replay.toggle}
        aria-label={replay.playing ? 'Pause' : ended ? 'Play again' : 'Play'}
        title={replay.playing ? 'Pause (Space)' : ended ? 'Play again (Space)' : 'Play (Space)'}
      >
        <Icon name={replay.playing ? 'pause' : 'play'} />
      </button>
      <div
        ref={track}
        className="rbar-track"
        role="slider"
        tabIndex={0}
        aria-label="Moment of the film"
        aria-valuemin={0}
        aria-valuemax={Math.round(length / 1000)}
        aria-valuenow={Math.round(played / 1000)}
        aria-valuetext={`${clock}, ${filmTime(played)} of ${filmTime(length)}`}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onKeyDown={onKeyDown}
      >
        <span className="rbar-fill" style={{ transform: `scaleX(${share})` }} />
        <span className="rbar-knob" style={{ left: `${share * 100}%` }} />
      </div>
      <span className="rbar-time">
        {filmTime(played)} / {filmTime(length)}
      </span>
      {/* On a narrow bar the words go and the icons stay: the names are said by aria-label either way. */}
      <button
        type="button"
        className="btn ghost small"
        onClick={replay.toggleCinema}
        aria-label={replay.cinema ? 'Exit cinema' : 'Cinema'}
        title={replay.cinema ? 'Exit cinema (C)' : 'Cinema (C)'}
      >
        <Icon name={replay.cinema ? 'narrow' : 'wide'} />
        <span className="rbar-word">{replay.cinema ? 'Exit cinema' : 'Cinema'}</span>
      </button>
      <button type="button" className="btn secondary small" onClick={replay.stop} aria-label="Back to live" title="Back to live (Escape)">
        <Icon name="back" />
        <span className="rbar-word">Back to live</span>
      </button>
    </div>
  );
}
