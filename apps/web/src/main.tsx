import '@/host/sharedRuntime';
import React from 'react';
import ReactDOM from 'react-dom/client';

import { App } from '@/App';
import { registerPackagedClientPlugins } from '@/plugins/packages';
import '@/styles/index.css';

registerPackagedClientPlugins();

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
