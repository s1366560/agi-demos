import { expect,it,vi } from 'vitest';
import { endpoint } from './channel';

it('does not let a document choose a different channel or carry an old handler across replacement',()=>{
  const request = vi.fn();
  let current = {kind:'agent',request};
  const invoke = endpoint(current.kind,()=>current);
  invoke('state',[false],false);
  expect(request).toHaveBeenCalledExactlyOnceWith('state',[false],false);
  current = {kind:'layout',request};
  expect(()=>invoke('state',[],true)).toThrow();
  expect(()=>endpoint(undefined,()=>current)('state',[],true)).toThrow();
  expect(()=>endpoint('layout',()=>current)('layout',{},true)).toThrow();
  expect(request).toHaveBeenCalledTimes(1);
});
