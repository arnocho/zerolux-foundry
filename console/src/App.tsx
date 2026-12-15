import { Component, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useGlances, type RunningRef } from './api/glance';
import { useLive } from './api/live';
import { Operations } from './components/Operations';
import { Gallery } from './components/Delivered';
import { Flow } from './components/Flow';
import { GlanceLine } from './components/Glance';
import { HeldLine, HoldBar } from './components/Holds';
import { Icon } from './components/Icon';
import { QualityPage } from './components/Quality';
import { ReplayPicker } from './components/ReplayPicker';
import { RightsPage } from './components/Rights';
import { TicketPanel } from './components/TicketPanel';
import { TopBar } from './components/TopBar';
import { PANEL_MAX, PANEL_MIN, usePanel } from './hooks/usePanel';
import { useReplay } from './hooks/useReplay';
import { useTheme } from './hooks/useTheme';
import { repoPath } from './model/delivered';
import { asksYou, matches, needsYou, type Ticket } from './model/flow';
import { landing } from './model/format';
import { holdViews, waitingStarts, type Names, type Waiting } from './model/holds';
import { hashOf, pageOf, type Page } from './model/pages';

export function App() {
  return (
    <Tripped>
      <Console />
    </Tripped>
  );
}

function Console() {
  const live = useLive();
  const [theme, toggleTheme] = useTheme();
  const panel = usePanel();
  const [arrival] = useState(() => landing(window.location.pathname));
  const [project, setProject] = useState(arrival.project);
  const [search, setSearch] = useState('');
  const [selected, setSelected] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const searchRef = useRef<HTMLInputElement>(null);
  const openFirst = useRef(arrival.needsYou);
  // The page on screen is kept in the address after the `#`: a reload stays on it, and Back goes to the one before.
  const [page, setPage] = useState<Page>(() => pageOf(window.location.hash));
  useEffect(() => {
    const sync = () => setPage(pageOf(window.location.hash));
    window.addEventListener('hashchange', sync);
    window.addEventListener('popstate', sync);
    return () => {
      window.removeEventListener('hashchange', sync);
      window.removeEventListener('popstate', sync);
    };
  }, []);
  const go = (next: Page) => {
    if (next === page) return;
    window.history.pushState(null, '', `${window.location.pathname}${window.location.search}${hashOf(next)}`);
    setPage(next);
  };

  // Times on screen ("4 min ago") follow each reading, each reading that failed, and the clock in between.
  useEffect(() => setNow(Date.now()), [live.readAt, live.failedAt]);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, []);

  // Escape closes the open ticket. A box that is open above it (new ticket, a confirmation) takes the key first.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        searchRef.current?.focus();
        searchRef.current?.select();
      } else if (e.key === 'Escape') {
        const el = document.activeElement;
        if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) return;
        setSelected(null);
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, []);

  // With a single project there is nothing to narrow down to: everything the engine holds is shown.
  const scope = live.projects.length > 1 && live.projects.some((p) => p.id === project) ? project : 'all';
  const shown = scope === 'all' ? (live.projects.length === 1 ? live.projects[0] : undefined) : live.projects.find((p) => p.id === scope);
  const withTickets = useMemo(() => new Set(live.tickets.map((t) => t.codebaseId)).size, [live.tickets]);
  const inScope = useMemo(() => live.tickets.filter((t) => scope === 'all' || t.codebaseId === scope), [live.tickets, scope]);
  const visible = useMemo(() => inScope.filter((t) => matches(t, search)), [inScope, search]);
  const needs = useMemo(() => inScope.filter(needsYou), [inScope]);
  const loose = useMemo(() => live.loose.filter((a) => scope === 'all' || a.project?.codebaseId === scope), [live.loose, scope]);
  const ticket = live.tickets.find((t) => t.uid === selected) ?? null;
  // Each project's repository on GitHub, where its checks store their pictures; a project elsewhere has none.
  const repos = useMemo(() => {
    const map = new Map<string, string>();
    for (const p of live.projects) {
      const path = repoPath(p.repositoryUrl);
      if (path) map.set(p.id, path);
    }
    return map;
  }, [live.projects]);
  const repo = ticket ? (repos.get(ticket.codebaseId) ?? null) : null;
  // Holds: what covers the project on screen, and the starts that wait behind them, by ticket for the rows of the flow.
  const names = useMemo<Names>(() => ({ projects: new Map(live.projects.map((p) => [p.id, p.path])), pack: live.pack }), [live.projects, live.pack]);
  const holds = useMemo(() => (live.holds ? holdViews(live.holds, live.held, scope, names) : []), [live.holds, live.held, scope, names]);
  const waits = useMemo(() => {
    const map = new Map<string, Waiting[]>();
    for (const w of waitingStarts(live.held, live.holds ?? [], scope, names)) map.set(w.uid, [...(map.get(w.uid) ?? []), w]);
    return map;
  }, [live.held, live.holds, scope, names]);
  const known = useMemo(() => new Set(live.tickets.map((t) => t.uid)), [live.tickets]);
  // The ticket of each run on the flow: the quality figures name some tickets by a run.
  const ticketOfRun = useMemo(() => new Map(live.tickets.flatMap((t) => t.runs.map((r): [string, string] => [r.id, t.uid]))), [live.tickets]);
  // A reading that failed leaves the last holds on screen: the bar says they are not fresh.
  let holdsReading: 'fresh' | 'stale' | 'never' = 'fresh';
  if (live.holds === null) holdsReading = live.holdsUnread ? 'never' : 'fresh';
  else if (live.holdsUnread || live.offline !== null) holdsReading = 'stale';
  // The flow fills the height left under the hold bar: it is told how tall the bar is.
  const holdBar = useRef<HTMLDivElement>(null);
  const [holdBarHeight, setHoldBarHeight] = useState(0);
  useEffect(() => {
    const el = holdBar.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const measure = () => setHoldBarHeight(el.offsetHeight);
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    measure();
    return () => observer.disconnect();
  }, []);
  // The tickets whose agents are watched at work: the open one first, so it is read every round, then those on screen.
  const running = useMemo(() => {
    const list: RunningRef[] = [];
    const add = (t: Ticket | null) => {
      if (t && t.state === 'running' && t.runId !== null && !list.some((r) => r.uid === t.uid)) list.push({ uid: t.uid, runId: t.runId });
    };
    add(ticket);
    for (const t of visible) add(t);
    return list;
  }, [ticket, visible]);

  // The replay plays a past period on the flow; everything else on screen (the panel, the counts, the title) stays live.
  // Escape closes the ticket open beside the film before it ends the film: the film is the harder one to get back.
  const ticketInView = ticket !== null && !panel.folded;
  const replay = useReplay(() => {
    if (!ticketInView) return false;
    setSelected(null);
    return true;
  });
  const film = replay.on;
  // During a film the flow shows the past, so only the open ticket is watched: the panel beside the film stays live.
  // The same holds on a page that is not the flow: its rows are not on screen.
  const glances = useGlances(film || page !== 'flow' ? running.filter((r) => r.uid === ticket?.uid) : running);
  const glance = ticket ? glances.get(ticket.uid) : undefined;
  const sources = useMemo(() => live.sources.filter((s) => scope === 'all' || s.codebase.id === scope), [live.sources, scope]);
  const filmTickets = film?.frame.tickets;
  const filmVisible = useMemo(() => filmTickets?.filter((t) => matches(t, search)) ?? [], [filmTickets, search]);
  // A film speaks of the project it was made for: another project on screen ends it. So does another page: the film
  // plays on the flow and nowhere else.
  const { stop: stopReplay } = replay;
  const filmScope = film?.scope;
  useEffect(() => {
    if (filmScope !== undefined && (filmScope !== scope || page !== 'flow')) stopReplay();
  }, [filmScope, scope, page, stopReplay]);

  // What the heading counts: questions for a person first, then everything else that needs a look.
  const waiting = needs.reduce((n, t) => n + t.asks.filter((a) => a.kind === 'attention').length, 0) + loose.filter((a) => a.kind === 'attention').length;
  const look = needs.filter((t) => !asksYou(t)).length + loose.filter((a) => a.kind !== 'attention').length;
  const calls = needs.length + loose.length;

  useEffect(() => {
    document.title = calls > 0 ? `(${calls}) zerolux-foundry` : 'zerolux-foundry';
  }, [calls]);

  const select = (uid: string | null) => {
    setSelected(uid);
    if (uid) panel.setFolded(false);
  };

  // Arriving from a "needs you" link: open the first ticket that needs someone, once.
  const first = needs[0]?.uid;
  const { setFolded } = panel;
  useEffect(() => {
    if (!openFirst.current || !live.ready) return;
    openFirst.current = false;
    if (first) {
      setSelected(first);
      setFolded(false);
    }
  }, [live.ready, first, setFolded]);

  return (
    <div className={film?.cinema ? 'app cinema' : 'app'} style={{ '--holdbar-h': `${holdBarHeight}px` } as React.CSSProperties}>
      <TopBar
        ready={live.ready}
        projects={live.projects}
        project={scope}
        onProject={setProject}
        onProjectAdded={live.reload}
        page={page}
        onPage={go}
        calls={calls}
        ticket={ticket}
        refresh={live.refresh}
        search={search}
        onSearch={(text) => {
          setSearch(text);
          // The search is about the tickets of the flow: typing in it from another page goes there.
          if (text.trim() && page !== 'operations') go('flow');
        }}
        searchRef={searchRef}
        theme={theme}
        onTheme={toggleTheme}
      />
      <HoldBar views={holds} reading={holdsReading} now={now} known={known} showProject={scope === 'all' && live.projects.length > 1} onOpen={select} refresh={live.refresh} barRef={holdBar} />
      <main className={panel.folded ? 'work folded' : 'work'} style={{ '--side-w': `${panel.width}px` } as React.CSSProperties}>
        {/* A page that trips on what the engine sent is replaced alone: the top bar, the holds and the panel stay, and another page can be opened. */}
        {page === 'operations' && (
          <Tripped key="operations">
            <Operations ready={live.ready} stale={live.offline !== null || live.notes.length > 0}
              tickets={visible} loose={loose.length} now={now} readAt={live.readAt}
              refresh={live.refresh} onOpen={select} selected={selected} />
          </Tripped>
        )}
        {page === 'rights' && (
          <Tripped key="rights">
            <RightsPage ready={live.ready} offline={live.offline} projects={live.projects} scope={scope} pack={live.pack} now={now} />
          </Tripped>
        )}
        {page === 'quality' && (
          <Tripped key="quality">
            <QualityPage ready={live.ready} offline={live.offline} projects={live.projects} scope={scope} known={known} runs={ticketOfRun} now={now} onOpen={select} />
          </Tripped>
        )}
        {page === 'flow' && (
          <Flow
            ready={film ? true : live.ready}
            offline={live.offline}
            notes={live.notes}
            readAt={live.readAt}
            now={film ? film.frame.at : now}
            scope={film ? film.frame.tickets : inScope}
            tickets={film ? filmVisible : visible}
            waiting={waiting}
            look={look}
            pack={film ? film.pack : live.pack}
            moves={film ? film.moves : live.moves}
            arrivals={film ? film.arrivals : live.arrivals}
            selected={selected}
            // In cinema mode the panel is hidden: a click on a row has nowhere to show the ticket.
            onSelect={film?.cinema ? ignore : select}
            showProject={scope === 'all' && withTickets > 1}
            unwatched={shown?.inFactory === false}
            searching={search.trim().length > 0}
            replay={film ?? undefined}
            rowExtra={
              film
                ? undefined
                : (t) => {
                    // Nothing at all on a row without a glance or a held start, so the other rows draw no empty element.
                    const glance = glances.get(t.uid);
                    const waiting = waits.get(t.uid);
                    if (!glance?.step && !waiting) return null;
                    return (
                      <>
                        {glance?.step && <GlanceLine glance={glance} />}
                        {waiting && <HeldLine waiting={waiting} />}
                      </>
                    );
                  }
            }
            action={
              <div className="head-controls">
                {/* The Gallery speaks of the factory as it is, even beside a film: it gets the live tickets. Opening one does
                    what a click on its row does, nothing in cinema mode, where the panel is hidden. */}
                <Gallery tickets={inScope} repos={repos} now={now} onOpen={film?.cinema ? ignore : select} />
                <ReplayPicker
                  sources={sources}
                  now={live.readAt ?? now}
                  ready={live.ready}
                  onPlay={(period) => replay.start(sources, scope, period, live.readAt ?? Date.now())}
                />
              </div>
            }
          />
        )}
        {panel.folded ? (
          <aside className="rail" aria-label="Ticket panel, folded">
            <button type="button" className="btn ghost icon" onClick={() => panel.setFolded(false)} title="Open the panel" aria-label="Open the panel">
              <Icon name="foldLeft" />
            </button>
            {calls > 0 && (
              <span className="count" title={calls === 1 ? '1 ticket needs you' : `${calls} tickets need you`}>
                {calls}
              </span>
            )}
          </aside>
        ) : (
          <aside className="side" aria-label="Ticket">
            <div
              className={panel.dragging ? 'grip drag' : 'grip'}
              role="separator"
              aria-orientation="vertical"
              aria-label="Resize the panel"
              aria-valuenow={panel.width}
              aria-valuemin={PANEL_MIN}
              aria-valuemax={PANEL_MAX}
              tabIndex={0}
              {...panel.grip}
            />
            {film && <p className="side-now">The flow replays the past. This panel is live: it shows the factory now.</p>}
            <TicketPanel
              ticket={ticket}
              needs={needs}
              loose={loose}
              refusals={live.refusals}
              ready={live.ready}
              offline={live.offline}
              readAt={live.readAt}
              now={now}
              glance={glance}
              repo={repo}
              holds={live.holds ?? []}
              held={live.held}
              names={names}
              onSelect={select}
              onFold={() => panel.setFolded(true)}
              refresh={live.refresh}
            />
          </aside>
        )}
      </main>
    </div>
  );
}

const ignore = (): void => {};

/** If something the engine sent breaks the screen, say so instead of leaving a blank page. */
class Tripped extends Component<{ children: ReactNode }, { broken: boolean }> {
  override state = { broken: false };
  static getDerivedStateFromError(): { broken: boolean } {
    return { broken: true };
  }
  override render(): ReactNode {
    if (!this.state.broken) return this.props.children;
    return (
      <div className="tripped" role="alert">
        <h1>The console tripped on something the engine sent</h1>
        <p>Nothing was changed in the factory. Reloading the page reads it again.</p>
        <button type="button" className="btn" onClick={() => window.location.reload()}>
          Reload
        </button>
      </div>
    );
  }
}
