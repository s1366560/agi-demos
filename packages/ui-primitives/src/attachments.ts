import { createContext, useContext, type ComponentType, type ReactNode } from 'react';

/** A URL alone cannot authenticate an image or download in a bearer session.
 * The caller may supply an image renderer and a user-initiated download. */
type AttachmentSource = ((id:string) => string) & {
  Preview?: ComponentType<{id:string; children:(src?:string) => ReactNode}>;
  download?: (id:string,name:string) => void;
  copyText?: (text:string) => Promise<void>;
};
const AttachmentUrl = createContext<AttachmentSource | undefined>(undefined);
export const AttachmentUrlProvider = AttachmentUrl.Provider;
export const useAttachmentUrl = () => useContext(AttachmentUrl);
