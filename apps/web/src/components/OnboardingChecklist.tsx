import React, { useState } from 'react';
import { CheckCircle2, Circle, Cpu, FolderCog, MessageSquarePlus, X } from 'lucide-react';
import { Badge, Button, Card } from '@agistack/ui-primitives';
import { useI18n } from '@/i18n/localeRuntime';

const DISMISSED_KEY = 'agistack.onboarding.dismissed';

function readDismissed(): boolean {
  try {
    return typeof localStorage !== 'undefined' && localStorage.getItem(DISMISSED_KEY) === '1';
  } catch {
    return false;
  }
}

export interface OnboardingChecklistProps {
  hasProviderConfigured: boolean;
  hasWorkspaceSection: boolean;
  hasActiveSession: boolean;
  onOpenModelsSettings: () => void;
  onOpenWorkspaceSettings: () => void;
  onStartFirstTask: () => void;
}

/** Calm 3-step first-run onboarding checklist shown until dismissed or completed. */
export function OnboardingChecklist({
  hasProviderConfigured,
  hasWorkspaceSection,
  hasActiveSession,
  onOpenModelsSettings,
  onOpenWorkspaceSettings,
  onStartFirstTask,
}: OnboardingChecklistProps): React.JSX.Element | null {
  const { t } = useI18n();
  const [dismissed, setDismissed] = useState<boolean>(readDismissed);
  const [workspaceReviewed, setWorkspaceReviewed] = useState(false);

  if (dismissed) return null;

  const steps = [
    {
      id: 'provider',
      done: hasProviderConfigured,
      icon: Cpu,
      title: t('onboarding.step1.title'),
      description: t('onboarding.step1.desc'),
      actionLabel: t('onboarding.step1.action'),
      onAction: onOpenModelsSettings,
    },
    {
      id: 'workspace',
      done: workspaceReviewed,
      icon: FolderCog,
      title: t('onboarding.step2.title'),
      description: t('onboarding.step2.desc'),
      actionLabel: t('onboarding.step2.action'),
      onAction: () => {
        setWorkspaceReviewed(true);
        onOpenWorkspaceSettings();
      },
      hidden: !hasWorkspaceSection,
    },
    {
      id: 'task',
      done: hasActiveSession,
      icon: MessageSquarePlus,
      title: t('onboarding.step3.title'),
      description: t('onboarding.step3.desc'),
      actionLabel: t('onboarding.step3.action'),
      onAction: onStartFirstTask,
    },
  ].filter((step) => !step.hidden);

  const completedCount = steps.filter((step) => step.done).length;
  if (completedCount === steps.length) return null;

  const handleDismiss = () => {
    setDismissed(true);
    try {
      localStorage.setItem(DISMISSED_KEY, '1');
    } catch {
      // Ignore storage errors
    }
  };

  return (
    <Card
      className="onboarding-checklist"
      data-testid="onboarding-checklist"
      padding="sm"
      title={t('onboarding.title')}
      description={t('onboarding.subtitle')}
      headerAction={
        <div className="onboarding-checklist-header-actions">
          <Badge tone="neutral">
            {t('onboarding.progress', { done: completedCount, total: steps.length })}
          </Badge>
          <button
            type="button"
            className="btn ghost icon-only sm"
            aria-label={t('common.dismiss')}
            onClick={handleDismiss}
            data-testid="onboarding-dismiss-btn"
          >
            <X size={13} />
          </button>
        </div>
      }
    >
      <ol className="onboarding-steps">
        {steps.map((step) => {
          const Icon = step.icon;
          return (
            <li
              key={step.id}
              className={`onboarding-step ${step.done ? 'done' : ''}`}
              data-testid={`onboarding-step-${step.id}`}
            >
              <div className="onboarding-step-copy">
                {step.done ? (
                  <CheckCircle2 size={14} className="onboarding-step-check" aria-hidden="true" />
                ) : (
                  <Circle size={14} className="onboarding-step-bullet" aria-hidden="true" />
                )}
                <Icon size={14} aria-hidden="true" />
                <div>
                  <div className="onboarding-step-title">{step.title}</div>
                  <div className="onboarding-step-desc">{step.description}</div>
                </div>
              </div>
              <Button size="sm" variant={step.done ? 'ghost' : 'default'} onClick={step.onAction}>
                {step.actionLabel}
              </Button>
            </li>
          );
        })}
      </ol>
    </Card>
  );
}
