import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';

// A controller is chosen by the shell's active layout catalog. Reusing the
// outlet name or copying the public props must not confer that selection.
const selected = new WeakMap<object,UiAssemblySlotDto>();

export function bindLayout<T extends object>(slot:UiAssemblySlotDto, props:T):T {
  selected.set(props,slot);
  return props;
}

export function selectedLayout(slot:UiAssemblySlotDto, props:unknown) {
  if (!props || typeof props !== 'object' || slot.scope !== 'root') return false;
  const choice = selected.get(props);
  return choice?.scope === 'root' && choice.plugin_id === slot.plugin_id &&
    choice.id === slot.id && choice.slot === slot.slot && choice.entry === slot.entry &&
    choice.export_name === slot.export_name;
}
