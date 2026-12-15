// Masking of what agents write, before any screen shows it. Pure functions, tested.
//
// The threat: a well-meaning agent echoes a credential by accident, in a command or a sentence, while the console is on
// a shared screen, in a demo or a recorded video. It is not an adversary who crafts text to dodge the filter: letters
// that look alike from other alphabets, combining accents and deliberate obfuscation are out of scope. What matters
// is the realistic forms: shell commands, config files, headers, addresses, the usual command-line tools and key shapes.
//
// This is a best effort, not a guarantee. It works in layers: the text is first made plain (one line, no invisible
// characters, one form per character, the few encodings agents echo decoded), then known key shapes, headers, the
// password options of known tools and names that say secret are masked, then prose such as "the password is", and last
// a generic rule hides runs whose characters change class as often as random keys do. When a rule is unsure it hides:
// a word hidden for nothing costs less than a secret shown. Every pattern costs time in proportion to the text: names
// are found first and their value read after, scans are bounded, and nothing is nested.

/** What stands in for the secret part of a text. */
export const MASK = '•••';

/**
 * A value as a shell, a header or a JSON text writes it: inside quotes escaped for a shell (`\"…\"`), inside quotes (to
 * the closing one, or to the end of the text), or bare up to a space, a quote, or the `;` or `&` that ends it.
 */
const VALUE = String.raw`(?:\\"[^"]*?(?:\\"|$)|"(?:[^"\\]|\\.)*(?:"|$)|'[^']*(?:'|$)|\`[^\`]*(?:\`|$)|[^\s"'\`;&]+)`;
const VALUE_HERE = new RegExp(VALUE, 'y');
/** An Authorization value with its scheme, or a cookie with all its pairs. */
const HEADER_VALUE_HERE = new RegExp(String.raw`(?:(?:Bearer|Basic|Token|Digest|Negotiate)[ ]+)?${VALUE}(?:;[ ]*[^\s;"'\`&]+){0,20}`, 'iy');
/** An XML element's text, up to its closing tag. */
const ELEMENT_TEXT_HERE = /[^<]+/y;
/**
 * The value of a flag or of `set NAME`: a redirection from a file (`--with-token < token.txt`) is none and reads as it
 * is, and `set PASSWORD = 'v'` leaves its `=` to the rule for names, which hides the quoted value after it.
 */
const OPTION_VALUE_HERE = new RegExp(String.raw`(?![<>|=])${VALUE}`, 'y');

