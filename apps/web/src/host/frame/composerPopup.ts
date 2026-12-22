// The shell owns the top layer, its anchor and bounds. The opaque document
// cannot place a surface at an arbitrary location or reorder host overlays.
export const composerSlot = 'composer.model-selector';
// Reserve the same block size in the chat document and its sibling frames.
export const composerHeight = {mode:40,toolbar:28,model:26} as const;

export function popupBounds(anchor:DOMRect, width:number, requestedHeight:number) {
  const margin = 6;
  const w = Math.max(0,Math.min(320,width - 2*margin));
  const h = Math.max(0,Math.min(360,Math.ceil(requestedHeight),anchor.bottom-margin));
  const x = Math.max(margin,Math.min(anchor.left,width-w-margin));
  return {x,y:anchor.bottom-h,w,h,offset:anchor.left-x,trigger:anchor.width};
}

export function composerPopup(frame:HTMLIFrameElement, send:(message:unknown)=>void, lifetime:AbortSignal) {
  const anchor = frame.parentElement!;
  let active:AbortController | undefined;
  let restore = '';
  function close(external:boolean) {
    if (!active) return;
    active.abort();
    active = undefined;
    if (frame.matches(':popover-open')) frame.hidePopover();
    frame.removeAttribute('popover');
    frame.style.cssText = restore;
    if (external) send({type:'dismissPopup'});
  }
  // Keep the opaque document at a fixed size across open/close. A cross-
  // process iframe resizing on pointerdown can otherwise receive mouseup
  // against a different hit-test region. The shell clips the idle frame to
  // the trigger, and only reveals the measured menu in the top layer.
  const resize = new ResizeObserver(() => {
    if (active) close(true);
    send({type:'popupBounds',offset:0,trigger:anchor.getBoundingClientRect().width});
  });
  resize.observe(anchor);
  lifetime.addEventListener('abort',()=>{resize.disconnect();close(false);},{once:true});
  return (height:number) => {
    if (lifetime.aborted) return;
    if (height === 0) return close(false);
    const bounds = anchor.getBoundingClientRect();
    if (!bounds.width || !bounds.height || !Number.isFinite(height) || height < 0) return;
    if (!active) {
      if (!navigator.userActivation?.isActive || document.activeElement !== frame || !frame.showPopover ||
          document.querySelector('dialog[open]')) return send({type:'dismissPopup'});
      active = new AbortController();
      const {signal} = active;
      restore = frame.style.cssText;
      frame.popover = 'manual';
      try { frame.showPopover(); } catch { close(true); return; }
      const dismiss = () => close(true);
      window.addEventListener('pointerdown',event=>{ if (event.target !== frame) dismiss(); },{capture:true,signal});
      window.addEventListener('keydown',event=>{ if (event.key === 'Escape') dismiss(); },{capture:true,signal});
      window.addEventListener('resize',dismiss,{signal});
      window.addEventListener('scroll',dismiss,{capture:true,signal});
      window.addEventListener('blur',()=>{ if (document.activeElement !== frame) dismiss(); },{signal});
    }
    const {x,y,w,h,offset,trigger} = popupBounds(bounds,window.innerWidth,360);
    const clip = Math.max(0,h-Math.max(bounds.height, Math.ceil(height)));
    Object.assign(frame.style,{position:'fixed',inset:'auto',left:x+'px',top:y+'px',width:w+'px',height:h+'px',
      clipPath:'inset('+clip+'px 0 0 0)',
      margin:'0',padding:'0',maxWidth:'none',maxHeight:'none',background:'transparent'});
    send({type:'popupBounds',offset,trigger});
  };
}
