import type { OverlayWindowController } from './overlayWindow';
import type { SurfaceRpcHandler } from './surfaceBridge';

function clampInt(raw: unknown, min: number, max: number, fallback: number): number {
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return fallback;
  return Math.max(min, Math.min(max, Math.round(raw)));
}

/**
 * Builds the read-only display/window/frame/permission capture RPC handlers
 * wired onto `SurfaceBridgeServer` during `startDesktopSurfaceRuntime`.
 */
export function buildElectronCaptureInspectionHandlers(
  electronMod: typeof import('electron'),
  overlay: OverlayWindowController,
): Record<string, SurfaceRpcHandler> {
  const { desktopCapturer, screen, systemPreferences } = electronMod;
  return {
    'capture.displays': () => {
      const primaryId = screen.getPrimaryDisplay().id;
      return {
        displays: screen.getAllDisplays().map((d, idx) => {
          const primary = d.id === primaryId;
          const rawLabel =
            typeof (d as { label?: unknown }).label === 'string'
              ? (d as { label: string }).label.trim()
              : '';
          const name = rawLabel || (primary ? 'Primary Display' : `Display ${idx + 1}`);
          return {
            id: String(d.id),
            name,
            x: d.bounds?.x ?? 0,
            y: d.bounds?.y ?? 0,
            width: d.bounds?.width ?? 0,
            height: d.bounds?.height ?? 0,
            bounds: d.bounds,
            work_area: d.workArea,
            scale_factor: d.scaleFactor,
            rotation: d.rotation,
            primary,
          };
        }),
      };
    },
    'capture.windows': async () => {
      const sources = await desktopCapturer.getSources({
        types: ['window'],
        thumbnailSize: { width: 0, height: 0 },
      });
      return {
        windows: sources.map((s) => ({
          id: s.id,
          name: s.name,
          display_id: s.display_id,
        })),
      };
    },
    'capture.frame': async (params) =>
      overlay.withCaptureHidden(async () => {
        const maxWidth = clampInt(params.max_width, 64, 3840, 1920);
        const format = params.format === 'jpeg' ? 'jpeg' : 'png';
        const wantWindow = typeof params.window_id === 'string' && params.window_id.length > 0;
        const sources = await desktopCapturer.getSources({
          types: [wantWindow ? 'window' : 'screen'],
          thumbnailSize: { width: maxWidth, height: Math.round((maxWidth * 9) / 16) },
        });
        const target = wantWindow
          ? sources.find((s) => s.id === params.window_id)
          : typeof params.display_id === 'string' && params.display_id.length > 0
            ? sources.find((s) => s.display_id === params.display_id || s.id === params.display_id)
            : sources[0];
        if (!target) {
          throw new Error('Requested capture source not found');
        }
        const size = target.thumbnail.getSize();
        const buf = format === 'jpeg' ? target.thumbnail.toJPEG(85) : target.thumbnail.toPNG();
        return {
          mime_type: format === 'jpeg' ? 'image/jpeg' : 'image/png',
          width: size.width,
          height: size.height,
          data_base64: buf.toString('base64'),
          display_id: target.display_id || null,
          source_id: target.id,
        };
      }),
    'capture.permissions': () => {
      const screenStatus =
        typeof systemPreferences.getMediaAccessStatus === 'function'
          ? systemPreferences.getMediaAccessStatus('screen')
          : 'unknown';
      const micStatus =
        typeof systemPreferences.getMediaAccessStatus === 'function'
          ? systemPreferences.getMediaAccessStatus('microphone')
          : 'unknown';
      const accessibility =
        process.platform === 'darwin' &&
        typeof systemPreferences.isTrustedAccessibilityClient === 'function'
          ? systemPreferences.isTrustedAccessibilityClient(false)
          : null;
      return {
        platform: process.platform,
        screen: screenStatus,
        microphone: micStatus,
        accessibility,
      };
    },
  };
}
