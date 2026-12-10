import React, { useState } from 'react';
import { Check, Copy, Download, X } from 'lucide-react';

import { apiClient } from '@/services/apiClient';

export interface MarkdownBodyProps {
  text: string;
  onOpenFile?: (path: string, line?: number) => void;
}

type BlockNode =
  | { kind: 'code'; lang: string; code: string }
  | { kind: 'heading'; level: number; text: string }
  | { kind: 'quote'; lines: string[] }
  | { kind: 'ul'; items: string[] }
  | { kind: 'ol'; items: string[] }
  | { kind: 'table'; headers: string[]; rows: string[][] }
  | { kind: 'paragraph'; text: string };

function isSafeHref(href: string): boolean {
  const trimmed = href.trim();
  return (
    trimmed.startsWith('https://') ||
    trimmed.startsWith('http://') ||
    trimmed.startsWith('/') ||
    trimmed.startsWith('#')
  );
}

function splitTableRow(line: string): string[] {
  return line
    .trim()
    .replace(/^\|/, '')
    .replace(/\|$/, '')
    .split('|')
    .map((cell) => cell.trim());
}

function isTableSeparator(line: string): boolean {
  const trimmed = line.trim();
  return /^\|?(\s*:?-{3,}:?\s*\|)+\s*:?-{3,}:?\s*\|?$/.test(trimmed);
}

function parseBlocks(src: string): BlockNode[] {
  const lines = src.replace(/\r\n/g, '\n').split('\n');
  const blocks: BlockNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Fenced code block
    const fence = line.match(/^```([\w.+-]*)\s*$/);
    if (fence) {
      const lang = fence[1] || 'text';
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !lines[i].startsWith('```')) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length && lines[i].startsWith('```')) i += 1;
      blocks.push({ kind: 'code', lang, code: codeLines.join('\n') });
      continue;
    }

    if (line.trim() === '') {
      i += 1;
      continue;
    }

    // Heading
    const heading = line.match(/^(#{1,4})\s+(.+)$/);
    if (heading) {
      blocks.push({ kind: 'heading', level: heading[1].length, text: heading[2].trim() });
      i += 1;
      continue;
    }

    // Markdown table
    if (line.includes('|') && i + 1 < lines.length && isTableSeparator(lines[i + 1])) {
      const headers = splitTableRow(line);
      i += 2;
      const rows: string[][] = [];
      while (i < lines.length && lines[i].includes('|') && lines[i].trim() !== '') {
        rows.push(splitTableRow(lines[i]));
        i += 1;
      }
      blocks.push({ kind: 'table', headers, rows });
      continue;
    }

    // Blockquote
    if (line.startsWith('>')) {
      const qLines: string[] = [];
      while (i < lines.length && lines[i].startsWith('>')) {
        qLines.push(lines[i].replace(/^>\s?/, ''));
        i += 1;
      }
      blocks.push({ kind: 'quote', lines: qLines });
      continue;
    }

    // Unordered list
    if (/^\s*[-*]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) {
        items.push(lines[i].replace(/^\s*[-*]\s+/, ''));
        i += 1;
      }
      blocks.push({ kind: 'ul', items });
      continue;
    }

    // Ordered list
    if (/^\s*\d+\.\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
        items.push(lines[i].replace(/^\s*\d+\.\s+/, ''));
        i += 1;
      }
      blocks.push({ kind: 'ol', items });
      continue;
    }

    // Paragraph (preserve internal line breaks until next block or blank line)
    const paraLines: string[] = [line];
    i += 1;
    while (
      i < lines.length &&
      lines[i].trim() !== '' &&
      !lines[i].startsWith('```') &&
      !/^(#{1,4})\s+/.test(lines[i]) &&
      !lines[i].startsWith('>') &&
      !/^\s*[-*]\s+/.test(lines[i]) &&
      !/^\s*\d+\.\s+/.test(lines[i])
    ) {
      paraLines.push(lines[i]);
      i += 1;
    }
    blocks.push({ kind: 'paragraph', text: paraLines.join('\n') });
  }

  return blocks;
}

