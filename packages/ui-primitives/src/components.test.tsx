import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import {
  Badge,
  Button,
  Card,
  ConfirmDialog,
  EmptyState,
  Panel,
  Select,
  StatusBanner,
  Tabs,
  Toast,
  ToastProvider,
  useToast,
} from './index';

describe('ui-primitives', () => {
  it('uses a native non-submit button by default and respects disabled controls', () => {
    const onClick = vi.fn();
    const { unmount } = render(
      <Panel>
        <Button disabled onClick={onClick}>
          Review
        </Button>
      </Panel>,
    );
    const button = screen.getByRole('button', { name: 'Review' });
    expect(button.getAttribute('type')).toBe('button');
    fireEvent.click(button);
    expect(onClick).not.toHaveBeenCalled();
    unmount();
  });

  it('renders ConfirmDialog with native dialog semantics, Escape cancellation, and Confirm action', () => {
    const onConfirm = vi.fn();
    const onCancel = vi.fn();
    const { unmount } = render(
      <ConfirmDialog
        open
        tone="danger"
        title="Uninstall plugin?"
        description="Removing this plugin disables its views."
        confirmLabel="Uninstall"
        cancelLabel="Keep"
        onConfirm={onConfirm}
        onCancel={onCancel}
      />,
    );
    const dialog = screen.getByRole('dialog', { name: 'Uninstall plugin?' });
    expect(dialog.tagName).toBe('DIALOG');
    expect(screen.getByText('Removing this plugin disables its views.')).toBeInTheDocument();

    fireEvent.keyDown(dialog, { key: 'Escape' });
    expect(onCancel).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'Uninstall' }));
    expect(onConfirm).toHaveBeenCalledTimes(1);
    unmount();
  });

  it('renders Card, Badge, Select, EmptyState, and StatusBanner cleanly', () => {
    const onChange = vi.fn();
    const onDismiss = vi.fn();
    const { unmount } = render(
      <Card
        title="Workspace Policy"
        description="Active execution settings"
        headerAction={<Badge tone="ok">Active</Badge>}
      >
        <Select
          label="Mode"
          value="local"
          onChange={onChange}
          options={[
            { value: 'local', label: 'Local Desktop' },
            { value: 'remote', label: 'Cloud Remote' },
          ]}
        />
        <StatusBanner tone="warning" title="Attention needed" onDismiss={onDismiss}>
          One approval waiting.
        </StatusBanner>
        <EmptyState
          title="No active runs"
          description="Create a task to start."
          action={<Button variant="primary">New Task</Button>}
        />
      </Card>,
    );
    expect(screen.getByText('Workspace Policy')).toBeInTheDocument();
    expect(screen.getByText('Active')).toHaveClass('pill', 'ok');
    expect(screen.getByLabelText('Mode')).toHaveValue('local');
    expect(screen.getByRole('alert')).toHaveTextContent('Attention needed');
    fireEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
    expect(screen.getByText('No active runs')).toBeInTheDocument();
    unmount();
  });

  it('supports keyboard navigation across Tabs', () => {
    const onChange = vi.fn();
    const { unmount } = render(
      <Tabs
        ariaLabel="Plugin sections"
        activeId="installed"
        onChange={onChange}
        items={[
          { id: 'installed', label: 'Installed', count: 3 },
          { id: 'market', label: 'Market' },
          { id: 'audit', label: 'Audit' },
        ]}
      />,
    );
    const tablist = screen.getByRole('tablist', { name: 'Plugin sections' });
    fireEvent.keyDown(tablist, { key: 'ArrowRight' });
    expect(onChange).toHaveBeenCalledWith('market');
    fireEvent.keyDown(tablist, { key: 'End' });
    expect(onChange).toHaveBeenCalledWith('audit');
    unmount();
  });

  it('pushes and auto-dismisses toasts through ToastProvider and renders standalone Toast', () => {
    vi.useFakeTimers();
    try {
      function Harness() {
        const { pushToast } = useToast();
        return (
          <Button
            onClick={() => pushToast({ title: 'Saved', message: 'Settings updated', tone: 'success', durationMs: 2000 })}
          >
            Notify
          </Button>
        );
      }

      const { unmount } = render(
        <ToastProvider>
          <Harness />
          <Toast message="Standalone warning" tone="danger" />
        </ToastProvider>,
      );

      expect(screen.getByRole('alert')).toHaveTextContent('Standalone warning');
      fireEvent.click(screen.getByRole('button', { name: 'Notify' }));
      expect(screen.getByRole('status')).toHaveTextContent('Settings updated');

      act(() => {
        vi.advanceTimersByTime(2100);
      });
      expect(screen.queryByText('Settings updated')).not.toBeInTheDocument();
      unmount();
    } finally {
      vi.useRealTimers();
    }
  });
});
