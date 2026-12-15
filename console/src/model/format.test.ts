import { describe, expect, it } from 'vitest';
import { duration, isBranchName, repositoryAddress } from './format';

describe('the address of a repository to add', () => {
  it('takes owner/repository as GitHub writes it', () => {
    expect(repositoryAddress(' acme/palette-lab ')).toBe('https://github.com/acme/palette-lab');
    expect(repositoryAddress('acme/docs.site')).toBe('https://github.com/acme/docs.site');
    expect(repositoryAddress('acme/.github')).toBe('https://github.com/acme/.github');
    expect(repositoryAddress('team_corp/app')).toBe('https://github.com/team_corp/app');
  });
  it("takes the page's address, with or without .git, a last slash or what follows a ? or a #", () => {
    expect(repositoryAddress('https://github.com/acme/palette-lab')).toBe('https://github.com/acme/palette-lab');
    expect(repositoryAddress('https://github.com/acme/palette-lab.git')).toBe('https://github.com/acme/palette-lab');
    expect(repositoryAddress('https://github.com/acme/palette-lab/')).toBe('https://github.com/acme/palette-lab');
    expect(repositoryAddress('HTTPS://GitHub.com/acme/palette-lab')).toBe('https://github.com/acme/palette-lab');
    expect(repositoryAddress('https://github.com/acme/palette-lab?tab=readme#top')).toBe('https://github.com/acme/palette-lab');
  });
  it('refuses another host, another scheme, a login and a page inside the repository', () => {
    expect(repositoryAddress('https://gitlab.com/acme/palette-lab')).toBeNull();
    expect(repositoryAddress('https://github.com.evil.example/acme/palette-lab')).toBeNull();
    expect(repositoryAddress('http://github.com/acme/palette-lab')).toBeNull();
    expect(repositoryAddress('https:github.com/acme/palette-lab')).toBeNull();
    expect(repositoryAddress('https://ｇｉｔｈｕｂ.com/acme/palette-lab')).toBeNull();
    expect(repositoryAddress('git@github.com:acme/palette-lab.git')).toBeNull();
    expect(repositoryAddress('file:///etc/passwd')).toBeNull();
    expect(repositoryAddress('https://someone:secret@github.com/acme/palette-lab')).toBeNull();
    expect(repositoryAddress('https://github.com/acme/palette-lab/issues/3')).toBeNull();
  });
  it('never lets an address resolve to another repository than the one written', () => {
    expect(repositoryAddress('https://github.com/acme/repo/tree/main/../../../../evil/x')).toBeNull();
    expect(repositoryAddress('https://github.com/acme/repo\\..\\x')).toBeNull();
    expect(repositoryAddress('https://github.com/acme/re\tpo')).toBeNull();
    expect(repositoryAddress('acme/re\npo')).toBeNull();
    expect(repositoryAddress('https://github.com/acme/%2e%2e')).toBeNull();
  });
  it('refuses what names no repository', () => {
    expect(repositoryAddress('')).toBeNull();
    expect(repositoryAddress('palette-lab')).toBeNull();
    expect(repositoryAddress('gitlab.com/acme')).toBeNull();
    expect(repositoryAddress('github.com/acme/palette-lab')).toBeNull();
    expect(repositoryAddress('/path/to/my-repo')).toBeNull();
    expect(repositoryAddress('../palette-lab')).toBeNull();
    expect(repositoryAddress('acme/..')).toBeNull();
    expect(repositoryAddress('acme/.git')).toBeNull();
    expect(repositoryAddress('acme/repo.git.git')).toBeNull();
    expect(repositoryAddress('acme/pal ette')).toBeNull();
    expect(repositoryAddress('https://github.com/acme')).toBeNull();
    expect(repositoryAddress('-/x')).toBeNull();
    expect(repositoryAddress('_/x')).toBeNull();
    expect(repositoryAddress('acme-/x')).toBeNull();
    expect(repositoryAddress(`${'a'.repeat(40)}/x`)).toBeNull();
    expect(repositoryAddress(`acme/${'x'.repeat(101)}`)).toBeNull();
  });
});

describe('the name of a base branch', () => {
  it('takes the names branches have', () => {
    for (const name of ['main', 'develop', 'release/2.4', 'feature/new_home-page', 'v1.0']) expect(isBranchName(name)).toBe(true);
  });
  it('refuses what git could take for an option or a path trick', () => {
    for (const name of ['', '-b', '--upload-pack=x', 'a b', 'a..b', '../main', 'main/', 'main.', 'a//b', 'a/.b', 'main.lock', 'x~1', 'a:b', 'a\nb', 'x'.repeat(201)]) {
      expect(isBranchName(name)).toBe(false);
    }
  });
});

describe('a length of time in the live glance', () => {
  it('says seconds, then minutes and seconds, then hours and minutes', () => {
    expect(duration(0)).toBe('0 s');
    expect(duration(38_900)).toBe('38 s');
    expect(duration(63_000)).toBe('1 min 03 s');
    expect(duration(59 * 60_000 + 59_999)).toBe('59 min 59 s');
    expect(duration(65 * 60_000)).toBe('1 h 05 min');
    expect(duration(26 * 3_600_000)).toBe('26 h 00 min');
  });
  it('says nothing for a length that is none', () => {
    expect(duration(-1)).toBe('');
    expect(duration(Number.NaN)).toBe('');
  });
});
