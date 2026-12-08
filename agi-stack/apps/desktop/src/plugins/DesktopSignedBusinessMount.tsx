import { SignedSlotMountV2, type SignedSlotMountResourceV2 } from '@agistack/plugin-slots';

type Resource = SignedSlotMountResourceV2 | null;

/** Desktop mount for a digest-checked slot document. A null resource clears the frame. */
export function DesktopSignedBusinessMount({
  resource,
  onAction,
}: {
  resource: Resource;
  onAction?: (id: string, payload?: Record<string, unknown>) => void;
}) {
  return (
    <SignedSlotMountV2
      resource={resource}
      target="desktop-renderer"
      slotId="desktop-signed"
      title="desktop-signed-business"
      onAction={onAction}
    />
  );
}
