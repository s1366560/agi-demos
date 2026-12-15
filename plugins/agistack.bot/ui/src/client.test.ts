import '@testing-library/jest-dom/vitest';
import { describe, expect, it } from 'vitest';

import { combine, draftBot, errorText, memberMentions } from './client';

import { task, message } from './fixtures';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';

describe('Bot snapshot reconciliation', () => {
  it('reconciles every accepted task when results and terminal summaries span pages', () => {
    const tasks = Array.from({length:97}, (_,i)=>task({task_id:String(i)}));
    const base: BotSnapshot = {revision:292, bots:[], rooms:[], tasks, messages:[]};
    const page = (from:number, to:number, revision:number): BotSnapshot => ({
      ...base, revision,
      tasks: tasks.slice(from,to).map(t=>({...t,state:'completed'})),
      messages: tasks.slice(from,to).map(t=>({...message,task_id:t.task_id,message_id:t.task_id})),
    });
    const first = page(0,31,387);
    const done = combine(combine(base,first),page(31,97,583));
    expect(done.tasks.filter(t=>t.state==='completed')).toHaveLength(97);
    expect(done.messages).toHaveLength(97);
    expect(combine(done,first)).toBe(done);
  });
  it('shows an actionable memory quota error without echoing the body', () => {
    const error = errorText({ status: 400, failure: {code:'MEMORY_FULL'}, bodyText:'secret' });
    expect(error).toContain('Memory is full');
    expect(error).not.toContain('secret');
  });
  it('merges changed tasks, keeps other branches, and ignores stale updates or replayed events', () => {
    const base: BotSnapshot = {
      revision: 1, bots: [draftBot()], rooms: [], tasks: [task(), task({task_id: 'sibling'})], messages: [message],
    };
    const next = combine(base, { ...base, revision: 2, tasks: [task({state: 'completed'})] });
    expect(next.tasks.map(t => t.state)).toEqual(['completed', 'accepted']);
    expect(next.messages).toEqual([message]);
    expect(combine(next, base)).toBe(next);
  });

  it('addresses only actual group members by exact name and deduplicates repeated mentions', () => {
    const members = ['研究', '研究员', 'QA Team'].map(name => ({...draftBot(), id: name, name}));
    expect(memberMentions('请 @研究员，@QA Team 复查 @研究员', members)).toEqual(['研究员', 'QA Team']);
    expect(memberMentions('name@研究.io', members)).toEqual([]);
  });
});
