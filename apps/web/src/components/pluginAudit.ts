import type { PluginLogEntryDto } from '@/generated/PluginLogEntryDto';
import type { I18nKey } from '@/i18n/localeRuntime';
import type { PluginTranslate } from './pluginLabels';

const levels = new Map<string, I18nKey>([
  ['info', 'plugin.audit.info'], ['warn', 'plugin.audit.warn'], ['error', 'plugin.audit.error'],
]);
const categories = new Map<string, I18nKey>([
  ['install', 'plugin.audit.install'], ['uninstall', 'plugin.audit.uninstall'],
  ['lifecycle', 'plugin.audit.lifecycle'], ['config', 'plugin.audit.config'],
  ['security', 'plugin.audit.security'], ['compatibility', 'plugin.audit.compatibility'],
  ['publishers', 'plugin.audit.publishers'], ['market', 'plugin.audit.market'],
]);

export function exemptionReason(t: PluginTranslate, reason: string): string {
  return reason === 'explicitly allowed during install' ? t('plugin.diag.installReason') : reason;
}

// Historical log entries contain the rendered host message. Limit translations to
// known templates and leave arbitrary plugin output and future formats untouched.
function auditMessage(t: PluginTranslate, entry: PluginLogEntryDto): string {
  const { message, category, plugin_id: id, details } = entry;
  if (category === 'market') {
    const updated = /^Updated market indexes \((\d+) configured\)$/.exec(message);
    if (updated) return t('plugin.audit.indexes', { count: updated[1] });
    const refreshed = /^Refreshed market indexes \((\d+)\/(\d+) succeeded\)$/.exec(message);
    if (refreshed) return t('plugin.audit.refreshed', { ok: refreshed[1], total: refreshed[2] });
  }
  if (category === 'publishers' && typeof details?.key_id === 'string') {
    const key = details.key_id;
    if (message === `Added trusted publisher '${key}'`) return t('plugin.audit.addedPublisher', { id: key });
    if (message === `Removed trusted publisher '${key}'`) return t('plugin.audit.removedPublisher', { id: key });
  }
  if (category === 'lifecycle' && id === null) {
    const applied = /^Applied (\d+) profile row changes$/.exec(message);
    if (applied) return t('plugin.audit.profileChanges', { count: applied[1] });
    const skipped = /^Skipped invalid installed package '(.+?)': (.+)$/s.exec(message);
    if (skipped) return t('plugin.audit.invalidPackage', { path: skipped[1], error: skipped[2] });
  }
  if (!id) return message;
  switch (category) {
    case 'install': {
      if (message === 'Explicit risk accepted for an untrusted publisher') {
        return t('plugin.audit.publisherRisk');
      }
      const version = details?.version;
      if (typeof version === 'string' && message === `Installed & hot-mounted '${id}' v${version}`) {
        return t('plugin.audit.installed', { id, version });
      }
      break;
    }
    case 'uninstall':
      if (message === `Uninstalled plugin '${id}'`) return t('plugin.audit.uninstalled', { id });
      break;
    case 'security':
      if (message === `Updated capability grants for '${id}'`) return t('plugin.audit.grants', { id });
      break;
    case 'config': {
      const revision = details?.revision;
      if (typeof revision === 'number') {
        const target = `config for '${id}' (rev ${revision})`;
        if (message === `Updated ${target}`) return t('plugin.audit.configured', { id, revision });
        if (message === `Patched ${target}`) return t('plugin.audit.patched', { id, revision });
      }
      break;
    }
    case 'compatibility': {
      const refused = 'Refused to mount incompatible plugin on boot: ';
      if (message.startsWith(refused)) {
        const reason = message.slice(refused.length);
        return t('plugin.audit.refused', { reason: reason === 'incompatible' ? t('plugin.compat.incompatible') : reason });
      }
      if (message === `Revoked compatibility exemption for '${id}'`) return t('plugin.audit.revoked', { id });
      const version = details?.allowed_version;
      if (typeof version === 'string') {
        const prefix = `Granted risk exemption for '${id}' v${version}: `;
        if (message.startsWith(prefix)) {
          return t('plugin.audit.granted', { id, version, reason: exemptionReason(t, message.slice(prefix.length)) });
        }
      }
      break;
    }
    case 'lifecycle': {
      const enabled = details?.enabled;
      if (typeof enabled === 'boolean') {
        for (const cascade of [true, false]) {
          if (message === `${enabled ? 'Enabled' : 'Disabled'} plugin '${id}' (cascade=${cascade})`) {
            return t(enabled ? 'plugin.audit.enabled' : 'plugin.audit.disabled', {
              id, cascade: t(cascade ? 'plugin.audit.cascade' : 'plugin.audit.single'),
            });
          }
        }
      }
      if (message === `Safe Mode (--disable-external-plugins): skipped external plugin '${id}' on boot`) {
        return t('plugin.audit.safeMode', { id });
      }
      if (message === 'Invalid client module package') return t('plugin.audit.invalid');
      if (message === 'Skipped disk package conflicting with a native instance') {
        return t('plugin.audit.nativeConflict');
      }
      const verification = 'Package entry verification failed on boot: ';
      if (message.startsWith(verification)) {
        return t('plugin.audit.verificationFailed', { error: message.slice(verification.length) });
      }
      const failed = 'Boot activation failed: ';
      if (message.startsWith(failed)) return t('plugin.audit.bootFailed', { error: message.slice(failed.length) });
      const missing = 'Skipped plugin with unsatisfied dependencies: ';
      if (message.startsWith(missing)) return t('plugin.audit.missing', { dependencies: message.slice(missing.length) });
    }
  }
  return message;
}

export function auditLine(t: PluginTranslate, entry: PluginLogEntryDto, original: boolean): string {
  const level = !original && levels.get(entry.level);
  const category = !original && categories.get(entry.category);
  const prefix = `[${level ? t(level) : entry.level.toUpperCase()}][${category ? t(category) : entry.category}]`;
  const plugin = entry.plugin_id ? ` [${entry.plugin_id}]` : '';
  return `${prefix}${plugin} ${original ? entry.message : auditMessage(t, entry)}`;
}
