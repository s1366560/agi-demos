import React from 'react';
import ReactDOM from 'react-dom';
import * as jsx from 'react/jsx-runtime';
import * as zustand from 'zustand';
import * as shallow from 'zustand/react/shallow';
import * as sdk from '@agistack/plugin-ui-sdk';
import * as primitives from '@agistack/ui-primitives';

// The same references are exported by the ESM import-map facades. Only
// public entry points belong here, never the host SDK factory or credentials.
export const sharedRuntime = Object.freeze({
  react: React,
  'react-dom': ReactDOM,
  'react/jsx-runtime': jsx,
  zustand, 'zustand/react/shallow': shallow,
  '@agistack/plugin-ui-sdk': sdk,
  '@agistack/ui-primitives': primitives,
});

declare global {
  interface Window {
    readonly __AGISTACK_SHARED__?: typeof sharedRuntime;
  }
}

if (!window.__AGISTACK_SHARED__) {
  Object.defineProperty(window, '__AGISTACK_SHARED__', { value: sharedRuntime });
}
