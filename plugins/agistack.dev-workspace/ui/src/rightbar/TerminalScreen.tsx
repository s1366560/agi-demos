import { useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { useWorkspacePorts } from '../ports';

/** Each attachment starts with the server replay. Never keep terminal text in layout storage. */
export default function TerminalScreen({ terminalId, sessionId, focusRequested, onExit, onOffline }: {
  onOffline?: (value:boolean) => void;
  terminalId: string;
  sessionId: string | null;
  focusRequested: RefObject<boolean>;
  onExit: (id: string) => void;
}) {
  const { t } = useI18n();
  const { terminal } = useWorkspacePorts();
  const container = useRef<HTMLDivElement>(null);
  const [status, setStatus] = useState<'connecting' | 'online' | 'reconnecting' | 'offline' | 'exited'>('connecting');
  const [attempt, setAttempt] = useState(0);
  useLayoutEffect(() => {
    const node = container.current;
    if (!node) return;
    setStatus('connecting');
    const style = getComputedStyle(node);
    const emulator = new Terminal({
      fontFamily: style.fontFamily || 'monospace',
      fontSize: parseFloat(style.fontSize) || 13,
      cursorBlink: true, scrollback: 3000, disableStdin: true,
      theme: { background: style.backgroundColor, foreground: style.color, cursor: style.color },
    });
    const fit = new FitAddon();
    emulator.loadAddon(fit);
    emulator.open(node);

    let disposed = false;
    let connected = false;
    let hadConnected = false;
    let exited = false;
    const socket = terminal(terminalId, frame => {
      if (disposed) return;
      if (frame.type === 'output') emulator.write(frame.data);
      if (frame.type === 'exit') {
        exited = true;
        emulator.options.disableStdin = true;
        setStatus('exited');
        onOffline?.(false);
        onExit(terminalId);
      }
    }, online => {
      if (disposed) return;
      connected = online;
      if (online) hadConnected = true;
      onOffline?.(!connected && !exited);
      emulator.options.disableStdin = !connected || exited;
      setStatus(exited ? 'exited' : connected ? 'online' : hadConnected ? 'reconnecting' : 'offline');
      if (connected) {
        socket.send({ type: 'resize', cols: emulator.cols, rows: emulator.rows });
        if (focusRequested.current) {
          focusRequested.current = false;
          if (document.activeElement === document.body ||
            node.parentElement?.contains(document.activeElement)) emulator.focus();
        }
      }
    }, sessionId);
    const input = emulator.onData(data => {
      if (!disposed && connected && !exited) socket.send({ type: 'input', data });
    });
    const resize = emulator.onResize(({ cols, rows }) => {
      if (!disposed && connected && !exited) socket.send({ type: 'resize', cols, rows });
    });
    const measure = () => {
      if (disposed || !node.clientWidth || !node.clientHeight) return;
      const proposed = fit.proposeDimensions();
      if (proposed) emulator.resize(Math.min(400, Math.max(20, proposed.cols)), Math.min(160, Math.max(5, proposed.rows)));
    };
    const observer = typeof ResizeObserver === 'undefined' ? undefined : new ResizeObserver(measure);
    observer?.observe(node);
    measure();
    socket.connect();
    return () => {
      disposed = true;
      observer?.disconnect();
      input.dispose();
      resize.dispose();
      socket.close();
      emulator.dispose();
    };
  }, [terminalId, sessionId, terminal, attempt, focusRequested, onExit, onOffline]);

  return <>
    <div className="pty-screen" ref={container} data-testid="pty-output" data-status={status} />
    {status !== 'online' && <div className="pty-feedback" role="status">
      {status === 'exited' ? t('terminal.exited') : status === 'connecting' ? t('common.loading') : <>
        {status === 'reconnecting' ? t('terminal.reconnecting') : t('shell.offline')}
        <button type="button" className="btn sm" onClick={() => setAttempt(n => n + 1)}>{t('terminal.reconnect')}</button>
      </>}
    </div>}
  </>;
}
