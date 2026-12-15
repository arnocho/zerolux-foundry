// The console's pages. The flow is the first screen; the others are a click away in the top bar.
// The page is kept in the address after the `#`, so a reload stays on it and the browser's back button works.

export type Page = 'flow' | 'operations' | 'rights' | 'quality';

export const PAGES: readonly { id: Page; label: string }[] = [
  { id: 'flow', label: 'Flow' },
  { id: 'operations', label: 'Operations' },
  { id: 'rights', label: 'Rights' },
  { id: 'quality', label: 'Quality' },
];

/** The page an address names after its `#`: the flow for anything else. */
export function pageOf(hash: string): Page {
  const name = hash.replace(/^#\/?/, '').toLowerCase();
  return PAGES.find((p) => p.id === name)?.id ?? 'flow';
}

/** What goes after the `#` for a page: nothing for the flow, so its address stays the plain one. */
export function hashOf(page: Page): string {
  return page === 'flow' ? '' : `#${page}`;
}
