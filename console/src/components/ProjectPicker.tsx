import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { api, ApiError, isAbort } from '../api/client';
import { TOO_LONG, within, type Project } from '../api/live';
import { useEscape } from '../hooks/useEscape';
import { isBranchName, repositoryAddress } from '../model/format';
import { Icon } from './Icon';

interface ProjectPickerProps {
  /** False until a first reading went through: the list is not known yet. */
  ready: boolean;
  projects: Project[];
  /** The project on screen, or `all`. */
  project: string;
  onProject: (id: string) => void;
  /** Called once the engine took a new project: the list is to be read again. */
  onAdded: () => void;
}

/**
 * Says which project is on screen, always, and lets a person change it or add one.
 * It lists every project the engine has, the ones the factory does not watch too, so that a project just added is there.
 */
export function ProjectPicker({ ready, projects, project, onProject, onAdded }: ProjectPickerProps) {
  const [open, setOpen] = useState(false);
  const [view, setView] = useState<'list' | 'add'>('list');
  /** True while the engine clones: the box stays until it answers. */
  const [busy, setBusy] = useState(false);
  const wrap = useRef<HTMLDivElement>(null);
  const opener = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);

  const close = (focus: boolean) => {
    if (busy) return;
    setOpen(false);
    setView('list');
    if (focus) opener.current?.focus();
  };
  const latest = useRef(close);
  latest.current = close;

  useEffect(() => {
    if (!open) return;
    const away = (e: PointerEvent) => {
      if (wrap.current && e.target instanceof Node && !wrap.current.contains(e.target)) latest.current(false);
    };
    document.addEventListener('pointerdown', away);
    return () => document.removeEventListener('pointerdown', away);
  }, [open]);
  useEscape(open, () => close(true));

  // With a single project there is nothing to choose: that project is the one on screen.
  const only = projects.length === 1 ? projects[0] : undefined;
  const current = projects.find((p) => p.id === project) ?? only;
  let name = 'All projects';
  if (!ready) name = 'Reading…';
  else if (projects.length === 0) name = 'None yet';
  else if (current) name = current.name;

  // The list opens on the project in use, and the arrows walk it, down to the row that adds one.
  useEffect(() => {
    if (!open || view !== 'list') return;
    const rows = list.current?.querySelectorAll<HTMLButtonElement>('button') ?? [];
    ([...rows].find((b) => b.getAttribute('aria-pressed') === 'true') ?? rows[0])?.focus();
  }, [open, view]);
  const walk = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const rows = [...(list.current?.querySelectorAll<HTMLButtonElement>('button') ?? [])];
    const at = rows.indexOf(document.activeElement as HTMLButtonElement);
    const next = rows[(at + (e.key === 'ArrowDown' ? 1 : rows.length - 1)) % rows.length];
    if (!next) return;
    e.preventDefault();
    next.focus();
  };

  const choose = (id: string) => {
    onProject(id);
    close(true);
  };

  return (
    <div className="pop-wrap picker" ref={wrap}>
      <button
        ref={opener}
        type="button"
        className="proj"
        aria-haspopup="dialog"
        aria-expanded={open}
        title={current ? `Project on screen: ${current.path}` : undefined}
        onClick={() => (open ? close(false) : setOpen(true))}
      >
        <span className="k">Project</span>
        <span className="v">{name}</span>
        <Icon name="pick" />
      </button>
      {open && view === 'list' && (
        <div ref={list} className="pop left menu" role="dialog" aria-label="Projects" onKeyDown={walk}>
          <div role="group" aria-label="Project on screen">
            {projects.length > 1 && (
              <button type="button" className="mi" aria-pressed={!current} onClick={() => choose('all')}>
                <span className="nm">All projects</span>
                {!current && <Icon name="check" />}
              </button>
            )}
            {projects.map((p) => (
              <button key={p.id} type="button" className="mi" aria-pressed={current?.id === p.id} onClick={() => choose(p.id)}>
                <span className="nm">{p.name}</span>
                <span className="pa">{p.path}</span>
                {p.inFactory === false && (
                  <span className="chip outline" title="The engine has this project but watches no label on it: its issues are not picked up.">
                    Not watched
                  </span>
                )}
                {current?.id === p.id && <Icon name="check" />}
              </button>
            ))}
            {ready && projects.length === 0 && <p className="note none">The engine has no project yet.</p>}
          </div>
          <div className="menu-foot">
            <button type="button" className="mi add" onClick={() => setView('add')}>
              <Icon name="plus" />
              Add a project
            </button>
          </div>
        </div>
      )}
      {open && view === 'add' && (
        <AddProject
          busy={busy}
          onBusy={setBusy}
          onBack={() => setView('list')}
          onDone={(id) => {
            onAdded();
            onProject(id);
            setOpen(false);
            setView('list');
            opener.current?.focus();
          }}
        />
      )}
    </div>
  );
}

