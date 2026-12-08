import { useCallback, type ReactNode } from 'react';

import { useTranslation } from 'react-i18next';

import {
  createPluginSlotDocumentV2,
  hasPluginSlotResourceV2,
} from '@/services/pluginSlotResourceV2';

import { SlotFrame } from '../../../../agi-stack/packages/plugin-slots/src/SlotFrame';

import type { UiSlotDefinition } from '@/types/pluginSlots';

import type { SlotActionV2, SlotBridgeIdentityV2, SlotContextV2 } from '@agistack/plugin-slots';

export interface PluginSlotHostProps {
  readonly slot: UiSlotDefinition;
  readonly generationId?: string | undefined;
  readonly initPayload?: SlotContextV2 | undefined;
  readonly onAction?: (action: SlotActionV2) => void;
  readonly onError?: ((message: string) => void) | undefined;
  readonly fallback?: ReactNode;
}

export function PluginSlotHost({
  slot,
  generationId = 'standalone',
  initPayload,
  onAction,
  onError,
  fallback,
}: PluginSlotHostProps) {
  const { t } = useTranslation();
  const loadDocument = useCallback(
    (identity: SlotBridgeIdentityV2) => createPluginSlotDocumentV2(slot.moduleRef, identity),
    [slot.moduleRef]
  );
  if (!hasPluginSlotResourceV2(slot.moduleRef))
    return (
      <div role="status" data-testid={`plugin-slot-fallback-${slot.id}`}>
        {fallback ?? t('plugins.rendererUnavailable')}
      </div>
    );
  return (
    <SlotFrame
      slotId={slot.id}
      mountId={slot.slot}
      generationId={generationId}
      loadDocument={loadDocument}
      initPayload={initPayload}
      autoSize
      title={`plugin-slot-${slot.pluginId}-${slot.id}`}
      testId={`plugin-slot-${slot.id}`}
      fallback={fallback ?? t('plugins.rendererUnavailable')}
      retryLabel={t('plugins.retryRenderer')}
      onError={onError}
      onAction={(action) => {
        if (action.type !== 'plugin.ui') onAction?.(action);
      }}
    />
  );
}
