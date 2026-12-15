import { describe, expect, it } from 'vitest';
import { cut, cutStart, mask, MASK } from './mask';

// Every credential below is made up, and put together at run time so the source itself holds nothing a scanner would stop.
const GH = ['ghp', 'Z'.repeat(36)].join('_');
const PAT = ['github', 'pat', `11ABCDEFG0${'x'.repeat(40)}`].join('_');
const SK = ['sk', 'proj', 'Q'.repeat(30)].join('-');
const SLACK = ['xoxb', '1234567890', 'abcdefghijkl'].join('-');
const AWS = ['AKIA', 'Q'.repeat(16)].join('');
const AWS_SECRET = ['wJalrXUtnFEMI', 'K7MDENG', 'bPxRfiCYEXAMPLEKEY'].join('/');
const JWT = ['eyJhbGciOiJIUzI1NiJ9', 'eyJzdWIiOiJhIn0', 'c2lnbmF0dXJlLWhlcmU'].join('.');
const SECRET = 'hunter2-Plain-Value';

/** True when no piece of the secret long enough to be useful is left in the text. */
const hides = (text: string, secret: string): boolean => {
  for (let i = 0; i + 6 <= secret.length; i++) if (text.includes(secret.slice(i, i + 6))) return false;
  return true;
};
const hidden = (text: string, secret = SECRET): void => {
  expect(hides(mask(text), secret), mask(text)).toBe(true);
};
const kept = (text: string): void => {
  expect(mask(text)).toBe(text);
};

describe('masking: known key shapes', () => {
  it('hides GitHub, OpenAI and Slack tokens, keeping their prefix readable', () => {
    expect(mask(`use ${GH} now`)).toBe(`use ghp_${MASK} now`);
    expect(mask(`use ${PAT} now`)).toBe(`use github_pat_${MASK} now`);
    expect(mask(`use ${SK} now`)).toBe(`use sk-${MASK} now`);
    expect(mask(`use ${SLACK} now`)).toBe(`use xoxb-${MASK} now`);
    for (const prefix of ['gho_', 'ghu_', 'ghs_', 'ghr_']) expect(mask(`${prefix}${'a1'.repeat(18)}`)).toBe(`${prefix}${MASK}`);
  });
  it('hides npm, GitLab, Hugging Face, Google, Stripe and SendGrid keys', () => {
    expect(mask(`npm_${'a1B2'.repeat(9)}`)).toBe(`npm_${MASK}`);
    expect(mask(`glpat-${'x'.repeat(20)}`)).toBe(`glpat-${MASK}`);
    expect(mask(`hf_${'a'.repeat(30)}`)).toBe(`hf_${MASK}`);
    expect(mask(`key=AIza${'S'.repeat(35)}`)).not.toContain('SSSSSS');
    expect(mask(`AIza${'S'.repeat(35)}`)).toBe(`AIza${MASK}`);
    for (const prefix of ['sk_live_', 'rk_live_', 'pk_live_']) expect(mask(`${prefix}${'a'.repeat(24)}`)).toBe(`${prefix}${MASK}`);
    expect(mask(`SG.${'a'.repeat(22)}.${'b'.repeat(43)}`)).toBe(`SG.${MASK}`);
  });
  it('hides an AWS key id, a JWT and private key blocks, closed or cut off', () => {
    expect(mask(`id ${AWS}.`)).toBe(`id ${MASK}.`);
    expect(mask(`a ${JWT} b`)).toBe(`a ${MASK} b`);
    const body = 'MIIEvQIBADANBgkqhkiG9w0BAQEFAASC';
    expect(mask(`key:\n-----BEGIN RSA PRIVATE KEY-----\n${body}\n-----END RSA PRIVATE KEY-----\ndone`)).toBe(`key: ${MASK} done`);
    hidden(`-----BEGIN PRIVATE KEY-----\n${body}`, body);
    expect(mask(`-----BEGIN PGP PRIVATE KEY BLOCK-----\n${body}\n-----END PGP PRIVATE KEY BLOCK-----`)).toBe(MASK);
  });
  it('hides the path of Slack and Discord webhook addresses', () => {
    expect(mask('curl https://hooks.slack.com/services/T000/B000/abcdefgh')).toBe(`curl https://hooks.slack.com/${MASK}`);
    expect(mask('https://discord.com/api/webhooks/123/abcDEF')).toBe(`https://discord.com/api/webhooks/${MASK}`);
  });
});

