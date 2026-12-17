import { usePackageBindings } from './composition';
import { useMemo } from 'react';
import { usePlanHydration } from '@agistack/plan-todo-ui/provider';
import { useDeliverablesHydration } from '@agistack/deliverables-ui/provider';

/** Bind only the active packages' public hydration callbacks to the session lifecycle. */
export function useSessionExtensions() {
  const hydratePlan = usePackageBindings().plan?.usePlanHydration ?? usePlanHydration;
  const { refresh, onResume } = hydratePlan();
  const useHydration = usePackageBindings().deliverables?.useDeliverablesHydration ?? useDeliverablesHydration;
  const deliverables = useHydration();
  const refreshByTool = useMemo(() => new Map([...refresh, ...deliverables]), [refresh, deliverables]);
  return { refreshByTool, onResume };
}
