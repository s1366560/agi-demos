import { ipcRenderer } from 'electron';

interface ConsentRenderPayload {
  readonly requestId: string;
  readonly pluginId: string;
  readonly title: string;
  readonly summary: string;
  readonly actionKind: string;
  readonly previewImageDataUrl?: string | null;
  readonly requiresScroll?: boolean;
  readonly minDisplayMs?: number;
  readonly shortcutHint?: string;
}

const ALLOWED_PREVIEW_DATA_URL_RE = /^data:image\/(?:png|jpeg|webp);base64,[A-Za-z0-9+/=]+$/;
const DEFAULT_MIN_DISPLAY_MS = 400;

let activeCleanup: (() => void) | null = null;

function isValidPayload(raw: unknown): raw is ConsentRenderPayload {
  if (!raw || typeof raw !== 'object') return false;
  const candidate = raw as Record<string, unknown>;
  return (
    typeof candidate.requestId === 'string' &&
    candidate.requestId.length > 0 &&
    typeof candidate.pluginId === 'string' &&
    typeof candidate.title === 'string' &&
    typeof candidate.summary === 'string' &&
    typeof candidate.actionKind === 'string'
  );
}

// Isolated consent prompt renderer: DOM is constructed strictly via createElement + textContent.
function renderConsentPrompt(payload: ConsentRenderPayload): void {
  if (!document.body) return;
  activeCleanup?.();
  activeCleanup = null;

  let settled = false;
  let submittingAllow = false;
  let settleReady = false;
  const requiresScroll = Boolean(payload.requiresScroll);
  let scrollReady = !requiresScroll;
  let scrollNotified = false;
  let settleTimer: number | null = null;

  const root = document.createElement('main');
  root.setAttribute('role', 'dialog');
  root.setAttribute('aria-modal', 'true');

  const header = document.createElement('header');
  const titleEl = document.createElement('h1');
  titleEl.textContent = payload.title;
  const metaEl = document.createElement('div');
  metaEl.textContent = `${payload.pluginId} - ${payload.actionKind}`;
  header.appendChild(titleEl);
  header.appendChild(metaEl);
  root.appendChild(header);

  const summaryEl = document.createElement('div');
  summaryEl.setAttribute('data-role', 'consent-summary');
  summaryEl.setAttribute('tabindex', '0');
  summaryEl.textContent = payload.summary;
  root.appendChild(summaryEl);

  if (payload.previewImageDataUrl) {
    if (!ALLOWED_PREVIEW_DATA_URL_RE.test(payload.previewImageDataUrl)) {
      ipcRenderer.send('surface:consent-preview-error', { requestId: payload.requestId });
      return;
    }
    const img = document.createElement('img');
    img.alt = 'Action preview';
    img.addEventListener('error', () => {
      if (!settled) {
        settled = true;
        ipcRenderer.send('surface:consent-preview-error', { requestId: payload.requestId });
      }
    });
    img.addEventListener('load', () => {
      if (!settled && img.naturalWidth === 0) {
        settled = true;
        ipcRenderer.send('surface:consent-preview-error', { requestId: payload.requestId });
      }
    });
    img.src = payload.previewImageDataUrl;
    root.appendChild(img);
  }

  const hintEl = document.createElement('p');
  hintEl.textContent = payload.shortcutHint ?? 'Press Cmd/Ctrl+Shift+Enter to approve';
  root.appendChild(hintEl);

  const actions = document.createElement('footer');
  const denyBtn = document.createElement('button');
  denyBtn.type = 'button';
  denyBtn.textContent = 'Deny';

  const allowBtn = document.createElement('button');
  allowBtn.type = 'button';
  allowBtn.textContent = 'Allow';
  allowBtn.disabled = true;

  const syncAllowState = (): void => {
    allowBtn.disabled = settled || submittingAllow || !settleReady || !scrollReady;
  };

  const checkScrollCompletion = (): void => {
    if (!requiresScroll || scrollNotified) return;
    const atBottom = summaryEl.scrollTop + summaryEl.clientHeight >= summaryEl.scrollHeight - 2;
    if (atBottom) {
      scrollReady = true;
      scrollNotified = true;
      ipcRenderer.send('surface:consent-scrolled', { requestId: payload.requestId });
      syncAllowState();
    }
  };

  if (requiresScroll) {
    summaryEl.addEventListener('scroll', checkScrollCompletion, { passive: true });
  }

  const onVerdictRejected = (_event: unknown, raw: unknown): void => {
    if (!raw || typeof raw !== 'object') return;
    const msg = raw as { requestId?: unknown };
    if (msg.requestId !== payload.requestId || settled) return;
    submittingAllow = false;
    denyBtn.disabled = false;
    syncAllowState();
  };
  ipcRenderer.on('surface:consent-verdict-rejected', onVerdictRejected);

  activeCleanup = () => {
    if (settleTimer !== null) {
      window.clearTimeout(settleTimer);
      settleTimer = null;
    }
    ipcRenderer.removeListener('surface:consent-verdict-rejected', onVerdictRejected);
  };

  const sendVerdict = (event: MouseEvent, decision: 'allow' | 'deny'): void => {
    if (event.isTrusted !== true || settled) {
      return;
    }
    if (decision === 'allow') {
      if (allowBtn.disabled || submittingAllow) return;
      submittingAllow = true;
      syncAllowState();
    } else {
      settled = true;
      denyBtn.disabled = true;
      allowBtn.disabled = true;
    }
    ipcRenderer.send('surface:consent-verdict', {
      requestId: payload.requestId,
      decision,
    });
  };

  denyBtn.addEventListener('click', (event) => sendVerdict(event, 'deny'));
  allowBtn.addEventListener('click', (event) => sendVerdict(event, 'allow'));

  actions.appendChild(denyBtn);
  actions.appendChild(allowBtn);
  root.appendChild(actions);

  document.body.replaceChildren(root);

  const minDisplayMs =
    typeof payload.minDisplayMs === 'number' && Number.isFinite(payload.minDisplayMs) && payload.minDisplayMs >= 0
      ? payload.minDisplayMs
      : DEFAULT_MIN_DISPLAY_MS;

  window.requestAnimationFrame(() => {
    checkScrollCompletion();
    window.requestAnimationFrame(() => {
      ipcRenderer.send('surface:consent-painted', { requestId: payload.requestId });
      settleTimer = window.setTimeout(() => {
        settleReady = true;
        checkScrollCompletion();
        syncAllowState();
      }, minDisplayMs);
    });
  });
}

ipcRenderer.on('surface:consent-render', (_event, raw: unknown) => {
  if (!isValidPayload(raw)) return;
  if (document.readyState === 'loading') {
    window.addEventListener('DOMContentLoaded', () => renderConsentPrompt(raw), { once: true });
  } else {
    renderConsentPrompt(raw);
  }
});