describe('masking: headers and addresses', () => {
  it('hides Authorization, Proxy-Authorization, Cookie and Set-Cookie values', () => {
    expect(mask('curl -H "Authorization: Bearer abc.def-123" https://x')).toBe(`curl -H "Authorization: ${MASK}" https://x`);
    expect(mask("curl --header 'Proxy-Authorization: Basic dXNlcjpwYXNz' x")).toBe(`curl --header 'Proxy-Authorization: ${MASK}' x`);
    expect(mask('Cookie: session=abc123; theme=dark')).toBe(`Cookie: ${MASK}`);
    expect(mask('Set-Cookie: sid=abc123; HttpOnly')).toBe(`Set-Cookie: ${MASK}`);
    expect(mask('{"Authorization":"Basic dXNlcjpwYXNz"}')).toBe(`{"Authorization":${MASK}}`);
    expect(mask('sent bearer QWERTY12345')).toBe(`sent bearer ${MASK}`);
  });
  it('hides X- headers whose name holds auth, key, token or secret', () => {
    for (const name of ['X-Api-Key', 'X-Auth-Token', 'x-goog-api-key', 'X-Webhook-Secret']) hidden(`curl -H "${name}: ${SECRET}" x`);
    kept('curl -H "X-Request-Id: 42" x');
  });
  it('hides the login of an address when it carries a password or looks like a key', () => {
    expect(mask('git clone https://x-access-token:s3cr3t@github.com/acme/app.git')).toBe(`git clone https://${MASK}@github.com/acme/app.git`);
    expect(mask(`git push https://${GH}@github.com/acme/app`)).toBe(`git push https://${MASK}@github.com/acme/app`);
    expect(mask('psql postgres://admin:pa55@db:5432/app')).toBe(`psql postgres://${MASK}@db:5432/app`);
  });
  it('keeps a plain login readable: ssh://git@host, https://user@host', () => {
    kept('git clone ssh://git@github.com/acme/app.git');
    kept('open https://someone@example.com/page');
  });
});

describe('masking: names that say secret', () => {
  it('hides assignments, quoted values and `name: value`', () => {
    const cases: [string, string][] = [
      [`TOKEN=${SECRET}`, `TOKEN=${MASK}`],
      [`export GH_TOKEN="${SECRET} with spaces"`, `export GH_TOKEN=${MASK}`],
      [`db_password='${SECRET}' psql`, `db_password=${MASK} psql`],
      [`client_secret: ${SECRET}`, `client_secret: ${MASK}`],
      [`OPENAI_API_KEY = ${SECRET}`, `OPENAI_API_KEY = ${MASK}`],
      [`PRIVATE_KEY=${SECRET}`, `PRIVATE_KEY=${MASK}`],
      [`aws_credentials=${SECRET}`, `aws_credentials=${MASK}`],
      [`passwd=${SECRET}`, `passwd=${MASK}`],
    ];
    for (const [input, output] of cases) expect(mask(input)).toBe(output);
  });
  it('hides the short and other names: pass, pwd, pw, passphrase, auth, cookie, session, sig, account keys', () => {
    hidden(`DB_PASS=${SECRET}`);
    hidden(`{"pass":"${SECRET}"}`);
    hidden(`{"pwd":"${SECRET}"}`);
    hidden(`Server=db;User Id=sa;Pwd=${SECRET};`);
    hidden(`AccountName=acme;AccountKey=${SECRET};EndpointSuffix=core.windows.net`);
    hidden(`https://acme.blob.core.windows.net/c?sv=2024&sig=${SECRET}`);
    hidden(`//registry.npmjs.org/:_auth=${SECRET}`);
    hidden(`//registry.npmjs.org/:_authToken=${SECRET}`);
    hidden(`passphrase: ${SECRET}`);
    hidden(`session=${SECRET}`);
    hidden(`signature=${SECRET}`);
    hidden(`secret_access_key=${SECRET}`);
    expect(mask(`PGPASSWORD=${SECRET} psql`)).toBe(`PGPASSWORD=${MASK} psql`);
  });
  it('hides flags: --name value and --name=value', () => {
    expect(mask(`--password ${SECRET} --verbose`)).toBe(`--password ${MASK} --verbose`);
    expect(mask(`--api-key=${SECRET}`)).toBe(`--api-key=${MASK}`);
    expect(mask(`tool --Token "${SECRET} x" run`)).toBe(`tool --Token ${MASK} run`);
    hidden(`login --pass ${SECRET}`);
    hidden(`login --pw=${SECRET}`);
  });
  it('hides JSON values, also when the quotes are escaped inside a shell command', () => {
    expect(mask(`"apiKey": "${SECRET}"`)).toBe(`"apiKey": ${MASK}`);
    hidden(`curl -d "{\\"password\\":\\"${SECRET}\\"}" https://x`);
    hidden(`curl -d "{\\"user\\":\\"a\\",\\"pass\\": \\"${SECRET}\\"}"`);
    hidden(`echo '{"Authorization":"Bearer ${SECRET}"}'`);
  });
  it('hides a value with escaped or missing quotes', () => {
    hidden(`SECRET="ab\\"${SECRET}"`);
    hidden(`SECRET="${SECRET}`);
    hidden(`SECRET='${SECRET}`);
    hidden(`SECRET=\`${SECRET}\``);
  });
  it('finds a secret name after a name that is none', () => {
    expect(mask(`url: https://x/?token=${SECRET}`)).toBe(`url: https://x/?token=${MASK}`);
    expect(mask(`mode=fast token=${SECRET}`)).toBe(`mode=fast token=${MASK}`);
  });
  it('keeps the rest of a query after the secret value', () => {
    expect(mask(`https://api.example.com/v1?token=${SECRET}&page=2`)).toBe(`https://api.example.com/v1?token=${MASK}&page=2`);
  });
});

