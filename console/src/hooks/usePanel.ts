import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';

const KEY = 'foundry.panel';
export const PANEL_MIN = 300;
export const PANEL_MAX = 640;
const DEFAULT = 360;

interface Saved {
  width: number;
  folded: boolean;
}

const clamp = (w: number): number => Math.round(Math.min(Math.min(PANEL_MAX, window.innerWidth * 0.6), Math.max(PANEL_MIN, w)));

function load(): Saved {
  try {
    const raw: unknown = JSON.parse(localStorage.getItem(KEY) ?? 'null');
    if (raw && typeof raw === 'object') {
      const r = raw as Record<string, unknown>;
      return { width: typeof r.width === 'number' ? clamp(r.width) : DEFAULT, folded: r.folded === true };
    }
  } catch {
    // Nothing saved, or nothing readable: start from the default.
  }
  return { width: DEFAULT, folded: false };
}

export interface Panel {
  width: number;
  folded: boolean;
  dragging: boolean;
  setFolded: (folded: boolean) => void;
  grip: {
    onPointerDown: (e: PointerEvent<HTMLDivElement>) => void;
    onPointerMove: (e: PointerEvent<HTMLDivElement>) => void;
    onPointerUp: (e: PointerEvent<HTMLDivElement>) => void;
    onPointerCancel: () => void;
    onLostPointerCapture: () => void;
    onDoubleClick: () => void;
    onKeyDown: (e: KeyboardEvent<HTMLDivElement>) => void;
  };
}

/** The side panel's width and whether it is folded, kept from one visit to the next. */
export function usePanel(): Panel {
  const [saved, setSaved] = useState<Saved>(load);
  const [dragging, setDragging] = useState(false);
  const drag = useRef<{ x: number; width: number } | null>(null);

  useEffect(() => {
    try {
      localStorage.setItem(KEY, JSON.stringify(saved));
    } catch {
      // Private browsing: the layout lasts for this visit only.
    }
  }, [saved]);

  // A narrower window can leave the panel wider than it may be: fit it again.
  useEffect(() => {
    const fit = () => setSaved((s) => (clamp(s.width) === s.width ? s : { ...s, width: clamp(s.width) }));
    window.addEventListener('resize', fit);
    return () => window.removeEventListener('resize', fit);
  }, []);

  const setWidth = useCallback((w: number) => setSaved((s) => ({ ...s, width: clamp(w) })), []);
  const setFolded = useCallback((folded: boolean) => setSaved((s) => ({ ...s, folded })), []);
  const endDrag = () => {
    drag.current = null;
    setDragging(false);
  };

  return {
    width: saved.width,
    folded: saved.folded,
    dragging,
    setFolded,
    grip: {
      onPointerDown: (e) => {
        if (e.button !== 0) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        drag.current = { x: e.clientX, width: saved.width };
        setDragging(true);
      },
      onPointerMove: (e) => {
        if (drag.current) setWidth(drag.current.width + (drag.current.x - e.clientX));
      },
      onPointerUp: (e) => {
        if (e.currentTarget.hasPointerCapture(e.pointerId)) e.currentTarget.releasePointerCapture(e.pointerId);
        endDrag();
      },
      onPointerCancel: endDrag,
      onLostPointerCapture: endDrag,
      onDoubleClick: () => setWidth(DEFAULT),
      onKeyDown: (e) => {
        if (e.key === 'ArrowLeft') setWidth(saved.width + 24);
        else if (e.key === 'ArrowRight') setWidth(saved.width - 24);
        else return;
        e.preventDefault();
      },
    },
  };
}
