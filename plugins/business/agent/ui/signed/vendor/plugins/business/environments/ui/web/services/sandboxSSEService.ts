/**
 * Sandbox SSE Service - Subscribe to sandbox events.
 *
 * **Migration Notice**: This service now uses WebSocket internally via
 * agentService. The SSE endpoint is deprecated. Previously used
 * unifiedEventService which created a duplicate WebSocket connection;
 * now shares the single agentService WebSocket.
 *
 * Provides subscription for sandbox lifecycle and service status events
 * (desktop, terminal).
 *
 * Events now come via WebSocket: subscribe_sandbox message type
 */

import { logger } from '../../../../../../../../../../../../web/src/utils/logger';

import { agentService } from '../../../../../../../chatContextAuthority';

import type { SandboxStateData } from '../../../../../../../../../../../../web/src/types/agent';

/**
 * Sandbox event types from backend
 */
export type SandboxEventType =
  | 'sandbox_created'
  | 'sandbox_terminated'
  | 'sandbox_status'
  | 'desktop_started'
  | 'desktop_stopped'
  | 'desktop_status'
  | 'terminal_started'
  | 'terminal_stopped'
  | 'terminal_status'
  | 'http_service_started'
  | 'http_service_updated'
  | 'http_service_stopped'
  | 'http_service_error';

/**
 * Sandbox SSE event format (from backend)
 */
export interface BaseSandboxSSEEvent {
  type: SandboxEventType;
  data: unknown;
  timestamp: string;
}

/**
 * Event handler for sandbox events
 */
export interface SandboxEventHandler {
  onSandboxCreated?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onSandboxTerminated?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onDesktopStarted?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onDesktopStopped?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onTerminalStarted?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onTerminalStopped?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onHttpServiceStarted?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onHttpServiceUpdated?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onHttpServiceStopped?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onHttpServiceError?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onStatusUpdate?: ((event: BaseSandboxSSEEvent) => void) | undefined;
  onError?: ((error: Error) => void) | undefined;
}

/**
 * SSE connection status
 */
export type SSEStatus = 'connecting' | 'connected' | 'disconnected' | 'error';

/**
 * Sandbox SSE Service implementation
 *
 * **Updated**: Now uses WebSocket via agentService (shared connection).
 * The API remains the same for backward compatibility.
 */
class SandboxSSEService {
  private status: SSEStatus = 'disconnected';
  private projectId: string | null = null;
  private handlers: Set<SandboxEventHandler> = new Set();
  private unsubscribeFn: (() => void) | null = null;
  private connectionToken = 0;
  private handlerTokens = new Map<SandboxEventHandler, symbol>();
  constructor() {
    agentService.onRetired(() => {
      this.disconnect();
      this.handlers.clear();
      this.handlerTokens.clear();
    });
  }

  /**
   * Subscribe to sandbox events for a project.
   *
   * @param projectId - Project ID to subscribe to
   * @param handler - Event handler callback
   * @returns Unsubscribe function
   */
  subscribe(projectId: string, handler: SandboxEventHandler): () => void {
    // If switching projects, clean up old subscription first
    if (this.projectId && this.projectId !== projectId) {
      this.disconnect();
    }

    this.projectId = projectId;
    const ticket = Symbol();
    this.handlers.add(handler);
    this.handlerTokens.set(handler, ticket);

    // Start WebSocket connection if not already connected or connecting.
    if (!this.unsubscribeFn && this.status !== 'connecting') {
      this.connect();
    }

    // Return unsubscribe function
    return () => {
      if (this.handlerTokens.get(handler) !== ticket) return;
      this.handlerTokens.delete(handler);
      this.handlers.delete(handler);
      if (this.handlers.size === 0) {
        this.disconnect();
      }
    };
  }

