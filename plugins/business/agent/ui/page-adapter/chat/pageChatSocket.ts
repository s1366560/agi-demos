/**
 * The signed chat socket. Frames travel on the page command path.
 * There is no second WebSocket.
 */

import {
  getWebOperationAvailabilityV2,
  runWebOperationV2,
  retryPageSubscription,
  subscribePageEvent,
  type WebOperationContextV2,
} from '@memstack/page-core';
import { chatSocket } from '../ports';

import type { ServerMessage, WebSocketStatus } from './messages';

export interface PageChatSocketOptions {
  onMessage?: (message: ServerMessage) => void;
  onReconnect?: () => void;
}

interface Listen {
  controller: AbortController;
  task: Promise<void>;
}

const projectSubscriptions = new Map([
  ['subscribe_status', 'agent.project.status'],
  ['unsubscribe_status', 'agent.project.status'],
  ['subscribe_lifecycle_state', 'agent.project.lifecycle'],
  ['unsubscribe_lifecycle_state', 'agent.project.lifecycle'],
  ['subscribe_sandbox', 'agent.project.sandbox'],
  ['unsubscribe_sandbox', 'agent.project.sandbox'],
]);

export class PageChatSocket {
  private status: WebSocketStatus = 'disconnected';
  private readonly statusListeners = new Set<(status: WebSocketStatus) => void>();
  private readonly retiredListeners = new Set<(context: WebOperationContextV2) => void>();
  private readonly listens = new Map<string, Listen>();
  private readonly projectListens = new Map<string, AbortController>();
  private session: AbortController | null = null;
  private connectedBefore = false;
  private context: WebOperationContextV2 | undefined;
  private readonly onMessage?: (message: ServerMessage) => void;
  private readonly onReconnect?: () => void;

  constructor(options: PageChatSocketOptions = {}) {
    this.onMessage = options.onMessage;
    this.onReconnect = options.onReconnect;
  }

  connect(): Promise<void> {
    if (this.context && !this.session?.signal.aborted) {
      this.setStatus('connected');
      return Promise.resolve();
    }
    const session = new AbortController();
    this.session = session;
    const owner = getWebOperationAvailabilityV2().owner;
    const operation: WebOperationContextV2 = {
      owner,
      signal: session.signal,
      generation: { id: 'chat-socket' },
      check() {
        session.signal.throwIfAborted();
      },
      runChild: (work) => runWebOperationV2(work, { parent: operation }),
    };
    this.context = operation;
    this.setStatus('connected');
    this.emit({ type: 'connected' });
    if (this.connectedBefore) this.onReconnect?.();
    this.connectedBefore = true;
    return Promise.resolve();
  }

  async disconnect(): Promise<void> {
    this.stopListens();
    this.session?.abort();
    this.session = null;
    const context = this.context;
    this.context = undefined;
    this.setStatus('disconnected');
    if (context) {
      for (const listener of this.retiredListeners) listener(context);
    }
  }

  getStatus(): WebSocketStatus {
    return this.status;
  }

  isConnected(): boolean {
    return this.status === 'connected' && !!this.context && !this.session?.signal.aborted;
  }

  getOperationContext(): WebOperationContextV2 | undefined {
    if (!this.isConnected()) return undefined;
    return this.context;
  }

  onStatusChange(listener: (status: WebSocketStatus) => void): () => void {
    this.statusListeners.add(listener);
    listener(this.status);
    return () => this.statusListeners.delete(listener);
  }

  onRetired(listener: (context: WebOperationContextV2) => void): () => void {
    this.retiredListeners.add(listener);
    return () => this.retiredListeners.delete(listener);
  }

