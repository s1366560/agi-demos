import { release } from './stream_upgrade.mjs';

// Recompile the guest with the updated manifest as well as the layout UI.
export function floatingLayout(kit) {
  const [, updated] = release(kit, 'rightbar', [
    ['ui/src/model.ts', ': entry.default_location;',
      ": entry.locations.includes('float') ? 'float' : entry.default_location;"],
  ]);
  return updated;
}
