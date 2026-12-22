import { expect, it, vi } from 'vitest';
import { connectGuest } from './guestBoot';

it('delivers visibility, active session and tool events in order while the module imports', async () => {
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  const receive = vi.fn();
  const port = {close:vi.fn(),postMessage:vi.fn()} as unknown as MessagePort;
  connectGuest(port,async (_boot, channel) => {
    await pending;
    channel.onmessage = e => receive(e.data);
  });
  const send = (data:unknown) => port.onmessage?.(new MessageEvent('message',{data}));
  send({type:'agistack:frame'});
  const events = [{type:'fields',props:{viewMounted:true}},{type:'scope',scope:{sessionId:'two'}},{type:'hydrate',session:'two'}];
  events.forEach(send);
  expect(receive).not.toHaveBeenCalled();
  finish();
  await vi.waitFor(()=>expect(receive.mock.calls).toEqual(events.map(data=>[data])));
  send({type:'reconnect'});
  expect(receive).toHaveBeenCalledTimes(4);
});

it('closes an invalid boot and signals failed imports without executing a second boot', async () => {
  const start = vi.fn().mockRejectedValue(new Error('invalid'));
  const port = {close:vi.fn(),postMessage:vi.fn()} as unknown as MessagePort;
  connectGuest(port,start);
  const send = (type:string) => port.onmessage?.(new MessageEvent('message',{data:{type}}));
  send('scope');
  expect(port.close).toHaveBeenCalledTimes(1);
  expect(start).not.toHaveBeenCalled();
  connectGuest(port,start);
  send('agistack:frame');
  send('agistack:frame');
  await vi.waitFor(()=>expect(port.postMessage).toHaveBeenCalledWith({method:'failed',args:[]}));
  expect(start).toHaveBeenCalledTimes(1);
});
