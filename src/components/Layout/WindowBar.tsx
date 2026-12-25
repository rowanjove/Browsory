import React, { useEffect, useState } from 'react';
import { isTauri } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { useAppStore } from '../../stores/useAppStore';

export const WindowBar: React.FC<{ standalone: boolean }> = ({ standalone }) => {
  const { currentTab, language, showToast } = useAppStore();
  const [visible, setVisible] = useState(false);
  const [maximized, setMaximized] = useState(false);
  const en = language === 'en-US';

  useEffect(() => {
    if (!isTauri()) return;
    const win = getCurrentWindow();
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const readSize = async () => {
      const value = await win.isMaximized();
      if (!disposed) setMaximized(value);
    };
    const connect = async () => {
      if (await win.isDecorated() || disposed) return;
      setVisible(true);
      const stop = await win.onResized(() => void readSize().catch(console.warn));
      if (disposed) return stop();
      unlisten = stop;
      await readSize();
    };
    void connect().catch(console.warn);
    return () => { disposed = true; unlisten?.(); };
  }, []);

  if (!visible) return null;
  const action = async (command: 'minimize' | 'toggleMaximize' | 'close') => {
    try {
      // close() follows the existing close-to-tray / confirm / quit policy.
      await getCurrentWindow()[command]();
    } catch {
      showToast(en ? 'Window action failed' : '窗口操作失败', 'error');
    }
  };
  const restoreLabel = maximized ? (en ? 'Restore' : '还原') : (en ? 'Maximize' : '最大化');
  const surface = ['home', 'analytics', 'ai', 'sources'].includes(currentTab)
    ? 'bg-slate-50 dark:bg-slate-950' : 'bg-white dark:bg-slate-900';
  return (
    <div className={`window-bar ${standalone ? 'window-standalone' : surface}`}
      data-tauri-drag-region="" role="group" aria-label={en ? 'Window controls' : '窗口控制'}>
      <button type="button" title={en ? 'Minimize' : '最小化'} onClick={() => void action('minimize')}>
        <svg aria-hidden="true" viewBox="0 0 12 12"><path d="M1 6.5h10" /></svg>
      </button>
      <button type="button" title={restoreLabel} onClick={() => void action('toggleMaximize')}>
        <svg aria-hidden="true" viewBox="0 0 12 12">
          {maximized ? <path d="M1.5 3.5h7v7h-7z M3.5 3.5v-2h7v7h-2" /> : <path d="M1.5 1.5h9v9h-9z" />}
        </svg>
      </button>
      <button type="button" title={en ? 'Close' : '关闭'} onClick={() => void action('close')}>
        <svg aria-hidden="true" viewBox="0 0 12 12"><path d="m1 1 10 10M11 1 1 11" /></svg>
      </button>
    </div>
  );
};
