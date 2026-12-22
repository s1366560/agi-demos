import type { FrameBoot } from './types';

export function connectGuest(port:MessagePort, mount:(boot:FrameBoot,port:MessagePort)=>Promise<void>) {
  port.onmessage = event => {
    port.onmessage = null;
    if (event.data?.type !== 'agistack:frame') return port.close();
    // Assigning onmessage to null does not pause an already started port.
    // The host can change views and sessions while the ESM graph imports.
    const backlog:MessageEvent[] = [];
    const enqueue = (next:MessageEvent) => {
      const type = next.data?.type;
      if ((type === 'scope' || type === 'fields') && backlog.at(-1)?.data?.type === type) backlog.pop();
      backlog.push(next);
    };
    port.onmessage = enqueue;
    void mount(event.data,port).then(() => {
      const receive = port.onmessage;
      if (!receive || receive === enqueue) throw Error('Missing plugin receiver');
      for (const update of backlog) receive.call(port,update);
    }).catch(() => {
      port.onmessage = null;
      port.postMessage({method:'failed',args:[]});
    });
  };
}
