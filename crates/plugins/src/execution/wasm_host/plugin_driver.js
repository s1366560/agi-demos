(() => {
  let dispatch;
  return async (request) => {
    globalThis.input = request.input;
    if (!dispatch) {
      if (request.kind === 'dispose') return;
      dispatch = await (async (tools, host) => {
        /*__PLUGIN_SOURCE__*/
        return async (kind, input) => {
          const cfg = input.config || {};
          const env = input.envelope || {};
          switch (kind) {
            case 'activate':
              if (typeof activate === 'function') return await activate(host, cfg);
              return;
            case 'config':
              if (typeof onConfigChange === 'function') return await onConfigChange(cfg);
              return;
            case 'dispose':
              if (typeof dispose === 'function') return await dispose();
              return;
            case 'tool':
              if (globalThis.agistackPlugin && typeof globalThis.agistackPlugin.execute === 'function')
                return await globalThis.agistackPlugin.execute(input.tool, input.args || {}, cfg);
              if (typeof handleTool === 'function') return await handleTool(input.tool, input.args || {}, cfg);
              throw new Error('Plugin entry must define handleTool(tool, args, config)');
            case 'route':
              if (typeof handleRoute === 'function') return await handleRoute(input.request || {}, cfg);
              throw new Error('Plugin entry does not define handleRoute(req, config)');
            case 'event-req':
              if (typeof handleEventRequest === 'function') return await handleEventRequest(env, cfg);
              if (typeof handleRequest === 'function') return await handleRequest(env, cfg);
              if (typeof handleEvent === 'function') return await handleEvent(env, cfg);
              throw new Error('Plugin entry does not define handleEventRequest/handleRequest/handleEvent');
            case 'event-ic':
              if (typeof interceptEvent === 'function') return await interceptEvent(env, cfg);
              if (typeof handleIntercept === 'function') return await handleIntercept(env, cfg);
              if (typeof handleEvent === 'function') return await handleEvent(env, cfg);
              return null;
            case 'event':
              if (typeof handleEvent === 'function') return await handleEvent(env, cfg);
              return null;
            default:
              throw new Error('Unsupported plugin operation');
          }
        };
      })(globalThis.tools, globalThis.host);
      await dispatch('activate', request.input);
    } else if (request.changed) {
      await dispatch('config', request.input);
    }
    if (request.kind === 'activate') return;
    return await dispatch(request.kind, request.input);
  };
})()
