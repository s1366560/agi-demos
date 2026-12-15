import '@/styles/index.css';
import '@/plugins/packages/styles';
import '@/host/sharedRuntime';
import React from 'react';
import ReactDOM from 'react-dom/client';

import { App } from '@/App';
import { registerPackagedClientPlugins } from '@/plugins/packages';

registerPackagedClientPlugins();

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
