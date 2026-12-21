import type { UiLeaseBatchRenewItemDto } from '@/generated/UiLeaseBatchRenewItemDto';
import type { UiLeaseBatchRenewRequestDto } from '@/generated/UiLeaseBatchRenewRequestDto';
import type { UiLeaseBatchRenewResponseDto } from '@/generated/UiLeaseBatchRenewResponseDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { API_BASE, HttpError, onHostAuthTokenChange, requestJson } from '@/services/httpBase';

const LEASE_ROOT = API_BASE + '/ui/leases';
const BASE_INIT = {
  method: 'POST',
  credentials: 'same-origin',
  cache: 'no-store',
  redirect: 'error',
} as const;

export const LEASE_RENEW_INTERVAL_MS = 50_000;
export const LEASE_WAKE_GRACE_MS = 15_000;
const LEASE_WAKE_STALE_MS = 45_000;
const LEASE_TRANSIENT_RETRY_MS = 10_000;
const LEASE_WAKE_RETRY_MS = 2_000;
const LEASE_REQUEST_TIMEOUT_MS = 15_000;
const MAX_BATCH_SIZE = 64;

export interface LeaseCoordinatorEntry {
  readonly leaseId: string;
  onRenewed: (item: UiLeaseBatchRenewItemDto) => void;
  onTransientError: (err: unknown) => void;
  onWakeGraceExpired?: () => void;
  isStaleAt?: (nowMs: number) => boolean;
}

export interface LeaseCoordinatorState {
  readonly recovering: boolean;
}

export type LeaseCoordinatorStateListener = (state: LeaseCoordinatorState) => void;

interface RegisteredLease {
  readonly entry: LeaseCoordinatorEntry;
  lastRenewedAtMs: number;
}

function isDocumentHidden(): boolean {
  return typeof document !== 'undefined' && document.hidden;
}

export function isTransientLeaseError(error: unknown): boolean {
  return (
    error instanceof TypeError ||
    (error instanceof HttpError && (error.status >= 500 || error.status === 429)) ||
    (error instanceof DOMException && error.name === 'TimeoutError')
  );
}

function isValidBatchResponse(value: unknown): value is UiLeaseBatchRenewResponseDto {
  return Boolean(
    value &&
      typeof value === 'object' &&
      Array.isArray((value as { results?: unknown }).results),
  );
}

/**
 * Single Host-level batched UI lease renewal coordinator.
 *
 * Replaces N independent 50s renewal timers across session/page/panel leases with
 * one shared loop using `POST /api/v1/ui/leases/renew-batch`, pausing ticks while
 * `document.hidden === true` and granting a brief wake-recovery window on
 * `visibilitychange` / `online` before enforcing client-side lease deadlines.
 */
export class LeaseCoordinator {
  private readonly entries = new Map<string, RegisteredLease>();
  private readonly stateListeners = new Set<LeaseCoordinatorStateListener>();
  private stateSnapshot: LeaseCoordinatorState = { recovering: false };
  private renewTimer: ReturnType<typeof setTimeout> | null = null;
  private graceTimer: ReturnType<typeof setTimeout> | null = null;
  private graceUntil = 0;
  private hiddenSinceMs = 0;
  private lastCycleAtMs = 0;
  private hadTransientError = false;
  private batchUnsupported = false;
  private inFlight: Promise<void> | null = null;
  private rerunAfterFlight = false;
  private authSeq = 0;
  private listenersAttached = false;
  private authUnsub: (() => void) | null = null;

  getState(): LeaseCoordinatorState {
    return this.stateSnapshot;
  }

  isRecovering(): boolean {
    return this.stateSnapshot.recovering;
  }

  subscribeState(listener: LeaseCoordinatorStateListener): () => void {
    this.stateListeners.add(listener);
    return () => {
      this.stateListeners.delete(listener);
    };
  }

