import { useEffect, useRef, useState, type RefObject } from 'react';
import type { Project } from '../api/live';
import { useEscape } from '../hooks/useEscape';
import type { Ticket } from '../model/flow';
import { newIssueUrl } from '../model/format';
import { PAGES, type Page } from '../model/pages';
import type { Theme } from '../hooks/useTheme';
import { HoldControl } from './Holds';
import { Icon } from './Icon';
import { ProjectPicker } from './ProjectPicker';

interface TopBarProps {
  ready: boolean;
  /** Every project the engine has. */
  projects: Project[];
  project: string;
  onProject: (id: string) => void;
  onProjectAdded: () => void;
  /** The page on screen, and the way to another one. */
  page: Page;
  onPage: (page: Page) => void;
  /** How many tickets need the operator: shown on the way back to the flow, whatever page is on screen. */
  calls: number;
  /** The open ticket, when there is one: a hold can be set on it alone. */
  ticket: Ticket | null;
  /** Reads the factory again at once: after a hold was set. */
  refresh: () => void;
  search: string;
  onSearch: (text: string) => void;
  searchRef: RefObject<HTMLInputElement | null>;
  theme: Theme;
  onTheme: () => void;
}

export function TopBar(props: TopBarProps) {
  const { ready, projects, project, onProject, onProjectAdded, page, onPage, calls, ticket, refresh, search, onSearch, searchRef, theme, onTheme } = props;
  return (
    <header className="topbar">
      <div className="brand">
        <svg className="mark" aria-hidden="true" viewBox="0 0 100 100" width="20" height="20">
          <path d="M16 7H96V28L44 70H69L56 93H4V72L56 30H3Z" fill="currentColor" />
          <path d="M78 70H99L86 93H65Z" fill="#ff570a" />
        </svg>
        zerolux-foundry
      </div>
      <span className="crumb" aria-hidden="true">
        /
      </span>
      <ProjectPicker ready={ready} projects={projects} project={project} onProject={onProject} onAdded={onProjectAdded} />
      <nav className="nav" aria-label="Pages">
        {PAGES.filter((p) => p.id === 'flow' || p.id === 'operations').map((p) => (
          <button key={p.id} type="button" aria-current={p.id === page ? 'page' : undefined} onClick={() => onPage(p.id)}>
            {p.label}
            {p.id === 'flow' && calls > 0 && (
              <span className="count" title={calls === 1 ? '1 ticket needs you' : `${calls} tickets need you`}>
                {calls}
                <span className="sr">{calls === 1 ? ' ticket needs you' : ' tickets need you'}</span>
              </span>
            )}
          </button>
        ))}
        <MorePages page={page} onPage={onPage} />
      </nav>
      <span className="grow" />
      <label className="field">
        <Icon name="search" />
        <span className="sr">Search a ticket</span>
        <input
          ref={searchRef}
          type="search"
          placeholder="Search a ticket"
          value={search}
          onChange={(e) => onSearch(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== 'Escape') return;
            e.stopPropagation();
            onSearch('');
            e.currentTarget.blur();
          }}
        />
        <kbd>⌘K</kbd>
      </label>
      <HoldControl projects={projects} project={project} ticket={ticket} refresh={refresh} />
      {/* A new ticket goes to a project the factory picks issues up on: the others are left out. */}
      <NewTicket projects={projects.filter((p) => p.inFactory !== false)} project={project} />
      <button
        type="button"
        className="btn ghost icon"
        onClick={onTheme}
        title={theme === 'dark' ? 'Switch to the light theme' : 'Switch to the dark theme'}
        aria-label={theme === 'dark' ? 'Switch to the light theme' : 'Switch to the dark theme'}
      >
        <Icon name={theme === 'dark' ? 'sun' : 'moon'} />
      </button>
    </header>
  );
}

/**
 * A new ticket is an issue on the project's repository, with the label the factory watches.
 * The console fills the issue page in and opens it: the issue exists only once it is submitted there.
 */
