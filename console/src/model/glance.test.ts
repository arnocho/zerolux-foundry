import { describe, expect, it } from 'vitest';
import type { ProviderEvent } from '../api/types';
import { cleanWhat, cursorOf, glanceOf, hear, NOTHING_HEARD, sameGlance, sayText, shownStep, type Glance } from './glance';
import { MASK } from './mask';
import type { Step } from './runs';

// Every credential below is made up, and put together at run time so the source itself holds nothing a scanner would stop.
const GH = ['ghp', 'Z'.repeat(36)].join('_');
const PAT = ['github', 'pat', `11ABCDEFG0${'x'.repeat(40)}`].join('_');
const SK = ['sk', 'proj', 'Q'.repeat(30)].join('-');
const SLACK = ['xoxb', '1234567890', 'abcdefghijkl'].join('-');
const AWS = ['AKIA', 'Q'.repeat(16)].join('');
const JWT = ['eyJhbGciOiJIUzI1NiJ9', 'eyJzdWIiOiJhIn0', 'c2lnbmF0dXJlLWhlcmU'].join('.');
const SECRET = 'hunter2-Plain-Value';

/** True when no piece of the secret long enough to be useful is left in the text. */
const hides = (text: string | null, secret: string): boolean => {
  if (text === null) return true;
  for (let i = 0; i + 6 <= secret.length; i++) if (text.includes(secret.slice(i, i + 6))) return false;
  return true;
};

describe('masking at the edges of the glance', () => {
  it('masks before it cuts: a secret at the cut position never shows in part', () => {
    const text = `TOKEN=${SECRET}${SECRET} and more after it ${'word '.repeat(78)}`;
    const said = sayText(text);
    expect(said).not.toBeNull();
    expect(hides(said, SECRET)).toBe(true);
    const what = cleanWhat(`${'echo x; '.repeat(19)}curl -H "Authorization: Bearer ${SECRET}"`);
    expect(hides(what, SECRET)).toBe(true);
    expect(what?.length).toBeLessThanOrEqual(160);
  });
  it('masks the tokens of known services in what the agent said', () => {
    for (const secret of [GH, PAT, SK, SLACK, AWS, JWT]) expect(hides(sayText(`I used ${secret} there.`), secret.slice(6))).toBe(true);
  });
});

describe('what the agent said last', () => {
  it('shows the end of a long block, from a sentence start, with an ellipsis in front', () => {
    const said = sayText(`${'An older sentence that goes on. '.repeat(40)}Now I store the picture and write the comment.`);
    expect(said?.startsWith('…')).toBe(true);
    expect(said?.endsWith('Now I store the picture and write the comment.')).toBe(true);
    expect(said?.length).toBeLessThanOrEqual(400);
  });
});

describe('what a tool was asked to do', () => {
  const tree = '/home/u/.foundry/workspaces/acme/app/worktrees/foundry/task-fix-the-header-1a2b3c';
  it('drops a leading cd, makes paths short and puts the line on one line', () => {
    expect(cleanWhat(`cd ${tree} && git diff --stat main...HEAD`)).toBe('git diff --stat main...HEAD');
    expect(cleanWhat(`cd "${tree}"; npm test`)).toBe('npm test');
    expect(cleanWhat(`cat ${tree}/src/app.tsx`)).toBe('cat src/app.tsx');
    expect(cleanWhat(`ls ${tree}`)).toBe('ls .');
    expect(cleanWhat('cp /.foundry/workspaces/acme/app/artifacts/runs/0f3c/shot.png out.png')).toBe('cp artifacts/shot.png out.png');
    expect(cleanWhat('S=/.foundry/workspaces/acme/app/artifacts/runs/0f3c/scratch; ls $S')).toBe('S=artifacts/scratch; ls $S');
    expect(cleanWhat('/.foundry/workspaces/acme/app/worktrees/x/y/README.md')).toBe('README.md');
    expect(cleanWhat('npm run build\n  && npm test')).toBe('npm run build && npm test');
  });
  it("makes the same paths short under the engine's own home folder", () => {
    const home = '/foundry/workspaces/acme/app';
    expect(cleanWhat(`cat ${home}/worktrees/foundry/task-fix-the-header-1a2b3c/src/app.tsx`)).toBe('cat src/app.tsx');
    expect(cleanWhat(`cp ${home}/artifacts/runs/0f3c/shot.png out.png`)).toBe('cp artifacts/shot.png out.png');
    // A folder that only looks like the home is no work tree: it is left as written.
    expect(cleanWhat('ls /srv/myfoundry/workspaces/acme/app/worktrees/x/y/src')).toBe('ls /srv/myfoundry/workspaces/acme/app/worktrees/x/y/src');
  });
  it('cuts a long line to about 160 characters', () => {
    const what = cleanWhat(`echo ${'abc '.repeat(100)}`);
    expect(what?.length).toBeLessThanOrEqual(160);
    expect(what?.endsWith('…')).toBe(true);
  });
});

