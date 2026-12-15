// Holds: what stops new starts, what each hold covers, and the starts that wait behind it.
// Pure functions, like flow.ts: no fetch, no clock of their own.
import type { HeldStart, Hold, HoldBody } from '../api/types';
import { itemLabel, projectName, ticketUid, type Pack } from './flow';
import { engineTime } from './runs';

/** True when the hold stops the starts of this ticket: it covers everything, the ticket's project, or the ticket itself. */
export function coversTicket(hold: Hold, codebaseId: string, item: string): boolean {
  if (hold.scope === 'installation') return true;
  if (hold.codebaseId !== codebaseId) return false;
  return hold.scope === 'project' || (hold.scope === 'item' && hold.item === item);
}

/** True when the hold stops every start of the project: it covers everything, or the project itself. */
export function coversProject(hold: Hold, codebaseId: string): boolean {
  return hold.scope === 'installation' || (hold.scope === 'project' && hold.codebaseId === codebaseId);
}

/**
 * True when the hold belongs on the project's screen: it covers everything, the project, or one of its tickets.
 * A hold of a scope this version does not know is shown everywhere: better shown than lost.
 */
export function touchesProject(hold: Hold, codebaseId: string): boolean {
  if (hold.scope !== 'project' && hold.scope !== 'item') return true;
  return hold.codebaseId === codebaseId;
}

const BREADTH: Record<string, number> = { installation: 0, project: 1, item: 2 };

/** The holds to show for the project on screen (`all` for every project): the widest first, then the oldest. */
export function holdsOnScreen(holds: readonly Hold[], screen: string): Hold[] {
  return holds
    .filter((hold) => screen === 'all' || touchesProject(hold, screen))
    .map((hold, index) => ({ hold, index, at: engineTime(hold.setAt) ?? 0 }))
    .sort((a, b) => (BREADTH[a.hold.scope] ?? 0) - (BREADTH[b.hold.scope] ?? 0) || a.at - b.at || a.index - b.index)
    .map((entry) => entry.hold);
}

/** The holds that stop the starts of one ticket, the narrowest first: the one on the ticket, its project's, then everything's. */
export function holdsOnTicket(holds: readonly Hold[], codebaseId: string, item: string): Hold[] {
  return holdsOnScreen(holds, codebaseId)
    .filter((hold) => coversTicket(hold, codebaseId, item))
    .reverse();
}

/** What the views need to put names on ids. */
export interface Names {
  /** Each project's name as the engine has it (`owner/repository`), by its id. */
  projects: ReadonlyMap<string, string>;
  pack: Pack;
}

/** The label of the stage a workflow is, as the flow names it; the workflow's own name when it is no stage of the flow. */
export function stageLabel(pack: Pack, workflow: string): string {
  // An answer a little off the contract must not break the screen.
  if (typeof workflow !== 'string') return 'a stage the engine did not name';
  const exact = pack.stages.get(workflow);
  if (exact) return exact.label;
  const id = workflow.slice(workflow.lastIndexOf(':') + 1);
  for (const stage of pack.stages.values()) if (stage.id === id) return stage.label;
  return id || workflow;
}

const nameOf = (names: Names, codebaseId: string): string => {
  const name = names.projects.get(codebaseId);
  return name ? projectName(name) : codebaseId;
};

/** A start that waits for a lift, ready for a row. */
export interface Waiting {
  id: string;
  /** The ticket as the flow keys it. */
  uid: string;
  codebaseId: string;
  label: string;
  project: string;
  stage: string;
  /** Since when it waits, in milliseconds, or null when the engine's text names no moment. */
  since: number | null;
  /** How many holds cover it: with more than one, lifting one of them does not release it. */
  holds: number;
}

function toWaiting(start: HeldStart, holds: readonly Hold[], names: Names): Waiting {
  return {
    id: start.id,
    uid: ticketUid(start.codebaseId, start.item),
    codebaseId: start.codebaseId,
    label: itemLabel(start.item),
    project: nameOf(names, start.codebaseId),
    stage: stageLabel(names.pack, start.workflow),
    since: engineTime(start.heldSince),
    holds: holds.filter((hold) => coversTicket(hold, start.codebaseId, start.item)).length,
  };
}

const oldestFirst = (a: Waiting, b: Waiting): number => (a.since ?? 0) - (b.since ?? 0);

/** Every start that waits on the project on screen (`all` for every project), the oldest first. */
export function waitingStarts(held: readonly HeldStart[], holds: readonly Hold[], screen: string, names: Names): Waiting[] {
  return held
    .filter((start) => screen === 'all' || start.codebaseId === screen)
    .map((start) => toWaiting(start, holds, names))
    .sort(oldestFirst);
}

