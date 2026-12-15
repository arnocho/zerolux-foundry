// The live glance: what an agent is doing on a running run, read from the run's steps and from what its agent streamed.
// Pure functions, tested. Every text an agent wrote goes through `mask` (mask.ts) here, when the glance is built,
// before any component sees it. Folding events in stays cheap: texts are only bounded there, never cleaned.
import type { ProviderEvent } from '../api/types';
import { cut, cutStart, mask, MASK } from './mask';
import { engineTime, type Step } from './runs';

/** What an agent is doing on a running run, as read last. */
export interface Glance {
  runId: string;
  /** The step in progress, or null between two steps or before the run's events were read. */
  step: { id: string; label: string; kind: 'agent' | 'script'; startedAt: number | null } | null;
  /** Steps in progress besides the one shown. */
  others: number;
  /** What the agent said last, in its own words; null when it said nothing yet or the step is a script. */
  said: { text: string; at: number } | null;
  /** The tool it used last. `what` is a short, cleaned line of what it was asked to do; `failed` once it ended in failure. */
  tool: { name: string; what: string | null; at: number; done: boolean; failed: boolean } | null;
  /** Tokens of the steps of this run that have ended (input + output). The step in progress counts once it ends. */
  tokensDone: number;
  stepsDone: number;
  /** When this was read, in milliseconds. */
  readAt: number;
}

/**
 * Keeps the start of a text, so a huge input costs little to mask, without ever leaving the start of a secret behind
 * on its own: the cut falls on a space, and a text with no space at all within the bound is dropped whole.
 */
function bound(text: string, max: number): string {
  if (text.length <= max) return text;
  const head = text.slice(0, max);
  const space = head.search(/\s\S*$/);
  return space > 0 ? head.slice(0, space) : MASK;
}

/** Keeps the end of a text the same way: the cut falls on a space, so no end of a secret is left on its own. */
function boundTail(text: string, max: number): string {
  if (text.length <= max) return text;
  const tail = text.slice(text.length - max);
  const space = tail.search(/\s/);
  return space >= 0 ? tail.slice(space + 1) : MASK;
}

/** On one line: runs of spaces, tabs and line breaks become one space. */
const oneLine = (text: string): string => text.replace(/\s+/g, ' ').trim();

// ---------------------------------------------------------------------------------------------------------------
// What the agent said and did

/** How long a line under a ticket or in the block can be, and how much raw text is kept to work it out. */
const SAID_MAX = 400;
const WHAT_MAX = 160;
const NAME_MAX = 32;
const RAW_BLOCK_MAX = 6000;
const RAW_WHAT_MAX = 4000;
/** Tool calls remembered as still open: enough for an agent that runs several at once, small enough to stay bounded. */
const OPEN_MAX = 32;

/** What the agent said last, as shown: masked, on one line, and its end kept when it is long. Null when nothing is left. */
export function sayText(raw: string): string | null {
  const text = cutStart(mask(oneLine(boundTail(raw, RAW_BLOCK_MAX))), SAID_MAX);
  return text ? text : null;
}

/**
 * Where a ticket's work tree is kept, up to the task folder: what is under it reads relative to the tree.
 * The layout is the default (`<home>/workspaces/<owner>/<repository>/worktrees/...`), under a home named `.foundry`
 * or `foundry`. A path the engine lays out another way is left as it is: still masked and cut, only longer.
 */
// It starts only where a word starts (the look-behind): otherwise a long text with no space costs the square of its length.
const PLACE = String.raw`(?<![^\s'"\`=:])[^\s'"\`=:]*\/(?:\.foundry|foundry)\/workspaces\/[^/\s'"\`]+\/[^/\s'"\`]+`;
const END = String.raw`(?:\/|(?=[\s'"\`;&|)]|$))`;
const WORKTREE_TASK = new RegExp(String.raw`${PLACE}\/worktrees\/(?:[^/\s'"\`]+\/)*?task-[^/\s'"\`]+${END}`, 'g');
const WORKTREE = new RegExp(String.raw`${PLACE}\/worktrees\/[^/\s'"\`]+\/[^/\s'"\`]+${END}`, 'g');
const ARTIFACTS = new RegExp(String.raw`${PLACE}\/artifacts\/runs\/[^/\s'"\`]+${END}`, 'g');
/** `cd <folder> && ` or `cd <folder>; ` at the start of a command: where it runs says nothing of what it does. */
const LEADING_CD = /^cd\s+(?:"[^"]*"|'[^']*'|[^\s;&]+)\s*(?:&&|;)\s*/;

