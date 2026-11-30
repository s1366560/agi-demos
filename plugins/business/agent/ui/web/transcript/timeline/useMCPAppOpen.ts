// A signed page has no host canvas. Tool steps do not open an MCP app there.
import type { MouseEvent } from 'react';

export const useMCPAppOpen = () => (_event: MouseEvent<HTMLButtonElement>) => {};
