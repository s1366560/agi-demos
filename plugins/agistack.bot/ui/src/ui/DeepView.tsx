import type { JSX, MouseEvent, ReactNode } from 'react';
import { Check } from 'lucide-react';
import './tokens.css';
import './DeepView.css';

export type DeepViewDotTone = 'accent' | 'warn' | 'danger' | 'green' | 'muted';

export interface DeepViewProps {
  title: ReactNode;
  detail?: ReactNode;
  icon?: ReactNode;
  dotTone?: DeepViewDotTone;
  badge?: ReactNode;
  settled?: boolean;
  settledLabel?: ReactNode;
  actions?: ReactNode;
  error?: ReactNode;
  children?: ReactNode;
  className?: string;
  role?: string;
  'aria-label'?: string;
}

export function DeepView({
  title,
  detail,
  icon,
  dotTone = 'accent',
  badge,
  settled = false,
  settledLabel,
  actions,
  error,
  children,
  className = '',
  role,
  'aria-label': ariaLabel,
}: DeepViewProps): JSX.Element {
  const classes = className ? `bt-deepview ${className}` : 'bt-deepview';
  return (
    <section
      className={classes}
      data-tone={dotTone}
      data-settled={settled ? 'true' : 'false'}
      role={role}
      aria-label={ariaLabel}
    >
      <header className="bt-dv-head">
        <div className="bt-dv-head-main">
          {icon ? (
            <span className="bt-dv-ico" aria-hidden="true">
              {icon}
            </span>
          ) : (
            <span className="bt-dv-dot" data-tone={dotTone} aria-hidden="true" />
          )}
          <div className="bt-dv-titles">
            <strong className="bt-dv-title">{title}</strong>
            {detail ? <span className="bt-dv-detail">{detail}</span> : null}
          </div>
        </div>
        {settled && settledLabel ? (
          <span className="bt-dv-settled" role="status">
            <Check size={12} aria-hidden="true" />
            <span>{settledLabel}</span>
          </span>
        ) : badge ? (
          <span className="bt-dv-badge">{badge}</span>
        ) : null}
      </header>
      {!settled && children ? <div className="bt-dv-body">{children}</div> : null}
      {!settled && error ? (
        <div className="bt-dv-error" role="alert">
          {error}
        </div>
      ) : null}
      {!settled && actions ? <footer className="bt-dv-actions">{actions}</footer> : null}
    </section>
  );
}

export interface DeepViewRowProps {
  icon?: ReactNode;
  label: ReactNode;
  value?: ReactNode;
  meta?: ReactNode;
  mono?: boolean;
  onClick?: (event: MouseEvent<HTMLButtonElement>) => void;
  ariaLabel?: string;
  className?: string;
}

export function DeepViewRow({
  icon,
  label,
  value,
  meta,
  mono = false,
  onClick,
  ariaLabel,
  className = '',
}: DeepViewRowProps): JSX.Element {
  const inner = (
    <>
      {icon ? (
        <span className="bt-dv-row-ico" aria-hidden="true">
          {icon}
        </span>
      ) : null}
      <span className="bt-dv-row-label">{label}</span>
      {value != null ? (
        <span className="bt-dv-row-value" data-mono={mono ? 'true' : undefined}>
          {value}
        </span>
      ) : null}
      {meta ? <span className="bt-dv-row-meta">{meta}</span> : null}
    </>
  );

  if (onClick) {
    return (
      <button
        type="button"
        className={className ? `bt-dv-row bt-dv-row-btn ${className}` : 'bt-dv-row bt-dv-row-btn'}
        onClick={onClick}
        aria-label={ariaLabel}
      >
        {inner}
      </button>
    );
  }
  return (
    <div className={className ? `bt-dv-row ${className}` : 'bt-dv-row'}>
      {inner}
    </div>
  );
}

export function DeepViewActions({
  children,
  className = '',
}: {
  children: ReactNode;
  className?: string;
}): JSX.Element {
  return (
    <div className={className ? `bt-dv-actions-group ${className}` : 'bt-dv-actions-group'}>
      {children}
    </div>
  );
}

export function DeepViewOptions({
  legend,
  children,
  className = '',
}: {
  legend?: ReactNode;
  children: ReactNode;
  className?: string;
}): JSX.Element {
  return (
    <fieldset className={className ? `bt-dv-options ${className}` : 'bt-dv-options'}>
      {legend ? <legend>{legend}</legend> : null}
      {children}
    </fieldset>
  );
}
