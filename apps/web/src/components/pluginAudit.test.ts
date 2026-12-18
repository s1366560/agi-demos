import { afterEach, expect, it } from 'vitest';

import type { PluginLogEntryDto } from '@/generated/PluginLogEntryDto';
import { localeRuntime } from '@/i18n/localeRuntime';
import { auditLine } from './pluginAudit';

const t = localeRuntime.translate.bind(localeRuntime);
const entry: PluginLogEntryDto = {
  timestamp_ms: 0, level: 'warn', category: 'lifecycle', plugin_id: 'demo', task_id: null,
  message: '', details: {},
};

afterEach(() => localeRuntime.setLocale('en'));

it.each([
  {
    category: 'config', level: 'info', details: { revision: 2 },
    message: "Patched config for 'demo' (rev 2)", zh: '已部分更新插件“demo”的配置（修订版 2）',
  },
  {
    category: 'install', message: 'Explicit risk accepted for an untrusted publisher',
    zh: '已明确接受来自不受信任发布者的风险',
  },
  {
    plugin_id: null, level: 'info', message: 'Applied 3 profile row changes',
    zh: '已应用 3 项插件配置变更',
  },
  {
    category: 'compatibility', message: 'Refused to mount incompatible plugin on boot: engine >= 3',
    zh: '启动时因兼容性问题拒绝挂载插件（engine >= 3）',
  },
  {
    plugin_id: null, message: "Skipped invalid installed package '/opt/demo's plugin': invalid: manifest",
    zh: "已跳过安装目录中的无效插件包“/opt/demo's plugin”，错误信息为 invalid: manifest",
  },
  {
    message: 'Skipped disk package conflicting with a native instance',
    zh: '已跳过与原生实例冲突的本地插件包',
  },
  {
    message: 'Package entry verification failed on boot: digest mismatch',
    zh: '启动时插件包条目校验失败，错误信息为 digest mismatch',
  },
])('localizes $message and keeps the raw line available', ({ zh, ...fields }) => {
  const log = { ...entry, ...fields };
  const original = auditLine(t, log, true);
  expect(auditLine(t, log, false)).toBe(original);
  localeRuntime.setLocale('zh-CN');
  expect(auditLine(t, log, false)).toContain(zh);
  expect(auditLine(t, log, true)).toBe(original);
});

it('preserves unknown messages and mismatched host data', () => {
  localeRuntime.setLocale('zh-CN');
  for (const fields of [
    { category: 'config', message: "Patched config for 'demo' (rev 2)", details: { revision: 9 } },
    { category: 'custom', message: 'Package entry verification failed on boot: unknown' },
    { message: 'Applied 3 profile row changes' },
    { plugin_id: null, message: 'Applied a new configuration' },
  ]) {
    expect(auditLine(t, { ...entry, ...fields }, false)).toContain(fields.message);
  }
});
