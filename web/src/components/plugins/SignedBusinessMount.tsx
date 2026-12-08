import { useTranslation } from 'react-i18next';

import {
  SignedSlotMountV2,
  type SignedSlotMountResourceV2,
  type SignedMountProps,
} from '@agistack/plugin-slots';

export type SignedBusinessDocumentV2 = SignedSlotMountResourceV2;

export function SignedBusinessMount({
  document,
  generationId,
  onAction,
}: {
  document: SignedBusinessDocumentV2 | null;
  generationId?: string;
  onAction?: SignedMountProps['onAction'];
}) {
  const { t, i18n } = useTranslation();
  return (
    <SignedSlotMountV2
      slotId="signed-business"
      title="signed-business-slot"
      testId="signed-business-slot"
      resource={document}
      generationId={generationId ?? document?.digest ?? 'standalone'}
      target="web"
      locale={i18n.language}
      onAction={onAction}
      loading={t('common.loading')}
      unavailable={t('plugins.rendererUnavailable')}
      retry={t('plugins.retryRenderer')}
    />
  );
}
