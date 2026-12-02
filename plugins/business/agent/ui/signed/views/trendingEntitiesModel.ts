import type { TrendingEntity } from '@memstack/agent-page-adapter';

export function buildTrendingEntityKey(entity: TrendingEntity, index: number): string {
  return `${entity.name}:${entity.mention_count.toString()}:${index.toString()}`;
}
