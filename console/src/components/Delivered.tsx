// What was delivered: the pictures a product check stored of a ticket's change, in the ticket panel and in the Gallery
// of a period's merges. Pictures load from the forge's raw host; each links to its page there.
import { useEffect, useId, useMemo, useRef, useState, type MouseEvent, type ReactElement } from 'react';
import { GALLERY_MAX, useDelivered, useDeliveredMany, type DeliveredRead } from '../api/delivered';
import { useEscape } from '../hooks/useEscape';
import { GALLERY_PERIODS, mergedIn, type GalleryPeriod, type Picture } from '../model/delivered';
import { clockLabel } from '../model/film';
import type { Ticket } from '../model/flow';
import { Icon } from './Icon';

/** "What #46 looks like after the change", with "picture 2 of 2" when there are several. */
function altOf(label: string, index: number, count: number): string {
  const base = `What ${label} looks like after the change`;
  return count > 1 ? `${base}, picture ${index + 1} of ${count}` : base;
}

/** One picture in the panel: a link to its page on the forge, or what to do when it cannot be loaded. */
function Shot({ picture, alt }: { picture: Picture; alt: string }) {
  const [failed, setFailed] = useState(false);
  if (failed) {
    return (
      <div className="dv-shot failed">
        <p>The picture could not be loaded.</p>
        <a href={picture.page} target="_blank" rel="noopener noreferrer">
          See it on GitHub <Icon name="out" />
        </a>
      </div>
    );
  }
  return (
    <a className="dv-shot" href={picture.page} target="_blank" rel="noopener noreferrer">
      <img src={picture.src} alt={alt} loading="lazy" decoding="async" referrerPolicy="no-referrer" onError={() => setFailed(true)} />
    </a>
  );
}

/** "What it looks like" in the ticket panel. Renders nothing when there is nothing to show. */
export function DeliveredSection(props: { ticket: Ticket; repo: string | null }): ReactElement | null {
  const { ticket, repo } = props;
  const read = useDelivered(ticket, repo);
  const titleId = useId();
  if (!read || read.state === 'loading' || read.state === 'none') return null;
  if (read.state === 'error') return <p className="note">The engine did not give the pictures of this ticket.</p>;
  const { pictures, summary, earlier } = read.delivered;
  return (
    <section className="dv" aria-labelledby={titleId}>
      <h3 id={titleId} className="dv-title">
        What it looks like
      </h3>
      <div className={pictures.length > 1 ? 'dv-shots many' : 'dv-shots'}>
        {pictures.map((p, i) => (
          <Shot key={p.src} picture={p} alt={altOf(ticket.label, i, pictures.length)} />
        ))}
      </div>
      {summary && (
        <div className="dv-says">
          <span className="dv-who">The check says</span>
          <p>{summary}</p>
        </div>
      )}
      {earlier && <p className="note">From an earlier round of checks: the last round left no picture.</p>}
    </section>
  );
}

// ---------------------------------------------------------------------------------------------------------------
// The Gallery

const TITLES: Record<GalleryPeriod, string> = {
  today: 'Merged today',
  yesterday: 'Merged yesterday',
  week: 'Merged in the last 7 days',
};
const EMPTY: Record<GalleryPeriod, string> = {
  today: 'Nothing was merged today.',
  yesterday: 'Nothing was merged yesterday.',
  week: 'Nothing was merged in the last 7 days.',
};

const tickets = (n: number): string => (n === 1 ? '1 ticket' : `${n} tickets`);

