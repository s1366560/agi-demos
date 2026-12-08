import { decodeSlotActionV2, type SlotActionV2 } from './ownerContext';
import { SLOT_MESSAGE_SOURCE } from './protocol';

/** Frame and port messages share one source. Identity fields still distinguish a port message. */
export const SLOT_PORT_MESSAGE_SOURCE_V2 = SLOT_MESSAGE_SOURCE;

export interface SlotBridgeIdentityV2 {
  readonly slotId: string;
  readonly mountId: string;
  readonly instanceNonce: string;
  readonly generationId: string;
}

export interface SignedSlotCommandAction {
  readonly type: 'plugin.ui';
  readonly id: string;
  readonly payload?: Record<string, unknown>;
}

export type SlotPortActionV2 = SlotActionV2 | SignedSlotCommandAction;

function decodePortAction(value: unknown): SlotPortActionV2 | null {
  if (!value || typeof value !== 'object' || !('type' in value) || value.type !== 'plugin.ui')
    return decodeSlotActionV2(value);
  if (!('id' in value) || typeof value.id !== 'string') return null;
  if (!('payload' in value) || value.payload === undefined) return { type: 'plugin.ui', id: value.id };
  if (!value.payload || typeof value.payload !== 'object' || Array.isArray(value.payload)) return null;
  return { type: 'plugin.ui', id: value.id, payload: value.payload as Record<string, unknown> };
}

export type SlotPortPayloadV2 =
  | { readonly type: 'slot:ready' }
  | { readonly type: 'slot:connect' }
  | {
      readonly type: 'slot:hello';
      readonly protocol: 2;
      readonly versions: readonly number[];
      readonly capabilities: readonly string[];
    }
  | { readonly type: 'slot:init'; readonly payload: unknown }
  | { readonly type: 'slot:dispose' }
  | { readonly type: 'slot:resize'; readonly height: number }
  | { readonly type: 'slot:action'; readonly action: SlotPortActionV2 }
  | { readonly type: 'slot:error'; readonly message: string };

export type SlotPortMessageV2 = SlotBridgeIdentityV2 &
  SlotPortPayloadV2 & {
    readonly source: typeof SLOT_PORT_MESSAGE_SOURCE_V2;
  };

export function encodeSlotPortMessageV2(
  identity: SlotBridgeIdentityV2,
  payload: SlotPortPayloadV2,
): SlotPortMessageV2 {
  return { source: SLOT_PORT_MESSAGE_SOURCE_V2, ...identity, ...payload };
}

export function matchesSlotBridgeIdentityV2(
  value: SlotBridgeIdentityV2,
  expected: SlotBridgeIdentityV2,
): boolean {
  return (
    value.slotId === expected.slotId &&
    value.mountId === expected.mountId &&
    value.instanceNonce === expected.instanceNonce &&
    value.generationId === expected.generationId
  );
}

/** Validate every message received at the iframe/MessagePort trust boundary. */
export function decodeSlotPortMessageV2(
  value: unknown,
): SlotPortMessageV2 | null {
  if (typeof value !== 'object' || value === null || Array.isArray(value))
    return null;
  const row = value as Record<string, unknown>;
  if (
    row.source !== SLOT_PORT_MESSAGE_SOURCE_V2 ||
    typeof row.slotId !== 'string' ||
    !row.slotId ||
    typeof row.mountId !== 'string' ||
    !row.mountId ||
    typeof row.instanceNonce !== 'string' ||
    !row.instanceNonce ||
    typeof row.generationId !== 'string' ||
    !row.generationId
  )
    return null;
  const identity = {
    slotId: row.slotId,
    mountId: row.mountId,
    instanceNonce: row.instanceNonce,
    generationId: row.generationId,
  };
  switch (row.type) {
    case 'slot:ready':
    case 'slot:connect':
    case 'slot:dispose':
      return encodeSlotPortMessageV2(identity, { type: row.type });
    case 'slot:hello': {
      const versions = row.versions;
      const capabilities = row.capabilities;
      if (
        row.protocol !== 2 ||
        !Array.isArray(versions) ||
        versions.length === 0 ||
        versions.some((version) => typeof version !== 'number' || !Number.isInteger(version)) ||
        !Array.isArray(capabilities) ||
        capabilities.some((capability) => typeof capability !== 'string' || !capability)
      )
        return null;
      return encodeSlotPortMessageV2(identity, {
        type: 'slot:hello',
        protocol: 2,
        versions,
        capabilities,
      });
    }
    case 'slot:init':
      return encodeSlotPortMessageV2(identity, {
        type: row.type,
        payload: row.payload,
      });
    case 'slot:resize':
      return typeof row.height === 'number' &&
        Number.isFinite(row.height) &&
        row.height > 0
        ? encodeSlotPortMessageV2(identity, {
            type: row.type,
            height: row.height,
          })
        : null;
    case 'slot:action': {
      const action = decodePortAction(row.action);
      return action
        ? encodeSlotPortMessageV2(identity, { type: row.type, action })
        : null;
    }
    case 'slot:error':
      return typeof row.message === 'string'
        ? encodeSlotPortMessageV2(identity, {
            type: row.type,
            message: row.message,
          })
        : null;
    default:
      return null;
  }
}
