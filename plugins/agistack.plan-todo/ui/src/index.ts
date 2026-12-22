import { PlanProvider, usePlan, usePlanHydration } from './provider';
import { PlanReviewCard, ModeToggle, TodoDock } from './composer';
import { en, zhCN } from './locale';
import './styles.css';
export { PlanPreviewTab, PlanTabSlot } from './PlanPreviewTab';

export {
    PlanProvider, usePlan, usePlanHydration,
    PlanReviewCard, ModeToggle, TodoDock,
  };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: {
    PlanProvider, usePlan, usePlanHydration,
    PlanReviewCard, ModeToggle, TodoDock,
  } },
  translations: { en, 'zh-CN': zhCN },
  sessionProvider: PlanProvider,
} as const;

export { PlanSurface, type PlanSnapshot } from './PlanSurface';