/** How long the console waits for the engine to clone before it gives the box back. The engine goes on by itself. */
const ADD_TIMEOUT_MS = 120_000;

interface AddProjectProps {
  busy: boolean;
  onBusy: (busy: boolean) => void;
  onBack: () => void;
  onDone: (id: string) => void;
}

/**
 * Registers a GitHub repository as a project: the engine clones it.
 * That is all it does. The factory picks up the project's issues once a label is watched on it, which the console does not set.
 */
function AddProject({ busy, onBusy, onBack, onDone }: AddProjectProps) {
  const [repo, setRepo] = useState('');
  const [branch, setBranch] = useState('');
  const [refused, setRefused] = useState<string | null>(null);
  const here = useRef(true);
  useEffect(() => {
    here.current = true;
    return () => {
      here.current = false;
    };
  }, []);

  const address = repositoryAddress(repo);
  const unread = repo.trim() !== '' && address === null;
  const base = branch.trim();
  const badBranch = base !== '' && !isBranchName(base);
  /** The wait for the engine's answer, so that a person can end it. */
  const waiting = useRef<AbortController | null>(null);

  const add = async () => {
    if (!address || badBranch || busy) return;
    const wait = new AbortController();
    waiting.current = wait;
    onBusy(true);
    setRefused(null);
    try {
      const made = await within(ADD_TIMEOUT_MS, wait.signal, (signal) => api.addCodebase({ url: address, base_branch: base || null }, signal));
      if (!here.current) return;
      onBusy(false);
      onDone(made.id);
    } catch (e) {
      if (!here.current) return;
      onBusy(false);
      // Ending the wait does not end the clone: the engine may still add the project, and the list is read again every minute.
      if (isAbort(e) || (e instanceof ApiError && e.status === TOO_LONG)) {
        setRefused('The console stopped waiting. If the engine is still cloning, the project shows in the list within a minute of the end.');
      } else {
        setRefused(e instanceof ApiError ? e.message : 'The console could not read what the engine answered.');
      }
    }
  };
  const stopWaiting = () => waiting.current?.abort();
  // While the engine clones, Escape ends the wait and nothing else: the box stays, with what happened written in it.
  useEscape(busy, stopWaiting);
  const onEnter = (e: KeyboardEvent<HTMLInputElement>) => {
    // Not the Enter that ends a composition, and not a key held down.
    if (e.key !== 'Enter' || e.repeat || e.nativeEvent.isComposing) return;
    void add();
  };

  return (
    <div className="pop left" role="dialog" aria-label="Add a project">
      <div className="pop-head">
        <button type="button" className="btn ghost icon small" onClick={onBack} disabled={busy} title="Back to the projects" aria-label="Back to the projects">
          <Icon name="back" />
        </button>
        Add a project
      </div>
      <label>
        GitHub repository
        <input
          type="text"
          value={repo}
          onChange={(e) => setRepo(e.target.value)}
          onKeyDown={onEnter}
          placeholder="https://github.com/owner/repo"
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          aria-invalid={unread}
          disabled={busy}
          autoFocus
        />
      </label>
      <label>
        Base branch
        <input
          type="text"
          value={branch}
          onChange={(e) => setBranch(e.target.value)}
          onKeyDown={onEnter}
          placeholder="The repository's default"
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          aria-invalid={badBranch}
          disabled={busy}
        />
      </label>
      <p className="note">
        {unread
          ? 'Write it as owner/repo, or paste the address of its GitHub page.'
          : badBranch
            ? 'A branch name holds letters, digits and . _ - / only.'
            : `The engine clones ${address ? address.slice('https://'.length) : 'the repository'} and lists it as a project. The factory picks up its issues only once a label is watched on it: that part is set up outside the console.`}
      </p>
      {refused && (
        <p className="note bad" role="alert">
          {refused}
        </p>
      )}
      <div className="row">
        <button type="button" className="btn small" onClick={() => void add()} disabled={!address || badBranch || busy}>
          {busy ? 'Adding…' : 'Add project'}
        </button>
        <button type="button" className="btn small secondary" onClick={busy ? stopWaiting : onBack}>
          {busy ? 'Stop waiting' : 'Cancel'}
        </button>
      </div>
    </div>
  );
}
