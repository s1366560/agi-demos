import type { CloudConnectionStatusDto } from '@agistack/cloud-edge-contracts/generated/CloudConnectionStatusDto';
import type { DispatchedTaskDto as Task } from '@agistack/cloud-edge-contracts/generated/DispatchedTaskDto';
import type { UserDeviceDto as Device } from '@agistack/cloud-edge-contracts/generated/UserDeviceDto';
import type { ClientPluginViewProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { usePluginScope } from '@agistack/plugin-ui-sdk';
import { Monitor, RefreshCw, Send, Trash2 } from 'lucide-react';
import { useCallback, useRef, useState } from 'react';
import { account, available, browserId, can, canReach, deviceLabel, post, useRefresh, useWebPresence } from './edge';

const card = { padding: 12, marginBottom: 8, border: '1px solid var(--border-color, currentColor)', borderRadius: 8 };
const row = { display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 };
const messages = {
  read: ['Could not load devices and tasks. Refresh to try again.', '无法加载设备和任务，请刷新后重试。'],
  dispatch: ['Dispatch unconfirmed. Refresh to check the task list.', '尚未确认任务是否已派发，请刷新后核对任务列表。'],
  forget: ['Removal unconfirmed. Refresh to check the device list.', '尚未确认设备是否已移除，请刷新后核对设备列表。'],
  cancel: ['Cancellation unconfirmed. Refresh to check the task list.', '尚未确认任务是否已取消，请刷新后核对任务列表。'],
};
const taskNames: Record<Task['status'], string[]> = {
  queued: ['Queued', '排队中'], dispatched: ['Dispatched', '已派发'], running: ['Running', '执行中'],
  waiting_approval: ['Awaiting approval', '待审批'], waiting_intervention: ['Needs attention', '待处理'],
  completed: ['Completed', '已完成'], failed: ['Failed', '失败'], cancelled: ['Cancelled', '已取消'],
};
const deviceNames = { online: ['Online', '在线'], busy: ['Busy', '忙碌'], offline: ['Offline', '离线'] };
const cancellable = (task: Task) => ['queued', 'dispatched', 'running', 'waiting_approval'].includes(task.status);

export function DevicesAndTasksView({ sdk }: ClientPluginViewProps) {
  return <Devices key={account(sdk)} sdk={sdk} />;
}

function Devices({ sdk }: { sdk: PluginUiSdk }) {
  const zh = usePluginScope(sdk).locale.startsWith('zh');
  const [devices, setDevices] = useState<Device[]>([]);
  const [tasks, setTasks] = useState<Task[]>([]);
  const [status, setStatus] = useState<CloudConnectionStatusDto>();
  const [selected, setSelected] = useState<string>();
  const [prompt, setPrompt] = useState('');
  const [error, setError] = useState<keyof typeof messages>();
  const [pending, setPending] = useState<string[]>([]);
  const [busy, setBusy] = useState(true);
  const processing = useRef(false);
  const intent = useRef<{ device_id: string; prompt: string; idempotency_key: string } | null>(null);
  const cloud = status?.runtime_profile === 'cloud';
  const reachable = !!status && canReach(status);
  const online = status && reachable ? available(devices, status) : [];
  const dispatch = can(sdk, 'dispatch');
  const connect = can(sdk, 'connect');
  const locked = busy || !!error || !reachable;
  useWebPresence(sdk, cloud);

  const load = useCallback(async () => {
    if (processing.current) return;
    const request = ++generation.current;
    try {
      const [d, t, current] = await Promise.all([
        sdk.routes.fetch<{ devices: Device[] }>('/devices'),
        sdk.routes.fetch<{ tasks: Task[] }>('/tasks'),
        sdk.routes.fetch<CloudConnectionStatusDto>('/cloud/status'),
      ]);
      if (request !== generation.current) return;
      if (typeof current?.connected !== 'boolean' || !Array.isArray(d?.devices) || !Array.isArray(t?.tasks)) throw Error('Incomplete list');
      const targets = available(d.devices, current);
      setDevices(d.devices);
      setTasks(t.tasks);
      setStatus(current);
      setSelected(previous => {
        if (previous === undefined) return targets.find(device => device.device_id !== current.device_id)?.device_id ?? '';
        return targets.some(device => device.device_id === previous) ? previous : '';
      });
      setPending(ids => ids.filter(id => t.tasks.some(task => task.task_id === id && cancellable(task))));
      setError(undefined);
    } catch {
      if (request === generation.current) setError(previous => previous ?? 'read');
    } finally {
      if (request === generation.current) setBusy(false);
    }
  }, [sdk]);
  const generation = useRefresh(load, busy || error ? null : 5000);

  async function mutate(kind: Exclude<keyof typeof messages, 'read'>, operation: () => Promise<void>) {
    if (locked || processing.current) return;
    processing.current = true;
    const request = ++generation.current;
    setBusy(true);
    try {
      await operation();
      if (generation.current !== request) return;
      processing.current = false;
      await load();
    } catch {
      if (request === generation.current) {
        setBusy(false);
        setError(kind);
      }
    } finally {
      processing.current = false;
    }
  }

  function send() {
    if (!dispatch || !selected || !prompt.trim() || !online.some(d => d.device_id === selected)) return;
    void mutate('dispatch', async () => {
      // Reuse the same request only when retrying an unconfirmed dispatch.
      const text = prompt.trim();
      if (intent.current?.device_id !== selected || intent.current.prompt !== text) {
        intent.current = { device_id: selected, prompt: text, idempotency_key: crypto.randomUUID() };
      }
      const task = await sdk.routes.fetch<Task>('/tasks', post(intent.current));
      if (!task?.task_id || task.target_device_id !== selected || task.idempotency_key !== intent.current.idempotency_key) {
        throw Error('Unconfirmed dispatch');
      }
      intent.current = null;
      setPrompt('');
    });
  }

  function cancel(task: Task) {
    if (!dispatch || !cancellable(task) || pending.includes(task.task_id)) return;
    void mutate('cancel', async () => {
      const reply = await sdk.routes.fetch<Task>('/tasks/' + encodeURIComponent(task.task_id) + '/cancel', { method: 'POST' });
      if (reply?.task_id !== task.task_id) throw Error('Unconfirmed cancellation');
      if (cancellable(reply)) setPending(ids => [...ids, task.task_id]);
    });
  }

  function forget(device: Device) {
    if (!connect || device.status !== 'offline') return;
    void mutate('forget', async () => {
      const reply = await sdk.routes.fetch<{ removed: boolean; device_id: string }>(
        '/devices/' + encodeURIComponent(device.device_id), { method: 'DELETE' });
      if (!reply?.removed || reply.device_id !== device.device_id) throw Error('Unconfirmed removal');
    });
  }

  return <div style={{ display: 'grid', gap: 16, padding: 16, overflowWrap: 'anywhere' }}>
    <div style={row}>
      <h3 style={{ margin: 0 }}><Monitor size={18} /> {zh ? '登录设备与远程任务' : 'Logged-In Devices & Remote Tasks'}</h3>
      <button type="button" data-testid="edge-refresh" disabled={busy} onClick={() => void load()}>
        <RefreshCw size={14} /> {zh ? '刷新' : 'Refresh'}
      </button>
    </div>
    {error && <div role="alert" className="pill err">{messages[error][Number(zh)]}</div>}
    {status && !reachable && <div role="status">{zh
      ? '请在设置的「Cloud-Edge」中连接云端。' : 'Connect to Cloud in Cloud-Edge settings.'}</div>}
    <section>
      <h4>{zh ? '你的设备' : 'Your Devices'} ({devices.length})</h4>
      {status && reachable && !devices.length && <p>{zh ? '此账号尚未注册设备。' : 'No devices registered for this account yet.'}</p>}
      {devices.map(d => <div key={d.device_id} style={{ ...card, ...row }}>
        <div>
          <strong>{d.device_name}</strong> · {deviceNames[d.status]?.[Number(zh)]}
          {(cloud ? d.kind === 'web' && browserId() === d.device_id : status?.device_id === d.device_id)
            && (zh ? '（本机）' : ' (This device)')}
          <div style={{ fontSize: 12, opacity: 0.75 }}>{d.kind} · {[d.platform, d.arch].filter(Boolean).join('/')} · {d.device_id}</div>
        </div>
        {connect && d.status === 'offline' && <button type="button" title={zh ? '移除设备' : 'Forget device'}
          disabled={locked} onClick={() => forget(d)}><Trash2 size={14} /></button>}
      </div>)}
    </section>
    {dispatch && <section style={{ ...card, display: 'grid', gap: 8 }}>
      <h4 style={{ margin: 0 }}>{zh ? '派发任务到设备' : 'Dispatch Task to Device'}</h4>
      <select disabled={locked || !online.length} value={selected ?? ''} data-testid="edge-device"
        aria-label={zh ? '目标设备' : 'Target device'} onChange={e => setSelected(e.target.value)}>
        <option value="">{zh ? '选择目标设备' : 'Select target device'}</option>
        {online.map(d => <option key={d.device_id} value={d.device_id}>
          {deviceLabel(d, status, zh)} ({d.platform} · {deviceNames[d.status][Number(zh)]})
        </option>)}
      </select>
      <textarea data-testid="edge-prompt" aria-label={zh ? '任务内容' : 'Task prompt'} disabled={busy}
        rows={3} value={prompt} onChange={e => setPrompt(e.target.value)}
        placeholder={zh ? '描述要在目标设备上执行的任务' : 'Describe the task to run on the selected device'} />
      <button type="button" data-testid="edge-dispatch" onClick={send} disabled={locked || !selected || !prompt.trim()}>
        <Send size={14} /> {zh ? '派发任务' : 'Dispatch Task'}
      </button>
    </section>}
    <section>
      <h4>{zh ? '已派发任务' : 'Dispatched Tasks'} ({tasks.length})</h4>
      {tasks.map(task => <div key={task.task_id} style={card} data-testid="edge-task">
        <div style={row}>
          <strong>{devices.find(d => d.device_id === task.target_device_id)?.device_name ?? task.target_device_id}
            {' · '}{taskNames[task.status]?.[Number(zh)]}</strong>
          {pending.includes(task.task_id)
            ? <span role="status">{zh ? '已请求取消，等待设备确认' : 'Cancellation requested. Waiting for device confirmation.'}</span>
            : dispatch && cancellable(task) && <button type="button" data-testid="edge-cancel" onClick={() => cancel(task)}
              disabled={locked || !online.some(d => d.device_id === task.target_device_id)}>
              {zh ? '取消任务' : 'Cancel task'}
            </button>}
        </div>
        <div style={{ fontSize: 12, opacity: 0.75 }}>{task.task_id}</div>
        <p>{task.prompt}</p>
        {task.final_text && <pre style={{ whiteSpace: 'pre-wrap' }}>{task.final_text}</pre>}
        {(task.error || task.status === 'waiting_approval' || task.status === 'waiting_intervention') && <div className="pill warn">
          {zh ? '请在目标设备上查看任务并处理。' : 'Check this task on the target device.'}
        </div>}
      </div>)}
    </section>
  </div>;
}
