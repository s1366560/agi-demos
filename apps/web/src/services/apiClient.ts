import { hostApiClient } from '@/services/hostApiClient';
import {
  AgiStackTerminalWsClient,
  AgiStackWsClient,
  getHostAuthToken,
  PLUGIN_IDS,
  pluginAssetUrl,
  pluginFetch,
  pluginRouteUrl,
  setHostAuthToken,
} from '@/services/httpBase';
import { pluginApiClients } from '@/services/pluginApiClients';

export {
  AgiStackTerminalWsClient,
  AgiStackWsClient,
  getHostAuthToken,
  PLUGIN_IDS,
  pluginAssetUrl,
  pluginFetch,
  pluginRouteUrl,
  setHostAuthToken,
};

export const apiClient = {
  ...hostApiClient,
  ...pluginApiClients,
};
