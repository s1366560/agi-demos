// In Chromium an out-of-process frame can post its click before the parent
// receives the focus change. Only defer actions already covered by transient
// activation. The actual handler still checks both activation and focus.
const interactions = new Set(['manageModels','settings','pickWorkspace','copyDiagnostic','planInvoke','panelShortcut','rescan']);
const channelActions = new Set([
  'showLayers','presentFullscreen','replace',
  'right','bottom','sidebar','palette','file','changes','settings','preferences','externalLink',
  'new','select','menu','delete','rename','meta','mount','popup','copy','pick','folders','copyPath','openPath',
]);

export function frameGestures(signal:AbortSignal, focused?:()=>boolean) {
  const waiting:Array<()=>void>=[];
  let timer:number;
  signal.addEventListener('abort',()=>{
    window.clearTimeout(timer);
    waiting.length=0;
  },{once:true});
  function settle(attempt:number) {
    if (attempt<12 && navigator.userActivation.isActive && !focused?.()) {
      timer=window.setTimeout(()=>settle(attempt+1),8);
      return;
    }
    for (const deliver of waiting.splice(0)) if (!signal.aborted) deliver();
  }
  return (method:string,action:unknown,deliver:()=>void,reject:()=>void)=>{
    // Preserve ordering of a layout change and its follow-up persistence or
    // close. A later geometry update must not overtake a pending overlay.
    const followUp=method==='close' || (method==='popup' && action===0) || (method==='channel' && typeof action==='string' &&
      ['close','closed','save','snapshot','present'].includes(action));
    const gated=interactions.has(method) || method==='popup' && typeof action==='number' && action>0 ||
      method==='agentTransport' && (action==='copy' || action==='download') ||
      method==='channel' && typeof action==='string' && channelActions.has(action);
    const active=gated && focused && navigator.userActivation?.isActive;
    if (waiting.length && (followUp || active)) {
      if (waiting.length>=16) return reject();
      waiting.push(deliver);
    } else if (active && !focused()) {
      waiting.push(deliver);
      timer=window.setTimeout(()=>settle(0),0);
    } else deliver();
  };
}