/** Values that are no secret whatever the name says: `session: 2`, `signature: none`, `auth: true`. */
const PLAIN_VALUE = /^["'\\]*(?:true|false|none|null|nil|yes|no|on|off|accepted|enabled|disabled|required|optional|empty|missing|valid|invalid|expired|-?\d+(?:[.,]\d+)?[kmb%]?)["'\\]*$/i;

/** The endings of a name that holds a secret, its words written together: `secret_access_key` ends in `secretaccesskey`. */
const SECRET_ENDINGS = new Set([
  'token',
  'secret',
  'secrets',
  'password',
  'passwords',
  'passwd',
  'pass',
  'pwd',
  'pw',
  'passphrase',
  'apikey',
  'privatekey',
  'credential',
  'credentials',
  'auth',
  'authkey',
  'cookie',
  'cookies',
  'session',
  'sig',
  'signature',
  'accountkey',
  'accesskey',
  'secretaccesskey',
]);
const LONG_ENDINGS = [...SECRET_ENDINGS].filter((ending) => ending.length >= 6);

/** The words of a name: `GH_TOKEN` gives gh, token; `tokenCount` gives token, count; `db.password` gives db, password. */
function wordsOf(name: string): string[] {
  return name
    .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
    .replace(/([A-Z]+)([A-Z][a-z])/g, '$1 $2')
    .split(/[\s_.:-]+/)
    .filter((w) => w.length > 0)
    .map((w) => w.toLowerCase());
}

/**
 * True when a name says it holds a secret: its last word, or its last two or three words together, is such an ending,
 * or its last word ends with a long one (`PGPASSWORD`). `tokenCount`, `tokenizer`, `tokens` and `tokens.ts` do not.
 */
function secretName(name: string): boolean {
  const words = wordsOf(name);
  for (let n = 1; n <= 3 && n <= words.length; n++) if (SECRET_ENDINGS.has(words.slice(-n).join(''))) return true;
  const last = words.at(-1) ?? '';
  return LONG_ENDINGS.some((ending) => last.endsWith(ending));
}

/**
 * Finds each `candidate` (a name and its separator, never its value, so a long text costs one pass), and when `decide`
 * says so, masks the value that follows it. A value that is plainly no secret stays.
 */
function maskAfter(text: string, candidate: RegExp, decide: (m: RegExpExecArray) => boolean, value: RegExp = VALUE_HERE): string {
  const find = new RegExp(candidate.source, candidate.flags.includes('g') ? candidate.flags : `${candidate.flags}g`);
  let out = '';
  let from = 0;
  for (let m = find.exec(text); m; m = find.exec(text)) {
    if (m[0].length === 0) {
      find.lastIndex += 1;
      continue;
    }
    const end = m.index + m[0].length;
    if (!decide(m)) continue;
    value.lastIndex = end;
    const v = value.exec(text);
    if (!v || v[0].length === 0 || PLAIN_VALUE.test(v[0])) continue;
    out += `${text.slice(from, end)}${MASK}`;
    from = end + v[0].length;
    find.lastIndex = from;
  }
  return out + text.slice(from);
}

/** Known key prefixes; the prefix stays readable, so the reader still knows what kind of key was there. */
const PREFIXES: readonly [prefix: string, body: string, min: number][] = [
  [String.raw`gh[pousr]_|github_pat_`, '[A-Za-z0-9_]', 8],
  ['npm_', '[A-Za-z0-9]', 16],
  ['glpat-', '[A-Za-z0-9_-]', 10],
  ['hf_', '[A-Za-z0-9]', 16],
  ['AIza', '[A-Za-z0-9_-]', 20],
  ['(?:sk|rk|pk)_(?:live|test)_', '[A-Za-z0-9]', 10],
  ['sk-', '[A-Za-z0-9_-]', 16],
  ['xox[a-z]-|xapp-', '[A-Za-z0-9-]', 8],
];
const PREFIXED = PREFIXES.map(([prefix, body, min]) => new RegExp(String.raw`\b(${prefix})${body}{${min},}`, 'g'));
/** A key being typed: a known prefix and four characters or more at the very end of the text. */
const PREFIXED_AT_END = PREFIXES.map(([prefix, body]) => new RegExp(String.raw`\b(${prefix})${body}{4,}$`));
const PREFIXED_TEST = PREFIXES.map(([prefix, body, min]) => new RegExp(String.raw`\b(?:${prefix})${body}{${min},}`));

/** A bounded stretch of one command, so a scan from a tool's name never runs to the end of a long text. */
const SAME_COMMAND = '[^;&|]{0,300}?';

/** The password options of known tools: `mysql -psecret`, `docker login -p secret`, `zip -P secret`, `7z a -psecret`. */
const TOOL_OPTIONS: readonly RegExp[] = [
  new RegExp(String.raw`(\b(?:mysql|mariadb|mysqldump|mongo|mongosh|mongodump|sshpass|docker[ ]+login|podman[ ]+login)\b${SAME_COMMAND}[ ]-p)[ ]?(?=[^\s-])${VALUE}`, 'g'),
  new RegExp(String.raw`(\bredis-cli\b${SAME_COMMAND}[ ]-a[ ]+)${VALUE}`, 'g'),
  new RegExp(String.raw`(\bopenssl\b${SAME_COMMAND}[ ]-k[ ]+)${VALUE}`, 'g'),
  new RegExp(String.raw`((?<![\w-])-pass(?:in|out)?[ ]+pass:)${VALUE}`, 'g'),
  new RegExp(String.raw`(\b(?:un)?zip\b${SAME_COMMAND}[ ]-P[ ]?)${VALUE}`, 'g'),
  new RegExp(String.raw`(\b7z[az]?\b${SAME_COMMAND}[ ]-p)(?=\S)${VALUE}`, 'g'),
  // `gh secret set NAME --body x`, `secrets put`, `kv put`: the value given on the command line.
  new RegExp(String.raw`(\b(?:secrets?[ ]+(?:set|put)|kv[ ]+put)\b${SAME_COMMAND}[ ](?:--value|--body|-b)(?:=|[ ]+))${VALUE}`, 'g'),
  new RegExp(String.raw`(\baws[ ]+configure[ ]+set[ ]+[\w.]*(?:secret|key|token)[\w.]*[ ]+)${VALUE}`, 'gi'),
  // `curl -u user:pass`: a login and its password.
  new RegExp(String.raw`((?<![\w-])(?:-u|--user)(?:=|[ ]+))(?=["'\`]?[^\s"'\`]*:)${VALUE}`, 'g'),
  // `htpasswd -b file user password`: the last word.
  new RegExp(String.raw`(\bhtpasswd(?:[ ]+-[A-Za-z]*b[A-Za-z]*)(?:[ ]+-[A-Za-z]+){0,4}[ ]+[^\s]+[ ]+[^\s]+[ ]+)${VALUE}`, 'g'),
  // `IDENTIFIED BY 'x'` in SQL.
  new RegExp(String.raw`(\bIDENTIFIED[ ]+(?:WITH[ ]+\w+[ ]+)?BY[ ]+(?:PASSWORD[ ]+)?)${VALUE}`, 'gi'),
];

/** A value fed on standard input to something that takes a credential: what `echo` or `printf` prints goes. */
const PIPED = new RegExp(
  String.raw`(\b(?:echo|printf)(?:[ ]+-[neE]+)*[ ]+)((?:"(?:[^"\\]|\\.)*"|'[^']*'|[^\s|;&]+)(?:[ ]+(?:"(?:[^"\\]|\\.)*"|'[^']*'|[^\s|;&]+)){0,5})(?=[ ]*\|[^|;&]{0,200}?(?:--with-token|--password-stdin|--password-from-stdin|--stdin|\bsudo(?:[ ]+-[A-Za-z]+)*[ ]+-[A-Za-z]*S))`,
  'g',
);

/** Headers given to a client, as an option or on a line of their own, that carry a credential. */
const HEADER = /(?<![\w-])((?:Proxy-)?Authorization|Set-Cookie|Cookie|X-[A-Za-z0-9-]{1,60})(?:\\?["'])?[ ]*[:=][ ]*/gi;
const BEARER = /(?<![\w-])Bearer[ ]+/gi;

/** A name and its separator: `name=`, `name: `, `"name": `, `{\"name\":`, `:name => `, `'name' => `, `name:` then a YAML item. */
const SEPARATOR = String.raw`(?:\\?["'])?[ ]*(?:=>|[:=])[ ]*(?:-[ ]+)?`;
const ASSIGNMENT = new RegExp(String.raw`(?<![\w./-])([A-Za-z_][\w.-]{0,100})${SEPARATOR}`, 'g');
/** `--name value` and `--name=value`, and `set NAME value`, `setx NAME value`. */
const FLAG = /(?<![\w-])--?([A-Za-z_][\w.-]{0,100})(?:=|[ ]+)/g;
const SET = /\bsetx?[ ]+([A-Za-z_][\w.]{0,100})[ ]+/gi;
/** An XML element whose tag says secret: `<password>x</password>`. */
const ELEMENT = /<([A-Za-z_][\w.:-]{0,60})(?:[ ][^<>]{0,200})?>/g;

/** Words that follow "password" in a sentence and are no password: `the password is required`, `password reset`. */
const NOT_A_PASSWORD = 'is|was|are|field|form|prompt|reset|manager|and|or|for|the|to|of|in|on|input|box|change|policy|hash|must|should|will|with|from|again|protected|required|wrong|correct|missing|empty|set|valid|invalid';
/** Prose: "the password is x" hides x; "the token is x" hides it when it looks like a key. */
const PROSE_PASSWORD = new RegExp(String.raw`\b((?:password|passphrase)[ ]+is[ ]+)(?!(?:${NOT_A_PASSWORD}|a|an|not|now|still|stored|saved|kept|in)\b)(["']?)([^\s"'\`,;]+?)([.,;]?(?=\s|$|["']))`, 'gi');
const PROSE_KEY = /\b((?:token|secret|key)[ ]+is[ ]+)(["']?)([^\s"'`,;]+?)([.,;]?(?=\s|$|["']))/gi;
/** A `.netrc` entry, which has its shape: `machine host login me password p`. */
/**
 * `password` then a word that is not one of the words above: `Use password v to log in`, a line `password v`, SQL's
 * `WITH PASSWORD 'v'`. Case does not matter.
 */
const PASSWORD_WORD = new RegExp(String.raw`\b(?:password|passwd)[ ]+(?!(?:${NOT_A_PASSWORD})\b|[•=:])`, 'gi');
const NETRC = /\b(machine[ ]+\S+|default)((?:[ ]+(?:login|account|port)[ ]+\S+){0,3})[ ]+password[ ]+(\S+)/g;

const looksLikeKey = (word: string): boolean => /[0-9]/.test(word) || (/[a-z]/.test(word) && /[A-Z]/.test(word));

/** True for the login part of an address that is a credential: one with a password, or one shaped like a key. */
function secretLogin(login: string): boolean {
  return login.includes(':') || PREFIXED_TEST.some((rule) => rule.test(login)) || randomPiece(login);
}

// ---------------------------------------------------------------------------------------------------------------
// The generic rule

/**
 * The pieces a word is made of: a capital and its lower-case letters, a run of capitals, a run of digits. Words and
 * identifiers have long pieces (`renders`, `Gallery`, `60`); random keys change class about every other character.
 */
const PIECES = /[A-Z]?[a-z]+|[A-Z]+(?![a-z])|[0-9]+/g;

/** The share of vowels among the letters of a text: about 0.4 in words of most languages written in Latin letters, about 0.2 in random letters. */
function vowelShare(text: string): number {
  const letters = text.replace(/[^A-Za-z]/g, '');
  return letters.length === 0 ? 1 : (letters.match(/[aeiouy]/gi)?.length ?? 0) / letters.length;
}

/**
 * True for a piece of text (no separators in it) that reads as random rather than as words. Calibrated on the table in
 * mask.test.ts. Where random keys and names overlap, the choice is written next to the rule.
 * - Lower and upper case: random when its pieces average under 3.3 characters, or when it has few vowels. camelCase
 *   names sit at 3.5 and more (`rendersTheGalleryWith60Cards` 4.7); a name made of one- and two-letter words, or of
 *   acronyms with few vowels, would be hidden.
 * - Lower case and digits: random with three runs of digits, two in 16 characters, or few vowels. Words with a version
 *   (`python311`, `v1beta2`) have one run or are short. A long name with two numbers (`claude3opus20240229`) is hidden.
 *   Hex only is never random: a digest cannot be told from a secret, and digests are far more common on screen.
 * - Upper case and digits: random from 16 characters, or when a quarter of it is digits. Constants put `_` between
 *   their words, so a long capital word with a digit is a base32 key far more often than a name: this side hides.
 * - All capitals, 16 or more with few vowels: random (a base32 key with no digit). All lower case or all digits: never.
 *   A word or a number cannot be told from a key.
 */
function randomPiece(text: string): boolean {
  if (text.length < 2 || /^[0-9a-f]+$/i.test(text)) return false;
  const lower = /[a-z]/.test(text);
  const upper = /[A-Z]/.test(text);
  const digits = /[0-9]/.test(text);
  if (lower && upper) return text.length / (text.match(PIECES)?.length ?? 1) < 3.3 || (text.length >= 16 && vowelShare(text) < 0.22);
  if (lower && digits) {
    const digitRuns = text.match(/[0-9]+/g)?.length ?? 0;
    return digitRuns >= 3 || (digitRuns >= 2 && text.length >= 16) || (text.length >= 12 && vowelShare(text) < (text.length >= 16 ? 0.3 : 0.25));
  }
  if (upper && digits) return text.length >= 16 || (text.match(/[0-9]/g)?.length ?? 0) / text.length >= 0.25;
  // All capitals: a long run with few vowels is a base32 key; capitals with vowels are a shouted word.
  return upper && !lower && !digits && text.length >= 16 && vowelShare(text) < 0.35;
}

/** A run of the characters random keys and base64 are made of. */
const RUN = /[A-Za-z0-9+/=_-]{20,}/g;

/**
 * Masks the random parts of a run. Base64 with a `+` or its padding is hidden whole when it mixes cases: nobody reads a
 * blob. Otherwise the run is cut at `/`, `_`, `-` and `=`, and each stretch of random parts that is long or most of the
 * run is hidden: `src/components/TicketPanelView2` and `task-some-words-5b462fc41a436657` stay, a key goes.
 */
function maskRun(run: string): string {
  if (/\+|={1,2}$/.test(run)) return /[a-z]/.test(run) && /[A-Z]/.test(run) ? MASK : run;
  const parts = run.split(/([/_=-]+)/);
  const random = parts.map((part, i) => i % 2 === 0 && randomPiece(part));
  // The shape of an AWS secret key: 40 characters, both cases and digits, `/` allowed. One random part in it is enough.
  if (/^[A-Za-z0-9/]{40}$/.test(run) && /[a-z]/.test(run) && /[A-Z]/.test(run) && /[0-9]/.test(run) && random.some(Boolean)) return MASK;
  let out = '';
  // A stretch of random parts is hidden when it is long, or when it is most of the run: a key cut by `-` or `_`.
  const total = parts.filter((_, i) => i % 2 === 0).join('').length;
  for (let i = 0; i < parts.length; ) {
    if (!random[i]) {
      out += parts[i] ?? '';
      i += 1;
      continue;
    }
    let j = i;
    let length = 0;
    // A part of one or two characters between random ones neither breaks the stretch nor counts in it.
    let last = i;
    while (j < parts.length && (random[j] || ((parts[j] ?? '').length <= 2 && random[j + 2]))) {
      if (random[j]) {
        length += (parts[j] ?? '').length;
        last = j;
      }
      j += 2;
    }
    out += length >= 16 || (length >= 10 && length >= 0.5 * total) ? MASK : parts.slice(i, last + 1).join('');
    i = last + 1;
  }
  return out;
}

// ---------------------------------------------------------------------------------------------------------------

/** Makes the text plain: one line, no invisible characters, one form per character, the usual encodings of `"`, `=`, `:` decoded. */
function plain(text: string): string {
  return text
    .normalize('NFKC')
    .replace(/\p{Cf}/gu, '')
    .replace(/&quot;|&#0*34;|&#x0*22;/gi, '"')
    .replace(/&apos;|&#0*39;|&#x0*27;/gi, "'")
    .replace(/%22/gi, '"')
    .replace(/%3D/gi, '=')
    .replace(/%3A/gi, ':')
    .replace(/\s+/g, ' ')
    .trim();
}

/** The text on one line with the secret part of every credential found replaced by `•••`. A best effort: see the head of this file. */
export function mask(text: string): string {
  let out = plain(text);

  out = out.replace(/-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|$)/g, MASK);
  // An address can be its own credential: a webhook's path, a Telegram bot's token.
  out = out.replace(/(hooks\.slack\.com\/)[^\s'"`<>]+/gi, `$1${MASK}`);
  out = out.replace(/(discord(?:app)?\.com\/api\/webhooks\/)[^\s'"`<>]+/gi, `$1${MASK}`);
  out = out.replace(/(\/bot)\d{5,}:[A-Za-z0-9_-]{20,}/g, `$1${MASK}`);
  // The login of an address goes only when it carries a password or looks like a key: `ssh://git@host` stays readable.
  out = out.replace(/(:\/\/)([^\s/@'"`]{1,300})@/g, (all: string, scheme: string, login: string) => (secretLogin(login) ? `${scheme}${MASK}@` : all));
  for (const rule of PREFIXED) out = out.replace(rule, `$1${MASK}`);
  for (const rule of PREFIXED_AT_END) out = out.replace(rule, `$1${MASK}`);
  out = out.replace(/\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}/g, `SG.${MASK}`);
  // A Twilio key: `SK` then 32 hex characters.
  out = out.replace(/\bSK[0-9a-fA-F]{32}\b/g, `SK${MASK}`);
  out = out.replace(/\b(?:AKIA|ASIA)[A-Z0-9]{12,}\b/g, MASK);
  // A JSON web token: `eyJ` then at least two dotted parts.
  out = out.replace(/\beyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}(?:\.[A-Za-z0-9_-]*)?/g, MASK);

  out = maskAfter(out, HEADER, (m) => !/^x-/i.test(m[1] ?? '') || /auth|key|token|secret/i.test(m[1] ?? ''), HEADER_VALUE_HERE);
  out = maskAfter(out, BEARER, () => true);
  for (const rule of TOOL_OPTIONS) out = out.replace(rule, `$1${MASK}`);
  out = out.replace(PIPED, `$1${MASK}`);

  out = out.replace(PROSE_PASSWORD, (_all: string, head: string, quote: string, _word: string, tail: string) => `${head}${quote}${MASK}${tail}`);
  out = out.replace(PROSE_KEY, (all: string, head: string, quote: string, word: string, tail: string) => (looksLikeKey(word) ? `${head}${quote}${MASK}${tail}` : all));
  out = out.replace(NETRC, (_all: string, machine: string, fields: string) => `${machine}${fields.replace(/((?:login|account)[ ]+)\S+/g, `$1${MASK}`)} password ${MASK}`);

  out = maskAfter(out, PASSWORD_WORD, () => true);

  out = maskAfter(out, ELEMENT, (m) => secretName(m[1] ?? ''), ELEMENT_TEXT_HERE);
  out = maskAfter(out, SET, (m) => secretName(m[1] ?? ''), OPTION_VALUE_HERE);
  out = maskAfter(out, FLAG, (m) => secretName(m[1] ?? ''), OPTION_VALUE_HERE);
  out = maskAfter(out, ASSIGNMENT, (m) => secretName(m[1] ?? ''));

  return out.replace(RUN, maskRun);
}

/**
 * Cut to `max` characters with an ellipsis. Masking is done before, so a cut cannot reveal half a secret; it still
 * avoids splitting a `•••` or a character written as two code units.
 */
export function cut(text: string, max: number): string {
  if (text.length <= max) return text;
  let end = max - 1;
  const code = text.charCodeAt(end - 1);
  if (code >= 0xd800 && code <= 0xdbff) end -= 1;
  let head = text.slice(0, end);
  if (head.endsWith('•') && text.charAt(end) === '•') head = head.replace(/•+$/, '');
  // A cut close to a space falls on it, so the last word shown is a whole one.
  const space = head.lastIndexOf(' ');
  if (space > end - 20 && space > 0) head = head.slice(0, space);
  return `${head.trimEnd()}…`;
}

/**
 * Keeps the end of a text, `max` characters at most, with an ellipsis in front: the last thing an agent said is the one
 * that matters. The cut falls on the start of a sentence when one is in range, else on a space.
 */
export function cutStart(text: string, max: number): string {
  if (text.length <= max) return text;
  let start = text.length - (max - 1);
  const code = text.charCodeAt(start);
  if (code >= 0xdc00 && code <= 0xdfff) start += 1;
  let tail = text.slice(start);
  if (tail.startsWith('•') && text.charAt(start - 1) === '•') tail = tail.replace(/^•+/, '');
  const sentence = /[.!?]["')\]]?\s+(?=\S)/.exec(tail);
  if (sentence && sentence.index + sentence[0].length < tail.length / 2) {
    tail = tail.slice(sentence.index + sentence[0].length);
  } else {
    const space = tail.indexOf(' ');
    if (space >= 0 && space < 20) tail = tail.slice(space + 1);
  }
  return `…${tail.trimStart()}`;
}