  register(entry: LeaseCoordinatorEntry): () => void {
    const wasEmpty = this.entries.size === 0;
    const now = Date.now();
    this.entries.set(entry.leaseId, { entry, lastRenewedAtMs: now });
    this.attachListeners();
    if (wasEmpty) {
      this.lastCycleAtMs = now;
      this.hadTransientError = false;
      if (isDocumentHidden()) {
        this.hiddenSinceMs = now;
      } else {
        this.scheduleNextTick(LEASE_RENEW_INTERVAL_MS);
      }
    }
    let removed = false;
    return () => {
      if (removed) return;
      removed = true;
      const current = this.entries.get(entry.leaseId);
      if (current?.entry === entry) {
        this.entries.delete(entry.leaseId);
      }
      if (this.entries.size === 0) {
        this.teardownIdle();
      }
    };
  }

  markRenewed(leaseId: string): void {
    const record = this.entries.get(leaseId);
    if (record) {
      record.lastRenewedAtMs = Date.now();
    }
  }

  triggerWakeRecovery(): void {
    this.beginWakeRecovery();
  }

  reset(): void {
    this.entries.clear();
    this.authSeq += 1;
    this.teardownIdle();
  }

  private setRecovering(next: boolean): void {
    if (this.stateSnapshot.recovering === next) return;
    this.stateSnapshot = { recovering: next };
    for (const listener of this.stateListeners) {
      try {
        listener(this.stateSnapshot);
      } catch {
        // Isolate subscriber errors
      }
    }
  }