/** The starts of one ticket that wait, the oldest first. */
export function waitingOnTicket(held: readonly HeldStart[], holds: readonly Hold[], codebaseId: string, item: string, names: Names): Waiting[] {
  return held
    .filter((start) => start.codebaseId === codebaseId && start.item === item)
    .map((start) => toWaiting(start, holds, names))
    .sort(oldestFirst);
}

/** A hold as the banner shows it. */
export interface HoldView {
  hold: Hold;
  /** What it holds, in a few words: `Everything`, a project's name, or a ticket's label with its project. */
  target: string;
  /** True for the hold the engine set at the usage limit: it lifts by itself, and no person lifts it from here. */
  byEngine: boolean;
  /** When it was set and when it lifts by itself, in milliseconds; null when there is no such moment. */
  setAt: number | null;
  liftsAt: number | null;
  /** The starts that wait behind it on this screen, the oldest first. */
  waiting: Waiting[];
  /** How many more wait behind it in projects that are not on screen. */
  elsewhere: number;
  /** Of all the starts behind it, how many would leave at its lift: those no other hold covers. */
  wouldRelease: number;
}

/** What a hold covers, in a few words. */
export function targetOf(hold: Hold, names: Names): string {
  if (hold.scope === 'project' && hold.codebaseId) return nameOf(names, hold.codebaseId);
  if (hold.scope === 'item' && hold.codebaseId && hold.item) return `${nameOf(names, hold.codebaseId)} ${itemLabel(hold.item)}`;
  return 'Everything';
}

/**
 * What a lift of one hold would do, over everything it covers: how many starts wait behind it, and how many of those
 * would leave, because no other hold covers them.
 */
export function liftEffect(hold: Hold, holds: readonly Hold[], held: readonly HeldStart[]): { behind: number; wouldRelease: number } {
  const behind = held.filter((start) => coversTicket(hold, start.codebaseId, start.item));
  const others = holds.filter((other) => other.id !== hold.id);
  return {
    behind: behind.length,
    wouldRelease: behind.filter((start) => !others.some((other) => coversTicket(other, start.codebaseId, start.item))).length,
  };
}

/** The holds of the project on screen (`all` for every project), each with the starts that wait behind it. */
export function holdViews(holds: readonly Hold[], held: readonly HeldStart[], screen: string, names: Names): HoldView[] {
  return holdsOnScreen(holds, screen).map((hold) => {
    const here = held.filter((start) => coversTicket(hold, start.codebaseId, start.item) && (screen === 'all' || start.codebaseId === screen));
    const effect = liftEffect(hold, holds, held);
    return {
      hold,
      target: targetOf(hold, names),
      byEngine: hold.kind === 'usage',
      setAt: engineTime(hold.setAt),
      liftsAt: engineTime(hold.liftsAt),
      waiting: here.map((start) => toWaiting(start, holds, names)).sort(oldestFirst),
      elsewhere: effect.behind - here.length,
      wouldRelease: effect.wouldRelease,
    };
  });
}

/** `No start waits`, `1 start waits`, `3 starts wait`. */
export function waitLine(n: number): string {
  if (n === 0) return 'No start waits';
  return n === 1 ? '1 start waits' : `${n} starts wait`;
}

/** What the operator chose in the box that sets a hold. */
export interface HoldDraft {
  scope: Hold['scope'];
  /** The project chosen for a hold on a project, or the open ticket's project for a hold on a ticket. */
  codebaseId: string | null;
  /** The open ticket's key, for a hold on a ticket. */
  item: string | null;
  reason: string;
}

/** The request that sets the hold, or what is still missing before it can be sent. A reason is always required. */
export function holdRequest(draft: HoldDraft): { body: HoldBody } | { missing: string } {
  const reason = draft.reason.trim();
  if (draft.scope === 'project' && !draft.codebaseId) return { missing: 'Pick the project to hold.' };
  if (draft.scope === 'item' && !(draft.codebaseId && draft.item)) return { missing: 'Open the ticket to hold first.' };
  if (!reason) return { missing: 'A reason is required.' };
  if (draft.scope === 'project' && draft.codebaseId) return { body: { scope: 'project', codebaseId: draft.codebaseId, reason } };
  if (draft.scope === 'item' && draft.codebaseId && draft.item) return { body: { scope: 'item', codebaseId: draft.codebaseId, item: draft.item, reason } };
  return { body: { scope: 'installation', reason } };
}