let seq = 0;
const AT = '2026-03-02T10:00:00.000Z';
function pe(event: ProviderEvent['event'], attemptId: string | null = 'att-1', s: number = seq++, observedAt = AT): ProviderEvent {
  return { runId: 'run-1', stepName: 'build__build', attemptId, seq: s, observedAt, event };
}
const say = (text: string, continues = false): ProviderEvent['event'] => (continues ? { type: 'agent_message_chunk', text, continuesPreviousBlock: true } : { type: 'agent_message_chunk', text });

describe('what was heard of an agent', () => {
  it('keeps the last message block, joining the chunks that continue it', () => {
    seq = 0;
    const heard = hear(NOTHING_HEARD, [pe(say('First block.')), pe(say('Second ')), pe(say('block, ', true)), pe(say('continued.', true))]);
    expect(heard.block?.raw).toBe('Second block, continued.');
    expect(heard.lastSeq).toBe(3);
    expect(cursorOf(heard)).toEqual({ attemptId: 'att-1', afterSeq: 3 });
  });

  it('never keeps the agent thoughts', () => {
    seq = 0;
    const heard = hear(NOTHING_HEARD, [pe(say('Out loud.')), pe({ type: 'agent_thought_chunk', text: 'private reasoning' })]);
    expect(JSON.stringify(heard)).not.toContain('private');
    expect(heard.block?.raw).toBe('Out loud.');
  });

  it('catches a secret split across two chunks of one block', () => {
    seq = 0;
    const half = Math.floor(GH.length / 2);
    const heard = hear(NOTHING_HEARD, [pe(say(`I set ${GH.slice(0, half)}`)), pe(say(`${GH.slice(half)} in the env.`, true))]);
    const said = sayText(heard.block?.raw ?? '');
    expect(said).toBe(`I set ghp_${MASK} in the env.`);
    const named = hear(NOTHING_HEARD, [pe(say('PASS'), 'a', 0), pe(say(`WORD=${SECRET}`, true), 'a', 1)]);
    expect(hides(sayText(named.block?.raw ?? ''), SECRET)).toBe(true);
  });

  it('follows the last tool and whether it ended', () => {
    seq = 0;
    let heard = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 't1', name: 'Bash', title: 'npm test', rawInput: { command: 'npm test' } })]);
    expect(heard.tool).toMatchObject({ id: 't1', name: 'Bash', what: 'npm test' });
    expect(heard.open).toEqual(['t1']);
    heard = hear(heard, [pe({ type: 'tool_call_update', toolCallId: 't1', status: 'completed', output: 'ok' })]);
    expect(heard.open).toEqual([]);
    expect(heard.tool?.failed).toBe(false);
  });

  it('says a tool that ended in failure failed', () => {
    seq = 0;
    const heard = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 't1', name: 'Bash', title: 'npm run lint' }), pe({ type: 'tool_call_update', toolCallId: 't1', status: 'failed' })]);
    const g = glanceOf('run-1', [step('build__build', 'agent', 'running', 1)], heard, 1);
    expect(g.tool).toMatchObject({ done: true, failed: true });
  });

  it('cuts a long tool name before it is shown', () => {
    seq = 0;
    const heard = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 't', name: `mcp__server__${'very_long_tool_name_'.repeat(5)}` })]);
    const g = glanceOf('run-1', [step('build__build', 'agent', 'running', 1)], heard, 1);
    expect(g.tool?.name.length).toBeLessThanOrEqual(32);
  });

  it('reads what a tool did from its input when it has no title, by priority', () => {
    seq = 0;
    const read = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 'r', name: 'Read', rawInput: { description: 'later', file_path: '/repo/a.ts' } })]);
    expect(read.tool?.what).toBe('/repo/a.ts');
    const grep = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 'g', name: 'Grep', rawInput: { pattern: 'TODO', path: 'src' } })]);
    expect(grep.tool?.what).toBe('src');
    const text = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 's', name: 'Web', rawInput: 'plain words' })]);
    expect(text.tool?.what).toBe('plain words');
    const none = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 'n', name: 'Odd', rawInput: [1, 2] })]);
    expect(none.tool?.what).toBeNull();
    const answer = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 'o', name: 'StructuredOutput', title: 'x', rawInput: { summary: 'the answer' } })]);
    expect(answer.tool?.what).toBeNull();
  });

  it('masks a credential in a command before the glance shows it', () => {
    seq = 0;
    const heard = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 't', name: 'Bash', rawInput: { command: `GH_TOKEN=${GH} gh pr view` } })]);
    const g = glanceOf('run-1', [step('build__build', 'agent', 'running', 1)], heard, 1);
    expect(g.tool?.what).toBe(`GH_TOKEN=${MASK} gh pr view`);
  });

  it('reads a whole step of 300 long tool calls quickly', () => {
    const events = Array.from({ length: 300 }, (_, i) => pe({ type: 'tool_call', toolCallId: `t${i}`, name: 'Bash', title: `${'x'.repeat(2000)}/${'Ab1'.repeat(666)}` }, 'a', i));
    const started = performance.now();
    const heard = hear(NOTHING_HEARD, events);
    glanceOf('run-1', [step('build__build', 'agent', 'running', 1)], heard, 1);
    expect(performance.now() - started).toBeLessThan(300);
  });

  it('cleans a single line of 100,000 characters quickly', () => {
    const started = performance.now();
    cleanWhat(`cat ${'/.foundry/workspaces/a/b/x'.repeat(4000)}`);
    cleanWhat('a'.repeat(100_000));
    expect(performance.now() - started).toBeLessThan(300);
  });

  it('skips events already heard, and sorts a batch by attempt then seq', () => {
    const first = hear(NOTHING_HEARD, [pe(say('two'), 'a', 2), pe(say('one'), 'a', 1)]);
    expect(first.block?.raw).toBe('two');
    const again = hear(first, [pe(say('two'), 'a', 2), pe(say('three'), 'a', 3)]);
    expect(again.block?.raw).toBe('three');
    const replayed = hear(again, [pe(say('old'), 'a', 1)]);
    expect(replayed.block?.raw).toBe('three');
  });

  it('starts the open tools afresh on a new attempt', () => {
    const heard = hear(NOTHING_HEARD, [pe({ type: 'tool_call', toolCallId: 't', name: 'Bash', title: 'sleep 9' }, 'a', 4), pe(say('Retrying.'), 'b', 0)]);
    expect(heard.open).toEqual([]);
    expect(cursorOf(heard)).toEqual({ attemptId: 'b', afterSeq: 0 });
  });

  it('has no cursor without an attempt id', () => {
    const heard = hear(NOTHING_HEARD, [pe(say('legacy'), null, 5)]);
    expect(cursorOf(heard)).toBeNull();
  });

  it('stays bounded however long the agent talks or however many tools it opens', () => {
    let heard = hear(NOTHING_HEARD, [pe(say('start '), 'a', 0)]);
    for (let i = 1; i < 500; i++) heard = hear(heard, [pe(say('more words here '.repeat(10), true), 'a', i), pe({ type: 'tool_call', toolCallId: `t${i}`, name: 'Bash', title: 'x' }, 'a', 1000 + i)]);
    expect(heard.block?.raw.length).toBeLessThanOrEqual(6000);
    expect(heard.open.length).toBeLessThanOrEqual(32);
    expect(sayText(heard.block?.raw ?? '')?.length).toBeLessThanOrEqual(400);
  });
});

