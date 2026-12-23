import type { JSX } from 'react';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import './tokens.css';

export const BOT_INK_KEYS = [
  'blue',
  'cyan',
  'green',
  'orange',
  'red',
  'violet',
  'magenta',
  'yellow',
  'brown',
  'gray',
  'black',
  'aurora',
] as const;

export type BotInkKey = (typeof BOT_INK_KEYS)[number];

const BOT_INK_SET: ReadonlySet<string> = new Set(BOT_INK_KEYS);

const BOT_AUTO_INKS: readonly BotInkKey[] = [
  'blue',
  'cyan',
  'green',
  'orange',
  'red',
  'violet',
  'magenta',
  'yellow',
];

export type AvatarState = 'idle' | 'working' | 'waiting' | 'failed';

export type AvatarBotLike = Pick<BotDefinition, 'id' | 'name' | 'avatar' | 'color' | 'is_main'>;

function hashString(input: string): number {
  let hash = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

export function resolveBotInk(
  bot?: Partial<Pick<BotDefinition, 'id' | 'color' | 'is_main'>>,
): BotInkKey {
  const explicit = bot?.color?.trim().toLowerCase();
  if (explicit && BOT_INK_SET.has(explicit)) {
    return explicit as BotInkKey;
  }
  if (bot?.is_main || bot?.id?.trim().toLowerCase() === 'chief') {
    return 'blue';
  }
  const seed = bot?.id?.trim();
  if (!seed) return 'blue';
  return BOT_AUTO_INKS[hashString(seed) % BOT_AUTO_INKS.length];
}

function avatarGlyph(bot?: Partial<Pick<BotDefinition, 'name' | 'avatar'>>): string | null {
  const explicit = bot?.avatar?.trim();
  if (explicit) return Array.from(explicit).slice(0, 2).join('');
  const name = bot?.name?.trim();
  if (!name) return null;
  const words = name.split(/\s+/).filter(Boolean);
  if (words.length >= 2) {
    const first = Array.from(words[0])[0] ?? '';
    const second = Array.from(words[1])[0] ?? '';
    return `${first}${second}`.toUpperCase();
  }
  return Array.from(name).slice(0, 2).join('');
}

function StarIcon({ filled }: { filled: boolean }) {
  return (
    <svg width="8" height="8" viewBox="0 0 16 16" aria-hidden="true">
      <path
        d="M8 1.4l2 4.1 4.5.7-3.3 3.2.8 4.5L8 11.7l-4 2.2.8-4.5-3.3-3.2 4.5-.7L8 1.4z"
        fill={filled ? 'currentColor' : 'none'}
        stroke="currentColor"
        strokeWidth={filled ? '1.1' : '1.5'}
        strokeLinejoin="round"
      />
    </svg>
  );
}

function DefaultBotIcon({ size }: { size: number }) {
  const iconSize = Math.max(12, Math.round(size * 0.52));
  return (
    <svg width={iconSize} height={iconSize} viewBox="0 0 20 20" fill="none" aria-hidden="true">
      <rect x="4" y="6" width="12" height="9" rx="3" stroke="currentColor" strokeWidth="1.6" />
      <path d="M10 3v3" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
      <circle cx="8" cy="10.5" r="1.1" fill="currentColor" />
      <circle cx="12" cy="10.5" r="1.1" fill="currentColor" />
    </svg>
  );
}

function GroupFallbackIcon({ size }: { size: number }) {
  const iconSize = Math.max(13, Math.round(size * 0.52));
  return (
    <svg width={iconSize} height={iconSize} viewBox="0 0 20 20" fill="none" aria-hidden="true">
      <circle cx="7.5" cy="7.5" r="2.5" stroke="currentColor" strokeWidth="1.5" />
      <circle cx="13" cy="8.5" r="2" stroke="currentColor" strokeWidth="1.5" />
      <path d="M3.5 15.5c.6-2.2 2.2-3.3 4-3.3s3.4 1.1 4 3.3" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
      <path d="M12 12.6c1.5.2 2.8 1.1 3.4 2.9" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
    </svg>
  );
}

export interface BotAvatarProps {
  bot?: Partial<AvatarBotLike>;
  size?: number;
  state?: AvatarState;
  showBadge?: boolean;
  main?: boolean;
  admin?: boolean;
  className?: string;
}

export function BotAvatar({
  bot,
  size = 36,
  state = 'idle',
  showBadge = true,
  main,
  admin = false,
  className = '',
}: BotAvatarProps): JSX.Element {
  const ink = resolveBotInk(bot);
  const isMain = main ?? Boolean(bot?.is_main);
  const glyph = avatarGlyph(bot);

  const badgeKind = !showBadge
    ? null
    : state === 'failed'
      ? 'failed'
      : state === 'waiting'
        ? 'waiting'
        : state === 'working'
          ? 'working'
          : isMain
            ? 'main'
            : admin
              ? 'admin'
              : null;

  const badgeLabel =
    badgeKind === 'working'
      ? 'Working'
      : badgeKind === 'waiting'
        ? 'Waiting for input'
        : badgeKind === 'failed'
          ? 'Failed'
          : badgeKind === 'main'
            ? 'Main Bot'
            : badgeKind === 'admin'
              ? 'Group admin'
              : undefined;

  const classes = className ? `bt-avatar ${className}` : 'bt-avatar';
  const fontSize = Math.max(10, Math.round(size * 0.36));

  return (
    <span
      className={classes}
      data-ink={ink}
      data-state={state}
      style={{ width: size, height: size, fontSize }}
      aria-hidden={badgeKind ? undefined : true}
    >
      {glyph ? <span aria-hidden="true">{glyph}</span> : <DefaultBotIcon size={size} />}
      {badgeKind ? (
        <span
          className="bt-avatar-badge"
          data-badge={badgeKind}
          role="img"
          aria-label={badgeLabel}
          title={badgeLabel}
        >
          {badgeKind === 'main' ? <StarIcon filled /> : null}
          {badgeKind === 'admin' ? <StarIcon filled={false} /> : null}
        </span>
      ) : null}
    </span>
  );
}

export interface RoomAvatarProps {
  members: ReadonlyArray<Partial<AvatarBotLike>>;
  size?: number;
  max?: number;
  room?: Pick<BotRoom, 'id' | 'name'>;
  className?: string;
}

export function RoomAvatar({
  members,
  size = 36,
  max = 3,
  room,
  className = '',
}: RoomAvatarProps): JSX.Element {
  const classes = className ? `bt-room-avatar ${className}` : 'bt-room-avatar';
  if (members.length === 0) {
    return (
      <span
        className="bt-avatar"
        data-ink="gray"
        style={{ width: size, height: size }}
        aria-label={room?.name}
      >
        <GroupFallbackIcon size={size} />
      </span>
    );
  }

  const shown = members.slice(0, Math.max(1, max));
  const overflow = members.length - shown.length;
  const itemSize = shown.length === 1 ? size : Math.max(18, Math.round(size * 0.68));

  return (
    <span className={classes} aria-label={room?.name}>
      {shown.map((member, idx) => (
        <span key={member.id ?? idx} className="bt-room-avatar-item">
          <BotAvatar bot={member} size={itemSize} showBadge={false} />
        </span>
      ))}
      {overflow > 0 ? (
        <span className="bt-room-avatar-more" data-overflow={overflow}>
          +{overflow}
        </span>
      ) : null}
    </span>
  );
}
