// The playback of a film: which beat is on screen, the clock that runs it, the keys, and the cinema mode.
// The film's own arithmetic lives in model/film.ts; this hook only asks it for one frame after another.
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { beatAt, frameAt, makeFilm, periodLabel, shotAt, type Film, type FilmSource, type Frame, type Period } from '../model/film';
import { arrivalsBetween, mergePacks, movesBetween, type Move, type Pack, type Ticket } from '../model/flow';
import { typing, useEscape } from './useEscape';

/**
 * A wait between two animation frames longer than this means the page was put away: the film waited too, and goes on
 * where it was. Shorter waits count in full, so a window the browser draws only once a second still keeps real time.
 */
const AWAY_MS = 1500;
/** What the film takes after such a wait: next to nothing, yet a machine that draws very rarely still gets to the end. */
const AFTER_AWAY_MS = 100;
/** How often the clock tells the screen where it is: enough for a clock and a progress bar, far below 60 a second. */
const TELL_EVERY_MS = 100;
/** How far an arrow key moves the film, in milliseconds of film. */
export const KEY_STEP_MS = 2000;

/** Where the film is, in milliseconds of film, for the parts of the screen that follow the clock on their own. */
export interface ReplayClock {
  played: () => number;
  /** Called about 10 times a second while the film plays, and at once after a jump, a pause or the end. */
  subscribe: (listener: () => void) => () => void;
}

/** One film on screen: what it is made of, and the picture of the beat played last. */
interface Session {
  /** The project on screen when the film was made: `'all'` or a codebase id. */
  scope: string;
  period: Period;
  title: string;
  /** The readings the film is made from, taken once when it started: later readings do not reach it. */
  snapshot: readonly FilmSource[];
  pack: Pack;
  film: Film;
  /** The index of the beat on screen, -1 before the first one. */
  beat: number;
  frame: Frame;
  /** Changes of card from the picture before, for the tokens; empty after a jump. */
  moves: Move[];
  arrivals: string[];
  /** Goes up at each jump: the flow drops what was in flight and just shows the new picture. */
  cut: number;
}

export interface ReplayOn {
  scope: string;
  period: Period;
  /** `Replaying 13 Dec`. */
  title: string;
  film: Film;
  pack: Pack;
  frame: Frame;
  moves: Move[];
  arrivals: string[];
  cut: number;
  playing: boolean;
  cinema: boolean;
  clock: ReplayClock;
  /** Plays or pauses; at the end of the film, plays again from the start. */
  toggle: () => void;
  /** Jumps to a moment of the film, in milliseconds of film. */
  seek: (played: number) => void;
  toggleCinema: () => void;
  /** Back to live. */
  stop: () => void;
}

export interface Replay {
  /** The film on screen, or null when the flow is live. */
  on: ReplayOn | null;
  /**
   * Makes the film of a period from these readings and plays it. False when nothing happened in the period:
   * there is no film to play and the flow stays as it was.
   */
  start: (sources: readonly FilmSource[], scope: string, period: Period, now: number) => boolean;
  stop: () => void;
}

const columnsOf = (tickets: readonly Ticket[]) => new Map(tickets.map((t) => [t.uid, t.column]));

/** True when the focus sits in a box open above the page (the period box, the new-ticket box, a menu): its keys are its own. */
const inBox = (el: Element | null): boolean => el !== null && el.closest('.pop, dialog, [role="dialog"]') !== null;

/**
 * Whether Space plays or pauses the film. A field and a box keep it. A button reached with Tab is being used from
 * the keyboard, and Space presses it; a button that was only clicked keeps the focus by accident, and Space goes to
 * the film, as on any player. The film's track has no use for Space.
 */
function spaceToFilm(el: Element | null, tabbed: boolean): boolean {
  if (typing(el) || inBox(el)) return false;
  const pressed = el instanceof HTMLButtonElement || el instanceof HTMLAnchorElement || (el instanceof HTMLElement && el.getAttribute('role') === 'button');
  return !(pressed && tabbed);
}

/**
 * `front` is asked first when Escape reaches the replay: it closes what stands in front of the film (the open
 * ticket) and says true, or says false and Escape goes back to live.
 */
