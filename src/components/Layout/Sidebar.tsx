import React, { useState } from 'react';
import {
  Compass, History, Clock3, FolderKanban, BarChart3, Database, Sparkles, Settings,
  Lock, Activity, ShieldCheck, AlertTriangle, Search, RefreshCw, type LucideIcon,
} from 'lucide-react';
import { useAppStore } from '../../stores/useAppStore';
import { useSecurityStore } from '../../stores/useSecurityStore';
import { NavTab } from '../../types';
import { AppLogo } from '../Common/AppLogo';
import { SyncCenterModal } from './SyncCenterModal';
import { JobManagerModal } from './JobManagerModal';
import { ChangelogModal } from './ChangelogModal';

const links: [NavTab, LucideIcon][] = [
  ['home', Compass], ['history', History], ['timeMachine', Clock3], ['workspace', FolderKanban],
  ['analytics', BarChart3], ['ai', Sparkles],
  ['sources', Database], ['privacy', ShieldCheck], ['settings', Settings],
];

export const Sidebar: React.FC = () => {
  const { currentTab, setCurrentTab, openChangelog, closeChangelog, isChangelogOpen, showToast, t, appVersion, language } = useAppStore();
  const ui = (zh: string, en: string) => language === 'en-US' ? en : zh;
  const { isLocked, lockVault, isSyncing, lastSyncTime, lastSyncCount, lastSyncError, hasDpapiWrap, pinEnabled } = useSecurityStore();
  const [syncOpen, setSyncOpen] = useState(false);
  const [jobsOpen, setJobsOpen] = useState(false);

  React.useEffect(() => {
    if (!isLocked) return;
    setSyncOpen(false);
    setJobsOpen(false);
    if (isChangelogOpen) closeChangelog();
  }, [closeChangelog, isChangelogOpen, isLocked]);

  const syncLabel = isSyncing ? ui('正在同步', 'Syncing')
    : lastSyncError ? t('settings.syncFailed')
    : lastSyncTime ? ui('已同步 ', 'Synced ') + new Date(lastSyncTime).toLocaleTimeString(language, {hour: '2-digit', minute: '2-digit'})
    : ui('同步中心', 'Sync center');
  const jobsLabel = ui('后台任务', 'Background jobs');
  const versionLabel = ui('版本更新说明', 'Release notes') + ' v' + appVersion;

  return (
    <>
      <aside aria-label={ui('侧边栏', 'Sidebar')} className="app-sidebar flex h-full w-[202px] shrink-0 flex-col overflow-y-auto border-r border-slate-200 bg-white px-3 py-4 text-[13px] select-none dark:border-slate-800 dark:bg-slate-900">
        <div data-tauri-drag-region="deep" className="rail-brand flex items-center gap-2.5 px-2 py-1 mb-5">
          <AppLogo size={32} className="h-8 w-8 rounded-lg" />
          <span className="rail-label text-xl font-bold tracking-tight">Browsory</span>
        </div>
        <button type="button" className="rail-button mb-4 whitespace-nowrap !gap-2 !px-2.5 border border-slate-200 dark:border-slate-700 shadow-sm"
          title={t('quickSearch.title') + ' (Ctrl+K)'} aria-label={t('quickSearch.title')} disabled={isLocked}
          onClick={() => window.dispatchEvent(new CustomEvent('browsory:open-quick-search'))}>
          <Search size={16} />
          <span className="rail-label">{ui('快速查找', 'Quick search')}</span>
          <kbd className="rail-label ml-auto text-[10px] text-slate-500 dark:text-slate-400">Ctrl K</kbd>
        </button>
        <nav aria-label={ui('主导航', 'Main navigation')} className="space-y-1">
          {links.map(([id, Icon]) => (
            <React.Fragment key={id}>
              {id === 'sources' && <div className="py-2.5"><div className="border-t border-slate-200 dark:border-slate-800" /></div>}
              <button type="button" aria-current={currentTab === id ? 'page' : undefined}
                className="rail-button" onClick={() => setCurrentTab(id)} disabled={isLocked}
                title={t('nav.' + id)} aria-label={t('nav.' + id)}>
                <Icon size={17} />
                <span className="rail-label">{t('nav.' + id)}</span>
              </button>
            </React.Fragment>
          ))}
        </nav>
        <div className="mt-auto pt-6">
          <button className="rail-button" onClick={() => setJobsOpen(true)} disabled={isLocked} title={jobsLabel} aria-label={jobsLabel}>
            <Activity size={16} /><span className="rail-label">{jobsLabel}</span>
          </button>
          <button className="rail-button" onClick={() => setSyncOpen(true)} disabled={isLocked}
            title={ui('打开同步中心', 'Open sync center')} aria-label={syncLabel}>
            {lastSyncError && !isSyncing ? <AlertTriangle size={16} className="text-rose-500" /> : <RefreshCw size={16} className={isSyncing ? 'animate-spin' : ''} />}
            <span className="rail-label truncate">{syncLabel}</span>
            {lastSyncCount > 0 && !isSyncing && !lastSyncError && <span className="rail-label ml-auto text-xs text-emerald-700 dark:text-emerald-400">+{lastSyncCount}</span>}
          </button>
          <div className="mt-3 flex items-center justify-between gap-1 border-t border-slate-200 pt-3 dark:border-slate-800">
            <button className="rail-label px-2 py-1 text-xs text-slate-500 hover:text-blue-600 dark:text-slate-400" disabled={isLocked} title={versionLabel} onClick={openChangelog}>v{appVersion}</button>
            <button type="button" title={t('settings.vaultLock') + ' (Ctrl+L)'} aria-label={t('settings.vaultLock')} disabled={isLocked}
              className="rounded-lg p-2 text-slate-600 hover:bg-slate-100 dark:text-slate-300 dark:hover:bg-slate-800"
              onClick={() => {
                if (!hasDpapiWrap || pinEnabled) void lockVault();
                else {
                  showToast(ui('请先在隐私与安全中设置 4 位 PIN 码，再主动锁屏。', 'Set a 4-digit PIN in Privacy & Security to lock manually.'), 'info');
                  setCurrentTab('privacy');
                }
              }}>
              <Lock size={16} />
            </button>
          </div>
        </div>
      </aside>
      {!isLocked && <SyncCenterModal isOpen={syncOpen} onClose={() => setSyncOpen(false)} />}
      {!isLocked && <JobManagerModal isOpen={jobsOpen} onClose={() => setJobsOpen(false)} />}
      {!isLocked && <ChangelogModal />}
    </>
  );
};