/** "14:32" for a merge of today or yesterday, "12 Dec 14:32" for one of the week. */
function mergedLabel(iso: string | null, period: GalleryPeriod): string {
  const at = iso ? Date.parse(iso) : NaN;
  if (!Number.isFinite(at)) return '';
  if (period === 'week') return clockLabel(at);
  const d = new Date(at);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

/** The Gallery button and the overlay it opens: the merges of a period with their pictures. */
export function Gallery(props: { tickets: readonly Ticket[]; repos: ReadonlyMap<string, string>; now: number; onOpen: (uid: string) => void }): ReactElement {
  const { repos, now, onOpen } = props;
  const [open, setOpen] = useState(false);
  const [period, setPeriod] = useState<GalleryPeriod>('today');
  const dialog = useRef<HTMLDialogElement>(null);
  const opener = useRef<HTMLButtonElement>(null);
  /** Where the last press on the box began: a press that starts inside and ends on the backdrop does not close it. */
  const pressedOn = useRef<EventTarget | null>(null);

  const merged = useMemo(() => (open ? mergedIn(props.tickets, period, now) : []), [open, props.tickets, period, now]);
  const shown = useMemo(() => merged.slice(0, GALLERY_MAX), [merged]);
  const reads = useDeliveredMany(shown, repos, open);

  // The box lives in the browser's top layer while open: above everything, the page behind it out of reach.
  useEffect(() => {
    const box = dialog.current;
    if (!box) return;
    if (open && !box.open) box.showModal();
    if (!open && box.open) {
      box.close();
      opener.current?.focus();
    }
  }, [open]);

  // Escape closes the Gallery and nothing behind it: neither the open ticket nor a film. Its layer is the top one,
  // since nothing else can open while the box holds the page.
  useEscape(open, () => setOpen(false));

  const show = () => {
    setPeriod('today');
    setOpen(true);
  };

  // A chosen card opens its ticket in the panel: the focus goes to the ticket, not back to the Gallery button. The card
  // loses the focus first, so the browser has nothing to give back when the box closes.
  const choose = (uid: string) => {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
    dialog.current?.close();
    setOpen(false);
    onOpen(uid);
    // The panel draws the ticket after this click; its title, marked for this, is the place to land. When nothing
    // opened (in cinema mode the panel is hidden), the focus goes back to the Gallery button rather than to the page.
    requestAnimationFrame(() => {
      const heading = document.querySelector<HTMLElement>('[data-ticket-heading]');
      heading?.focus();
      if (!heading || document.activeElement !== heading) opener.current?.focus();
    });
  };

  const onBackdrop = (e: MouseEvent<HTMLDialogElement>) => {
    // The box has no padding of its own: a click on the dialog element itself is a click on its backdrop.
    if (e.target === e.currentTarget && pressedOn.current === e.currentTarget) setOpen(false);
  };

  let known = 0;
  let withPicture = 0;
  for (const t of shown) {
    const read = reads.get(t.uid);
    if (read?.state === 'loading') continue;
    known++;
    if (read?.state === 'ready') withPicture++;
  }
  const allKnown = known === shown.length;
  const more = merged.length - shown.length;
  let count = tickets(merged.length);
  if (more > 0) count += `, the ${shown.length} latest shown`;
  if (merged.length > 0 && allKnown) count += `, ${withPicture} with a picture`;

  return (
    <div className="gl-wrap">
      <button ref={opener} type="button" className="btn secondary small" aria-haspopup="dialog" aria-expanded={open} onClick={() => (open ? setOpen(false) : show())}>
        <Icon name="gallery" />
        Gallery
      </button>
      <dialog
        ref={dialog}
        className="gl"
        aria-labelledby="gl-title"
        onPointerDown={(e) => {
          pressedOn.current = e.target;
        }}
        onClick={onBackdrop}
        // Escape is handled by the Escape layer above; whatever closes the box otherwise, the state follows it.
        onCancel={(e) => {
          e.preventDefault();
          setOpen(false);
        }}
        onClose={() => setOpen(false)}
      >
        {open && (
          <div className="gl-frame">
            <div className="gl-head">
              <div className="gl-heading">
                <h2 id="gl-title">{TITLES[period]}</h2>
                {merged.length > 0 && (
                  <p className="gl-count" aria-live="polite">
                    {count}
                  </p>
                )}
              </div>
              <div className="gl-periods" role="group" aria-label="Period">
                {GALLERY_PERIODS.map((p) => (
                  <button key={p.id} type="button" className="btn secondary small" aria-pressed={period === p.id} onClick={() => setPeriod(p.id)}>
                    {p.name}
                  </button>
                ))}
              </div>
              <button type="button" className="btn ghost icon" onClick={() => setOpen(false)} title="Close the gallery (Esc)" aria-label="Close the gallery">
                <Icon name="close" />
              </button>
            </div>
            <div className="gl-body">
              {merged.length === 0 ? (
                <p className="note">{EMPTY[period]}</p>
              ) : (
                <>
                  <ul className="gl-grid">
                    {shown.map((t) => (
                      <li key={t.uid}>
                        <Card
                          ticket={t}
                          read={reads.get(t.uid) ?? null}
                          merged={mergedLabel(t.mergedAt, period)}
                          onChoose={() => choose(t.uid)}
                        />
                      </li>
                    ))}
                  </ul>
                  {more > 0 && <p className="note gl-more">{more === 1 ? '1 more ticket was merged in this period.' : `${more} more tickets were merged in this period.`}</p>}
                </>
              )}
            </div>
          </div>
        )}
      </dialog>
    </div>
  );
}

/** A short name for a card's button: what it is and whether it has a picture, not everything the card shows. */
function cardName(ticket: Ticket, merged: string, read: DeliveredRead | null, failed: boolean): string {
  let picture = 'no picture';
  if (read?.state === 'loading') picture = 'looking for a picture';
  else if (read?.state === 'error') picture = 'the pictures could not be read';
  else if (read?.state === 'ready') {
    const n = read.delivered.pictures.length;
    picture = failed ? 'the picture could not be loaded' : n > 1 ? `with ${n} pictures` : 'with a picture';
  }
  const when = merged ? (merged.includes(' ') ? `merged ${merged}` : `merged at ${merged}`) : 'merged';
  return [ticket.label, ticket.title ?? 'No title', ticket.project, when, picture].join(', ');
}

interface CardProps {
  ticket: Ticket;
  read: DeliveredRead | null;
  merged: string;
  onChoose: () => void;
}

/** One merge: its first picture, what it is, when it was merged, what the check said. The whole card is one button. */
function Card({ ticket, read, merged, onChoose }: CardProps) {
  const [failed, setFailed] = useState<string | null>(null);
  const delivered = read?.state === 'ready' ? read.delivered : null;
  const first = delivered?.pictures[0];
  const count = delivered?.pictures.length ?? 0;

  let tile: ReactElement;
  if (read?.state === 'loading') tile = (
      <span className="gl-tile waiting">
        <span className="sr">Looking for a picture</span>
      </span>
    );
  else if (first && failed === first.src) tile = <span className="gl-tile">Could not be loaded</span>;
  else if (first) {
    tile = (
      <span className="gl-tile shot">
        <img src={first.src} alt="" loading="lazy" decoding="async" referrerPolicy="no-referrer" onError={() => setFailed(first.src)} />
        {count > 1 && (
          <span className="gl-many">
            {count}
            <span className="sr"> pictures</span>
          </span>
        )}
      </span>
    );
  } else if (read?.state === 'error') tile = <span className="gl-tile">Could not be read</span>;
  else tile = <span className="gl-tile">No picture</span>;

  return (
    <button type="button" className="gl-card" aria-label={cardName(ticket, merged, read, failed !== null && failed === first?.src)} onClick={onChoose}>
      {tile}
      <span className="gl-text">
        <span className="gl-top">
          <span className="gl-label">{ticket.label}</span>
          <span className="gl-project">{ticket.project}</span>
          {merged && <time dateTime={ticket.mergedAt ?? undefined}>{merged}</time>}
        </span>
        <span className={ticket.title ? 'gl-name' : 'gl-name none'}>{ticket.title ?? 'No title'}</span>
        {delivered?.summary && <span className="gl-says">{delivered.summary}</span>}
      </span>
    </button>
  );
}
