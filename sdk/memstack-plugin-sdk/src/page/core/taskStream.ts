export interface TaskSseEvent {
  event: string;
  data: string;
}

export interface TaskStreamHandlers {
  onOpen?: (() => void) | undefined;
  onProgress?: ((event: TaskSseEvent) => void) | undefined;
  onCompleted?: ((event: TaskSseEvent) => void) | undefined;
  onFailed?: ((event: TaskSseEvent) => void) | undefined;
  onError?: ((error: Error) => void) | undefined;
}