/** A short, cleaned line of what a tool was asked to do: on one line, paths made short, masked, cut. */
export function cleanWhat(raw: string): string | null {
  let text = oneLine(bound(raw, RAW_WHAT_MAX)).replace(LEADING_CD, '');
  // The root of the tree itself reads `.`; a path under it reads from it.
  const relative = (match: string): string => (match.endsWith('/') ? '' : '.');
  text = text.replace(WORKTREE_TASK, relative).replace(WORKTREE, relative);
  text = text.replace(ARTIFACTS, (match) => (match.endsWith('/') ? 'artifacts/' : 'artifacts'));
  text = cut(mask(text).trim(), WHAT_MAX);
  return text ? text : null;
}

/** The input fields that say best what a tool was asked to do, most telling first. */
const WHAT_FIELDS = ['command', 'file_path', 'path', 'pattern', 'url', 'query', 'description'] as const;

type ToolCall = Extract<ProviderEvent['event'], { type: 'tool_call' }>;

/** What a tool call was asked to do, as written: its title, else the most telling field of its input. */
function whatOf(call: ToolCall): string | null {
  if (call.name === 'StructuredOutput') return null;
  if (typeof call.title === 'string' && call.title.trim()) return call.title;
  const input = call.rawInput;
  if (typeof input === 'string') return input.trim() ? input : null;
  if (input && typeof input === 'object' && !Array.isArray(input)) {
    for (const field of WHAT_FIELDS) {
      const value = input[field];
      if (typeof value === 'string' && value.trim()) return value;
    }
  }
  return null;
}

/** What was heard of one step's agent so far: small and bounded, never the events themselves. */
export interface Heard {
  /** The attempt and the `seq` of the last event folded in: the cursor of the next reading. */
  attemptId: string | null;
  lastSeq: number | null;
  /** The end of the last message block, as the agent wrote it (bounded); masked only when shown, so a secret split across chunks is caught whole. */
  block: { raw: string; at: number } | null;
  /** The last tool call, as written (bounded): cleaned and masked when the glance is built. */
  tool: { id: string; name: string; what: string | null; at: number; failed: boolean } | null;
  /** Tool calls that started and have not ended yet. */
  open: readonly string[];
}

export const NOTHING_HEARD: Heard = { attemptId: null, lastSeq: null, block: null, tool: null, open: [] };

/** The events in the order the agent produced them: attempt after attempt, as they first appear, each by its `seq`. */
function inOrder(events: readonly ProviderEvent[]): ProviderEvent[] {
  const attempts: (string | null)[] = [];
  for (const e of events) if (!attempts.includes(e.attemptId)) attempts.push(e.attemptId);
  return events
    .map((e, index) => ({ e, index, attempt: attempts.indexOf(e.attemptId) }))
    .sort((a, b) => a.attempt - b.attempt || a.e.seq - b.e.seq || a.index - b.index)
    .map((x) => x.e);
}

