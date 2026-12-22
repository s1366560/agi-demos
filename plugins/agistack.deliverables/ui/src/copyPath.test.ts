import { afterEach, expect, it, vi } from 'vitest';
import { copySelectedPath } from './copyPath';

afterEach(()=>{
  Reflect.deleteProperty(document,'execCommand');
  document.body.replaceChildren();
});

it.each([false,true])('copies only the selected path and restores focus on result %s',success=>{
  const action = document.createElement('button');
  document.body.append(action);
  action.focus();
  const copy = vi.fn((command:string) => {
    const field = document.querySelector('textarea')!;
    expect(command).toBe('copy');
    expect(field.value.slice(field.selectionStart,field.selectionEnd)).toBe('/root/sample');
    return success;
  });
  document.execCommand = copy;
  if (success) copySelectedPath('/root/sample');
  else expect(()=>copySelectedPath('/root/sample')).toThrow('Copy unavailable');
  expect(copy).toHaveBeenCalledOnce();
  expect(document.querySelector('textarea')).toBeNull();
  expect(document.activeElement).toBe(action);
});
