import { useId, type ComponentProps, type KeyboardEvent, type ReactNode } from 'react';

export interface ButtonProps extends ComponentProps<'button'> {
  variant?: 'default' | 'primary' | 'ghost' | 'danger';
  size?: 'sm' | 'md';
}

/** Shared semantic controls use the current Host theme and native element semantics. */
export function Button({
  className,
  type = 'button',
  variant,
  size,
  ...props
}: ButtonProps) {
  const classes =
    className ??
    ['btn', variant && variant !== 'default' ? variant : '', size === 'sm' ? 'sm' : '']
      .filter(Boolean)
      .join(' ');
  return <button className={classes} type={type} {...props} />;
}

export function Panel({ className = 'card', ...props }: ComponentProps<'div'>) {
  return <div className={className} {...props} />;
}

export interface CardProps extends Omit<ComponentProps<'section'>, 'title'> {
  title?: ReactNode;
  description?: ReactNode;
  headerAction?: ReactNode;
  padding?: 'sm' | 'md' | 'lg';
}

export function Card({
  title,
  description,
  headerAction,
  padding = 'md',
  className,
  children,
  ...props
}: CardProps) {
  return (
    <section
      className={['ui-card', `ui-card-pad-${padding}`, className].filter(Boolean).join(' ')}
      {...props}
    >
      {title || description || headerAction ? (
        <div className="ui-card-header">
          <div className="ui-card-heading">
            {title ? <div className="ui-card-title">{title}</div> : null}
            {description ? <div className="ui-card-description">{description}</div> : null}
          </div>
          {headerAction ? <div className="ui-card-action">{headerAction}</div> : null}
        </div>
      ) : null}
      {children}
    </section>
  );
}

export type BadgeTone = 'neutral' | 'ok' | 'warn' | 'err' | 'violet';

export interface BadgeProps extends ComponentProps<'span'> {
  tone?: BadgeTone;
  caps?: boolean;
}

export function Badge({ tone = 'neutral', caps = false, className, ...props }: BadgeProps) {
  return (
    <span
      className={['pill', tone, caps ? 'caps' : '', className].filter(Boolean).join(' ')}
      {...props}
    />
  );
}

export interface TabItem {
  id: string;
  label: ReactNode;
  count?: number;
  disabled?: boolean;
}

export interface TabsProps {
  items: readonly TabItem[];
  activeId: string;
  onChange: (id: string) => void;
  ariaLabel?: string;
  className?: string;
}

export function Tabs({ items, activeId, onChange, ariaLabel, className }: TabsProps) {
  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const enabled = items.filter((item) => !item.disabled);
    if (enabled.length === 0) return;
    const currentIdx = enabled.findIndex((item) => item.id === activeId);
    if (event.key === 'ArrowRight') {
      event.preventDefault();
      const next = enabled[(currentIdx + 1) % enabled.length];
      onChange(next.id);
    } else if (event.key === 'ArrowLeft') {
      event.preventDefault();
      const prev = enabled[(currentIdx - 1 + enabled.length) % enabled.length];
      onChange(prev.id);
    } else if (event.key === 'Home') {
      event.preventDefault();
      onChange(enabled[0].id);
    } else if (event.key === 'End') {
      event.preventDefault();
      onChange(enabled[enabled.length - 1].id);
    }
  };

  return (
    <div
      className={['ui-tabs', className].filter(Boolean).join(' ')}
      role="tablist"
      aria-label={ariaLabel}
      onKeyDown={handleKeyDown}
    >
      {items.map((item) => {
        const active = item.id === activeId;
        return (
          <button
            key={item.id}
            type="button"
            role="tab"
            aria-selected={active}
            tabIndex={active ? 0 : -1}
            disabled={item.disabled}
            className={['ui-tab', active ? 'active' : ''].filter(Boolean).join(' ')}
            onClick={() => onChange(item.id)}
          >
            <span>{item.label}</span>
            {typeof item.count === 'number' ? (
              <span className="count-badge">{item.count}</span>
            ) : null}
          </button>
        );
      })}
    </div>
  );
}

export interface SelectOption {
  value: string;
  label: string;
  disabled?: boolean;
}

export interface SelectProps extends ComponentProps<'select'> {
  label?: string;
  options?: readonly SelectOption[];
}

export function Select({ label, options, id, className, children, ...props }: SelectProps) {
  const generatedId = useId();
  const selectId = id ?? generatedId;
  const control = (
    <select
      id={selectId}
      className={['select-input', className].filter(Boolean).join(' ')}
      {...props}
    >
      {options
        ? options.map((opt) => (
            <option key={opt.value} value={opt.value} disabled={opt.disabled}>
              {opt.label}
            </option>
          ))
        : children}
    </select>
  );

  if (!label) return control;
  return (
    <label className="form-row" htmlFor={selectId}>
      <span className="form-label">{label}</span>
      {control}
    </label>
  );
}

export interface EmptyStateProps {
  icon?: ReactNode;
  title: string;
  description?: ReactNode;
  action?: ReactNode;
  className?: string;
}

export function EmptyState({ icon, title, description, action, className }: EmptyStateProps) {
  return (
    <div className={['ui-empty-state', className].filter(Boolean).join(' ')}>
      {icon ? <div className="ui-empty-state-icon" aria-hidden="true">{icon}</div> : null}
      <div className="ui-empty-state-title">{title}</div>
      {description ? <div className="ui-empty-state-description">{description}</div> : null}
      {action ? <div className="ui-empty-state-action">{action}</div> : null}
    </div>
  );
}

export type StatusBannerTone = 'info' | 'success' | 'warning' | 'danger';

export interface StatusBannerProps {
  tone?: StatusBannerTone;
  title?: string;
  children?: ReactNode;
  action?: ReactNode;
  onDismiss?: () => void;
  dismissLabel?: string;
  className?: string;
  role?: 'status' | 'alert';
}

export function StatusBanner({
  tone = 'info',
  title,
  children,
  action,
  onDismiss,
  dismissLabel = 'Dismiss',
  className,
  role,
}: StatusBannerProps) {
  const resolvedRole = role ?? (tone === 'danger' || tone === 'warning' ? 'alert' : 'status');
  return (
    <div
      className={['ui-status-banner', `ui-status-banner-${tone}`, className]
        .filter(Boolean)
        .join(' ')}
      role={resolvedRole}
    >
      <div className="ui-status-banner-copy">
        {title ? <strong className="ui-status-banner-title">{title}</strong> : null}
        {children ? <div className="ui-status-banner-body">{children}</div> : null}
      </div>
      {action || onDismiss ? (
        <div className="ui-status-banner-actions">
          {action}
          {onDismiss ? (
            <button
              type="button"
              className="btn ghost sm"
              onClick={onDismiss}
              aria-label={dismissLabel}
            >
              ×
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
