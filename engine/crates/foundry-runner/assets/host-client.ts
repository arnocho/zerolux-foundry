// zerolux-foundry: the step's end of the host bridge.
//
// The engine puts this file's path in FOUNDRY_CLI_COMMAND and behind the `foundry` and
// `foundry` names on a step's PATH. It forwards one command line to the engine over the
// Unix socket of the node's attempt, then prints what the engine answers and exits with
// its code: to the caller it is the host CLI. It imports only Node and Bun built-ins.
import { readFileSync } from 'node:fs';
import { connect } from 'node:net';

// A code no host command uses: the engine could not be reached, so nothing is known.
const UNREACHABLE = 70;

const args = process.argv.slice(2);
let socketPath = '';
if (args[0] === '--socket') {
  socketPath = args[1] ?? '';
  args.splice(0, 2);
}

// A request body travels as a file so it never appears in an argv; the engine may not
// share this process's view of the disk, so the text goes with the request.
const files: Record<string, string> = {};
for (let index = 0; index < args.length - 1; index += 1) {
  if (args[index] === '--') break;
  if (args[index] === '--data-file' || args[index] === '--inputs') {
    try {
      files[args[index + 1]] = readFileSync(args[index + 1], 'utf8');
    } catch {
      // Left out: the engine reports the file it was not given.
    }
  }
}

// Only these commands read stdin; reading it for any other would wait on a terminal.
const readsStdin =
  (args[0] === 'state' && ['put', 'patch', 'claim'].includes(args[1] ?? '')) ||
  (args[0] === 'workflow' && args[1] === 'notice' && args[2] === '--json' && args[3] === '--stdin');
const stdin = readsStdin ? await Bun.stdin.text() : null;

function exchange(request: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const socket = connect({ path: socketPath });
    let received = '';
    socket.setEncoding('utf8');
    socket.on('connect', () => {
      socket.write(request);
    });
    socket.on('data', chunk => {
      received += chunk;
    });
    socket.on('end', () => {
      resolve(received);
    });
    socket.on('error', reject);
  });
}

// The exit code is set, never forced: `process.exit()` does not drain a piped stdout.
try {
  if (socketPath === '') throw new Error('no engine socket was given');
  const raw = await exchange(`${JSON.stringify({ args, stdin, files, cwd: process.cwd() })}\n`);
  const answer = JSON.parse(raw) as { code: number; stdout: string; stderr: string };
  if (answer.stdout !== '') process.stdout.write(answer.stdout);
  if (answer.stderr !== '') process.stderr.write(answer.stderr);
  process.exitCode = answer.code;
} catch (error) {
  const reason = error instanceof Error ? error.message : String(error);
  console.error(`foundry: the engine did not answer '${args.slice(0, 2).join(' ')}': ${reason}`);
  process.exitCode = UNREACHABLE;
}
