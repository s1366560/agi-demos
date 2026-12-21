import { useId, useState } from 'react';
import { BookOpen, ChartNoAxesCombined, Check, ListChecks, Sparkles } from 'lucide-react';

import { draftBot, errorText, type BotClient } from './client';
import { useBotI18n } from './i18n';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

type Props = {
  value: BotDefinition;
  patch: (fields: Partial<BotDefinition>) => void;
  suggest: BotClient['suggest'];
  recommend: (capabilities: string[]) => void;
};

export function Purpose({ value, patch, suggest, recommend }: Props) {
  const { bt } = useBotI18n();
  const purposeHint = useId();
  const [pending, setPending] = useState(false);
  const [proposal, setProposal] = useState<BotDefinition>();
  const [error, setError] = useState('');
  const templates = [
    {
      icon: ListChecks,
      name: bt('bot.purpose.templateAssistantName'),
      description: bt('bot.purpose.templateAssistantDesc'),
    },
    {
      icon: ChartNoAxesCombined,
      name: bt('bot.purpose.templateAnalystName'),
      description: bt('bot.purpose.templateAnalystDesc'),
    },
    {
      icon: BookOpen,
      name: bt('bot.purpose.templateResearchName'),
      description: bt('bot.purpose.templateResearchDesc'),
    },
  ];

  async function propose() {
    setPending(true);
    setProposal(undefined);
    setError('');
    try {
      // The builder needs a purpose, not this Bot's memory, credentials or grants.
      const suggestion = await suggest({ ...draftBot(), description: value.description.trim(),
        model: value.model.trim(), provider: value.provider.trim(), reasoning: value.reasoning });
      setProposal(suggestion);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setPending(false);
    }
  }

  function apply() {
    if (!proposal) return;
    patch({
      name: value.name.trim() || proposal.name, role: proposal.role,
      instructions: proposal.instructions, greeting: proposal.greeting,
      skills: [...new Set([...value.skills, ...proposal.skills])],
    });
    recommend([...proposal.tools, ...proposal.targets]);
    setProposal(undefined);
  }

  return <section className="bot-purpose bot-stack">
    {!value.id && <div className="bot-row bot-wrap">
      {templates.map(({ icon: Icon, name, description }) =>
        <button key={name} className="btn sm" disabled={pending}
          aria-pressed={value.description === description}
          onClick={() => {
            const preset = templates.some(t => t.name === value.name && t.description === value.description);
            patch({ description, name: preset || !value.name.trim() ? name : value.name });
            setProposal(undefined);
            recommend([]);
          }}><Icon size={14} />{name}</button>)}
    </div>}
    <label>{bt('bot.purpose.label')}
      <textarea className="text-area" disabled={pending} value={value.description} rows={2} aria-describedby={purposeHint}
        placeholder={bt('bot.purpose.placeholder')}
        onChange={event => {
          patch({ description: event.target.value });
          setProposal(undefined);
          recommend([]);
        }} />
    </label>
    <div className="bot-row bot-wrap">
      <button className="btn sm" disabled={pending || !value.description.trim()} onClick={() => void propose()}>
        <Sparkles size={14} />{pending ? bt('bot.purpose.preparing') : bt('bot.purpose.suggestSetup')}
      </button>
      <p id={purposeHint}>{bt('bot.purpose.hint')}</p>
    </div>
    {error && <p role="alert">{error}</p>}
    {proposal && <section className="bot-proposal bot-stack">
      <strong>{value.name.trim() || proposal.name} · {proposal.role}</strong>
      {proposal.instructions && <div className="bot-text">{proposal.instructions}</div>}
      {proposal.greeting && <p>{proposal.greeting}</p>}
      {!!proposal.skills.length && <ul>{proposal.skills.map((skill, i) => <li key={i}>{skill}</li>)}</ul>}
      <p>{bt('bot.purpose.applyHint')}</p>
      <div className="bot-row">
        <button className="btn primary sm" onClick={apply}><Check size={14} />{bt('bot.purpose.applySuggestions')}</button>
        <button className="btn ghost sm" onClick={() => setProposal(undefined)}>{bt('bot.common.dismiss')}</button>
      </div>
    </section>}
  </section>;
}
