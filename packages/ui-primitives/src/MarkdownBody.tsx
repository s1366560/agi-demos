import React, { useMemo, useState } from 'react';
import { Check, Copy, Download, WrapText, X } from 'lucide-react';

import { useAttachmentUrl } from './attachments';
import { extractMath } from './MarkdownMath';

export interface MarkdownBodyProps {
  text: string;
  allowImages?: boolean;
  variant?: 'default' | 'compact';
  onOpenFile?: (path: string, line?: number) => void;
}

type ListItemNode = {
  text: string;
  checked?: boolean;
};

type BlockNode =
  | { kind: 'code'; lang: string; code: string; unclosed?: boolean }
  | { kind: 'heading'; level: number; text: string }
  | { kind: 'hr' }
  | { kind: 'quote'; lines: string[] }
  | { kind: 'ul'; items: ListItemNode[] }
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

function isHorizontalRule(line: string): boolean {
  return /^\s*(?:---+|___+|\*\*\*+)\s*$/.test(line);
}

function parseListItem(rawLine: string): ListItemNode {
  const stripped = rawLine.replace(/^\s*[-*+]\s+/, '');
  const taskMatch = stripped.match(/^\[([ xX])\]\s+(.*)$/);
  if (taskMatch) {
    return {
      checked: taskMatch[1].toLowerCase() === 'x',
      text: taskMatch[2],
    };
  }
  return { text: stripped };
}

