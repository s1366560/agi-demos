import React from 'react';

export type ProviderIconKey =
  | 'openai'
  | 'anthropic'
  | 'google'
  | 'deepseek'
  | 'xai'
  | 'mistral'
  | 'meta'
  | 'qwen'
  | 'moonshot'
  | 'zhipu'
  | 'minimax'
  | 'cohere'
  | 'groq'
  | 'openrouter'
  | 'together'
  | 'fireworks'
  | 'perplexity'
  | 'bedrock'
  | 'azure'
  | 'github'
  | 'ollama'
  | 'local'
  | 'huggingface'
  | 'nvidia'
  | 'cloudflare'
  | 'cerebras'
  | 'siliconflow'
  | 'volcengine'
  | 'stepfun'
  | 'baidu'
  | 'tencent'
  | 'auto';

const ALIAS_MAP: Record<string, ProviderIconKey> = {
  openai: 'openai',
  'openai-compatible': 'openai',
  chatgpt: 'openai',
  anthropic: 'anthropic',
  claude: 'anthropic',
  google: 'google',
  'google-ai': 'google',
  'google-vertex': 'google',
  'google-vertex-anthropic': 'google',
  vertex: 'google',
  vertexai: 'google',
  gemini: 'google',
  deepseek: 'deepseek',
  xai: 'xai',
  'x-ai': 'xai',
  grok: 'xai',
  mistral: 'mistral',
  mistralai: 'mistral',
  meta: 'meta',
  llama: 'meta',
  qwen: 'qwen',
  alibaba: 'qwen',
  'alibaba-cn': 'qwen',
  dashscope: 'qwen',
  moonshot: 'moonshot',
  moonshotai: 'moonshot',
  'moonshotai-cn': 'moonshot',
  kimi: 'moonshot',
  zhipu: 'zhipu',
  zhipuai: 'zhipu',
  'zhipuai-coding-plan': 'zhipu',
  zai: 'zhipu',
  'z-ai': 'zhipu',
  glm: 'zhipu',
  minimax: 'minimax',
  'minimax-cn': 'minimax',
  cohere: 'cohere',
  groq: 'groq',
  openrouter: 'openrouter',
  together: 'together',
  togetherai: 'together',
  fireworks: 'fireworks',
  'fireworks-ai': 'fireworks',
  perplexity: 'perplexity',
  bedrock: 'bedrock',
  'amazon-bedrock': 'bedrock',
  aws: 'bedrock',
  azure: 'azure',
  'azure-openai': 'azure',
  microsoft: 'azure',
  github: 'github',
  'github-models': 'github',
  'github-copilot': 'github',
  ollama: 'ollama',
  'ollama-cloud': 'ollama',
  lmstudio: 'local',
  'lm-studio': 'local',
  vllm: 'local',
  local: 'local',
  huggingface: 'huggingface',
  'hugging-face': 'huggingface',
  nvidia: 'nvidia',
  cloudflare: 'cloudflare',
  'cloudflare-workers-ai': 'cloudflare',
  'cloudflare-ai-gateway': 'cloudflare',
  cerebras: 'cerebras',
  sambanova: 'cerebras',
  siliconflow: 'siliconflow',
  'siliconflow-cn': 'siliconflow',
  volcengine: 'volcengine',
  doubao: 'volcengine',
  bytedance: 'volcengine',
  ark: 'volcengine',
  stepfun: 'stepfun',
  baidu: 'baidu',
  qianfan: 'baidu',
  ernie: 'baidu',
  tencent: 'tencent',
  hunyuan: 'tencent',
  auto: 'auto',
  autobroker: 'auto',
  custom: 'auto',
};