describe('masking: text made plain before matching', () => {
  it('sees a name through a zero-width space, a direction mark or a full-width sign', () => {
    hidden(`GH_TO​KEN=${SECRET}`);
    hidden(`PASSWORD‏=${SECRET}`);
    hidden(`PASSWORD＝${SECRET}`);
    hidden(`﻿TOKEN=${SECRET}`);
  });
});

describe('masking: the password options of known clients', () => {
  it('hides -p values after database and login clients', () => {
    hidden(`mysql -u root -p${SECRET} app`);
    hidden(`mysqldump -u root -p ${SECRET} app`);
    hidden(`mariadb -p"${SECRET}"`);
    hidden(`mongosh --host db -u admin -p ${SECRET}`);
    hidden(`sshpass -p ${SECRET} ssh me@host`);
    hidden(`docker login -u me -p ${SECRET} ghcr.io`);
    hidden(`podman login -u me -p ${SECRET} quay.io`);
    kept('mysql -u root -p -h db app');
  });
  it('hides redis-cli -a, gh secret set --body and the like, aws configure set', () => {
    hidden(`redis-cli -h cache -a ${SECRET} ping`);
    hidden(`gh secret set DEPLOY_KEY --body ${SECRET}`);
    hidden(`gh secret set DEPLOY_KEY --body "${SECRET} x"`);
    hidden(`wrangler secrets put API --value=${SECRET}`);
    hidden(`vault kv put secret/app --value ${SECRET}`);
    hidden(`aws configure set aws_secret_access_key ${SECRET}`);
    kept('aws configure set region eu-west-3');
  });
  it('hides curl -u user:pass and .netrc lines', () => {
    expect(mask('curl -u admin:pa55word https://x')).toBe(`curl -u ${MASK} https://x`);
    expect(mask('curl --user="admin:pa 55" https://x')).toBe(`curl --user=${MASK} https://x`);
    kept('sort -u file.txt');
    const netrc = mask(`machine github.com login octo password ${SECRET}`);
    expect(netrc).toBe(`machine github.com login ${MASK} password ${MASK}`);
  });
});

