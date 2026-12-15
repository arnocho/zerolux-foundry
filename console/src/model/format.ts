/** `4 min ago`, `3 h ago`, `2 d ago`: how long since an ISO time. */
export function ago(iso: string | null | undefined, now: number): string {
  return iso ? agoAt(Date.parse(iso), now) : '';
}

/** The same words for a moment in milliseconds; empty when there is none. */
export function agoAt(at: number | null | undefined, now: number): string {
  if (at === null || at === undefined) return '';
  const ms = now - at;
  if (!Number.isFinite(ms)) return '';
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return 'just now';
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 48) return `${h} h ago`;
  return `${Math.round(h / 24)} d ago`;
}

/** `in 4 min`, `in 1 h 35 min`, `in 3 d`: how long until a moment in milliseconds. `any moment now` once it is due. */
export function until(at: number, now: number): string {
  const ms = at - now;
  if (!Number.isFinite(ms)) return '';
  const m = Math.ceil(ms / 60_000);
  if (m <= 0) return 'any moment now';
  if (m < 60) return `in ${m} min`;
  const h = Math.floor(m / 60);
  if (h < 48) return m % 60 === 0 ? `in ${h} h` : `in ${h} h ${String(m % 60).padStart(2, '0')} min`;
  return `in ${Math.round(h / 24)} d`;
}

/** `2m14s`, `1h05m`, `38s`: how long between two ISO times. */
export function took(from: string, to: string | null, now: number): string {
  const ms = (to ? Date.parse(to) : now) - Date.parse(from);
  if (!Number.isFinite(ms) || ms < 0) return '';
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m${String(s % 60).padStart(2, '0')}s`;
  return `${Math.floor(m / 60)}h${String(m % 60).padStart(2, '0')}m`;
}

/** `38 s`, `1 min 03 s`, `1 h 05 min`: a length of time, as the live glance says it. Empty for no length at all. */
export function duration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return '';
  const s = Math.floor(ms / 1000);
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} min ${String(s % 60).padStart(2, '0')} s`;
  return `${Math.floor(m / 60)} h ${String(m % 60).padStart(2, '0')} min`;
}

/** `41k tokens`, `2.8M tokens`. */
export function tokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M tokens`;
  if (n >= 1000) return `${Math.round(n / 1000)}k tokens`;
  return `${n} tokens`;
}

/**
 * A link is shown only when it is plain http or https and carries no login.
 * With a host, it must also point to that very host: a ticket's links go to its project's forge and nowhere else.
 */
export function safeUrl(url: string | null | undefined, host?: string | null): string | null {
  if (!url) return null;
  try {
    const u = new URL(url);
    if (u.protocol !== 'https:' && u.protocol !== 'http:') return null;
    if (u.username || u.password) return null;
    // `host` carries the port when there is one: another port is another server.
    if (host !== undefined && u.host !== host) return null;
    return u.toString();
  } catch {
    return null;
  }
}

/** The page on GitHub that opens a new issue, already filled in. Nothing is created until it is submitted there. */
export function newIssueUrl(repositoryUrl: string | null | undefined, title: string, body: string, label: string): string | null {
  if (!repositoryUrl) return null;
  let u: URL;
  try {
    u = new URL(repositoryUrl);
  } catch {
    return null;
  }
  // Only the host and the path are used, so a login written in the address never reaches the link.
  if ((u.protocol !== 'https:' && u.protocol !== 'http:') || u.host !== 'github.com') return null;
  const path = u.pathname.replace(/\.git$/, '').replace(/\/+$/, '');
  if (!/^\/[\w.-]+\/[\w.-]+$/.test(path)) return null;
  const q = new URLSearchParams({ title, body, labels: label });
  return `https://github.com${path}/issues/new?${q.toString()}`;
}

/**
 * The address of a GitHub repository as the console hands it to the engine, from what a person typed:
 * `owner/repository`, or the address of its page. Null for anything else.
 * The text is matched as it stands and never resolved as an address first, so what is sent is what was read:
 * a login, a backslash, a `..` or a detour through another page cannot change the repository.
 */
export function repositoryAddress(typed: string): string | null {
  const m = /^(?:https:\/\/github\.com\/)?([a-z0-9](?:[-_]?[a-z0-9])*)\/([\w.-]{1,100}?)(?:\.git)?\/?(?:[?#][\x21-\x7e]*)?$/i.exec(typed.trim());
  if (!m) return null;
  const [, owner, name] = m;
  // GitHub's own limits: an owner of 39 characters at most, and no repository named `.`, `..` or `something.git`.
  if (!owner || !name || owner.length > 39 || /^\.+$/.test(name) || /\.git$/i.test(name)) return null;
  return `https://github.com/${owner}/${name}`;
}

/** True when the text can name a branch: plain letters, digits and `. _ - /`, and nothing git could take for an option or a path trick. */
export function isBranchName(text: string): boolean {
  if (text.length > 200 || !/^[A-Za-z0-9_][\w./-]*$/.test(text)) return false;
  return !/\.\.|\/\/|\/\.|\.lock(?:\/|$)|[/.]$/.test(text);
}

/**
 * The address the factory's Slack messages point to, `/console/p/<project id>/needs-you`:
 * which project to show, and whether to open the first ticket that needs someone.
 */
export function landing(pathname: string): { project: string; needsYou: boolean } {
  const m = /^\/console\/p\/([^/]+)(\/needs-you)?(?:\/|$)/.exec(pathname);
  if (!m?.[1]) return { project: 'all', needsYou: false };
  try {
    return { project: decodeURIComponent(m[1]), needsYou: m[2] !== undefined };
  } catch {
    return { project: 'all', needsYou: false };
  }
}
