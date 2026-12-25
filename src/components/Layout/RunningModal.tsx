import React, { useState } from 'react';
import { AlertCircle, Loader2 } from 'lucide-react';
import { useAppStore } from '../../stores/useAppStore';
import { tauriApi } from '../../services/tauri';
import { useHistoryStore } from '../../stores/useHistoryStore';
import { describeSyncResults } from '../../services/syncFeedback';
import { useManualSync } from '../../hooks/useManualSync';
import { useDialogFocus } from '../../hooks/useDialogFocus';

export const RunningModal: React.FC = () => {
  const { runningModal, closeRunningModal, showToast, t } = useAppStore();
  const fetchHistory = useHistoryStore(state => state.fetchHistory);
  const { isSyncing, syncAll } = useManualSync(runningModal.isOpen);
  const [loadingAction, setLoadingAction] = useState<'try' | null>(null);
  const dialogRef = useDialogFocus<HTMLDivElement>({ isOpen: runningModal.isOpen, onClose: loadingAction ? undefined : closeRunningModal });

  if (!runningModal.isOpen) return null;

  const handleTrySync = async () => {
    setLoadingAction('try');
    try {
      if (runningModal.sourceId) {
        const res = await tauriApi.syncSource(runningModal.sourceId);
        const feedback = describeSyncResults([res], useAppStore.getState().language);
        showToast(feedback.message, feedback.type);
        if (feedback.allFailed) return;
        if (feedback.inserted > 0) void fetchHistory(true);
      } else {
        const feedback = await syncAll();
        if (!feedback || feedback.allFailed) return;
      }
      closeRunningModal();
    } catch (err: any) {
      showToast(err?.message || t('dialogs.syncReadFailed'), 'error');
    } finally {
      setLoadingAction(null);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40 backdrop-blur-[1px] animate-in fade-in duration-150">
      <div ref={dialogRef} role="dialog" aria-modal="true" aria-labelledby="process-modal-title" tabIndex={-1} className="w-[420px] bg-white dark:bg-slate-800 rounded border border-slate-300 dark:border-slate-700 shadow-xl p-5 flex flex-col gap-4 text-xs">
        <div className="flex items-start gap-3">
          <div className="p-2 rounded bg-amber-100 text-amber-600 dark:bg-amber-950 dark:text-amber-400 shrink-0">
            <AlertCircle className="w-5 h-5" />
          </div>
          <div className="flex flex-col gap-1">
            <h3 id="process-modal-title" className="text-sm font-semibold text-slate-800 dark:text-slate-100">
              {t('processModal.title')}
            </h3>
            <p className="text-slate-600 dark:text-slate-300 leading-relaxed">
              {t('processModal.desc', { browser: runningModal.browser })}
            </p>
            <p className="text-[11px] text-amber-700 dark:text-amber-400 leading-relaxed">
              {t('dialogs.processWarning')}
            </p>
          </div>
        </div>

        <div className="flex items-center justify-end gap-2 pt-2 border-t border-slate-200 dark:border-slate-700">
          <button
            onClick={closeRunningModal}
            disabled={loadingAction !== null}
            className="px-3 py-1.5 rounded border border-slate-300 dark:border-slate-600 text-slate-700 dark:text-slate-200 hover:bg-slate-100 dark:hover:bg-slate-700 transition"
          >
            {t('processModal.cancel')}
          </button>
          <button
            onClick={handleTrySync}
            disabled={loadingAction !== null || isSyncing}
            className="px-3 py-1.5 rounded bg-blue-600 text-white hover:bg-blue-700 transition flex items-center gap-1.5"
          >
            {loadingAction === 'try' && <Loader2 className="w-3.5 h-3.5 animate-spin" />}
            {t('processModal.trySync')}
          </button>
        </div>
      </div>
    </div>
  );
};
