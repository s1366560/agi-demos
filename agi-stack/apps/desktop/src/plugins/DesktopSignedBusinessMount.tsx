import { SignedSlotMountV2, type SignedMountProps } from '@agistack/plugin-slots';
import { marketText } from '../../../../packages/plugin-marketplace-ui/src/pluginMarketText';

export function DesktopSignedBusinessMount({
  resource,
  generationId,
  locale,
  onAction,
}: Pick<SignedMountProps, 'resource' | 'locale' | 'onAction'> & { generationId?: string }) {
  if (!resource) return null;
  const labels = marketText(locale || document.documentElement.lang || navigator.language);
  return (
    <SignedSlotMountV2
      slotId="desktop-signed"
      title="desktop-signed-business"
      testId="desktop-signed-business"
      resource={resource}
      target="desktop-renderer"
      generationId={generationId ?? resource.digest}
      locale={locale}
      onAction={onAction}
      loading={labels.loadingDetail}
      unavailable={labels.rendererUnavailable}
      retry={labels.retry}
    />
  );
}
