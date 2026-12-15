import { describe, expect, it } from 'vitest';
import { hashOf, pageOf, PAGES } from './pages';

describe('the pages', () => {
  it('opens on the flow, whatever comes after the # that is no page', () => {
    expect(pageOf('')).toBe('flow');
    expect(pageOf('#')).toBe('flow');
    expect(pageOf('#flow')).toBe('flow');
    expect(pageOf('#something-else')).toBe('flow');
  });
  it('reads the other pages from the address', () => {
    expect(pageOf('#rights')).toBe('rights');
    expect(pageOf('#/quality')).toBe('quality');
    expect(pageOf('#Quality')).toBe('quality');
  });
  it('writes a page back as it reads it, and nothing for the flow', () => {
    expect(hashOf('flow')).toBe('');
    for (const page of PAGES) expect(pageOf(hashOf(page.id))).toBe(page.id);
  });
  it('lists the flow first', () => {
    expect(PAGES.map((p) => p.label)).toEqual(['Flow', 'Operations', 'Rights', 'Quality']);
  });
});
