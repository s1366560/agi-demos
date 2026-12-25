export const en = {
  'cloudSandbox.title': 'Cloud Sandbox Infrastructure',
  'cloudSandbox.refresh': 'Refresh',
  'cloudSandbox.healthCardTitle': 'Runtime Failover & Health',
  'cloudSandbox.configuredProvider': 'Configured provider',
  'cloudSandbox.effectiveProvider': 'Effective provider',
  'cloudSandbox.fallbackProvider': 'Fallback provider',
  'cloudSandbox.fallbackDisabled': 'Disabled',
  'cloudSandbox.persistenceModeLabel': 'Workspace Persistence Mode',
  'cloudSandbox.persistenceDurable': 'Durable Volume (CubeSandbox, no silent downgrade)',
  'cloudSandbox.persistenceEphemeral': 'Ephemeral Local Dev (not cross-node durable)',
  'cloudSandbox.persistenceStatusLabel': 'Persistence',
  'cloudSandbox.persistenceDurableBadge': 'Durable volume',
  'cloudSandbox.persistenceEphemeralBadge': 'Ephemeral (non-durable)',
  'cloudSandbox.degradedBanner': 'Degraded failover active: running on {effective} (fallback from {configured}).',
  'cloudSandbox.healthyStatus': 'Primary provider active',
  'cloudSandbox.activeProviderLabel': 'Active Sandbox Infrastructure',
  'cloudSandbox.lifecycleLabel': 'Sandbox Lifecycle',
  'cloudSandbox.lifecyclePerSession': 'Per-Session Persistent',
  'cloudSandbox.lifecycleEphemeral': 'Ephemeral Per-Command',
  'cloudSandbox.cubeOption': 'CubeSandbox (MicroVM / E2B)',
  'cloudSandbox.dockerOption': 'Docker (Hardened Container)',
  'cloudSandbox.cubeUrlLabel': 'CubeAPI / E2B Endpoint URL',
  'cloudSandbox.cubeTemplateLabel': 'Template ID',
  'cloudSandbox.cubeDomainLabel': 'Sandbox Domain',
  'cloudSandbox.cubeApiKeyConfigured': 'API Key (configured)',
  'cloudSandbox.cubeApiKeyOptional': 'API Key (optional)',
  'cloudSandbox.cubeApiKeyPlaceholder': 'Leave blank to keep existing',
  'cloudSandbox.cubeProxyIpLabel': 'CubeProxy Node IP (optional)',
  'cloudSandbox.cubeProxyPortLabel': 'CubeProxy Port',
  'cloudSandbox.dockerImageLabel': 'Docker Image',
  'cloudSandbox.idleTimeoutLabel': 'Idle Timeout (seconds)',
  'cloudSandbox.allowInternet': 'Allow outbound internet access inside cloud sandboxes',
  'cloudSandbox.applying': 'Applying...',
  'cloudSandbox.applySwitch': 'Apply & Hot-Switch Provider',
  'cloudSandbox.testing': 'Testing...',
  'cloudSandbox.testConnection': 'Test Connection',
  'cloudSandbox.activeSandboxes': 'Active Session Sandboxes ({count})',
  'cloudSandbox.noSandboxes': 'No active cloud sandboxes for this tenant.',
  'cloudSandbox.sandboxMeta': 'Session: {session} · Template: {template} · State: {state}',
  'cloudSandbox.pause': 'Pause',
  'cloudSandbox.resume': 'Resume',
  'cloudSandbox.destroy': 'Destroy',
  'cloudSandbox.destroyTitle': 'Destroy cloud sandbox?',
  'cloudSandbox.destroyDesc': 'Permanently terminate sandbox {id} ({provider}) and discard ephemeral state.',
  'cloudSandbox.confirm': 'Destroy',
  'cloudSandbox.cancel': 'Cancel',
} as const;

export type CloudSandboxI18nKey = keyof typeof en;

