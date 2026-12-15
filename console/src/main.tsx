import '@fontsource-variable/geist';
import '@fontsource-variable/geist-mono';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import './styles/tokens.css';
import './styles/app.css';
import './styles/replay.css';
import './styles/replay-picker.css';
import './styles/glance.css';
import './styles/delivered.css';
import './styles/holds.css';
import './styles/pages.css';

const root = document.getElementById('root');
// Inside another site's frame, a click could be steered: the console shows nothing there.
if (window.self !== window.top) {
  document.body.textContent = 'The console does not run inside another page.';
} else if (root) {
  createRoot(root).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}
