import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';

export type Messages = NonNullable<ClientUiContributions['translations']>;

// Before these plugins owned their dictionaries, their panels only emitted
// message keys. The exact historical data is loaded after graph authorization.
// An unknown or newer version must provide its own copy.
export async function packageTranslations(id: string, version: string | undefined, module: object): Promise<Messages | undefined> {
  const { agistackUi } = module as { agistackUi?: ClientUiContributions };
  if (agistackUi?.translations) return agistackUi.translations;
  // Signed local builds of these releases used -local.<build>[.<revision>].
  // Other prereleases have no known dictionary contract.
  const release = version?.replace(/-local\.\d+(?:\.\d+)?$/, '');
  switch (id + '@' + release) {
    case 'agistack.agent-runtime@0.2.4':
    case 'agistack.agent-runtime@0.2.5':
    case 'agistack.agent-runtime@0.2.6': return (await import('@/i18n/legacy/agent-runtime.json')).default;
    case 'agistack.dev-workspace@0.2.3':
    case 'agistack.dev-workspace@0.2.4': return (await import('@/i18n/legacy/dev-workspace.json')).default;
    case 'agistack.deliverables@0.2.3':
    case 'agistack.deliverables@0.2.4': return (await import('@/i18n/legacy/deliverables.json')).default;
    case 'agistack.plan-todo@0.2.3':
    case 'agistack.plan-todo@0.2.4': return (await import('@/i18n/legacy/plan-todo.json')).default;
    case 'agistack.llm-router@0.2.4': return (await import('@/i18n/legacy/llm-router.json')).default;
  }
}

export function lookupMessage(messages: Messages | undefined, locale: string, key: string,
  params?: Record<string, string | number>) {
  const translated = messages?.[locale]?.[key] ?? messages?.en?.[key];
  if (typeof translated !== 'string') return undefined;
  return translated.replace(/\{(\w+)\}/g, (match, token) =>
    params && Object.hasOwn(params, token) ? String(params[token]) : match);
}

export type PackageMessages = Readonly<Record<string, Messages | undefined>>;

// Some public ports (composer, timeline, file links) share translation keys.
// Resolve those only inside the authorized page, never in the global Host dictionary.
export function translateForPage(packages: PackageMessages | undefined, locale: string, key: string,
  params?: Record<string, string | number>) {
  for (const dictionary of Object.values(packages ?? {})) {
    const value = lookupMessage(dictionary, locale, key, params);
    if (value !== undefined) return value;
  }
}
