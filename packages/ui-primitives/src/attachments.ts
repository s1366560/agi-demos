import { createContext, useContext } from 'react';

const AttachmentUrl = createContext<((id: string) => string) | undefined>(undefined);
export const AttachmentUrlProvider = AttachmentUrl.Provider;
export const useAttachmentUrl = () => useContext(AttachmentUrl);
