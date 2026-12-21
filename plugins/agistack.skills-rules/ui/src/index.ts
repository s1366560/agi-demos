import { SkillsPanel, SkillsSettingsView } from './SkillsPanel';
import { SkillsProvider, useListSkills, useSkillsRevision } from './SkillsProvider';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';


export { SkillsPanel, SkillsSettingsView, SkillsProvider, useListSkills, useSkillsRevision };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { SkillsPanel, SkillsProvider, useListSkills, useSkillsRevision } },
  settings: { skills: SkillsSettingsView },
} satisfies ClientUiContributions;
