import '@testing-library/jest-dom/vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { Button, Panel } from './components';

it('uses a native non-submit button by default and respects disabled controls', () => {
  const onClick = vi.fn();
  const { unmount } = render(<Panel><Button disabled onClick={onClick}>Review</Button></Panel>);
  const button = screen.getByRole('button', { name: 'Review' });
  expect(button.getAttribute('type')).toBe('button');
  fireEvent.click(button);
  expect(onClick).not.toHaveBeenCalled();
  unmount();
});