const INLINE_PATTERN =
  /(\[image:([A-Za-z0-9._-]+)\]|!\[([^\]]*)\]\(([^)]+)\)|`([^`]+)`|\*\*([^*]+)\*\*|~~([^~]+)~~|\[([^\]]+)\]\(([^)]+)\))/g;

function looksLikeWorkspacePath(token: string): boolean {
  if (!token || token.includes(' ') || token.length > 180) return false;
  if (token.startsWith('http://') || token.startsWith('https://')) return false;
  return /^(?:@?[\w.-]+\/)+[\w.-]+(?::\d+)?$/.test(token);
}

function renderInline(
  text: string,
  onOpenImage: (src: string, alt: string) => void,
  onOpenFile?: (path: string, line?: number) => void,
): React.ReactNode[] {
  const out: React.ReactNode[] = [];
  let lastIndex = 0;
  let key = 0;

  INLINE_PATTERN.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = INLINE_PATTERN.exec(text)) !== null) {
    if (match.index > lastIndex) {
      out.push(text.slice(lastIndex, match.index));
    }

    if (match[2]) {
      // [image:att-...] local attachment reference
      const attId = match[2];
      const src = apiClient.attachmentUrl(attId);
      out.push(
        <button
          key={`img-${key++}`}
          type="button"
          className="md-img-thumb"
          onClick={() => onOpenImage(src, attId)}
          title={`Preview local image ${attId}`}
        >
          <img src={src} alt={attId} />
          <span className="mono">{attId}</span>
        </button>,
      );
    } else if (match[4] && isSafeHref(match[4])) {
      const alt = match[3] || 'image';
      const src = match[4].trim();
      out.push(
        <button
          key={`mdimg-${key++}`}
          type="button"
          className="md-img-thumb"
          onClick={() => onOpenImage(src, alt)}
          title={`Preview ${alt}`}
        >
          <img src={src} alt={alt} />
          <span className="mono">{alt}</span>
        </button>,
      );
    } else if (match[5]) {
      const codeToken = match[5];
      if (onOpenFile && looksLikeWorkspacePath(codeToken)) {
        const clean = codeToken.replace(/^@/, '');
        const lineMatch = clean.match(/^(.*):(\d+)$/);
        const filePath = lineMatch ? lineMatch[1] : clean;
        const lineNum = lineMatch ? Number(lineMatch[2]) : undefined;
        out.push(
          <button
            key={`file-${key++}`}
            type="button"
            className="md-inline-code"
            style={{ cursor: 'pointer' }}
            onClick={() => onOpenFile(filePath, lineNum)}
            title={`Open ${filePath}`}
          >
            {codeToken}
          </button>,
        );
      } else {
        out.push(
          <code key={`code-${key++}`} className="md-inline-code">
            {codeToken}
          </code>,
        );
      }
    } else if (match[6]) {
      out.push(<strong key={`b-${key++}`}>{match[6]}</strong>);
    } else if (match[7]) {
      out.push(<del key={`del-${key++}`}>{match[7]}</del>);
    } else if (match[8] && match[9] && isSafeHref(match[9])) {
      out.push(
        <a
          key={`a-${key++}`}
          href={match[9].trim()}
          target="_blank"
          rel="noreferrer"
          className="md-inline-link"
        >
          {match[8]}
        </a>,
      );
    } else {
      out.push(match[0]);
    }

    lastIndex = match.index + match[0].length;
  }

  if (lastIndex < text.length) {
    out.push(text.slice(lastIndex));
  }
  return out;
}

function CodeBlock({ lang, code }: { lang: string; code: string }): React.JSX.Element {
  const [copied, setCopied] = useState(false);

  const handleCopy = (): void => {
    if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(code).catch(() => {});
    }
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };

  return (
    <div className="md-code-block">
      <div className="md-code-header">
        <span className="mono">{lang}</span>
        <button
          type="button"
          className="btn"
          style={{ padding: '2px 7px', fontSize: 11 }}
          onClick={handleCopy}
        >
          {copied ? <Check size={11} /> : <Copy size={11} />}
          {copied ? 'Copied' : 'Copy'}
        </button>
      </div>
      <pre className="mono">
        <code>{code}</code>
      </pre>
    </div>
  );
}

export function MarkdownBody({ text, onOpenFile }: MarkdownBodyProps): React.JSX.Element {
  const [lightbox, setLightbox] = useState<{ src: string; alt: string } | null>(null);
  const blocks = parseBlocks(text);

  if (blocks.length === 0) {
    return <div className="message-body" />;
  }

  const openImage = (src: string, alt: string): void => setLightbox({ src, alt });
  const renderLine = (line: string): React.ReactNode[] => renderInline(line, openImage, onOpenFile);

  return (
    <div className="message-body md-body">
      {blocks.map((block, idx) => {
        switch (block.kind) {
          case 'code':
            return <CodeBlock key={idx} lang={block.lang} code={block.code} />;
          case 'heading': {
            const Tag = (`h${Math.min(4, Math.max(1, block.level))}`) as
              | 'h1'
              | 'h2'
              | 'h3'
              | 'h4';
            return <Tag key={idx}>{renderLine(block.text)}</Tag>;
          }
          case 'quote':
            return (
              <blockquote key={idx} className="md-quote">
                {block.lines.map((l, li) => (
                  <div key={li}>{renderLine(l)}</div>
                ))}
              </blockquote>
            );
          case 'ul':
            return (
              <ul key={idx} className="md-list">
                {block.items.map((item, ii) => (
                  <li key={ii}>{renderLine(item)}</li>
                ))}
              </ul>
            );
          case 'ol':
            return (
              <ol key={idx} className="md-list">
                {block.items.map((item, ii) => (
                  <li key={ii}>{renderLine(item)}</li>
                ))}
              </ol>
            );
          case 'table':
            return (
              <div key={idx} style={{ overflowX: 'auto' }}>
                <table className="md-table">
                  <thead>
                    <tr>
                      {block.headers.map((h, hi) => (
                        <th key={hi}>{renderLine(h)}</th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {block.rows.map((row, ri) => (
                      <tr key={ri}>
                        {row.map((cell, ci) => (
                          <td key={ci}>{renderLine(cell)}</td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            );
          case 'paragraph':
            return (
              <p key={idx} className="md-paragraph">
                {renderLine(block.text)}
              </p>
            );
        }
      })}

      {lightbox && (
        <div
          className="lightbox-backdrop"
          role="dialog"
          aria-label={`Image preview ${lightbox.alt}`}
          onClick={() => setLightbox(null)}
        >
          <div className="lightbox-card" onClick={(e) => e.stopPropagation()}>
            <div className="card-title">
              <span className="mono">{lightbox.alt}</span>
              <div style={{ display: 'flex', gap: 6 }}>
                <a
                  className="btn"
                  href={lightbox.src}
                  download={lightbox.alt}
                  style={{ padding: '4px 8px', fontSize: 12, textDecoration: 'none' }}
                >
                  <Download size={12} />
                  Download
                </a>
                <button
                  type="button"
                  className="btn"
                  style={{ padding: '4px 8px', fontSize: 12 }}
                  onClick={() => setLightbox(null)}
                >
                  <X size={12} />
                  Close
                </button>
              </div>
            </div>
            <img src={lightbox.src} alt={lightbox.alt} className="lightbox-img" />
          </div>
        </div>
      )}
    </div>
  );
}