  /**
   * Establish WebSocket connection via agentService (shared connection)
   */
  private connect(): void {
    if (!this.projectId) {
      logger.warn('[SandboxWS] No project_id set');
      return;
    }

    this.status = 'connecting';
    const projectId = this.projectId;
    const connectionToken = (this.connectionToken += 1);

    // Ensure agentService WebSocket is connected with timeout
    const connectPromise = agentService.connectSession();

    let timer: ReturnType<typeof setTimeout>;
    const timeoutPromise = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        reject(new Error('WebSocket connection timeout'));
      }, 15000);
    });

    Promise.race([connectPromise, timeoutPromise])
      .finally(() => clearTimeout(timer))
      .then((operation) => {
        agentService.assertSession(operation);
        // Guard: project may have changed during async connect
        if (
          this.projectId !== projectId ||
          this.connectionToken !== connectionToken ||
          this.handlers.size === 0
        ) {
          return;
        }

        // Subscribe to sandbox events via agentService WebSocket
        this.unsubscribeFn = agentService.subscribeSandboxState(
          projectId,
          '',
          (state: SandboxStateData) => {
            this.handleSandboxState(state);
          },
          operation
        );

        this.status = 'connected';
        logger.debug(`[SandboxWS] Connected to project ${projectId} via agentService`);
      })
      .catch((err: unknown) => {
        if (this.connectionToken !== connectionToken) {
          return;
        }
        logger.error('[SandboxWS] Failed to connect:', err);
        this.status = 'error';
        this.notifyHandlers('onError', err instanceof Error ? err : new Error(String(err)));
      });
  }

  /**
   * Handle incoming sandbox state change from agentService
   */
  private handleSandboxState(state: SandboxStateData): void {
    // Normalize event type from both broadcast and stream formats.
    const normalizedType = (() => {
      const rawType = state.eventType.replace(/^sandbox_/, '');
      switch (rawType) {
        case 'created':
        case 'restarted':
          return 'sandbox_created';
        case 'terminated':
          return 'sandbox_terminated';
        case 'status':
        case 'status_changed':
          return 'sandbox_status';
        case 'desktop_started':
        case 'desktop_stopped':
        case 'desktop_status':
        case 'terminal_started':
        case 'terminal_stopped':
        case 'terminal_status':
        case 'http_service_started':
        case 'http_service_updated':
        case 'http_service_stopped':
        case 'http_service_error':
          return rawType;
        default:
          return state.eventType;
      }
    })();

    const sandboxEvent: BaseSandboxSSEEvent = {
      type: normalizedType as SandboxEventType,
      data: state,
      timestamp: new Date().toISOString(),
    };
    this.routeEvent(sandboxEvent);
  }

  /**
   * Route event to appropriate handler based on event type.
   * Exposed as public for testing purposes.
   */
  routeEvent(event: BaseSandboxSSEEvent): void {
    const { type } = event;

    switch (type) {
      case 'sandbox_created':
        this.notifyHandlers('onSandboxCreated', event);
        break;
      case 'sandbox_terminated':
        this.notifyHandlers('onSandboxTerminated', event);
        break;
      case 'desktop_started':
        this.notifyHandlers('onDesktopStarted', event);
        break;
      case 'desktop_stopped':
        this.notifyHandlers('onDesktopStopped', event);
        break;
      case 'terminal_started':
        this.notifyHandlers('onTerminalStarted', event);
        break;
      case 'terminal_stopped':
        this.notifyHandlers('onTerminalStopped', event);
        break;
      case 'http_service_started':
        this.notifyHandlers('onHttpServiceStarted', event);
        break;
      case 'http_service_updated':
        this.notifyHandlers('onHttpServiceUpdated', event);
        break;
      case 'http_service_stopped':
        this.notifyHandlers('onHttpServiceStopped', event);
        break;
      case 'http_service_error':
        this.notifyHandlers('onHttpServiceError', event);
        break;
      case 'sandbox_status':
      case 'desktop_status':
      case 'terminal_status':
        this.notifyHandlers('onStatusUpdate', event);
        break;
    }
  }

  /**
   * Notify all handlers of an event
   */
  private notifyHandlers<K extends keyof SandboxEventHandler>(
    handlerKey: K,
    ...args: Parameters<NonNullable<SandboxEventHandler[K]>>
  ): void {
    this.handlers.forEach((handler) => {
      try {
        const fn = handler[handlerKey];
        if (typeof fn === 'function') {
          (fn as (...args: unknown[]) => void)(...args);
        }
      } catch (err) {
        logger.error(`[SandboxWS] Handler error for ${handlerKey}:`, err);
      }
    });
  }

  /**
   * Disconnect from WebSocket stream
   */
  disconnect(): void {
    this.connectionToken += 1;
    if (this.unsubscribeFn) {
      this.unsubscribeFn();
      this.unsubscribeFn = null;
    }

    this.status = 'disconnected';
    this.projectId = null;
  }

  /**
   * Get current connection status
   */
  getStatus(): SSEStatus {
    return this.status;
  }
}

// Export singleton instance
export const sandboxSSEService = new SandboxSSEService();