  private attachListeners(): void {
    if (this.listenersAttached) return;
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', this.handleVisibilityChange);
    }
    if (typeof window !== 'undefined') {
      window.addEventListener('online', this.handleOnline);
    }
    this.authUnsub = onHostAuthTokenChange(() => this.handleAuthChange());
    this.listenersAttached = true;
  }

  private detachListeners(): void {
    if (!this.listenersAttached) return;
    if (typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', this.handleVisibilityChange);
    }
    if (typeof window !== 'undefined') {
      window.removeEventListener('online', this.handleOnline);
    }
    if (this.authUnsub) {
      this.authUnsub();
      this.authUnsub = null;
    }
    this.listenersAttached = false;
  }

  private clearRenewTimer(): void {
    if (this.renewTimer) {
      clearTimeout(this.renewTimer);
      this.renewTimer = null;
    }
  }

  private clearGraceTimer(): void {
    if (this.graceTimer) {
      clearTimeout(this.graceTimer);
      this.graceTimer = null;
    }
  }

  private teardownIdle(): void {
    this.clearRenewTimer();
    this.clearGraceTimer();
    this.detachListeners();
    this.graceUntil = 0;
    this.hiddenSinceMs = 0;
    this.lastCycleAtMs = 0;
    this.hadTransientError = false;
    this.batchUnsupported = false;
    this.rerunAfterFlight = false;
    this.setRecovering(false);
  }

  private handleAuthChange(): void {
    this.authSeq += 1;
    this.clearGraceTimer();
    this.graceUntil = 0;
    this.batchUnsupported = false;
    this.hadTransientError = false;
    this.rerunAfterFlight = false;
    this.setRecovering(false);
  }

  private hasStaleOrExpiredEntry(nowMs: number): boolean {
    for (const record of this.entries.values()) {
      if (record.entry.isStaleAt) {
        if (record.entry.isStaleAt(nowMs)) return true;
      } else if (nowMs - record.lastRenewedAtMs > LEASE_WAKE_STALE_MS) {
        return true;
      }
    }
    return false;
  }

  private readonly handleVisibilityChange = (): void => {
    if (this.entries.size === 0) return;
    if (isDocumentHidden()) {
      if (this.hiddenSinceMs === 0) {
        this.hiddenSinceMs = Date.now();
      }
      this.clearRenewTimer();
      return;
    }
    const now = Date.now();
    const hiddenMs = this.hiddenSinceMs > 0 ? now - this.hiddenSinceMs : 0;
    this.hiddenSinceMs = 0;
    const needsWakeRenewal =
      this.hadTransientError ||
      hiddenMs >= LEASE_WAKE_STALE_MS ||
      this.hasStaleOrExpiredEntry(now);
    if (needsWakeRenewal) {
      this.beginWakeRecovery();
    } else {
      const elapsed = this.lastCycleAtMs > 0 ? now - this.lastCycleAtMs : 0;
      const remaining = Math.max(1_000, LEASE_RENEW_INTERVAL_MS - elapsed);
      this.scheduleNextTick(remaining);
    }
  };

  private readonly handleOnline = (): void => {
    if (this.entries.size === 0 || isDocumentHidden()) return;
    this.beginWakeRecovery();
  };

  private beginWakeRecovery(): void {
    if (this.entries.size === 0) return;
    const now = Date.now();
    this.graceUntil = Math.max(this.graceUntil, now + LEASE_WAKE_GRACE_MS);
    this.clearGraceTimer();
    this.graceTimer = setTimeout(() => {
      this.graceTimer = null;
      this.finishWakeRecovery(true);
    }, Math.max(0, this.graceUntil - now));
    this.setRecovering(true);
    void this.runCycle(true);
  }

  private finishWakeRecovery(graceExpired: boolean): void {
    this.clearGraceTimer();
    this.graceUntil = 0;
    this.setRecovering(false);
    if (!graceExpired) return;
    for (const record of Array.from(this.entries.values())) {
      try {
        record.entry.onWakeGraceExpired?.();
      } catch {
        // Isolate entry errors
      }
    }
  }

  private scheduleNextTick(delayMs: number): void {
    if (this.entries.size === 0 || isDocumentHidden()) return;
    this.clearRenewTimer();
    this.renewTimer = setTimeout(() => {
      this.renewTimer = null;
      if (this.entries.size > 0 && !isDocumentHidden()) {
        void this.runCycle(false);
      }
    }, Math.max(0, delayMs));
  }

  private runCycle(fromWake: boolean): Promise<void> {
    if (this.entries.size === 0) return Promise.resolve();
    if (this.inFlight) {
      if (fromWake) this.rerunAfterFlight = true;
      return this.inFlight;
    }
    this.clearRenewTimer();
    const expectedAuthSeq = this.authSeq;
    const task = this.executeCycle(expectedAuthSeq);
    this.inFlight = task;
    return task;
  }

  private async executeCycle(expectedAuthSeq: number): Promise<void> {
    let anyTransient = false;
    try {
      const leaseIds = Array.from(this.entries.keys());
      if (leaseIds.length === 0) return;
      if (this.batchUnsupported) {
        anyTransient = await this.renewIndividually(leaseIds, expectedAuthSeq);
      } else {
        anyTransient = await this.renewInBatches(leaseIds, expectedAuthSeq);
      }
    } finally {
      this.inFlight = null;
    }

    if (this.authSeq !== expectedAuthSeq || this.entries.size === 0) return;

    if (this.rerunAfterFlight) {
      this.rerunAfterFlight = false;
      if (anyTransient || this.hasStaleOrExpiredEntry(Date.now())) {
        void this.runCycle(this.stateSnapshot.recovering);
        return;
      }
    }

    if (!anyTransient) {
      this.hadTransientError = false;
      this.lastCycleAtMs = Date.now();
      if (this.stateSnapshot.recovering) {
        this.finishWakeRecovery(false);
      }
      if (!isDocumentHidden() && this.entries.size > 0) {
        this.scheduleNextTick(LEASE_RENEW_INTERVAL_MS);
      }
      return;
    }

    this.hadTransientError = true;
    if (this.stateSnapshot.recovering) {
      const remainingGrace = this.graceUntil - Date.now();
      if (remainingGrace > 0) {
        this.scheduleNextTick(Math.min(LEASE_WAKE_RETRY_MS, remainingGrace));
        return;
      }
      this.finishWakeRecovery(true);
    }
    if (!isDocumentHidden() && this.entries.size > 0) {
      this.scheduleNextTick(LEASE_TRANSIENT_RETRY_MS);
    }
  }

  private async renewInBatches(
    leaseIds: readonly string[],
    expectedAuthSeq: number,
  ): Promise<boolean> {
    let anyTransient = false;
    for (let i = 0; i < leaseIds.length; i += MAX_BATCH_SIZE) {
      if (this.authSeq !== expectedAuthSeq) return false;
      const chunk = leaseIds.slice(i, i + MAX_BATCH_SIZE);
      if (this.batchUnsupported) {
        if (await this.renewIndividually(chunk, expectedAuthSeq)) {
          anyTransient = true;
        }
        continue;
      }
      const payload: UiLeaseBatchRenewRequestDto = { lease_ids: chunk };
      try {
        const resp = await requestJson<UiLeaseBatchRenewResponseDto>(
          `${LEASE_ROOT}/renew-batch`,
          {
            ...BASE_INIT,
            body: JSON.stringify(payload),
            signal: AbortSignal.timeout(LEASE_REQUEST_TIMEOUT_MS),
          },
        );
        if (this.authSeq !== expectedAuthSeq) return false;
        if (!isValidBatchResponse(resp)) {
          if (await this.renewIndividually(chunk, expectedAuthSeq)) {
            anyTransient = true;
          }
          continue;
        }
        if (this.dispatchBatchResults(chunk, resp.results)) {
          anyTransient = true;
        }
      } catch (err) {
        if (this.authSeq !== expectedAuthSeq) return false;
        if (err instanceof HttpError && (err.status === 404 || err.status === 405)) {
          this.batchUnsupported = true;
          if (await this.renewIndividually(chunk, expectedAuthSeq)) {
            anyTransient = true;
          }
          continue;
        }
        if (err instanceof HttpError && !isTransientLeaseError(err)) {
          for (const id of chunk) {
            this.deliverItem(id, { lease_id: id, status: err.status, error: err.message });
          }
          continue;
        }
        anyTransient = true;
        for (const id of chunk) {
          this.deliverTransientError(id, err);
        }
      }
    }
    return anyTransient;
  }

  private dispatchBatchResults(
    requestedIds: readonly string[],
    results: readonly UiLeaseBatchRenewItemDto[],
  ): boolean {
    let anyTransient = false;
    const byId = new Map<string, UiLeaseBatchRenewItemDto>();
    for (const item of results) {
      if (item && typeof item.lease_id === 'string') {
        byId.set(item.lease_id, item);
      }
    }
    for (const id of requestedIds) {
      const item = byId.get(id);
      if (!item) {
        this.deliverItem(id, { lease_id: id, status: 404, error: 'Missing lease result' });
        continue;
      }
      if (item.status >= 500 || item.status === 429) {
        anyTransient = true;
        this.deliverTransientError(id, new HttpError(item.status, item.error ?? ''));
        continue;
      }
      this.deliverItem(id, item);
    }
    return anyTransient;
  }

  private async renewIndividually(
    leaseIds: readonly string[],
    expectedAuthSeq: number,
  ): Promise<boolean> {
    let anyTransient = false;
    await Promise.all(
      leaseIds.map(async (id) => {
        if (this.authSeq !== expectedAuthSeq || !this.entries.has(id)) return;
        try {
          const lease = await requestJson<UiLeaseDto>(
            `${LEASE_ROOT}/${encodeURIComponent(id)}/renew`,
            { ...BASE_INIT, signal: AbortSignal.timeout(LEASE_REQUEST_TIMEOUT_MS) },
          );
          if (this.authSeq !== expectedAuthSeq) return;
          this.deliverItem(id, { lease_id: id, status: 200, lease });
        } catch (err) {
          if (this.authSeq !== expectedAuthSeq) return;
          if (isTransientLeaseError(err)) {
            anyTransient = true;
            this.deliverTransientError(id, err);
          } else if (err instanceof HttpError) {
            this.deliverItem(id, { lease_id: id, status: err.status, error: err.message });
          } else {
            anyTransient = true;
            this.deliverTransientError(id, err);
          }
        }
      }),
    );
    return anyTransient;
  }

  private deliverItem(leaseId: string, item: UiLeaseBatchRenewItemDto): void {
    const record = this.entries.get(leaseId);
    if (!record) return;
    if (item.status === 200 && item.lease) {
      record.lastRenewedAtMs = Date.now();
    }
    try {
      record.entry.onRenewed(item);
    } catch {
      // Isolate entry errors
    }
  }

  private deliverTransientError(leaseId: string, err: unknown): void {
    const record = this.entries.get(leaseId);
    if (!record) return;
    try {
      record.entry.onTransientError(err);
    } catch {
      // Isolate entry errors
    }
  }
}

export const leaseCoordinator = new LeaseCoordinator();

export function subscribeCoordinatorState(
  listener: LeaseCoordinatorStateListener,
): () => void {
  return leaseCoordinator.subscribeState(listener);
}
