import { useTranslation } from 'react-i18next';

import {
  SignedSlotMount,
  type SignedSlotDocument,
  type SignedMountProps,
} from '../../../../agi-stack/packages/plugin-slots/src/SignedSlotMount';

export type SignedBusinessDocumentV2 = SignedSlotDocument;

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
    <SignedSlotMount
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
