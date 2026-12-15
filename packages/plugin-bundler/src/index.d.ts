import type { UserConfig } from 'vite';
export { sharedModules } from './shared.mjs';
export interface PluginBuildOptions {
  pluginId: string;
  root?: string;
  entry?: string;
  outDir?: string;
  externalImports?: string[];
}
export function pluginPreset(options: PluginBuildOptions): UserConfig;
export { pluginPreset as defineAgiStackPluginBuild };