function step(id: string, kind: Step['kind'], state: Step['state'], startOrder: number, tokens: number | null = null): Step {
  return { id, label: id, kind, state, startedAt: 1000 + startOrder, endedAt: state === 'running' ? null : 2000, startOrder, endOrder: state === 'running' ? null : startOrder + 1, tokens, summary: null };
}

describe('the glance of a run', () => {
  it('shows the agent step that started last among those in progress, and counts the others', () => {
    const steps = [step('a', 'agent', 'running', 1), step('s', 'script', 'running', 5), step('b', 'agent', 'running', 3)];
    expect(shownStep(steps)).toMatchObject({ step: { id: 'b' }, others: 2 });
    expect(shownStep([step('s1', 'script', 'running', 1), step('s2', 'script', 'running', 2)])).toMatchObject({ step: { id: 's2' }, others: 1 });
    expect(shownStep([step('a', 'agent', 'completed', 1)])).toEqual({ step: null, others: 0 });
  });

  it('adds up the tokens of ended steps and counts those that are not skipped', () => {
    const steps = [step('a', 'agent', 'completed', 1, 1000), step('b', 'agent', 'failed', 3, 50), step('c', 'agent', 'skipped', 5), step('d', 'script', 'completed', 6), step('e', 'agent', 'running', 8, 999)];
    const g = glanceOf('run-1', steps, null, 5);
    expect([g.tokensDone, g.stepsDone]).toEqual([1050, 3]);
  });

  it('says what the agent said and its last tool, masked, on an agent step', () => {
    seq = 0;
    const heard = hear(NOTHING_HEARD, [pe(say(`Using\n  ${SK}   now.`)), pe({ type: 'tool_call', toolCallId: 't', name: 'Bash', title: 'npm test' })]);
    const g = glanceOf('run-1', [step('build__build', 'agent', 'running', 1)], heard, 7);
    expect(g.said?.text).toBe(`Using sk-${MASK} now.`);
    expect(g.tool).toEqual({ name: 'Bash', what: 'npm test', at: Date.parse(AT), done: false, failed: false });
    expect(g.step).toEqual({ id: 'build__build', label: 'build__build', kind: 'agent', startedAt: 1001 });
    expect(g.readAt).toBe(7);
  });

  it('says nothing heard on a script step, and has no step between two steps', () => {
    const heard = hear(NOTHING_HEARD, [pe(say('old words'), 'a', 0)]);
    const script = glanceOf('run-1', [step('commit', 'script', 'running', 4)], heard, 1);
    expect([script.said, script.tool]).toEqual([null, null]);
    const between = glanceOf('run-1', [step('a', 'agent', 'completed', 1, 10)], heard, 1);
    expect(between.step).toBeNull();
  });

  it('tells a glance that changed from one only read again', () => {
    const base: Glance = glanceOf('run-1', [step('a', 'agent', 'running', 1)], null, 1);
    expect(sameGlance(base, { ...base, readAt: 99 })).toBe(true);
    expect(sameGlance(base, { ...base, others: 1 })).toBe(false);
    expect(sameGlance(base, { ...base, said: { text: 'x', at: 1 } })).toBe(false);
    expect(sameGlance(base, { ...base, tool: { name: 'Bash', what: null, at: 1, done: true, failed: false } })).toBe(false);
    expect(sameGlance(base, { ...base, step: null })).toBe(false);
  });
});