/** Folds a batch of provider events of one step into what was heard so far. Events already folded in are skipped. */
export function hear(heard: Heard, events: readonly ProviderEvent[]): Heard {
  let { attemptId, lastSeq, block, tool } = heard;
  const open = new Set(heard.open);
  for (const record of inOrder(events)) {
    if (record.attemptId !== null && record.attemptId === attemptId && lastSeq !== null && record.seq <= lastSeq) continue;
    if (attemptId !== null && record.attemptId !== null && record.attemptId !== attemptId) {
      // A new attempt: the agent started over, and the tools the old one left open will never end.
      open.clear();
    }
    attemptId = record.attemptId;
    lastSeq = record.seq;
    const at = engineTime(record.observedAt) ?? 0;
    const e = record.event;
    if (e.type === 'agent_message_chunk') {
      const raw = e.continuesPreviousBlock && block ? block.raw + e.text : e.text;
      // The end of a long block is what is shown: its start goes.
      block = { raw: boundTail(raw, RAW_BLOCK_MAX), at };
    } else if (e.type === 'tool_call') {
      const what = whatOf(e);
      tool = { id: e.toolCallId, name: bound(e.name, RAW_WHAT_MAX), what: what === null ? null : bound(what, RAW_WHAT_MAX), at, failed: false };
      open.add(e.toolCallId);
      if (open.size > OPEN_MAX) {
        const oldest = open.values().next();
        if (!oldest.done) open.delete(oldest.value);
      }
    } else if (e.type === 'tool_call_update') {
      open.delete(e.toolCallId);
      if (tool && tool.id === e.toolCallId) tool = { ...tool, failed: e.status !== 'completed' };
    }
    // The agent's thoughts (`agent_thought_chunk`) are its private reasoning: never kept, never shown.
  }
  return { attemptId, lastSeq, block, tool, open: [...open] };
}

/** Where the next reading of the step starts, or null when it must read the step whole. */
export function cursorOf(heard: Heard): { attemptId: string; afterSeq: number } | null {
  return heard.attemptId !== null && heard.lastSeq !== null ? { attemptId: heard.attemptId, afterSeq: heard.lastSeq } : null;
}

// ---------------------------------------------------------------------------------------------------------------
// The glance

/** The step shown: among those in progress, the agent step that started last, else the script step that started last. */
export function shownStep(steps: readonly Step[]): { step: Step | null; others: number } {
  const running = steps.filter((s) => s.state === 'running');
  const last = (kind: Step['kind']): Step | null =>
    running.filter((s) => s.kind === kind).reduce<Step | null>((best, s) => (best === null || s.startOrder > best.startOrder ? s : best), null);
  const step = last('agent') ?? last('script');
  return { step, others: step ? running.length - 1 : 0 };
}

/** The glance of a run from its steps and from what was heard of the step shown, if it is an agent step. */
export function glanceOf(runId: string, steps: readonly Step[], heard: Heard | null, readAt: number): Glance {
  const { step, others } = shownStep(steps);
  const ended = steps.filter((s) => s.state !== 'running');
  const agent = step?.kind === 'agent' && heard !== null ? heard : null;
  const said = agent?.block ? sayText(agent.block.raw) : null;
  return {
    runId,
    step: step ? { id: step.id, label: step.label, kind: step.kind, startedAt: step.startedAt } : null,
    others,
    said: said !== null && agent?.block ? { text: said, at: agent.block.at } : null,
    tool: agent?.tool
      ? {
          name: cut(oneLine(mask(agent.tool.name)), NAME_MAX),
          what: agent.tool.what === null ? null : cleanWhat(agent.tool.what),
          at: agent.tool.at,
          done: !agent.open.includes(agent.tool.id),
          failed: agent.tool.failed,
        }
      : null,
    tokensDone: ended.reduce((sum, s) => sum + (s.tokens ?? 0), 0),
    stepsDone: ended.filter((s) => s.state !== 'skipped').length,
    readAt,
  };
}

/** True when two glances show the same thing: everything but when they were read. */
export function sameGlance(a: Glance, b: Glance): boolean {
  return (
    a.runId === b.runId &&
    a.others === b.others &&
    a.tokensDone === b.tokensDone &&
    a.stepsDone === b.stepsDone &&
    a.step?.id === b.step?.id &&
    a.step?.label === b.step?.label &&
    a.step?.kind === b.step?.kind &&
    a.step?.startedAt === b.step?.startedAt &&
    a.said?.text === b.said?.text &&
    a.said?.at === b.said?.at &&
    a.tool?.name === b.tool?.name &&
    a.tool?.what === b.tool?.what &&
    a.tool?.at === b.tool?.at &&
    a.tool?.done === b.tool?.done &&
    a.tool?.failed === b.tool?.failed
  );
}