describe('masking: prose', () => {
  it('hides the word after "password is" and "passphrase is"', () => {
    expect(mask('The password is tulip.')).toBe(`The password is ${MASK}.`);
    expect(mask('the passphrase is "blue horse"')).toContain(MASK);
  });
  it('hides the word after "token is" or "key is" only when it looks like a key', () => {
    expect(mask('The token is Ab12cd.')).toBe(`The token is ${MASK}.`);
    expect(mask('The key is xYz')).toBe(`The key is ${MASK}`);
    kept('The token is valid and the key is missing.');
  });
  it('keeps sentences about passwords readable', () => {
    kept('The password field is required and the password reset works.');
  });
});

describe('masking: the generic rule for long random runs', () => {
  it('hides a bare AWS secret, Basic auth in base64 and a key of an unknown shape', () => {
    expect(mask(`value ${AWS_SECRET} end`)).toBe(`value ${MASK} end`);
    expect(mask('dXNlcm5hbWU6c3VwZXJTZWNyZXQxMjM0NTY=')).toBe(MASK);
    expect(mask('k: 9fQ2xLmP7wRtZb4KcVn8sHjD3aYe')).toBe(`k: ${MASK}`);
  });
  it('leaves hex runs, slugs, identifiers and paths whole', () => {
    kept('git log a94a8fe5ccb19ba61c4c0873d391e987982fbbd3 and A94A8FE5CCB19BA61C4C0873D391E987982FBBD3');
    kept('run 1e6057c7-8da1-4d81-bcdc-c265c919f343 sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08');
    kept('git switch task-fix-the-header-of-the-palette-page-2');
    kept('open src/components/TicketPanelView2.tsx');
    kept('/private/tmp/claude-501/s/675830817566/scratchpad/glance/run-check.json');
    kept('cat node_modules/@fontsource-variable/geist-mono/LatinExtended2.css');
    kept('useGlancesForTheOpenTicket');
  });
  it('hides a random piece inside a path, keeping the path around it', () => {
    expect(mask('cat /etc/keys/9fQ2xLmP7wRtZb4KcVn8sHjD3aYe/id')).toBe(`cat /etc/keys/${MASK}/id`);
  });
});

describe('masking: what stays readable', () => {
  it('keeps counts, files and tools whose names hold a secret word', () => {
    for (const text of ['tokens: 1.2M', 'tokens.ts:12', 'credentials.md: done', 'tokenizer=fast', 'const tokenCount = 3', 'tokens.css: --muted', 'secretsManager.ts:4']) kept(text);
  });
  it('keeps commit hashes, paths and plain words', () => {
    kept('git diff --stat 46563d7 HEAD; cat src/components/palette.tsx');
    kept('The task-example branch is ready and the tests pass.');
    kept('ssh git@github.com and cat /etc/passwd');
    kept('cd $PWD && ls');
  });
  it('hides several secrets on one line', () => {
    const out = mask(`GH_TOKEN=${GH} curl -H "Authorization: Bearer ${JWT}" && echo ${SK} ${AWS} ${SLACK}`);
    for (const secret of [GH, JWT, SK, AWS, SLACK]) expect(hides(out, secret)).toBe(true);
    expect(out).toContain(`GH_TOKEN=${MASK}`);
  });
});