  send(message: Record<string, unknown>): boolean {
    if (!this.isConnected()) return false;
    const type = message.type;
    if (type === 'subscribe' && typeof message.conversation_id === 'string') {
      this.listen(message.conversation_id, message);
      return true;
    }
    if (type === 'unsubscribe' && typeof message.conversation_id === 'string') {
      this.listens.get(message.conversation_id)?.controller.abort();
      this.listens.delete(message.conversation_id);
      return true;
    }
    const event = typeof type === 'string' ? projectSubscriptions.get(type) : undefined;
    if (event && typeof type === 'string') {
      this.projectListens.get(event)?.abort();
      this.projectListens.delete(event);
      if (type.startsWith('subscribe_')) this.listenProject(event);
      return true;
    }
    const conversationId =
      typeof message.conversation_id === 'string' ? message.conversation_id : undefined;
    void chatSocket(
      {
        action: 'send',
        ...(conversationId ? { conversation_id: conversationId } : {}),
        frame: message,
      },
      {
        signal: this.session?.signal,
        onEvent: (value) => this.emit(asMessage(value)),
      }
    )
      .then((value) => {
        if (value && typeof value === 'object') this.emit(asMessage(value));
      })
      .catch((error: unknown) => {
        this.emit({
          type: 'error',
          conversation_id: conversationId,
          data: { message: error instanceof Error ? error.message : 'chat_socket_failed' },
        });
      });
    return true;
  }

  private listen(conversationId: string, message: Record<string, unknown>): void {
    this.listens.get(conversationId)?.controller.abort();
    const controller = new AbortController();
    let time = typeof message.from_time_us === 'number' ? message.from_time_us : 0;
    let counter = typeof message.from_counter === 'number' ? message.from_counter : 0;
    let resumable = true;
    const task = retryPageSubscription(controller.signal, async () => {
      if (!resumable) throw new Error('conversation_cursor_unavailable');
      return chatSocket(
        {
          action: 'subscribe',
          conversation_id: conversationId,
          from_time_us: time,
          from_counter: counter,
        },
        {
          signal: controller.signal,
          onEvent: (value) => {
            if (controller.signal.aborted) return;
            const frame = asMessage(value, conversationId);
            if (
              typeof frame.event_time_us === 'number' &&
              typeof frame.event_counter === 'number'
            ) {
              time = frame.event_time_us;
              counter = frame.event_counter;
              resumable = true;
            } else if (frame.type !== 'accepted') {
              resumable = false;
            }
            this.emit(frame);
          },
        }
      );
    })
      .then((value) => {
        if (value && typeof value === 'object') this.emit(asMessage(value, conversationId));
      })
      .catch((error: unknown) => {
        if (!controller.signal.aborted)
          this.emit({
            type: 'error',
            conversation_id: conversationId,
            data: { message: error instanceof Error ? error.message : 'chat_subscription_failed' },
          });
      })
      .finally(() => {
        if (this.listens.get(conversationId)?.controller === controller) {
          this.listens.delete(conversationId);
        }
      });
    this.listens.set(conversationId, { controller, task });
  }

  private listenProject(event: string): void {
    const controller = new AbortController();
    this.projectListens.set(event, controller);
    void subscribePageEvent('chat-socket', event, {
      signal: controller.signal,
      onEvent: (frame) => {
        const message = asMessage(frame.payload);
        this.emit({
          ...message,
          type: message.type === 'lifecycle_state_change' ? 'lifecycle_state' : message.type,
          project_id: frame.project_id,
        });
      },
    })
      .catch((error: unknown) => {
        if (!controller.signal.aborted)
          this.emit({
            type: 'error',
            data: {
              message: error instanceof Error ? error.message : 'project_subscription_failed',
            },
          });
      })
      .finally(() => {
        if (this.projectListens.get(event) === controller) this.projectListens.delete(event);
      });
  }

  private stopListens(): void {
    for (const listen of this.listens.values()) listen.controller.abort();
    this.listens.clear();
    for (const controller of this.projectListens.values()) controller.abort();
    this.projectListens.clear();
  }

  private setStatus(status: WebSocketStatus): void {
    if (this.status === status) return;
    this.status = status;
    for (const listener of this.statusListeners) listener(status);
  }

  private emit(message: ServerMessage): void {
    const normalized =
      message.type === 'accepted'
        ? { ...message, type: 'ack', data: message.data ?? message }
        : message;
    this.onMessage?.(normalized);
  }
}

function asMessage(value: unknown, conversationId?: string): ServerMessage {
  if (value && typeof value === 'object' && 'type' in value && typeof value.type === 'string') {
    const message = value as ServerMessage;
    return conversationId && !message.conversation_id
      ? { ...message, conversation_id: conversationId }
      : message;
  }
  return { type: 'event', conversation_id: conversationId, data: value };
}