export function useReplay(front?: () => boolean): Replay {
  const [session, setSession] = useState<Session | null>(null);
  const [playing, setPlaying] = useState(false);
  const [cinema, setCinema] = useState(false);
  // The clock runs in a ref: the app must not draw itself again 60 times a second.
  const played = useRef(0);
  const current = useRef<Session | null>(null);
  const listeners = useRef(new Set<() => void>());

  const tell = useCallback(() => {
    for (const listener of listeners.current) listener();
  }, []);
  const clock = useMemo<ReplayClock>(
    () => ({
      played: () => played.current,
      subscribe: (listener) => {
        listeners.current.add(listener);
        return () => listeners.current.delete(listener);
      },
    }),
    [],
  );

  const keep = useCallback((next: Session | null) => {
    current.current = next;
    setSession(next);
  }, []);

  /** Shows the beat the clock has reached, if it is another one. Going forward, the tickets ride the arrows. */
  const advance = useCallback(
    (at: number) => {
      const s = current.current;
      if (!s) return;
      const beat = beatAt(s.film, at);
      if (beat === s.beat) return;
      const frame = frameAt(s.snapshot, s.film, shotAt(s.film, beat));
      const before = columnsOf(s.frame.tickets);
      keep({ ...s, beat, frame, moves: movesBetween(before, frame.tickets), arrivals: arrivalsBetween(before, frame.tickets) });
    },
    [keep],
  );

  /** Shows the picture of a moment with no ride: after a jump the picture just changes. */
  const jump = useCallback(
    (to: number) => {
      const s = current.current;
      if (!s) return;
      const at = Math.min(Math.max(0, to), s.film.length);
      played.current = at;
      const beat = beatAt(s.film, at);
      // The same picture with nothing in flight: only the clock moved. A drag along the track asks this many times.
      if (beat !== s.beat || s.moves.length > 0 || s.arrivals.length > 0) {
        const frame = beat === s.beat ? s.frame : frameAt(s.snapshot, s.film, shotAt(s.film, beat));
        keep({ ...s, beat, frame, moves: [], arrivals: [], cut: s.cut + 1 });
      }
      tell();
    },
    [keep, tell],
  );

  const stop = useCallback(() => {
    played.current = 0;
    keep(null);
    setPlaying(false);
    setCinema(false);
    tell();
  }, [keep, tell]);

  const start = useCallback(
    (sources: readonly FilmSource[], scope: string, period: Period, now: number): boolean => {
      // A copy of what the readings hold now: the titles map is the one live readings keep filling.
      const snapshot = sources.map((s) => ({ ...s, subjects: new Map(s.subjects) }));
      const film = makeFilm(snapshot, period);
      if (film.length === 0) return false;
      const beat = beatAt(film, 0);
      const frame = frameAt(snapshot, film, shotAt(film, beat));
      played.current = 0;
      keep({
        scope,
        period,
        title: `Replaying ${periodLabel(period, now)}`,
        snapshot,
        pack: mergePacks(snapshot.map((s) => s.pack)),
        film,
        beat,
        frame,
        moves: [],
        arrivals: [],
        cut: (current.current?.cut ?? 0) + 1,
      });
      setPlaying(true);
      tell();
      return true;
    },
    [keep, tell],
  );

  const film = session?.film;
  // The clock: it moves with the animation frames while the film plays, and stops on the last picture at the end.
  useEffect(() => {
    if (!film || !playing) return;
    let frame = 0;
    let last = performance.now();
    let told = last;
    const step = (t: number) => {
      const gap = Math.max(0, t - last);
      const dt = gap > AWAY_MS ? AFTER_AWAY_MS : gap;
      last = t;
      const at = Math.min(film.length, played.current + dt);
      played.current = at;
      advance(at);
      if (at >= film.length) {
        setPlaying(false);
        tell();
        return;
      }
      if (t - told >= TELL_EVERY_MS) {
        told = t;
        tell();
      }
      frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => cancelAnimationFrame(frame);
  }, [film, playing, advance, tell]);

  const toggle = useCallback(() => {
    const s = current.current;
    if (!s) return;
    if (playing) {
      setPlaying(false);
      tell();
      return;
    }
    if (played.current >= s.film.length) jump(0);
    setPlaying(true);
  }, [playing, jump, tell]);

  const toggleCinema = useCallback(() => setCinema((c) => !c), []);

  // Escape leaves the cinema mode first, then closes what stands in front of the film, then goes back to live:
  // the replay's layer goes under the cinema's. A field that is being typed in keeps the key.
  const on = session !== null;
  const inFront = useRef(front);
  inFront.current = front;
  useEscape(
    on,
    () => {
      if (!inFront.current?.()) stop();
    },
    true,
  );
  useEscape(on && cinema, () => setCinema(false), true);

  // Whether the focus was last moved with Tab or with the pointer: see spaceToFilm.
  const tabbed = useRef(false);
  useEffect(() => {
    const pointer = () => {
      tabbed.current = false;
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === 'Tab') tabbed.current = true;
    };
    document.addEventListener('pointerdown', pointer, true);
    document.addEventListener('keydown', key, true);
    return () => {
      document.removeEventListener('pointerdown', pointer, true);
      document.removeEventListener('keydown', key, true);
    };
  }, []);

  // Space plays or pauses, C goes in and out of the cinema mode.
  const tookSpace = useRef(false);
  useEffect(() => {
    if (!on) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      const el = document.activeElement;
      const held = e.metaKey || e.ctrlKey || e.altKey;
      if (e.key === ' ' && !held && spaceToFilm(el, tabbed.current)) {
        // Held down, Space repeats: the film toggles once, and the page does not scroll under it.
        e.preventDefault();
        tookSpace.current = true;
        if (!e.repeat) toggle();
      } else if ((e.key === 'c' || e.key === 'C') && !held && !e.shiftKey && !e.repeat && !typing(el) && !inBox(el)) {
        e.preventDefault();
        toggleCinema();
      }
    };
    // A clicked button still has the focus: without this, some browsers press it again when Space comes up.
    const onKeyUp = (e: KeyboardEvent) => {
      if (e.key !== ' ' || !tookSpace.current) return;
      tookSpace.current = false;
      e.preventDefault();
    };
    document.addEventListener('keydown', onKey);
    document.addEventListener('keyup', onKeyUp);
    return () => {
      document.removeEventListener('keydown', onKey);
      document.removeEventListener('keyup', onKeyUp);
    };
  }, [on, toggle, toggleCinema]);

  return {
    on: session
      ? {
          scope: session.scope,
          period: session.period,
          title: session.title,
          film: session.film,
          pack: session.pack,
          frame: session.frame,
          moves: session.moves,
          arrivals: session.arrivals,
          cut: session.cut,
          playing,
          cinema,
          clock,
          toggle,
          seek: jump,
          toggleCinema,
          stop,
        }
      : null,
    start,
    stop,
  };
}
