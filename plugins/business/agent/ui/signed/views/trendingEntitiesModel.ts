import type { TrendingEntity } from '@memstack/plugin-sdk/page';

export function buildTrendingEntityKey(entity: TrendingEntity, index: number): string {
  return `${entity.name}:${entity.mention_count.toString()}:${index.toString()}`;
}
