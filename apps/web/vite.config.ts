import { defineConfig } from 'vitest/config';
import react from '@vitejs/plugin-react';
import path from 'node:path';
import { pluginBoundaries, workspaceTestFiles } from './scripts/plugin-workspace';

import { sharedModuleMap } from './scripts/shared-modules';

const repo = path.resolve(__dirname, '../..');

export default defineConfig(({ command }) => ({
  // The Rust host replaces this placeholder with a fresh nonce per HTML response.
  html: { cspNonce: command === 'build' ? '__AGISTACK_CSP_NONCE__' : undefined },
  plugins: [pluginBoundaries(repo), sharedModuleMap(), react()],
  resolve: {
    dedupe: ['react', 'react-dom', 'zustand', '@agistack/plugin-ui-sdk', '@agistack/ui-primitives'],
    alias: {
      '@/generated': path.join(repo, 'packages/plugin-contracts/src/generated'),
      '@': path.resolve(__dirname, 'src'),
    },
  },
  server: {
    port: 3000,
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:8000',
        changeOrigin: true,
        ws: true,
      },
      '/health': {
        target: 'http://127.0.0.1:8000',
        changeOrigin: true,
      },
    },
  },
  build: {
    outDir: 'dist',
    sourcemap: false,
    target: 'es2022',
  },
  test: {
    ...workspaceTestFiles(repo),
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/testSetup.ts'],
    // Node.js 25+ defines globalThis.localStorage/sessionStorage before jsdom
    // populates globals in Vitest 3; disable Node's Web Storage in test workers.
    poolOptions: {
      forks: { execArgv: ['--no-experimental-webstorage'] },
      threads: { execArgv: ['--no-experimental-webstorage'] },
    },
  },
}));
