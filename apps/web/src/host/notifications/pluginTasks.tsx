import { createContext, useContext, useEffect, useMemo, type ReactNode, type RefObject } from 'react';
import type { PluginTaskDto } from '@/generated/PluginTaskDto';
import { hostApiClient } from '@/services/hostApiClient';
import type { PanelIssues } from './panels';

export const inProgress = (task: PluginTaskDto) => task.status === 'pending' || task.status === 'running';

type Panel = ReturnType<PanelIssues['for']>;
type Handle = Pick<PluginTaskDto, 'id' | 'created_at_ms' | 'plugin_id' | 'kind'>;
const Tasks = createContext<PluginTaskWatch | undefined>(undefined);
export const usePluginTasks = () => useContext(Tasks);

/** The task list includes old failures. Only follow running tasks and the ones
 * submitted here. Opening the notification never invokes the original command. */
export class PluginTaskWatch {
  private active = new Set<string>();
  private finished = new Set<string>();
  private failed = new Map<string, Handle>();
  private revision = 0;
  private first = true;
  private schedule?: (delay: number) => void;
  constructor(private panel: Panel) {}

  // A slow overview request can predate a submission or a newer poll.
  beginRead = (source: 'overview' | 'queue' = 'overview') => {
    const revision = this.revision;
    return (tasks: PluginTaskDto[]) => {
      // Pending jobs may not yet be present in the full profile. Only the
      // independent queue can establish their terminal or missing status.
      if (revision !== this.revision || (source === 'overview' && this.active.size)) return;
      this.observe(tasks);
    };
  };

  readFailed = () => {
    if (this.active.size) this.panel.report('task-read', 'notice.tasksRead');
  };

  // An enqueue reply can arrive after the queue already returned a terminal
  // result. Only observe may register a still-running job, after checking finished.
  submitted = (tasks: PluginTaskDto[]) => this.observe(tasks, false);

  observe = (tasks: PluginTaskDto[], snapshot = true) => {
    this.revision++;
    if (snapshot) this.panel.resolve('task-read');
    for (const task of tasks) {
      if (this.finished.has(task.id)) continue;
      if (inProgress(task)) {
        this.active.add(task.id);
        continue;
      }
      const followed = this.active.delete(task.id);
      this.finished.add(task.id);
      if (task.status === 'failed' && (!snapshot || followed || !this.first)) {
        const { id, kind, plugin_id, created_at_ms } = task;
        this.failed.set(id, { id, kind, plugin_id, created_at_ms });
        const label = /^[a-z0-9][a-z0-9._-]{0,100}$/i.test(plugin_id)
          ? plugin_id.split('.').pop()?.replace(/[-_]+/g, ' ')
          : undefined;
        this.panel.report('task:' + id, 'notice.pluginFailure', label);
      }
    }
    for (const [id, old] of this.failed) {
      if (!this.panel.read().has('task:' + id)) {
        this.failed.delete(id);
        continue;
      }
      if (
        tasks.some(
          (t) =>
            t.status === 'done' &&
            t.kind === old.kind &&
            t.plugin_id === old.plugin_id &&
            t.created_at_ms > old.created_at_ms,
        )
      ) {
        this.panel.resolve('task:' + id);
        this.failed.delete(id);
      }
    }
    if (snapshot) {
      this.first = false;
      const ids = new Set(tasks.map((t) => t.id));
      // The in-memory task list can disappear on a host restart. Never turn
      // a missing receipt into success, or leave an unreachable task action.
      for (const id of this.active) {
        if (ids.has(id)) continue;
        this.active.delete(id);
        this.panel.report('lost-task', 'notice.checkTask');
      }
      for (const id of this.finished) {
        if (ids.has(id)) continue;
        this.finished.delete(id);
        if (this.failed.delete(id)) this.panel.resolve('task:' + id, 'removed');
      }
    }
    if (this.active.size) this.schedule?.(1500);
  };

  start = () => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let alive = true;
    let busy = false;
    const schedule = (delay: number) => {
      clearTimeout(timer);
      if (alive) timer = setTimeout(() => void read(), delay);
    };
    this.schedule = schedule;
    const read = async () => {
      if (busy || !alive || document.visibilityState === 'hidden') return;
      const revision = this.revision;
      busy = true;
      try {
        const tasks = await hostApiClient.listPluginTasks();
        if (alive && revision === this.revision && Array.isArray(tasks)) this.observe(tasks);
      } catch {
        if (alive && this.active.size && revision === this.revision) {
          this.readFailed();
          schedule(8000);
        }
      } finally {
        busy = false;
        if (alive && revision !== this.revision && this.active.size) schedule(1500);
      }
    };
    const refresh = () => schedule(150);
    window.addEventListener('online', refresh);
    document.addEventListener('visibilitychange', refresh);
    void read();
    return () => {
      alive = false;
      this.schedule = undefined;
      clearTimeout(timer);
      window.removeEventListener('online', refresh);
      document.removeEventListener('visibilitychange', refresh);
    };
  };
}

export function PluginTaskProvider({ panel, children }: { panel?: Panel; children: ReactNode }) {
  const tasks = useMemo(() => panel && new PluginTaskWatch(panel), [panel]);
  useEffect(() => tasks?.start(), [tasks]);
  return <Tasks.Provider value={tasks}>{children}</Tasks.Provider>;
}

/** Read the queue immediately on entry, refresh and cancellation. Keep
 * tracking progress and failures without competing with profile requests. */
export function usePluginTaskPolling({
  running, request, setRequest, taskRevision, setTasks, loadAll, onAssemblyChanged, panel,
}: {
  running: boolean;
  request: number;
  setRequest: (request: number) => void;
  taskRevision: RefObject<number>;
  setTasks: (tasks: PluginTaskDto[]) => void;
  loadAll: () => Promise<void>;
  onAssemblyChanged?: () => Promise<void>;
  panel: Panel;
}) {
  const tracking = usePluginTasks();
  useEffect(() => {
    if (!running && !request) return;
    let stopped = false;
    const poll = async () => {
      const revision = taskRevision.current;
      const applyTasks = tracking?.beginRead('queue');
      try {
        const next = await hostApiClient.listPluginTasks();
        if (stopped) return;
        if (revision === taskRevision.current) {
          taskRevision.current++;
          applyTasks?.(next);
          if (!tracking) panel.resolve('task-read');
          setTasks(next);
          if (!next.some(inProgress)) {
            if (running) {
              // The Tasks tab resumes its deferred overview on this transition.
              if (panel.target !== 'plugins:tasks') void loadAll();
              void onAssemblyChanged?.();
            }
            return;
          }
        }
      } catch {
        if (!stopped && revision === taskRevision.current) {
          if (tracking) tracking.readFailed();
          else if (panel.target === 'plugins:tasks') panel.report('task-read', 'notice.tasksRead');
        }
      } finally {
        if (!stopped && request) setRequest(0);
      }
      if (!stopped && !request) timer = setTimeout(poll, 600);
    };
    let timer = setTimeout(poll, request ? 0 : 600);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [running, request, setRequest, loadAll, onAssemblyChanged, panel, setTasks, taskRevision, tracking]);
}
