import { ipcRenderer } from 'electron';

interface BadgeItem {
  readonly x: number;
  readonly y: number;
  readonly text: string;
  readonly color?: string;
}

type OverlayCommand =
  | { readonly kind: 'pointer'; readonly id: string; readonly x: number; readonly y: number; readonly color?: string }
  | { readonly kind: 'tap'; readonly id: string; readonly x: number; readonly y: number; readonly radius?: number; readonly color?: string }
  | { readonly kind: 'badges'; readonly id: string; readonly items: readonly BadgeItem[] }
  | { readonly kind: 'label'; readonly id: string; readonly x: number; readonly y: number; readonly text: string; readonly color?: string }
  | {
      readonly kind: 'box';
      readonly id: string;
      readonly x: number;
      readonly y: number;
      readonly width: number;
      readonly height: number;
      readonly label?: string;
      readonly color?: string;
    }
  | {
      readonly kind: 'line';
      readonly id: string;
      readonly x1: number;
      readonly y1: number;
      readonly x2: number;
      readonly y2: number;
      readonly color?: string;
      readonly stroke_width?: number;
    }
  | { readonly kind: 'clear'; readonly id?: string };

const SAFE_COLOR_RE = /^(?:#[0-9a-fA-F]{3,8}|rgba?\(\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}(?:\s*,\s*(?:0|1|0?\.\d+))?\s*\))$/;
const DEFAULT_COLOR = '#2563eb';

function safeColor(raw: unknown): string {
  return typeof raw === 'string' && SAFE_COLOR_RE.test(raw.trim()) ? raw.trim() : DEFAULT_COLOR;
}

const activeMarks = new Map<string, Exclude<OverlayCommand, { kind: 'clear' }>>();
let canvas: HTMLCanvasElement | null = null;

function ensureCanvas(): HTMLCanvasElement | null {
  if (canvas) return canvas;
  if (!document.body) return null;
  document.documentElement.setAttribute('data-overlay', 'active');
  const el = document.createElement('canvas');
  el.width = Math.max(1, window.innerWidth);
  el.height = Math.max(1, window.innerHeight);
  document.body.replaceChildren(el);
  canvas = el;
  return el;
}

function drawBadge(ctx: CanvasRenderingContext2D, x: number, y: number, text: string, color: string): void {
  ctx.font = '600 12px sans-serif';
  const metrics = ctx.measureText(text);
  const padX = 6;
  const boxW = Math.max(20, metrics.width + padX * 2);
  const boxH = 20;
  ctx.fillStyle = color;
  ctx.fillRect(x, y - boxH, boxW, boxH);
  ctx.fillStyle = '#ffffff';
  ctx.fillText(text, x + padX, y - 6);
}

function redraw(): void {
  const el = ensureCanvas();
  if (!el) return;
  const width = Math.max(1, window.innerWidth);
  const height = Math.max(1, window.innerHeight);
  if (el.width !== width || el.height !== height) {
    el.width = width;
    el.height = height;
  }
  const ctx = el.getContext('2d');
  if (!ctx) return;
  ctx.clearRect(0, 0, el.width, el.height);

  for (const mark of activeMarks.values()) {
    switch (mark.kind) {
      case 'pointer': {
        const color = safeColor(mark.color);
        ctx.fillStyle = color;
        ctx.beginPath();
        ctx.arc(mark.x, mark.y, 7, 0, Math.PI * 2);
        ctx.fill();
        ctx.strokeStyle = '#ffffff';
        ctx.lineWidth = 2;
        ctx.stroke();
        break;
      }
      case 'tap': {
        const color = safeColor(mark.color);
        const radius = typeof mark.radius === 'number' && Number.isFinite(mark.radius) ? mark.radius : 18;
        ctx.strokeStyle = color;
        ctx.lineWidth = 3;
        ctx.beginPath();
        ctx.arc(mark.x, mark.y, Math.max(4, Math.min(120, radius)), 0, Math.PI * 2);
        ctx.stroke();
        break;
      }
      case 'badges': {
        for (const item of mark.items) {
          drawBadge(ctx, item.x, item.y, item.text, safeColor(item.color));
        }
        break;
      }
      case 'label': {
        drawBadge(ctx, mark.x, mark.y, mark.text, safeColor(mark.color));
        break;
      }
      case 'box': {
        const color = safeColor(mark.color);
        ctx.strokeStyle = color;
        ctx.lineWidth = 2;
        ctx.strokeRect(mark.x, mark.y, mark.width, mark.height);
        if (mark.label) {
          drawBadge(ctx, mark.x, Math.max(20, mark.y), mark.label, color);
        }
        break;
      }
      case 'line': {
        const color = safeColor(mark.color);
        ctx.strokeStyle = color;
        ctx.lineWidth = typeof mark.stroke_width === 'number' && Number.isFinite(mark.stroke_width)
          ? Math.max(1, Math.min(20, mark.stroke_width))
          : 2;
        ctx.beginPath();
        ctx.moveTo(mark.x1, mark.y1);
        ctx.lineTo(mark.x2, mark.y2);
        ctx.stroke();
        break;
      }
    }
  }
}

ipcRenderer.on('surface:overlay-command', (_event, raw: unknown) => {
  if (!raw || typeof raw !== 'object') return;
  const cmd = raw as OverlayCommand;
  if (cmd.kind === 'clear') {
    if (typeof cmd.id === 'string' && cmd.id.length > 0) {
      activeMarks.delete(cmd.id);
    } else {
      activeMarks.clear();
    }
    redraw();
    return;
  }
  if (typeof cmd.id === 'string' && cmd.id.length > 0) {
    activeMarks.set(cmd.id, cmd);
    redraw();
  }
});

window.addEventListener('DOMContentLoaded', redraw);
window.addEventListener('resize', redraw);
