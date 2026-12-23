import type { SurfaceBridgeServer } from './surfaceBridge';
import type { CaptureWindowController } from './captureWindow';
import type {
  CaptureDesktopSourceLike,
  CaptureSessionLike,
  CaptureWindowControllerDeps,
  CaptureWindowLike,
} from './captureWindowPolicy';

export function attachCaptureWindowToBridge(
  bridge: SurfaceBridgeServer,
  controller: CaptureWindowController,
): () => void {
  controller.setBridgeEmitter((method, params) => bridge.emitEvent(method, params));
  const detachHooks = bridge.registerCaptureHooks(
    {
      'capture.record_start': (params, ctx) => controller.startRecording(params, ctx.lease),
      'capture.record_stop': (params, ctx) => controller.stopRecording(params, ctx.lease),
      'capture.audio_start': (params, ctx) => controller.startAudioStream(params, ctx.lease),
      'capture.audio_stop': (params, ctx) => controller.stopAudioStream(params, ctx.lease),
      'capture.audio_play': (params, ctx) => controller.playAudioPcm(params, ctx.lease),
      'capture.audio_stop_playback': (_params, ctx) => controller.stopAudioPlayback(ctx.lease),
    },
    {
      releaseGeneration: (pluginId, generation) => controller.releaseGeneration(pluginId, generation),
      revokePlugin: (pluginId) => controller.revokePlugin(pluginId),
      onTeardown: () => controller.destroy(),
    },
  );
  return () => {
    controller.setBridgeEmitter(null);
    detachHooks();
  };
}

export function createElectronCaptureWindowController(
  CaptureWindowControllerCtor: new (deps: CaptureWindowControllerDeps) => CaptureWindowController,
  electronMod: typeof import('electron'),
  opts?: {
    readonly onRecordingCompleted?: CaptureWindowControllerDeps['onRecordingCompleted'];
  },
): CaptureWindowController {
  const { BrowserWindow, desktopCapturer, ipcMain, session } = electronMod;
  return new CaptureWindowControllerCtor({
    ipcMain,
    onRecordingCompleted: opts?.onRecordingCompleted,
    createSession: (partition, options) =>
      session.fromPartition(partition, options) as unknown as CaptureSessionLike,
    createWindow: (spec) =>
      new BrowserWindow({
        width: spec.width,
        height: spec.height,
        show: spec.show,
        frame: spec.frame,
        focusable: spec.focusable,
        skipTaskbar: spec.skipTaskbar,
        resizable: spec.resizable,
        autoHideMenuBar: spec.autoHideMenuBar,
        fullscreenable: spec.fullscreenable,
        webPreferences: {
          ...spec.webPreferences,
          session: spec.webPreferences.session as unknown as Electron.Session,
        },
      }) as unknown as CaptureWindowLike,
    getDesktopSources: (sourceOpts) =>
      desktopCapturer.getSources(sourceOpts) as Promise<readonly CaptureDesktopSourceLike[]>,
  });
}
