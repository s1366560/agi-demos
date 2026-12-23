import { expect, it, vi } from 'vitest';
import { planChannel } from './planChannel';

it('keeps a single operation owner for the lifetime of a session document', async () => {
  const resume = vi.fn();
  const update = vi.fn();
  const channel = planChannel('A',update);
  const lifetime = new AbortController();
  const send = vi.fn();
  channel.connect(send,lifetime.signal);
  channel.onResume(resume);
  channel.receive('resume','B');
  channel.receive('snapshot',{sessionId:'B',todos:[],mode:'execute'});
  expect(resume).not.toHaveBeenCalled();
  expect(update).not.toHaveBeenCalled();
  channel.receive('snapshot',{sessionId:'A',todos:[],mode:'plan'});
  expect(update).toHaveBeenCalledOnce();
  channel.receive('resume','A');
  expect(resume).toHaveBeenCalledWith('A');
  const call = channel.call('approve',true,3);
  expect(send).toHaveBeenCalledExactlyOnceWith({type:'plan',id:1,method:'approve',args:[true,3]});
  channel.receive('result',1,true);
  await call;
  const outstanding = channel.call('refreshTodos','A');
  lifetime.abort();
  await expect(outstanding).rejects.toThrow();
  await expect(channel.call('approve',true,3)).rejects.toThrow();
  expect(send).toHaveBeenCalledTimes(2);
});
