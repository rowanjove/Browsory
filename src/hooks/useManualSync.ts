import { useAppStore } from '../stores/useAppStore';
import { useSecurityStore } from '../stores/useSecurityStore';
import { describeSyncResults } from '../services/syncFeedback';
import { useSensitiveAction } from './useSensitiveAction';

/** All user-initiated full syncs share the startup/tray busy flag and result handling. */
export function useManualSync(active = true) {
  const isSyncing = useSecurityStore(state => state.isSyncing);
  const captureAction = useSensitiveAction(active);

  const syncAll = async () => {
    const before = useSecurityStore.getState();
    if (before.isSyncing || before.isLocked || before.vaultStatus !== 'unlocked') return null;
    const assertCurrent = captureAction();
    let failure: unknown;
    try {
      await before.triggerSyncAll();
    } catch (err) {
      // A run with no successful sources also publishes its per-source results.
      failure = err;
    }
    try {
      assertCurrent();
    } catch {
      return null;
    }
    const results = useSecurityStore.getState().lastSyncResults;
    const { language, showToast } = useAppStore.getState();
    if (results === before.lastSyncResults) {
      if (failure) throw failure;
      return null;
    }
    const feedback = describeSyncResults(results, language);
    showToast(feedback.message, feedback.type);
    return feedback;
  };

  return { isSyncing, syncAll };
}
