import { searchEn, searchZh } from './searchMessages';
import type { ComponentProps } from 'react';
import { useI18n } from '../../i18n';
import { ConversationSearch as PackageConversationSearch } from './conversationSearchView';

export function ConversationSearch(props: Omit<ComponentProps<typeof PackageConversationSearch>, 't'>) {
  const { t } = useI18n(searchEn, searchZh);
  return <PackageConversationSearch {...props} t={t} />;
}
