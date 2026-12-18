import { useCallback, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

/** Keep same-named stylesheet selectors, the plugin's portal target and
 * keyboard focus inside this signed contribution. Shadow DOM isolates styles,
 * not code. Untrusted modules still require a sandbox renderer. */
export function LeasedSurface({ id, styles, children }: {
  id: string;
  styles?: readonly string[];
  children: (target: HTMLElement) => ReactNode;
}) {
  const [target, setTarget] = useState<HTMLElement>();
  const mount = useCallback((host: HTMLSpanElement | null) => {
    if (!host) return;
    const shadow = host.shadowRoot ?? host.attachShadow({mode: 'open'});
    const element = shadow.querySelector('span') ?? document.createElement('span');
    element.style.display = 'contents';
    element.dataset.plugin = id;
    if (!element.parentNode) shadow.append(element);
    setTarget(element);
  }, [id]);
  return <span ref={mount} style={{display:'contents'}} data-plugin-surface={id}>
    {target && createPortal(<>
      {styles?.map(url => <link key={url} rel="stylesheet" data-plugin={id} href={url} />)}
      {children(target)}
    </>, target)}
  </span>;
}
