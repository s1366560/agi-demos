import type { ComponentProps } from 'react';

/** Shared semantic controls use the current Host theme and native element semantics. */
export function Button({ className = 'btn', type = 'button', ...props }: ComponentProps<'button'>) {
  return <button className={className} type={type} {...props} />;
}

export function Panel({ className = 'card', ...props }: ComponentProps<'div'>) {
  return <div className={className} {...props} />;
}