const PREFIX_RULES: ReadonlyArray<readonly [RegExp, ProviderIconKey]> = [
  [/\bopenai\b|\bgpt\b/, 'openai'],
  [/\banthropic\b|\bclaude\b/, 'anthropic'],
  [/\bgoogle\b|\bgemini\b|\bvertex\b/, 'google'],
  [/\bdeepseek\b/, 'deepseek'],
  [/\bx\.?ai\b|\bgrok\b/, 'xai'],
  [/\bmistral\b|\bmixtral\b/, 'mistral'],
  [/\bmeta\b|\bllama\b/, 'meta'],
  [/\bqwen\b|\balibaba\b|\bdashscope\b/, 'qwen'],
  [/\bmoonshot\b|\bkimi\b/, 'moonshot'],
  [/\bzhipu\b|\bglm\b|\bz\.ai\b/, 'zhipu'],
  [/\bminimax\b/, 'minimax'],
  [/\bcohere\b/, 'cohere'],
  [/\bgroq\b/, 'groq'],
  [/\bopenrouter\b/, 'openrouter'],
  [/\btogether\b/, 'together'],
  [/\bfireworks\b/, 'fireworks'],
  [/\bperplexity\b/, 'perplexity'],
  [/\bbedrock\b|\bamazon\b|\baws\b/, 'bedrock'],
  [/\bazure\b|\bmicrosoft\b/, 'azure'],
  [/\bgithub\b|\bcopilot\b/, 'github'],
  [/\bollama\b/, 'ollama'],
  [/\blm\s*studio\b|\bvllm\b|\blocal\b/, 'local'],
  [/\bhugging\s*face\b/, 'huggingface'],
  [/\bnvidia\b/, 'nvidia'],
  [/\bcloudflare\b/, 'cloudflare'],
  [/\bcerebras\b|\bsambanova\b/, 'cerebras'],
  [/\bsiliconflow\b/, 'siliconflow'],
  [/\bvolcengine\b|\bdoubao\b|\bbytedance\b/, 'volcengine'],
  [/\bstepfun\b/, 'stepfun'],
  [/\bbaidu\b|\bqianfan\b|\bernie\b/, 'baidu'],
  [/\btencent\b|\bhunyuan\b/, 'tencent'],
];

