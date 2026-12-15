import { createContext, useContext, type ReactNode } from 'react';

const Contributions = createContext<ReactNode>(null);

/** The provider tree adds and removes sections together with their owning plugin. */
export function GeneralSettingsContribution({ section, children }: {
  section: ReactNode;
  children: ReactNode;
}) {
  const parent = useContext(Contributions);
  return <Contributions.Provider value={<>{parent}{section}</>}>{children}</Contributions.Provider>;
}

export function GeneralSettingsContributions() {
  return useContext(Contributions);
}
