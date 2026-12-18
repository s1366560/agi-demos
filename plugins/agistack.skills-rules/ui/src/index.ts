import { SkillsPanel } from './SkillsPanel';
import { SkillsProvider, useListSkills } from './SkillsProvider';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';


export { SkillsPanel, SkillsProvider, useListSkills };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { SkillsPanel, SkillsProvider, useListSkills } },
} satisfies ClientUiContributions;
