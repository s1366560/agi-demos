/**
 * Frontend plugin slot contract (P3), mirroring
 * `src/domain/ports/plugins/ui.py` on the backend.
 */

import type { UiSlotKind } from './generatedSlotKind';

export type { UiSlotKind };

export interface UiSlotDefinition {
  pluginId: string;
  slot: UiSlotKind;
  id: string;
  /** Capability contract id, e.g. `tool-result:memory_search` (renderer key). */
  contract: string;
  moduleRef: string;
  permission: string;
  sandbox: boolean;
}