describe('masking: forms written on several lines, in config files and in other syntaxes', () => {
  it('puts the text on one line and hides YAML values on the next line or in a list', () => {
    expect(mask(`api_token:\n  ${SECRET}`)).toBe(`api_token: ${MASK}`);
    expect(mask(`client_secret:\n ${SECRET}`)).toBe(`client_secret: ${MASK}`);
    expect(mask(`password:\n  - ${SECRET}`)).toBe(`password: - ${MASK}`);
  });
  it('hides a known key prefix being typed at the very end of the text', () => {
    expect(mask('echo ghp_ZZZZ')).toBe(`echo ghp_${MASK}`);
    kept('echo ghp_ZZ');
  });
  it('hides Windows set and setx, dotted names and SQL IDENTIFIED BY', () => {
    hidden(`setx API_KEY ${SECRET}`);
    hidden(`set API_TOKEN ${SECRET}`);
    kept('set NODE_ENV production');
    hidden(`db.password=${SECRET}`);
    hidden(`helm upgrade app ./chart --set db.password=${SECRET}`);
    hidden(`spring.datasource.password: ${SECRET}`);
    hidden(`CREATE USER app IDENTIFIED BY '${SECRET}';`);
  });
  it('hides XML elements, Ruby and PHP hashes, and encoded quotes, equals and colons', () => {
    expect(mask(`<password>${SECRET}</password> <user>me</user>`)).toBe(`<password>${MASK}</password> <user>me</user>`);
    hidden(`<clientSecret>${SECRET}</clientSecret>`);
    hidden(`:password => "${SECRET}"`);
    hidden(`'password' => '${SECRET}'`);
    hidden(`https://x/?token%3D${SECRET}&page=2`);
    hidden(`password%3A+${SECRET}`);
    hidden(`{&quot;password&quot;:&quot;${SECRET}&quot;}`);
  });
  it('hides what echo or printf feeds to a command that reads a credential on its input', () => {
    hidden(`echo ${SECRET} | gh auth login --with-token`);
    hidden(`echo "${SECRET}" | docker login -u me --password-stdin ghcr.io`);
    hidden(`printf ${SECRET} | sudo -S apt update`);
    kept('echo done | tee log.txt');
  });
  it('hides the password options of openssl, zip, unzip, 7z and htpasswd', () => {
    hidden(`openssl enc -aes-256-cbc -k ${SECRET} -in a`);
    hidden(`openssl rsa -in k.pem -passin pass:${SECRET}`);
    hidden(`openssl pkcs12 -export -pass pass:${SECRET}`);
    hidden(`zip -P ${SECRET} out.zip a`);
    hidden(`unzip -P ${SECRET} out.zip`);
    hidden(`7z a -p${SECRET} out.7z a`);
    hidden(`htpasswd -b .htpasswd admin ${SECRET}`);
  });
  it('hides a Telegram bot token in an address', () => {
    const bot = ['123456789', 'AAH' + 'k'.repeat(30)].join(':');
    expect(mask(`curl https://api.telegram.org/bot${bot}/getMe`)).toBe(`curl https://api.telegram.org/bot${MASK}/getMe`);
  });
});

describe('masking: forms hidden in round 2, kept from coming back', () => {
  it('hides a quoted value after PASSWORD in SQL', () => {
    hidden(`ALTER USER bob WITH PASSWORD '${SECRET}';`);
    hidden(`CREATE USER bob PASSWORD '${SECRET}'`);
    hidden(`SET PASSWORD = '${SECRET}'`);
  });
  it('hides a Twilio key', () => {
    const twilio = `SK${'0a1b2c3d'.repeat(4)}`;
    expect(mask(`key ${twilio} end`)).toBe(`key SK${MASK} end`);
  });
  it('hides the word after password in a sentence, and a line that is only password and a value', () => {
    hidden('Use password tulip42 to log in', 'tulip42');
    expect(mask(`password ${SECRET}`)).toBe(`password ${MASK}`);
    for (const text of ['The password is required here.', 'Fill the password field.', 'The password prompt shows.']) kept(text);
  });
  it('leaves a redirection from a file readable', () => {
    kept('gh auth login --with-token < token.txt');
  });
});

describe('masking: values and sentences that are no secret', () => {
  it('keeps plain values after a secret name: numbers, true, false, none, null, yes, no', () => {
    for (const text of ['session: 2', 'signature: none', 'Set auth: true', 'password: null', 'cookie=no', 'token: false', 'session_timeout=30']) kept(text);
  });
  it('keeps prose that says something about a password, and machine learning', () => {
    kept('The password is required here.');
    kept('The password is stored in the vault.');
    kept('machine learning login page');
    kept('the machine login prompt');
  });
});

