import { useEffect, useRef } from 'react';

/** True when the focus is on something that types: its keys are its own. */
export function typing(el: Element | null): boolean {
  return el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement || (el instanceof HTMLElement && el.isContentEditable);
}

interface Layer {
  close: () => void;
  /** Leaves Escape alone while a field is being typed in. */
  leaveTyping: boolean;
}

// The boxes open above the page (the new-ticket box, a confirmation), the last opened on top.
// Escape closes the top one and nothing else: one layer per press.
const layers: { current: Layer }[] = [];
let listening = false;

function onKey(e: KeyboardEvent): void {
  if (e.key !== 'Escape') return;
  const top = layers.at(-1);
  if (!top) return;
  // A layer that is no box (a replay over the whole flow) does not own the fields of the page: Escape in the search
  // field clears the search, as it does live.
  if (top.current.leaveTyping && typing(document.activeElement)) return;
  e.stopImmediatePropagation();
  top.current.close();
}

/**
 * While `open` holds, Escape calls `close` when this layer is the top one, and reaches nothing behind it.
 * With `leaveTyping`, a field that is being typed in keeps the key.
 */
export function useEscape(open: boolean, close: () => void, leaveTyping = false): void {
  const latest = useRef<Layer>({ close, leaveTyping });
  latest.current = { close, leaveTyping };
  useEffect(() => {
    if (!open) return;
    if (!listening) {
      document.addEventListener('keydown', onKey, true);
      listening = true;
    }
    layers.push(latest);
    return () => {
      const i = layers.indexOf(latest);
      if (i !== -1) layers.splice(i, 1);
    };
  }, [open]);
}