function extractSlugFromSrc(src?: string | null): string | null {
  if (!src) return null;
  const match = src.match(/\/logos\/(?:labs\/)?([a-z0-9._-]+)\.svg(?:[?#]|$)/i);
  return match ? match[1].toLowerCase() : null;
}

function normalizeToken(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[._\s]+/g, '-')
    .replace(/[^a-z0-9-]/g, '');
}

/**
 * Resolves a bundled monochrome SVG icon key from either a catalog logo URL
 * (such as `/logos/openai.svg` or `/logos/labs/anthropic.svg`) or display name.
 */
export function resolveProviderIconKey(
  src?: string | null,
  name?: string,
): ProviderIconKey | null {
  const slug = extractSlugFromSrc(src);
  if (slug) {
    const exact = ALIAS_MAP[slug] ?? ALIAS_MAP[normalizeToken(slug)];
    if (exact) return exact;
  }

  if (name) {
    const normalized = normalizeToken(name);
    const direct = ALIAS_MAP[normalized];
    if (direct) return direct;

    const lower = name.toLowerCase();
    for (const [pattern, key] of PREFIX_RULES) {
      if (pattern.test(lower)) return key;
    }
  }

  return null;
}

function renderGlyphPaths(iconKey: ProviderIconKey): React.JSX.Element {
  switch (iconKey) {
    case 'openai':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
          <polygon points="12 3 19.5 7.3 19.5 16.7 12 21 4.5 16.7 4.5 7.3" />
          <circle cx="12" cy="12" r="3" />
          <path d="M12 3v6M19.5 7.3l-5.1 3M19.5 16.7l-5.1-3M12 21v-6M4.5 16.7l5.1-3M4.5 7.3l5.1 3" />
        </g>
      );
    case 'anthropic':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <path d="M6.5 19L12 5l5.5 14" />
          <path d="M8.8 14h6.4" />
          <path d="M15.8 5l4.2 14" />
        </g>
      );
    case 'google':
      return (
        <path
          fill="currentColor"
          d="M12 2.5c.8 5.2 4.3 8.7 9.5 9.5-5.2.8-8.7 4.3-9.5 9.5-.8-5.2-4.3-8.7-9.5-9.5 5.2-.8 8.7-4.3 9.5-9.5Z"
        />
      );
    case 'deepseek':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
          <path d="M3.5 14.5c1.5 3 4.8 4.5 8.8 4.5 4.8 0 8.2-2.7 8.2-6.8 0-3.2-2.2-5.4-5.4-5.4-2.4 0-4.4 1.3-5.3 3.4-1.2-1.4-2.7-2-4.5-1.7.7 1.7.5 3.3-.6 4.4" />
          <circle cx="15.2" cy="11.2" r="1" fill="currentColor" stroke="none" />
        </g>
      );
    case 'xai':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round">
          <path d="M5 19L19 5" />
          <path d="M6.5 5.5L11 11" />
          <path d="M13 13l4.5 5.5" />
        </g>
      );
    case 'mistral':
      return (
        <g fill="currentColor">
          <rect x="3" y="4" width="4" height="4" rx="0.6" />
          <rect x="17" y="4" width="4" height="4" rx="0.6" />
          <rect x="3" y="10" width="8" height="4" rx="0.6" />
          <rect x="13" y="10" width="8" height="4" rx="0.6" />
          <rect x="3" y="16" width="4" height="4" rx="0.6" />
          <rect x="10" y="16" width="4" height="4" rx="0.6" />
          <rect x="17" y="16" width="4" height="4" rx="0.6" />
        </g>
      );
    case 'meta':
      return (
        <path
          fill="none"
          stroke="currentColor"
          strokeWidth="1.9"
          strokeLinecap="round"
          strokeLinejoin="round"
          d="M4.5 14.5c0-3.5 2-6.5 4.2-6.5 1.8 0 2.8 1.6 3.3 3.4.5-1.8 1.5-3.4 3.3-3.4 2.2 0 4.2 3 4.2 6.5 0 2-1.1 3.2-2.7 3.2-1.8 0-3.1-1.9-4.8-5-1.7 3.1-3 5-4.8 5-1.6 0-2.7-1.2-2.7-3.2Z"
        />
      );
    case 'qwen':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.85" strokeLinecap="round" strokeLinejoin="round">
          <polygon points="12 3 20 7.6 20 16.4 12 21 4 16.4 4 7.6" />
          <circle cx="12" cy="11.5" r="3.6" />
          <path d="M14.6 14.1L18.5 18" />
        </g>
      );
    case 'moonshot':
      return (
        <g fill="currentColor">
          <path d="M15.8 4.2A8 8 0 1 0 19.8 15.8 6.4 6.4 0 0 1 15.8 4.2Z" />
          <circle cx="17.5" cy="7.5" r="1.6" />
        </g>
      );
    case 'zhipu':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
          <path d="M5 6h14L5 18h14" />
        </g>
      );
    case 'minimax':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
          <path d="M3.5 15.5V8.5l4.2 5 4.3-5 4.3 5 4.2-5v7" />
        </g>
      );
    case 'cohere':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.9">
          <rect x="4" y="6" width="10" height="5.5" rx="2.75" />
          <rect x="10" y="12.5" width="10" height="5.5" rx="2.75" />
          <circle cx="17.5" cy="8.75" r="2" fill="currentColor" stroke="none" />
        </g>
      );
    case 'groq':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <path d="M19.5 12a7.5 7.5 0 1 1-2.2-5.3" />
          <path d="M19.5 12h-6.5" />
          <circle cx="12" cy="12" r="2.2" />
        </g>
      );
    case 'openrouter':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
          <circle cx="5.5" cy="12" r="2" />
          <circle cx="18.5" cy="6.5" r="2" />
          <circle cx="18.5" cy="17.5" r="2" />
          <path d="M7.5 12h3.5l5.5-4.7M11 12l5.5 4.7" />
        </g>
      );
    case 'together':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.85">
          <circle cx="12" cy="7" r="3" />
          <circle cx="7.5" cy="16" r="3" />
          <circle cx="16.5" cy="16" r="3" />
        </g>
      );
    case 'fireworks':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round">
          <path d="M12 3v5M12 16v5M3 12h5M16 12h5M5.6 5.6l3.5 3.5M14.9 14.9l3.5 3.5M18.4 5.6l-3.5 3.5M9.1 14.9l-3.5 3.5" />
        </g>
      );
    case 'perplexity':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
          <path d="M12 3v18M4.5 7.5L12 12l7.5-4.5M4.5 16.5L12 12l7.5 4.5" />
          <rect x="6" y="6" width="12" height="12" rx="1.2" />
        </g>
      );
    case 'bedrock':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
          <polygon points="12 3 20 7.5 12 12 4 7.5" />
          <path d="M4 12l8 4.5 8-4.5M4 16.5L12 21l8-4.5" />
        </g>
      );
    case 'azure':
      return (
        <g fill="currentColor">
          <rect x="4" y="4" width="7.2" height="7.2" rx="1" />
          <rect x="12.8" y="4" width="7.2" height="7.2" rx="1" />
          <rect x="4" y="12.8" width="7.2" height="7.2" rx="1" />
          <rect x="12.8" y="12.8" width="7.2" height="7.2" rx="1" />
        </g>
      );
    case 'github':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.85" strokeLinecap="round" strokeLinejoin="round">
          <circle cx="7" cy="6.5" r="2.2" />
          <circle cx="17" cy="6.5" r="2.2" />
          <circle cx="12" cy="17.5" r="2.2" />
          <path d="M7 8.7v2.3a4 4 0 0 0 5 3.8M17 8.7v2.3a4 4 0 0 1-5 3.8" />
        </g>
      );
    case 'ollama':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.85" strokeLinecap="round" strokeLinejoin="round">
          <path d="M8 9V5.5a1.5 1.5 0 0 1 3 0V8h2V5.5a1.5 1.5 0 0 1 3 0V9a5 5 0 0 1 2 4v3a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4v-3a5 5 0 0 1 2-4Z" />
          <circle cx="10" cy="13.5" r="0.9" fill="currentColor" stroke="none" />
          <circle cx="14" cy="13.5" r="0.9" fill="currentColor" stroke="none" />
        </g>
      );
    case 'local':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.85" strokeLinecap="round" strokeLinejoin="round">
          <rect x="4" y="5" width="16" height="14" rx="2.5" />
          <path d="M8 10l2.5 2L8 14M12.5 14H16" />
        </g>
      );
    case 'huggingface':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.85" strokeLinecap="round" strokeLinejoin="round">
          <circle cx="12" cy="12" r="8" />
          <circle cx="9.2" cy="10.2" r="1" fill="currentColor" stroke="none" />
          <circle cx="14.8" cy="10.2" r="1" fill="currentColor" stroke="none" />
          <path d="M8.5 14.5c1 1.4 2.2 2 3.5 2s2.5-.6 3.5-2" />
        </g>
      );
    case 'nvidia':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.85" strokeLinecap="round" strokeLinejoin="round">
          <path d="M3 12c2.5-4.5 6-6.5 9-6.5s6.5 2 9 6.5c-2.5 4.5-6 6.5-9 6.5S5.5 16.5 3 12Z" />
          <circle cx="12" cy="12" r="3" />
        </g>
      );
    case 'cloudflare':
      return (
        <path
          fill="none"
          stroke="currentColor"
          strokeWidth="1.85"
          strokeLinecap="round"
          strokeLinejoin="round"
          d="M7 17.5h10.5a3.5 3.5 0 0 0 .6-6.95A5.5 5.5 0 0 0 7.4 8.9 4 4 0 0 0 7 17.5Z"
        />
      );
    case 'cerebras':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
          <rect x="6" y="6" width="12" height="12" rx="2" />
          <rect x="9.5" y="9.5" width="5" height="5" rx="0.6" />
          <path d="M9 3v3M15 3v3M9 18v3M15 18v3M3 9h3M3 15h3M18 9h3M18 15h3" />
        </g>
      );
    case 'siliconflow':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round">
          <path d="M4 8.5c2.5-2 5.5-2 8 0s5.5 2 8 0" />
          <path d="M4 12.5c2.5-2 5.5-2 8 0s5.5 2 8 0" />
          <path d="M4 16.5c2.5-2 5.5-2 8 0s5.5 2 8 0" />
        </g>
      );
    case 'volcengine':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
          <path d="M3.5 18L9.5 6l4.5 8 2.5-4 4 8H3.5Z" />
        </g>
      );
    case 'stepfun':
      return (
        <g fill="currentColor">
          <rect x="4" y="14" width="4" height="6" rx="1" />
          <rect x="10" y="10" width="4" height="10" rx="1" />
          <rect x="16" y="5" width="4" height="15" rx="1" />
        </g>
      );
    case 'baidu':
      return (
        <g fill="currentColor">
          <circle cx="8" cy="8.5" r="1.8" />
          <circle cx="12" cy="6.5" r="1.8" />
          <circle cx="16" cy="8.5" r="1.8" />
          <path d="M7.5 15.8c0-2.4 2-4.3 4.5-4.3s4.5 1.9 4.5 4.3c0 1.4-1.1 2.4-2.5 2.4h-4c-1.4 0-2.5-1-2.5-2.4Z" />
        </g>
      );
    case 'tencent':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.85" strokeLinecap="round">
          <ellipse cx="12" cy="12" rx="8.5" ry="4.5" transform="rotate(-24 12 12)" />
          <circle cx="12" cy="12" r="2.5" fill="currentColor" stroke="none" />
        </g>
      );
    case 'auto':
      return (
        <g fill="none" stroke="currentColor" strokeWidth="1.85" strokeLinecap="round" strokeLinejoin="round">
          <path d="M4 8h10M18 8h2M4 16h2M10 16h10" />
          <circle cx="16" cy="8" r="2" />
          <circle cx="8" cy="16" r="2" />
        </g>
      );
  }
}

export function ProviderGlyph({
  iconKey,
  size,
}: {
  iconKey: ProviderIconKey;
  size: number;
}): React.JSX.Element {
  return (
    <svg
      className="llm-logo-svg"
      width={size}
      height={size}
      viewBox="0 0 24 24"
      aria-hidden="true"
      focusable="false"
      data-provider-icon={iconKey}
    >
      {renderGlyphPaths(iconKey)}
    </svg>
  );
}
