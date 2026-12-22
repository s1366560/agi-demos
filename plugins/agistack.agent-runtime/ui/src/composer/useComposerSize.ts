import { useLayoutEffect, type RefObject } from 'react';

const MAX_HEIGHT = 168;

function fit(editor: HTMLTextAreaElement) {
  editor.style.height = 'auto';
  editor.style.overflowY = 'hidden';
  const height = editor.scrollHeight;
  if (height > 0) editor.style.height = `${Math.min(height, MAX_HEIGHT)}px`;
  if (height > MAX_HEIGHT) editor.style.overflowY = 'auto';
}

export function useComposerSize(
  textareaRef: RefObject<HTMLTextAreaElement | null>,
  draft: string,
  isWelcomeEmpty: boolean,
  placeholder: string,
) {
  useLayoutEffect(() => {
    if (textareaRef.current) fit(textareaRef.current);
  }, [textareaRef, draft, isWelcomeEmpty, placeholder]);

  useLayoutEffect(() => {
    const editor = textareaRef.current;
    if (!editor || typeof ResizeObserver === 'undefined') return;
    let width = editor.clientWidth;
    const observer = new ResizeObserver(() => {
      // Height changes from fitting the draft also trigger the observer.
      if (editor.clientWidth === width) return;
      fit(editor);
      width = editor.clientWidth;
    });
    observer.observe(editor);
    return () => observer.disconnect();
  }, [textareaRef]);
}
