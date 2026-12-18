import { createContext, useContext, useLayoutEffect, useMemo, useState, type ReactNode } from 'react';

type Published = { key:symbol; value:unknown };
type Publish = (entry:Published) => () => void;
const Output = createContext<Publish | null>(null);
const Values = createContext<ReadonlyMap<symbol, unknown>>(new Map());

/** Keep the surrounding workspace mounted when replacing a session provider.
 * Only code from the same ESM instance has its private context key. */
export function SessionProviderHost({ provider, children }: { provider: ReactNode; children:ReactNode }) {
  const outer = useContext(Values);
  const [current, set] = useState<Published>();
  const publish = useMemo<Publish>(() => entry => {
    set(entry);
    return () => set(active => active === entry ? undefined : active);
  }, []);
  const values = useMemo(() => current ? new Map(outer).set(current.key,current.value) : outer, [outer,current]);
  return <>
    <Output.Provider value={publish}>{provider}</Output.Provider>
    <Values.Provider value={values}>{children}</Values.Provider>
  </>;
}

export function createSessionContext<T>() {
  const key = Symbol();
  function Publish({value}: {value:T}) {
    const publish = useContext(Output);
    useLayoutEffect(() => publish?.({key,value}), [publish,value]);
    return null;
  }
  return { Publish, useValue: () => useContext(Values).get(key) as T | undefined };
}
