import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './index.css';
import App from './App';

window.addEventListener('vite:preloadError', (event) => {
  const key = 'nocap-chunk-reload-ts';
  if (Date.now() - Number(sessionStorage.getItem(key) || '0') > 15_000) {
    event.preventDefault();
    sessionStorage.setItem(key, String(Date.now()));
    window.location.reload();
  }
});

createRoot(document.getElementById('root')!).render(<StrictMode><App /></StrictMode>);
