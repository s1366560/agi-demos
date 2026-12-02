/**
 * Signed-page command ports. Every call goes through the page handshake.
 * The host binds tenant and project; these helpers do not send either one.
 */

import { invoke } from '@memstack/page-core';

export const DEFAULT_GENERAL_AGENT_ID = 'builtin:all-access';

export interface PageCallOptions {
  signal?: AbortSignal;
  onEvent?: (value: unknown) => void;
}

export function chatSocket(
  payload: Record<string, unknown>,
  options?: PageCallOptions,
): Promise<unknown> {
  return invoke('chat-socket', payload, options);
}

export function controlSubagent(
  payload: Record<string, unknown>,
  options?: PageCallOptions,
): Promise<unknown> {
  return invoke('subagent-control', payload, options);
}

export function readSandboxBytes(
  payload: Record<string, unknown>,
  options?: PageCallOptions,
): Promise<unknown> {
  return invoke('sandbox-bytes', payload, options);
}

export function readPlan(
  payload: Record<string, unknown>,
  options?: PageCallOptions,
): Promise<unknown> {
  return invoke('plan-read', payload, options);
}

export function callDefinitions(
  payload: Record<string, unknown>,
  options?: PageCallOptions,
): Promise<unknown> {
  return invoke('definitions', payload, options);
}
