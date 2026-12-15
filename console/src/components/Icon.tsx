const PATHS = {
  search: 'M7 12.5a5.5 5.5 0 1 0 0-11 5.5 5.5 0 0 0 0 11ZM11 11l3.5 3.5',
  plus: 'M8 3v10M3 8h10',
  moon: 'M13.5 9.5A5.8 5.8 0 0 1 6.5 2.5a5.8 5.8 0 1 0 7 7Z',
  sun: 'M8 10.8a2.8 2.8 0 1 0 0-5.6 2.8 2.8 0 0 0 0 5.6ZM8 1.5v1.3M8 13.2v1.3M1.5 8h1.3M13.2 8h1.3M3.4 3.4l.9.9M11.7 11.7l.9.9M3.4 12.6l.9-.9M11.7 4.3l.9-.9',
  close: 'M4 4l8 8M12 4l-8 8',
  foldRight: 'M9.5 4.5 13 8l-3.5 3.5M3 3v10M13 8H6',
  foldLeft: 'M6.5 4.5 3 8l3.5 3.5M13 3v10M3 8h7',
  out: 'M6 3.5h6.5V10M12.5 3.5l-9 9',
  stop: 'M4.5 4.5h7v7h-7z',
  play: 'M5 3.5v9l7.5-4.5L5 3.5Z',
  send: 'M2.5 8h10M8.5 4l4 4-4 4',
  check: 'M3.5 8.5l3 3 6-7',
  pick: 'M5 6.5 8 3.5l3 3M5 9.5l3 3 3-3',
  back: 'M13 8H3M7 4 3 8l4 4',
  pause: 'M5.5 3.5v9M10.5 3.5v9',
  replay: 'M2 8a6 6 0 1 0 6-6 6.5 6.5 0 0 0-4.5 1.83L2 5.33M2 2v3.33h3.33',
  wide: 'M3 6V3h3M10 3h3v3M13 10v3h-3M6 13H3v-3',
  narrow: 'M6 3v3H3M13 6h-3V3M10 13v-3h3M3 10h3v3',
  gallery: 'M2.5 3.5h11v9h-11zM2.5 10.5l3-3 3 3 1.5-1.5 3.5 3.5M10.25 6.75a.75.75 0 1 0 0-.01',
} as const;

export type IconName = keyof typeof PATHS;

export function Icon({ name }: { name: IconName }) {
  return (
    <svg className="i" viewBox="0 0 16 16" aria-hidden="true">
      <path d={PATHS[name]} />
    </svg>
  );
}
