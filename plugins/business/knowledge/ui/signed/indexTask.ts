import type { TaskStreamHandlers } from '@memstack/plugin-sdk/page-core';

export function subscribeToTaskEvents(id: string, handlers: TaskStreamHandlers) {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout>;
  async function poll() {
    try {
      const task = (await window.memstack.invoke(
        'index-status',
        { id },
        { signal: controller.signal },
      )) as { status: string };
      if (controller.signal.aborted) return;
      const status = task.status.toLowerCase();
      const event = { event: status, data: JSON.stringify(task) };
      if (status === 'completed') handlers.onCompleted?.(event);
      else if (['failed', 'stopped', 'cancelled'].includes(status)) handlers.onFailed?.(event);
      else {
        handlers.onProgress?.(event);
        timer = setTimeout(poll, 1500);
      }
    } catch (cause) {
      if (!controller.signal.aborted)
        handlers.onError?.(cause instanceof Error ? cause : new Error(String(cause)));
    }
  }
  void poll();
  return () => {
    controller.abort();
    clearTimeout(timer);
  };
}

export interface IndexedTaskStatus {
  task_id: string;
  status: 'pending' | 'running' | 'completed' | 'failed';
  progress: number;
  message: string;
  result?: unknown;
  error?: string;
}

function taskStatus(id: string, raw: string, fallback: IndexedTaskStatus['status']): IndexedTaskStatus {
  const data = JSON.parse(raw) as {
    id?: string;
    status?: string;
    progress?: number;
    message?: string;
    result?: unknown;
    error?: string;
  };
  const status = (data.status ?? fallback).toLowerCase();
  const normalized: IndexedTaskStatus['status'] =
    status === 'completed' || status === 'failed' || status === 'running' || status === 'pending'
      ? status
      : fallback;
  return {
    task_id: data.id ?? id,
    status: normalized,
    progress: typeof data.progress === 'number' ? data.progress : fallback === 'completed' ? 100 : 0,
    message: data.message ?? fallback,
    result: data.result,
    error: data.error,
  };
}

/** The shape memory detail used when the host pushed task events. The page polls instead. */
export function subscribeToTask(
  taskId: string,
  callbacks: {
    onProgress?: (task: IndexedTaskStatus) => void;
    onCompleted?: (task: IndexedTaskStatus) => void;
    onFailed?: (task: IndexedTaskStatus) => void;
    onError?: (error: Error) => void;
  },
): () => void {
  return subscribeToTaskEvents(taskId, {
    onProgress: (event) => callbacks.onProgress?.(taskStatus(taskId, event.data, 'running')),
    onCompleted: (event) => callbacks.onCompleted?.(taskStatus(taskId, event.data, 'completed')),
    onFailed: (event) => callbacks.onFailed?.(taskStatus(taskId, event.data, 'failed')),
    onError: callbacks.onError,
  });
}