function NewTicket({ projects, project }: { projects: Project[]; project: string }) {
  const [open, setOpen] = useState(false);
  const [target, setTarget] = useState('');
  const [title, setTitle] = useState('');
  const [body, setBody] = useState('');
  const wrap = useRef<HTMLDivElement>(null);
  const opener = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    const away = (e: PointerEvent) => {
      if (wrap.current && e.target instanceof Node && !wrap.current.contains(e.target)) setOpen(false);
    };
    document.addEventListener('pointerdown', away);
    return () => document.removeEventListener('pointerdown', away);
  }, [open]);
  // Escape closes this box and nothing behind it, and hands the focus back to the button that opened it.
  useEscape(open, () => {
    setOpen(false);
    opener.current?.focus();
  });

  const chosen = projects.find((p) => p.id === target) ?? projects.find((p) => p.id === project) ?? projects[0];
  const url = chosen && title.trim() ? newIssueUrl(chosen.repositoryUrl, title.trim(), body, chosen.label ?? '') : null;
  const noAddress = chosen !== undefined && newIssueUrl(chosen.repositoryUrl, 'x', '', '') === null;

  return (
    <div className="pop-wrap" ref={wrap}>
      <button ref={opener} type="button" className="btn" aria-expanded={open} aria-haspopup="dialog" onClick={() => setOpen((o) => !o)} disabled={projects.length === 0}>
        <Icon name="plus" />
        New ticket
      </button>
      {open && chosen && (
        <div className="pop" role="dialog" aria-label="New ticket">
          {projects.length > 1 && (
            <label>
              Project
              <select value={chosen.id} onChange={(e) => setTarget(e.target.value)}>
                {projects.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}
                  </option>
                ))}
              </select>
            </label>
          )}
          <label>
            Title
            <input type="text" value={title} onChange={(e) => setTitle(e.target.value)} placeholder="What should change" autoFocus />
          </label>
          <label>
            Details
            <textarea value={body} onChange={(e) => setBody(e.target.value)} placeholder="What you expect, and how to tell it is done" />
          </label>
          <p className="note">
            {noAddress
              ? 'This project has no GitHub address the console can open.'
              : chosen.label
                ? `Opens an issue on ${chosen.path}, filled in, with the "${chosen.label}" label set. The ticket exists once you submit it there.`
                : `Opens an issue on ${chosen.path}, filled in. The engine watches no label on this project: add the right one there before you submit.`}
          </p>
          <div className="row">
            <a
              className="btn small"
              href={url ?? undefined}
              aria-disabled={url === null}
              target="_blank"
              rel="noopener noreferrer"
              onClick={() => {
                if (!url) return;
                setOpen(false);
                opener.current?.focus();
              }}
            >
              Open on GitHub
              <Icon name="out" />
            </a>
          </div>
        </div>
      )}
    </div>
  );
}

function MorePages({ page, onPage }: Pick<TopBarProps, 'page' | 'onPage'>) {
  const [open, setOpen] = useState(false);
  const wrap = useRef<HTMLDivElement>(null);
  const opener = useRef<HTMLButtonElement>(null);
  const pages = PAGES.filter((p) => p.id !== 'flow' && p.id !== 'operations');
  const current = pages.find((p) => p.id === page);
  const close = () => {
    setOpen(false);
    opener.current?.focus();
  };
  useEscape(open, close);
  useEffect(() => {
    if (!open) return;
    const away = (event: PointerEvent) => {
      if (event.target instanceof Node && !wrap.current?.contains(event.target)) setOpen(false);
    };
    document.addEventListener('pointerdown', away);
    return () => document.removeEventListener('pointerdown', away);
  }, [open]);
  return (
    <div className="pop-wrap more-pages" ref={wrap}
      onBlur={(e) => { if (!e.currentTarget.contains(e.relatedTarget)) setOpen(false); }}>
      <button type="button" ref={opener} aria-expanded={open} aria-controls={open ? 'other-pages' : undefined}
        aria-current={current && !open ? 'page' : undefined} onClick={() => setOpen(!open)}>
        {current?.label ?? 'More'} <Icon name="pick" />
      </button>
      {open && (
        <div className="pop" id="other-pages">
          {pages.map((p) => (
            <button type="button" key={p.id} aria-current={p.id === page ? 'page' : undefined}
              onClick={() => { close(); onPage(p.id); }}>
              {p.label}
              <span>{p.id === 'rights' ? 'Tools and identities' : 'Findings and approvals'}</span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
