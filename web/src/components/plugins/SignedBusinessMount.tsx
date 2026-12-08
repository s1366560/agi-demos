import { SignedSlotMountV2, type SignedSlotMountResourceV2 } from '@agistack/plugin-slots';

export type SignedBusinessDocumentV2 = SignedSlotMountResourceV2;

/** Mount one verified signed document. Unmount drops the document state. */
export function SignedBusinessMount({
  document,
  onAction,
}: {
  readonly document: SignedBusinessDocumentV2 | null;
  readonly onAction?: (id: string, payload?: Record<string, unknown>) => void;
}) {
  return (
    <SignedSlotMountV2
      resource={document}
      target="web"
      slotId="signed-business"
      title="signed-business-slot"
      testId="signed-business-slot"
      onAction={onAction}
    />
  );
}
