import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './index.css';
import App from './App';

// Auto-recover once when a hashed lazy chunk 404s after an in-place app upgrade
window.addEventListener('vite:preloadError', (event) => {
  const key = 'nocap-chunk-reload-ts';
  const last = Number(sessionStorage.getItem(key) || '0');
  if (Date.now() - last > 15000) {
    event.preventDefault();
    sessionStorage.setItem(key, String(Date.now()));
    window.location.reload();
  }
});

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
