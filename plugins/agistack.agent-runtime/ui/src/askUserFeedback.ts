export type ResolveApprovalStatus = 'submitted' | 'not_submitted' | 'unconfirmed';

export interface ResolveApprovalOutcome {
  readonly status: ResolveApprovalStatus;
  readonly message?: string;
}

export interface AskUserCopy {
  readonly answerLabel: string;
  readonly answerPlaceholder: string;
  readonly awaitingReply: string;
  readonly submitting: string;
  readonly receivedStatus: string;
  readonly received: string;
  readonly notSubmittedStale: string;
  readonly notSubmittedDenied: string;
  readonly notSubmittedBlocked: string;
  readonly unconfirmed: string;
  readonly dismissNotice: string;
}

const EN_COPY: AskUserCopy = {
  answerLabel: 'Your reply',
  answerPlaceholder: 'Type your reply...',
  awaitingReply: 'Awaiting your reply',
  submitting: 'Submitting reply...',
  receivedStatus: 'Reply received',
  received:
    'Reply received. Waiting for the session to continue; receipt alone does not mean the task is complete.',
  notSubmittedStale:
    'Question state changed or expired. Your reply was not submitted; your draft is kept and state refreshed.',
  notSubmittedDenied:
    'Could not submit reply due to access verification. Your draft is kept.',
  notSubmittedBlocked:
    'Could not start reply submission. Your reply was not sent and your draft is kept.',
  unconfirmed:
    'Could not confirm whether your reply was received. Your draft is kept; check session status before trying again.',
  dismissNotice: 'Dismiss',
};

const ZH_COPY: AskUserCopy = {
  answerLabel: '你的回复',
  answerPlaceholder: '输入你的回复...',
  awaitingReply: '等待你的回复',
  submitting: '正在提交回复...',
  receivedStatus: '已收到回复',
  received: '已收到回复，等待会话继续；收到回执不代表任务已完成。',
  notSubmittedStale: '提问状态已变化或已失效，本次回复未提交，草稿已保留并已刷新状态。',
  notSubmittedDenied: '权限校验未通过，本次回复未提交，草稿已保留。',
  notSubmittedBlocked: '暂时无法发起回复提交，本次回复未发送，草稿已保留。',
  unconfirmed: '未能确认回复是否送达，草稿已保留，请先核对当前会话状态后再决定是否重试。',
  dismissNotice: '关闭提示',
};

export function askUserCopy(locale: string): AskUserCopy {
  return locale === 'zh-CN' ? ZH_COPY : EN_COPY;
}

function readHttpStatus(err: unknown): number {
  if (!err || typeof err !== 'object' || !('status' in err)) return 0;
  const raw = (err as { status?: unknown }).status;
  return typeof raw === 'number' && Number.isFinite(raw) ? raw : 0;
}

export function classifyAskUserResolveError(
  err: unknown,
  locale: string,
): ResolveApprovalOutcome {
  const copy = askUserCopy(locale);
  const status = readHttpStatus(err);
  if (status === 401 || status === 403) {
    return { status: 'not_submitted', message: copy.notSubmittedDenied };
  }
  if (status === 400 || status === 404 || status === 409 || status === 422) {
    return { status: 'not_submitted', message: copy.notSubmittedStale };
  }
  return { status: 'unconfirmed', message: copy.unconfirmed };
}

export function isResolveApprovalOutcome(value: unknown): value is ResolveApprovalOutcome {
  if (!value || typeof value !== 'object' || !('status' in value)) return false;
  const status = (value as { status?: unknown }).status;
  return status === 'submitted' || status === 'not_submitted' || status === 'unconfirmed';
}