function parseBlocks(src: string): BlockNode[] {
  const lines = src.split('\n');
  const blocks: BlockNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Fenced code block (including smooth streaming support when closing ``` has not arrived yet)
    const fence = line.match(/^```([\w.+-]*)\s*$/);
    if (fence) {
      const lang = fence[1] || 'text';
      const codeLines: string[] = [];
      i += 1;
      let closed = false;
      while (i < lines.length) {
        if (/^```\s*$/.test(lines[i])) {
          closed = true;
          i += 1;
          break;
        }
        codeLines.push(lines[i]);
        i += 1;
      }
      blocks.push({ kind: 'code', lang, code: codeLines.join('\n'), unclosed: !closed });
      continue;
    }

    if (line.trim() === '') {
      i += 1;
      continue;
    }

    // Horizontal rule
    if (isHorizontalRule(line)) {
      blocks.push({ kind: 'hr' });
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

    // Unordered list (including GFM task list items)
    if (/^\s*[-*+]\s+/.test(line)) {
      const items: ListItemNode[] = [];
      while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i])) {
        items.push(parseListItem(lines[i]));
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
      !isHorizontalRule(lines[i]) &&
      !/^(#{1,4})\s+/.test(lines[i]) &&
      !lines[i].startsWith('>') &&
      !/^\s*[-*+]\s+/.test(lines[i]) &&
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
  /(\[image:([A-Za-z0-9._-]+)\]|!\[([^\]]*)\]\(([^)]+)\)|`([^`]+)`|\*\*([^*]+)\*\*|~~([^~]+)~~|\*([^*\n]+)\*|_([^_\n]+)_|\[([^\]]+)\]\(([^)]+)\))/g;

function looksLikeWorkspacePath(token: string): boolean {
  if (!token || token.includes(' ') || token.length > 180) return false;
  if (token.startsWith('http://') || token.startsWith('https://')) return false;
  return /^(?:@?[\w.-]+\/)+[\w.-]+(?::\d+)?$/.test(token);
}

function renderInline(
  text: string,
  renderMath: (value: string) => React.ReactNode,
  attachmentUrl?: ReturnType<typeof useAttachmentUrl>,
  onOpenImage?: (src: string, alt: string, id?:string) => void,
  onOpenFile?: (path: string, line?: number) => void,
): React.ReactNode[] {
  const out: React.ReactNode[] = [];
  let lastIndex = 0;
  let key = 0;

  INLINE_PATTERN.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = INLINE_PATTERN.exec(text)) !== null) {
    // Guard `_italic_` against mid-identifier underscores like `foo_bar_baz`
    if (match[9] !== undefined) {
      const before = match.index > 0 ? text[match.index - 1] : '';
      const after = text[match.index + match[0].length] ?? '';
      if (/\w/.test(before) || /\w/.test(after)) {
        continue;
      }
    }

    if (match.index > lastIndex) {
      out.push(renderMath(text.slice(lastIndex, match.index)));
    }

    if (onOpenImage && attachmentUrl && match[2]) {
      // [image:att-...] local attachment reference
      const attId = match[2];
      const Preview = attachmentUrl.Preview;
      const childKey = 'img-'+key++;
      const thumbnail = (src?:string) => (
        <button
          key={childKey}
          type="button"
          className="md-img-thumb"
          disabled={!src}
          onClick={() => src && onOpenImage(src, attId,attId)}
          title={`Preview local image ${attId}`}
        >
          <img src={src} alt={attId} />
          <span className="mono">{attId}</span>
        </button>
      );
      out.push(Preview ? <Preview key={childKey} id={attId}>{thumbnail}</Preview> : thumbnail(attachmentUrl(attId)));
    } else if (onOpenImage && match[4] && isSafeHref(match[4])) {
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
            className="md-inline-code md-inline-file-link"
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
      out.push(<strong key={`b-${key++}`}>{renderMath(match[6])}</strong>);
    } else if (match[7]) {
      out.push(<del key={`del-${key++}`}>{renderMath(match[7])}</del>);
    } else if (match[8] || match[9]) {
      out.push(<em key={`em-${key++}`}>{renderMath(match[8] ?? match[9])}</em>);
    } else if (match[10] && match[11] && isSafeHref(match[11])) {
      out.push(
        <a
          key={`a-${key++}`}
          href={match[11].trim()}
          target="_blank"
          rel="noreferrer"
          className="md-inline-link"
        >
          {match[10]}
        </a>,
      );
    } else {
      out.push(match[0]);
    }

    lastIndex = match.index + match[0].length;
  }

  if (lastIndex < text.length) {
    out.push(renderMath(text.slice(lastIndex)));
  }
  return out;
}

function CodeBlock({
  lang,
  code,
  compact,
  unclosed,
}: {
  lang: string;
  code: string;
  compact: boolean;
  unclosed?: boolean;
}): React.JSX.Element {
  const copyText = useAttachmentUrl()?.copyText;
  const [copied, setCopied] = useState<boolean|null>(null);
  const [wrapped, setWrapped] = useState(false);
  const normalizedLang = lang.toLowerCase();
  const isDiffFence = normalizedLang === 'diff' || normalizedLang === 'patch';

  const handleCopy = async () => {
    try {
      await (copyText ? copyText(code) : navigator.clipboard.writeText(code));
      setCopied(true);
    } catch { setCopied(false); }
    setTimeout(() => setCopied(null), 1500);
  };

  return (
    <div className={`md-code-block ${compact ? 'compact' : ''} ${unclosed ? 'streaming' : ''}`}>
      <div className={`md-code-header ${compact ? 'static' : 'sticky'}`}>
        <span className="mono md-code-lang">{lang}</span>
        <div className="md-code-actions">
          <button
            type="button"
            className={`md-code-action-btn ${wrapped ? 'active' : ''}`}
            onClick={() => setWrapped((v) => !v)}
            aria-pressed={wrapped}
            title={wrapped ? 'Disable line wrap' : 'Toggle line wrap'}
          >
            <WrapText size={11} />
            <span>Wrap</span>
          </button>
          <button
            type="button"
            className="md-code-action-btn"
            onClick={handleCopy}
          >
            {copied ? <Check size={11} /> : <Copy size={11} />}
            <span>{copied === null ? 'Copy' : copied ? 'Copied' : 'Copy failed'}</span>
          </button>
        </div>
      </div>
      {isDiffFence ? (
        <pre className={`mono md-diff-pre ${wrapped ? 'wrap' : ''}`} data-testid="md-diff-fence">
          <code>
            {code.split('\n').map((line, idx) => {
              const lineKind =
                line.startsWith('+++') || line.startsWith('---') || line.startsWith('@@')
                  ? 'hunk'
                  : line.startsWith('+')
                    ? 'add'
                    : line.startsWith('-')
                      ? 'del'
                      : 'ctx';
              return (
                <span key={idx} className={`md-diff-line ${lineKind}`}>
                  {line || ' '}
                </span>
              );
            })}
          </code>
        </pre>
      ) : (
        <pre className={`mono ${wrapped ? 'wrap' : ''}`}>
          <code>{code}</code>
        </pre>
      )}
    </div>
  );
}

export function MarkdownBody({
  text,
  variant = 'default',
  allowImages = true,
  onOpenFile,
}: MarkdownBodyProps): React.JSX.Element {
  const [lightbox, setLightbox] = useState<{ src: string; alt: string; id?:string } | null>(null);
  const { blocks, renderMath, original } = useMemo(() => {
    const { markdown, render, original } = extractMath(text.replace(/\r\n/g, '\n'));
    return { blocks: parseBlocks(markdown), renderMath: render, original };
  }, [text]);
  const attachmentUrl = useAttachmentUrl();
  const isCompact = variant === 'compact';

  if (blocks.length === 0) {
    return <div className={`message-body md-body ${isCompact ? 'compact' : ''}`} />;
  }

  const openImage = (src: string, alt: string, id?:string): void => setLightbox({ src, alt, id });
  const renderLine = (line: string): React.ReactNode[] =>
    renderInline(line, renderMath, attachmentUrl, allowImages ? openImage : undefined, onOpenFile);

  return (
    <div className={`message-body md-body ${isCompact ? 'compact' : ''}`}>
      {blocks.map((block, idx) => {
        switch (block.kind) {
          case 'code':
            return (
              <CodeBlock
                key={idx}
                lang={block.lang}
                code={block.code}
                compact={isCompact}
                unclosed={block.unclosed}
              />
            );
          case 'hr':
            return <hr key={idx} className="md-hr" />;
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
                {block.items.map((item, ii) =>
                  item.checked !== undefined ? (
                    <li key={ii} className="md-task-item">
                      <input
                        type="checkbox"
                        checked={item.checked}
                        readOnly
                        tabIndex={-1}
                        aria-label={original(item.text)}
                      />
                      <span className={item.checked ? 'md-task-done' : undefined}>
                        {renderLine(item.text)}
                      </span>
                    </li>
                  ) : (
                    <li key={ii}>{renderLine(item.text)}</li>
                  ),
                )}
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
          case 'table': {
            const isWide = block.headers.length >= 4;
            return (
              <div key={idx} className={`md-table-wrap ${isWide ? 'md-table-wide' : ''}`}>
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
          }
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
                {lightbox.id && attachmentUrl?.download ? (
                  <button className="btn" type="button" onClick={()=>attachmentUrl.download?.(lightbox.id!,lightbox.alt)}>
                    <Download size={12} /> Download
                  </button>
                ) : <a
                  className="btn"
                  href={lightbox.src}
                  download={lightbox.alt}
                  style={{ padding: '4px 8px', fontSize: 12, textDecoration: 'none' }}
                >
                  <Download size={12} />
                  Download
                </a>}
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