describe('masking: calibration of the generic rule', () => {
  // A small seeded generator, so the table is the same on every run.
  let seed = 7;
  const next = (): number => {
    seed = (seed * 1103515245 + 12345) % 2147483648;
    return seed / 2147483648;
  };
  const LETTERS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ';
  const ALPHABETS: Record<string, string> = {
    base62: `${LETTERS}${LETTERS.toLowerCase()}0123456789`,
    base64: `${LETTERS}${LETTERS.toLowerCase()}0123456789+/`,
    base36: `${LETTERS.toLowerCase()}0123456789`,
    base32: `${LETTERS}234567`,
  };
  const key = (alphabet: string, length: number): string => Array.from({ length }, () => alphabet.charAt(Math.floor(next() * alphabet.length))).join('');

  // Measured on 500 keys a cell: from 24 characters at most 1 in 500 escapes; at 20, at most 4 in 500 (base64 cut by
  // its `/` into short pieces). The test asks 98 in 100 at 20 and 99 in 100 from 24, on 200 keys a cell.
  for (const [family, alphabet] of Object.entries(ALPHABETS)) {
    for (const length of [20, 24, 32, 40]) {
      it(`hides random ${family} keys of ${length} characters`, () => {
        let shown = 0;
        for (let i = 0; i < 200; i++) {
          const k = key(alphabet, length);
          if (!hides(mask(`value ${k} end`), k.slice(0, 8)) || !hides(mask(`value ${k} end`), k.slice(-8))) shown += 1;
        }
        expect(shown).toBeLessThanOrEqual(length === 20 ? 4 : 2);
      });
    }
  }

  it('keeps names, slugs, digests, identifiers, paths and versions', () => {
    for (const text of [
      'rendersTheGalleryWith60Cards',
      'class HTTP2ConnectionPoolManagerV3',
      'it masksAwsSecretsIn2Layers',
      'readsTheRunDetailEvery8Seconds',
      'XMLHttpRequestUpload2Handler',
      'getElementsByClassName',
      'MAX_RETRIES_FOR_UPLOAD_2',
      'foundry/task-some-words-softwar-5b462fc41a436657',
      'a94a8fe5ccb19ba61c4c0873d391e987982fbbd3',
      '9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08',
      '1e6057c7-8da1-4d81-bcdc-c265c919f343',
      'src/components/TicketPanelView2.tsx',
      '@fontsource-variable/geist-mono@5.3.0',
      'node_modules/.pnpm/react-dom@19.3.1_react@19.3.1/node_modules',
      'feature/JIRA-1234-fix-login-page',
      'ghcr.io/acme/app:sha-5b462fc',
      'v1beta2/projects/my-project-123/locations',
      'utm_source=newsletter_2024',
    ]) {
      kept(text);
    }
  });
});

describe('masking: speed', () => {
  it('stays linear on 200,000 characters of repeats', () => {
    for (const unit of ['a=', 'mysql', 'X-a', 'password=', '--password ', 'echo ', '<a>', 'set ', 'machine ']) {
      const text = unit.repeat(Math.ceil(200_000 / unit.length));
      const started = performance.now();
      mask(text);
      expect(performance.now() - started, unit).toBeLessThan(100);
    }
  });
  it('stays quick on a single line of 100,000 characters', () => {
    const started = performance.now();
    mask('a'.repeat(100_000));
    mask(`x${'tokenA1'.repeat(15_000)}`);
    mask(`${'key=val '.repeat(12_000)}`);
    mask(`mysql ${'a '.repeat(50_000)}`);
    expect(performance.now() - started).toBeLessThan(300);
  });
});

describe('cutting a line', () => {
  it('cuts with an ellipsis, on a space when one is close', () => {
    expect(cut('short', 10)).toBe('short');
    expect(cut('one two three four five', 12)).toBe('one two…');
    expect(cut('x'.repeat(50), 10)).toBe(`${'x'.repeat(9)}…`);
  });
  it('never splits a mask or a character in two', () => {
    expect(cut(`${'x'.repeat(30)}${MASK}${'y'.repeat(30)}`, 32)).toBe(`${'x'.repeat(30)}…`);
    expect(cut(`${'x'.repeat(8)}😀${'y'.repeat(10)}`, 10)).toBe(`${'x'.repeat(8)}…`);
  });
  it('keeps the end from a sentence start when it cuts at the front', () => {
    const text = `${'Older words here. '.repeat(30)}Now I open the page. Then I store the picture.`;
    const end = cutStart(text, 60);
    expect(end.startsWith('…')).toBe(true);
    expect(end.endsWith('Then I store the picture.')).toBe(true);
    expect(end.length).toBeLessThanOrEqual(60);
    expect(cutStart('short', 60)).toBe('short');
    expect(cutStart(`${'y'.repeat(30)}${MASK}${'z'.repeat(10)}`, 12)).toBe(`…${'z'.repeat(10)}`);
  });
});
