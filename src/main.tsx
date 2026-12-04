import { StrictMode, Suspense } from 'react';
import { createRoot } from 'react-dom/client';
import { getCurrentWindow } from '@tauri-apps/api/window';
import App from './App';
import SettingsApp from './SettingsApp';
import TodoWidget from './components/TodoWidget';
import './assets/fonts/fonts.css';
import './styles.css';

function currentLabel(): string {
  try {
    return getCurrentWindow().label;
  } catch {
    // Plain browser (e.g. `npm run dev` without Tauri): behave like the first clock window.
    return 'clock-1';
  }
}

const label = currentLabel();
// A todo widget window carries its animation halo in the URL. Rust owns that number (it is
// what the window is sized with), so the card pads by exactly the same value.
const widgetHalo = Number(new URLSearchParams(window.location.search).get('halo'));
if (Number.isFinite(widgetHalo) && widgetHalo > 0) {
  document.documentElement.style.setProperty('--widget-halo', `${widgetHalo}px`);
}
if (label === 'settings') {
  document.body.classList.add('window--settings');
}
if (label.startsWith('todo-')) {
  document.body.classList.add('window--todo');
}

const container = document.getElementById('root');
if (!container) {
  throw new Error('Missing #root element');
}

// Settings are loaded with `use()` inside the views, so each tree suspends once at startup.
createRoot(container).render(
  <StrictMode>
    <Suspense fallback={null}>
      {label === 'settings' ? (
        <SettingsApp />
      ) : label.startsWith('todo-') ? (
        <TodoWidget />
      ) : (
        <App />
      )}
    </Suspense>
  </StrictMode>,
);
