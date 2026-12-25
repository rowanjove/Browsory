import { useAppStore } from '../stores/useAppStore';
import { tauriApi } from './tauri';
import { captureSensitiveSession, isSensitiveSessionCurrent } from './vaultSession';

/** Show a generic error without putting the browsing URL into logs or toasts. */
export function openWebPage(url: string) {
  let session: number;
  try {
    session = captureSensitiveSession();
  } catch {
    return;
  }
  void tauriApi.openExternalUrl(url).catch(() => {
    if (!isSensitiveSessionCurrent(session)) return;
    const { language, showToast } = useAppStore.getState();
    showToast(language === 'en-US' ? 'Unable to open this link.' : '无法打开此链接。', 'error');
  });
}