export const zhCN: Record<CloudSandboxI18nKey, string> = {
  'cloudSandbox.title': '云端沙箱基础设施',
  'cloudSandbox.refresh': '刷新',
  'cloudSandbox.healthCardTitle': '运行时容灾与健康状态',
  'cloudSandbox.configuredProvider': '配置的提供方',
  'cloudSandbox.effectiveProvider': '当前生效提供方',
  'cloudSandbox.fallbackProvider': '降级备用提供方',
  'cloudSandbox.fallbackDisabled': '未启用',
  'cloudSandbox.persistenceModeLabel': '工作区持久化模式',
  'cloudSandbox.persistenceDurable': '持久卷模式（CubeSandbox，禁止静默降级）',
  'cloudSandbox.persistenceEphemeral': '临时本地开发模式（不跨节点持久化）',
  'cloudSandbox.persistenceStatusLabel': '持久化模式',
  'cloudSandbox.persistenceDurableBadge': '持久卷已启用',
  'cloudSandbox.persistenceEphemeralBadge': '非持久（临时模式）',
  'cloudSandbox.degradedBanner': '已触发降级容灾：当前使用 {effective}（由 {configured} 降级）。',
  'cloudSandbox.healthyStatus': '主提供方运行正常',
  'cloudSandbox.activeProviderLabel': '当前沙箱引擎',
  'cloudSandbox.lifecycleLabel': '沙箱生命周期',
  'cloudSandbox.lifecyclePerSession': '按会话持久化',
  'cloudSandbox.lifecycleEphemeral': '按命令临时创建',
  'cloudSandbox.cubeOption': 'CubeSandbox（MicroVM / E2B）',
  'cloudSandbox.dockerOption': 'Docker（加固容器）',
  'cloudSandbox.cubeUrlLabel': 'CubeAPI / E2B 端点地址',
  'cloudSandbox.cubeTemplateLabel': '模板 ID',
  'cloudSandbox.cubeDomainLabel': '沙箱域名',
  'cloudSandbox.cubeApiKeyConfigured': 'API 密钥（已配置）',
  'cloudSandbox.cubeApiKeyOptional': 'API 密钥（可选）',
  'cloudSandbox.cubeApiKeyPlaceholder': '留空则保留现有密钥',
  'cloudSandbox.cubeProxyIpLabel': 'CubeProxy 节点 IP（可选）',
  'cloudSandbox.cubeProxyPortLabel': 'CubeProxy 端口',
  'cloudSandbox.dockerImageLabel': 'Docker 镜像',
  'cloudSandbox.idleTimeoutLabel': '空闲超时（秒）',
  'cloudSandbox.allowInternet': '允许云端沙箱访问外部互联网',
  'cloudSandbox.applying': '正在应用...',
  'cloudSandbox.applySwitch': '应用并热切换引擎',
  'cloudSandbox.testing': '测试中...',
  'cloudSandbox.testConnection': '测试连接',
  'cloudSandbox.activeSandboxes': '活跃会话沙箱（{count}）',
  'cloudSandbox.noSandboxes': '当前租户暂无活跃云端沙箱。',
  'cloudSandbox.sandboxMeta': '会话：{session} · 模板：{template} · 状态：{state}',
  'cloudSandbox.pause': '暂停',
  'cloudSandbox.resume': '恢复',
  'cloudSandbox.destroy': '销毁',
  'cloudSandbox.destroyTitle': '确认销毁云端沙箱？',
  'cloudSandbox.destroyDesc': '将永久终止沙箱 {id}（{provider}）并丢弃临时状态。',
  'cloudSandbox.confirm': '销毁',
  'cloudSandbox.cancel': '取消',
};

const DICTIONARIES: Readonly<Record<string, Readonly<Record<CloudSandboxI18nKey, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function translateCloudSandbox(
  key: CloudSandboxI18nKey,
  locale: string,
  hostT?: (k: string, params?: Record<string, string | number>) => string,
  params?: Record<string, string | number>,
): string {
  const fromHost = hostT?.(key, params);
  if (fromHost && fromHost !== key) return fromHost;
  const dict = DICTIONARIES[locale] ?? en;
  let value = dict[key] ?? en[key] ?? key;
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      value = value.replace(new RegExp(`\\{${k}\\}`, 'g'), String(v));
    }
  }
  return value;
}
