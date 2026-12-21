import { SkillsPanel } from './SkillsPanel';
import { SkillsProvider, useListSkills } from './SkillsProvider';
import { en, zhCN } from './locale';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';

export { SkillsPanel, SkillsProvider, useListSkills };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { SkillsPanel, SkillsProvider, useListSkills } },
  translations: { en, 'zh-CN': zhCN },
} satisfies ClientUiContributions;
