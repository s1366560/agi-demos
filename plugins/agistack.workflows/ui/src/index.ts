import { WorkflowPanel } from './WorkflowPanel';
import { WorkflowProvider, useWorkflowCount } from './WorkflowProvider';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import './styles.css';

export { WorkflowPanel, WorkflowProvider, useWorkflowCount };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { WorkflowPanel, WorkflowProvider, useWorkflowCount } },
} satisfies ClientUiContributions;
