import { definePlugin } from '@agistack/plugin-sdk';

let prefix: string | undefined;

export default definePlugin({
  activate(_host, config) { prefix = String(config.prefix ?? ''); },
  onConfigChange(config) { prefix = String(config.prefix ?? ''); },
  dispose() { prefix = undefined; },
  tools: {
    sdk_echo(args, config) {
      return { message: (prefix ?? String(config.prefix ?? '')) + String(args.text ?? '') };
    },
  },
  routes: {
    async 'POST /echo'(request, _config, host) {
      await host.storage.set('last', request.body);
      return { status: 200, body: request.body };
    },
  },
  events: {
    handles: {
      'example.last'(_event, _config, host) {
        return host.storage.get('last');
      },
    },
  },
});
