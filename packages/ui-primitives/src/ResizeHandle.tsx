import React, { useRef } from 'react';

interface ResizeHandleProps {
  side: 'left' | 'right';
  label: string;
  onDragDelta: (deltaX: number) => void;
}

export function ResizeHandle({ side, label, onDragDelta }: ResizeHandleProps): React.JSX.Element {
  const startXRef = useRef<number | null>(null);

  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      tabIndex={0}
      className={`layout-drag-handle handle-${side}`}
      onPointerDown={(e) => {
        startXRef.current = e.clientX;
        e.currentTarget.setPointerCapture(e.pointerId);
      }}
      onPointerMove={(e) => {
        if (startXRef.current === null) return;
        const delta = e.clientX - startXRef.current;
        startXRef.current = e.clientX;
        onDragDelta(side === 'left' ? delta : -delta);
      }}
      onPointerUp={(e) => {
        startXRef.current = null;
        if (e.currentTarget.hasPointerCapture(e.pointerId)) {
          e.currentTarget.releasePointerCapture(e.pointerId);
        }
      }}
      onKeyDown={(e) => {
        if (e.key === 'ArrowLeft') {
          e.preventDefault();
          onDragDelta(side === 'left' ? -16 : 16);
        } else if (e.key === 'ArrowRight') {
          e.preventDefault();
          onDragDelta(side === 'left' ? 16 : -16);
        }
      }}
    />
  );
}
