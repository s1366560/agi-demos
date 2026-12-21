import { useId, useState } from 'react';
import { BookOpen, ChartNoAxesCombined, Check, ListChecks, Sparkles } from 'lucide-react';

import { draftBot, errorText, type BotClient } from './client';
import { useCopy } from './shared';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

type Props = {
  value: BotDefinition;
  patch: (fields: Partial<BotDefinition>) => void;
  suggest: BotClient['suggest'];
  recommend: (capabilities: string[]) => void;
};

export function Purpose({ value, patch, suggest, recommend }: Props) {
  const copy = useCopy();
  const purposeHint = useId();
  const [pending, setPending] = useState(false);
  const [proposal, setProposal] = useState<BotDefinition>();
  const [error, setError] = useState('');
  const templates = [
    {
      icon: ListChecks,
      name: copy('个人助理', 'Personal assistant'),
      description: copy('帮助我安排工作，跟进未完成的请求，在需要我决定时提醒我。',
        'Organize my work, follow up on open requests and tell me when I need to make a decision.'),
    },
    {
      icon: ChartNoAxesCombined,
      name: copy('数据分析', 'Data analyst'),
      description: copy('核实数据来源和计算过程，比较趋势，说明结论的适用范围。',
        'Check sources and calculations, compare trends and explain the limits of each finding.'),
    },
    {
      icon: BookOpen,
      name: copy('研究助理', 'Research assistant'),
      description: copy('阅读我提供的资料，引用来源，区分有依据的发现和需要验证的假设。',
        'Study the sources I provide, cite them and distinguish verified findings from hypotheses.'),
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
    <label>{copy('用途', 'Purpose')}
      <textarea className="text-area" disabled={pending} value={value.description} rows={2} aria-describedby={purposeHint}
        placeholder={copy('你希望 Bot 帮你做什么？', 'What would you like this Bot to do?')}
        onChange={event => {
          patch({ description: event.target.value });
          setProposal(undefined);
          recommend([]);
        }} />
    </label>
    <div className="bot-row bot-wrap">
      <button className="btn sm" disabled={pending || !value.description.trim()} onClick={() => void propose()}>
        <Sparkles size={14} />{pending ? copy('正在生成…', 'Preparing…') : copy('生成建议', 'Suggest setup')}
      </button>
      <p id={purposeHint}>{copy('描述 Bot 要完成的工作。模型会据此建议角色、技能和连接。',
        'Describe the work you want done. The model uses this to suggest a role, skills and connections.')}</p>
    </div>
    {error && <p role="alert">{error}</p>}
    {proposal && <section className="bot-proposal bot-stack">
      <strong>{value.name.trim() || proposal.name} · {proposal.role}</strong>
      {proposal.instructions && <div className="bot-text">{proposal.instructions}</div>}
      {proposal.greeting && <p>{proposal.greeting}</p>}
      {!!proposal.skills.length && <ul>{proposal.skills.map((skill, i) => <li key={i}>{skill}</li>)}</ul>}
      <p>{copy('应用后将更新角色、行为指令和开场白，并添加建议的技能。保存后可在「连接与协作」中核对建议的连接及授权。',
        'Applying replaces the role, behavior instructions and greeting, and adds the suggested skills. After saving, review suggested connections in Connections.')}</p>
      <div className="bot-row">
        <button className="btn primary sm" onClick={apply}><Check size={14} />{copy('应用建议', 'Apply suggestions')}</button>
        <button className="btn ghost sm" onClick={() => setProposal(undefined)}>{copy('忽略', 'Dismiss')}</button>
      </div>
    </section>}
  </section>;
}
