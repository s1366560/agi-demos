import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { OnboardingChecklist } from '@/components/OnboardingChecklist';

describe('OnboardingChecklist', () => {
  afterEach(() => {
    cleanup();
    localStorage.clear();
  });

  it('renders the 3-step checklist, fires step actions, and persists dismissal', () => {
    const onModels = vi.fn();
    const onWorkspace = vi.fn();
    const onTask = vi.fn();

    const { unmount } = render(
      <OnboardingChecklist
        hasProviderConfigured={false}
        hasWorkspaceSection={true}
        hasActiveSession={false}
        onOpenModelsSettings={onModels}
        onOpenWorkspaceSettings={onWorkspace}
        onStartFirstTask={onTask}
      />,
    );

    expect(screen.getByTestId('onboarding-checklist')).toBeInTheDocument();
    expect(screen.getByText('0/3 complete')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Open Models' }));
    expect(onModels).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'Open Workspace' }));
    expect(onWorkspace).toHaveBeenCalledTimes(1);
    expect(screen.getByText('1/3 complete')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'New Session' }));
    expect(onTask).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByTestId('onboarding-dismiss-btn'));
    expect(screen.queryByTestId('onboarding-checklist')).toBeNull();
    expect(localStorage.getItem('agistack.onboarding.dismissed')).toBe('1');
    unmount();

    // Remains dismissed across remounts
    render(
      <OnboardingChecklist
        hasProviderConfigured={false}
        hasWorkspaceSection={true}
        hasActiveSession={false}
        onOpenModelsSettings={onModels}
        onOpenWorkspaceSettings={onWorkspace}
        onStartFirstTask={onTask}
      />,
    );
    expect(screen.queryByTestId('onboarding-checklist')).toBeNull();
  });
});
