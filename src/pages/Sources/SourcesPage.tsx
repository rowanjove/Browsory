import React, { useEffect, useRef, useState } from 'react';
import {
  RefreshCw,
  Play,
  AlertCircle,
  CheckCircle2,
  Loader2,
  FolderOpen,
  Upload,
  Files,
  XCircle,
  FileJson,
} from 'lucide-react';
import { open } from '@tauri-apps/plugin-dialog';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { tauriApi } from '../../services/tauri';
import { useManualSync } from '../../hooks/useManualSync';
import { bindDisposableListener } from '../../services/disposableListener';
import { createRequestSequence } from '../../services/requestSequence';
import { useSecurityStore } from '../../stores/useSecurityStore';
import {
  BatchImportResult,
  DiscoveredProfile,
  Source,
  SourceCollectionMode,
  SourceHealthItem,
  TakeoutImportSummary,
} from '../../types';
import { useAppStore } from '../../stores/useAppStore';
import { useHistoryStore } from '../../stores/useHistoryStore';
import { useSensitiveAction } from '../../hooks/useSensitiveAction';

export const SourcesPage: React.FC = () => {
  const { showToast, t, language } = useAppStore();
  const captureAction = useSensitiveAction();
  const ui = (zh: string, en: string) => (language === 'en-US' ? en : zh);
  const fetchHistory = useHistoryStore(state => state.fetchHistory);
  const { isSyncing, syncAll } = useManualSync();

  const [profiles, setProfiles] = useState<DiscoveredProfile[]>([]);
  const [boundSources, setBoundSources] = useState<Source[]>([]);
  const [healthItems, setHealthItems] = useState<SourceHealthItem[]>([]);
  const [reconcilingSourceId, setReconcilingSourceId] = useState<number | null>(null);
  const [retryingSourceId, setRetryingSourceId] = useState<number | null>(null);
  const [isScanning, setIsScanning] = useState(false);
  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [updatingConsentKey, setUpdatingConsentKey] = useState<string | null>(null);
  const scanSeqRef = useRef(createRequestSequence());

  const [isDragging, setIsDragging] = useState(false);
  const [isImportingBatch, setIsImportingBatch] = useState(false);
  const isImportingBatchRef = useRef(false);
  isImportingBatchRef.current = isImportingBatch;
  const [batchResult, setBatchResult] = useState<BatchImportResult | null>(null);

  const [isImportingTakeout, setIsImportingTakeout] = useState(false);
  const [takeoutResult, setTakeoutResult] = useState<TakeoutImportSummary | null>(null);

  const scan = async () => {
    const seq = scanSeqRef.current.next();
    setIsScanning(true);
    try {
      const [list, bound, health] = await Promise.all([
        tauriApi.scanBrowsers(),
        tauriApi.listBoundSources(),
        tauriApi.getSourceHealthReport().catch(() => [] as SourceHealthItem[]),
      ]);
      if (!scanSeqRef.current.isCurrent(seq)) return;
      setProfiles(list);
      setBoundSources(bound);
      setHealthItems(health);
    } catch (err: any) {
      if (!scanSeqRef.current.isCurrent(seq)) return;
      showToast(err?.message || ui('扫描浏览器失败', 'Failed to scan browsers'), 'error');
    } finally {
      if (scanSeqRef.current.isCurrent(seq)) {
        setIsScanning(false);
      }
    }
  };

  useEffect(() => {
    void scan();
    return () => {
      scanSeqRef.current.next();
    };
  }, []);

  const modeLabel = (mode?: SourceCollectionMode | null, needsReconsent?: boolean) => {
    if (needsReconsent) return ui('待复核授权（已暂停）', 'Review required (Paused)');
    switch (mode) {
      case 'one_time':
        return ui('一次性导入', 'One-time import');
      case 'in_app':
        return ui('应用内持续采集', 'In-app collection');
      case 'headless':
        return ui('应用内 + 无头计划采集', 'In-app + Headless');
      case 'paused':
        return ui('已暂停', 'Paused');
      default:
        return ui('仅发现（未授权）', 'Detected only');
    }
  };

  const handleProfileConsentChange = async (
    profile: DiscoveredProfile,
    nextValue: string,
  ) => {
    if (
      nextValue !== 'one_time' &&
      nextValue !== 'in_app' &&
      nextValue !== 'headless' &&
      nextValue !== 'paused'
    ) {
      return;
    }
    const mode: SourceCollectionMode = nextValue;
    const key = `${profile.browser}-${profile.profile_id}`;
    setUpdatingConsentKey(key);
    try {
      const assertActionCurrent = captureAction();
      const updated =
        profile.source_id == null
          ? await tauriApi.bindDiscoveredSource(profile, mode)
          : await tauriApi.setSourceConsent(profile.source_id, mode);
      assertActionCurrent();
      showToast(
        ui(
          `已更新 ${updated.browser} (${updated.profile}) 授权模式：${modeLabel(updated.collection_mode, false)}`,
          `Updated ${updated.browser} (${updated.profile}) consent: ${modeLabel(updated.collection_mode, false)}`,
        ),
        'success',
      );
      await scan();
    } catch (err: any) {
      const msg = typeof err === 'string' ? err : err?.message || ui('更新来源授权失败', 'Failed to update source consent');
      showToast(msg, 'error');
    } finally {
      setUpdatingConsentKey(null);
    }
  };

  const handleBoundConsentChange = async (source: Source, nextValue: string) => {
    if (
      nextValue !== 'one_time' &&
      nextValue !== 'in_app' &&
      nextValue !== 'headless' &&
      nextValue !== 'paused'
    ) {
      return;
    }
    const mode: SourceCollectionMode = nextValue;
    const key = `source-${source.id}`;
    setUpdatingConsentKey(key);
    try {
      const assertActionCurrent = captureAction();
      const updated = await tauriApi.setSourceConsent(source.id, mode);
      assertActionCurrent();
      showToast(
        ui(
          `已更新 ${updated.browser} (${updated.profile}) 授权模式：${modeLabel(updated.collection_mode, false)}`,
          `Updated ${updated.browser} (${updated.profile}) consent: ${modeLabel(updated.collection_mode, false)}`,
        ),
        'success',
      );
      await scan();
    } catch (err: any) {
      const msg = typeof err === 'string' ? err : err?.message || ui('更新来源授权失败', 'Failed to update source consent');
      showToast(msg, 'error');
    } finally {
      setUpdatingConsentKey(null);
    }
  };

  const handleRetryBoundSource = async (sourceId: number) => {
    setRetryingSourceId(sourceId);
    try {
      const assertActionCurrent = captureAction();
      const res = await tauriApi.syncSource(sourceId);
      assertActionCurrent();
      showToast(
        ui(
          `单源重试完成：读取 ${res.read_count}，新增 ${res.inserted_count}，排除 ${res.excluded_count ?? 0}`,
          `Source retry finished: read ${res.read_count}, inserted ${res.inserted_count}, excluded ${res.excluded_count ?? 0}`,
        ),
        'success',
      );
      await Promise.all([scan(), fetchHistory(true)]);
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('单源同步失败', 'Source sync failed'), 'error');
      await scan();
    } finally {
      setRetryingSourceId(null);
    }
  };

  const handleReconcileBoundSource = async (sourceId: number) => {
    setReconcilingSourceId(sourceId);
    try {
      const assertActionCurrent = captureAction();
      const res = await tauriApi.reconcileSource(sourceId);
      assertActionCurrent();
      showToast(
        ui(
          `分段对账完成（ID ${res.segment_start_id}..${res.segment_end_id}/${res.max_source_id}）：补采 ${res.inserted_count} 条，排除 ${res.excluded_count} 条`,
          `Segment reconcile finished (ID ${res.segment_start_id}..${res.segment_end_id}/${res.max_source_id}): backfilled ${res.inserted_count}, excluded ${res.excluded_count}`,
        ),
        'success',
      );
      await Promise.all([scan(), fetchHistory(true)]);
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('分段补采失败', 'Segment reconciliation failed'), 'error');
    } finally {
      setReconcilingSourceId(null);
    }
  };

  const healthStatusBadge = (status: string) => {
    switch (status) {
      case 'synced':
        return { label: ui('正常同步', 'Synced'), cls: 'bg-emerald-100 text-emerald-700 dark:bg-emerald-950/60 dark:text-emerald-300' };
      case 'no_change':
        return { label: ui('无变化', 'No change'), cls: 'bg-slate-100 text-slate-600 dark:bg-slate-700 dark:text-slate-300' };
      case 'partial_success':
        return { label: ui('部分成功', 'Partial'), cls: 'bg-amber-100 text-amber-800 dark:bg-amber-950/60 dark:text-amber-300' };
      case 'failed':
        return { label: ui('采集失败', 'Failed'), cls: 'bg-rose-100 text-rose-700 dark:bg-rose-950/60 dark:text-rose-300' };
      case 'needs_reconsent':
        return { label: ui('待复核授权', 'Re-consent'), cls: 'bg-amber-100 text-amber-800 dark:bg-amber-950/60 dark:text-amber-300' };
      case 'paused':
        return { label: ui('已暂停', 'Paused'), cls: 'bg-slate-100 text-slate-500 dark:bg-slate-800 dark:text-slate-400' };
      default:
        return { label: ui('未检查', 'Unchecked'), cls: 'bg-blue-50 text-blue-600 dark:bg-blue-950/40 dark:text-blue-300' };
    }
  };

  useEffect(() => {
    return bindDisposableListener(() => {
      const webview = getCurrentWebview();
      return webview.onDragDropEvent((event) => {
        if (useSecurityStore.getState().isLocked) {
          setIsDragging(false);
          return;
        }
        if (event.payload.type === 'over') {
          setIsDragging(true);
        } else if (event.payload.type === 'drop') {
          setIsDragging(false);
          if (isImportingBatchRef.current) return;
          const paths = event.payload.paths;
          if (paths && paths.length > 0) {
            void handleProcessBatchFiles(paths);
          }
        } else {
          setIsDragging(false);
        }
      });
    });
  }, []);

  const handleProcessBatchFiles = async (filePaths: string[]) => {
    if (filePaths.length === 0) return;
    try {
      const assertActionCurrent = captureAction();
      setIsImportingBatch(true);
      setBatchResult(null);
      showToast(ui(`正在批量导入并清洗整理 ${filePaths.length} 个历史文件...`, `Importing ${filePaths.length} history file(s)...`), 'info');

      const result = await tauriApi.importHistoryBatch(filePaths);
      assertActionCurrent();
      setBatchResult(result);

      if (result.failed_files === 0) {
        showToast(
          ui(
            `批量导入完成！成功 ${result.successful_files} 个文件，新增 ${result.total_inserted} 条，去重 ${result.total_duplicate} 条`,
            `Batch import complete: ${result.successful_files} file(s), ${result.total_inserted} inserted, ${result.total_duplicate} deduplicated`
          ),
          'success'
        );
      } else {
        showToast(
          ui(
            `导入完成：成功 ${result.successful_files} 个，失败 ${result.failed_files} 个，新增 ${result.total_inserted} 条，去重 ${result.total_duplicate} 条`,
            `Import finished: ${result.successful_files} succeeded, ${result.failed_files} failed, ${result.total_inserted} inserted, ${result.total_duplicate} deduplicated`
          ),
          result.successful_files > 0 ? 'warning' : 'error'
        );
      }

      fetchHistory(true);
      scan();
    } catch (err: any) {
      showToast(err?.message || ui('批量导入失败', 'Batch import failed'), 'error');
    } finally {
      setIsImportingBatch(false);
    }
  };

  const handleSelectFiles = async () => {
    try {
      const assertActionCurrent = captureAction();
      const selected = await open({
        multiple: true,
        title: ui('选择浏览器 History 数据库或 Google Takeout JSON 归档（支持多选）', 'Select browser History SQLite or Google Takeout JSON files'),
        filters: [
          {
            name: ui('浏览器历史数据文件 (*.json, *.sqlite, *.*)', 'Browser history files (*.json, *.sqlite, *.*)'),
            extensions: ['json', 'sqlite', 'sqlite3', 'db', '*'],
          },
          {
            name: 'Google Takeout (*.json)',
            extensions: ['json'],
          },
          {
            name: ui('所有文件 (*.*)', 'All files (*.*)'),
            extensions: ['*'],
          },
        ],
      });
      if (!selected) return;

      assertActionCurrent();

      const paths = Array.isArray(selected) ? selected : [selected];
      if (paths.length > 0) {
        await handleProcessBatchFiles(paths);
      }
    } catch (err: any) {
      showToast(err?.message || ui('选择文件失败', 'Failed to pick files'), 'error');
    }
  };

  const handleSelectTakeoutFile = async () => {
    try {
      const assertActionCurrent = captureAction();
      const selected = await open({
        multiple: false,
        filters: [
          { name: ui('Google Takeout 历史文件 (*.json)', 'Google Takeout JSON (*.json)'), extensions: ['json'] },
          { name: ui('所有文件 (*.*)', 'All files (*.*)') , extensions: ['*'] },
        ],
        title: ui('选择 Google Takeout 导出的 Records.json / BrowserHistory.json', 'Select Google Takeout history JSON file'),
      });
      if (!selected) return;
      const filePath = Array.isArray(selected) ? selected[0] : selected;
      if (!filePath) return;

      assertActionCurrent();

      setIsImportingTakeout(true);
      setTakeoutResult(null);
      showToast(ui('正在解析并流式导入 Google Takeout 历史...', 'Streaming Google Takeout history import...'), 'info');

      const summary = await tauriApi.importTakeoutFile(filePath);
      setTakeoutResult(summary);
      showToast(
        ui(
          `Google Takeout 导入完成：新增访问 ${summary.visits_inserted} 条，去重 ${summary.duplicates_skipped} 条，已删除排除 ${summary.excluded_skipped ?? 0} 条，无效记录 ${summary.invalid_records_skipped ?? 0} 条，未知时间 ${summary.unknown_time_records ?? 0} 条 (${summary.duration_ms}ms)`,
          `Takeout import complete: ${summary.visits_inserted} inserted, ${summary.duplicates_skipped} duplicate, ${summary.excluded_skipped ?? 0} excluded, ${summary.invalid_records_skipped ?? 0} invalid, ${summary.unknown_time_records ?? 0} unknown timestamp (${summary.duration_ms}ms)`
        ),
        (summary.invalid_records_skipped || summary.unknown_time_records) ? 'warning' : 'success'
      );
      fetchHistory(true);
      scan();
    } catch (err: any) {
      showToast(err?.message || ui('导入 Google Takeout 失败', 'Failed to import Google Takeout'), 'error');
    } finally {
      setIsImportingTakeout(false);
    }
  };

  const handleSyncProfile = async (p: DiscoveredProfile) => {
    setSyncingId(`${p.browser}-${p.profile_id}`);
    try {
      const assertActionCurrent = captureAction();
      const result = await tauriApi.importDiscoveredHistory(p);
      assertActionCurrent();
      if (result.status !== 'success') throw new Error(result.error || ui('导入失败', 'Import failed'));
      showToast(
        t('sources.syncSuccess', {
          inserted: result.inserted_count,
          duplicate: result.duplicate_count,
        }),
        'success'
      );
      void fetchHistory(true);
      void scan();
    } catch (err: any) {
      const msg = typeof err === 'string' ? err : err?.message || ui('导入失败', 'Import failed');
      showToast(msg, 'error');
    } finally {
      setSyncingId(null);
    }
  };

  const handleSyncAll = async () => {
    try {
      if (await syncAll()) await scan();
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), 'error');
    }
  };

  const formatBytes = (bytes: number) => {
    if (bytes === 0) return '0 B';
    const k = 1024;
    const sizes = ['B', 'KB', 'MB', 'GB'];
    const i = Math.floor(Math.log(bytes) / Math.log(k));
    return parseFloat((bytes / Math.pow(k, i)).toFixed(1)) + ' ' + sizes[i];
  };

  return (
    <div className="flex-1 h-full bg-slate-50 dark:bg-slate-950 overflow-y-auto p-6 text-xs select-none">
      {/* Page Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 pb-5 border-b border-slate-200 dark:border-slate-800">
        <div className="flex flex-col gap-1">
          <h1 className="text-base font-semibold text-slate-800 dark:text-slate-100">
            {t('sources.title')}
          </h1>
          <p className="text-slate-500">{t('sources.subtitle')}</p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={handleSelectTakeoutFile}
            disabled={isImportingBatch || isImportingTakeout}
            className="flex items-center gap-1.5 px-3 py-1.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-800 hover:bg-slate-100 dark:hover:bg-slate-700 text-slate-700 dark:text-slate-200 transition font-medium cursor-pointer"
          >
            {isImportingTakeout ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <FileJson className="w-3.5 h-3.5 text-blue-500" />}
            <span>{ui('导入 Google Takeout (JSON)', 'Import Google Takeout (JSON)')}</span>
          </button>
          <button
            type="button"
            onClick={handleSelectFiles}
            disabled={isImportingBatch || isImportingTakeout}
            className="flex items-center gap-1.5 px-3 py-1.5 rounded border border-blue-300 dark:border-blue-700 bg-blue-50 dark:bg-blue-950/50 hover:bg-blue-100 dark:hover:bg-blue-900/60 text-blue-700 dark:text-blue-300 transition font-medium cursor-pointer"
          >
            {isImportingBatch ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Upload className="w-3.5 h-3.5" />}
            <span>{ui('批量导入外部 History', 'Batch import files')}</span>
          </button>
          <button
            type="button"
            onClick={scan}
            disabled={isScanning}
            className="flex items-center gap-1.5 px-3 py-1.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-800 hover:bg-slate-100 dark:hover:bg-slate-700 text-slate-700 dark:text-slate-200 transition cursor-pointer"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${isScanning ? 'animate-spin' : ''}`} />
            <span>{t('sources.rescan')}</span>
          </button>
          <button
            type="button"
            onClick={handleSyncAll}
            disabled={isScanning || isSyncing}
            className="flex items-center gap-1.5 px-3 py-1.5 rounded bg-blue-600 text-white hover:bg-blue-700 transition cursor-pointer"
          >
            {isSyncing ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Play className="w-3.5 h-3.5" />}
            <span>{t('sources.syncAll')}</span>
          </button>
        </div>
      </div>

      {/* Drag & Drop Zone */}
      <div
        onDragOver={(e) => {
          e.preventDefault();
          setIsDragging(true);
        }}
        onDragLeave={() => setIsDragging(false)}
        onDrop={(e) => {
          e.preventDefault();
          setIsDragging(false);
        }}
        onClick={handleSelectFiles}
        role="button"
        tabIndex={0}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            void handleSelectFiles();
          }
        }}
        className={`mt-4 p-5 rounded-lg border-2 border-dashed transition-all cursor-pointer flex flex-col items-center justify-center gap-2 text-center select-none ${
          isDragging
            ? 'border-blue-500 bg-blue-50/80 dark:bg-blue-950/40 scale-[0.99] shadow-inner'
            : 'border-slate-300 dark:border-slate-700 hover:border-blue-400 dark:hover:border-blue-600 bg-white/60 dark:bg-slate-800/40 hover:bg-blue-50/20'
        }`}
      >
        <div className="w-10 h-10 rounded-full bg-blue-100 dark:bg-blue-950/80 text-blue-600 dark:text-blue-400 flex items-center justify-center">
          {isImportingBatch ? <Loader2 className="w-5 h-5 animate-spin" /> : <Files className="w-5 h-5" />}
        </div>
        <div className="flex flex-col gap-0.5">
          <span className="font-semibold text-slate-700 dark:text-slate-200 text-xs">
            {isDragging
              ? ui('松开鼠标即可立即批量解析并整理导入', 'Drop files to parse and import')
              : ui('拖入一个或多个浏览器 History 文件，或点击此处多选导入', 'Drag & drop browser History databases here, or click to select files')}
          </span>
          <span className="text-xs text-slate-500 dark:text-slate-400">
            {ui(
              '支持 Chromium 系 History、Firefox places.sqlite 数据库与 Google Takeout JSON 归档。入库时自动按时刻与 URL 去重。',
              'Supports Chromium History, Firefox places.sqlite, and Google Takeout JSON with automatic deduplication.'
            )}
          </span>
        </div>
      </div>

      {/* Google Takeout Import Results Banner */}
      {takeoutResult && (
        <div className="mt-4 p-4 rounded-lg bg-white dark:bg-slate-800 border border-blue-200 dark:border-blue-800/60 shadow-sm flex flex-col gap-2.5">
          <div className="flex items-center justify-between pb-2 border-b border-slate-100 dark:border-slate-700">
            <div className="flex items-center gap-2">
              <CheckCircle2 className="w-4 h-4 text-blue-500" />
              <span className="font-semibold text-slate-800 dark:text-slate-100">
                {ui('Google Takeout 归档导入完成', 'Google Takeout import complete')}
              </span>
            </div>
            <button
              type="button"
              onClick={() => setTakeoutResult(null)}
              className="text-slate-400 hover:text-slate-600 dark:hover:text-slate-200 text-xs cursor-pointer"
            >
              {ui('关闭报告', 'Dismiss')}
            </button>
          </div>

          <div className="grid grid-cols-2 sm:grid-cols-4 gap-3 text-center">
            <div className="p-2 rounded bg-slate-50 dark:bg-slate-900">
              <div className="text-slate-400 text-[11px]">{ui('解析条目', 'Parsed')}</div>
              <div className="font-semibold text-slate-800 dark:text-slate-200 text-sm mt-0.5">
                {takeoutResult.total_records_parsed.toLocaleString()}
              </div>
            </div>
            <div className="p-2 rounded bg-blue-50/60 dark:bg-blue-950/30">
              <div className="text-blue-600 dark:text-blue-400 text-[11px]">{ui('新增访问记录', 'Inserted')}</div>
              <div className="font-semibold text-blue-700 dark:text-blue-300 text-sm mt-0.5">
                +{takeoutResult.visits_inserted.toLocaleString()}
              </div>
            </div>
            <div className="p-2 rounded bg-amber-50/60 dark:bg-amber-950/30">
              <div className="text-amber-600 dark:text-amber-400 text-[11px]">{ui('智能去重跳过', 'Deduplicated')}</div>
              <div className="font-semibold text-amber-700 dark:text-amber-300 text-sm mt-0.5">
                {takeoutResult.duplicates_skipped.toLocaleString()}
              </div>
            </div>
            <div className="p-2 rounded bg-slate-50 dark:bg-slate-900">
              <div className="text-slate-400 text-[11px]">{ui('导入耗时', 'Duration')}</div>
              <div className="font-semibold text-slate-700 dark:text-slate-300 text-sm mt-0.5">
                {(takeoutResult.duration_ms / 1000).toFixed(2)}s
              </div>
            </div>
          </div>
        </div>
      )}

      {/* Batch Import Results Banner */}
      {batchResult && (
        <div className="mt-4 p-4 rounded-lg bg-white dark:bg-slate-800 border border-slate-200 dark:border-slate-700 shadow-sm flex flex-col gap-2.5">
          <div className="flex items-center justify-between pb-2 border-b border-slate-100 dark:border-slate-700">
            <div className="flex items-center gap-2">
              <CheckCircle2 className="w-4 h-4 text-emerald-500" />
              <span className="font-semibold text-slate-800 dark:text-slate-100">
                {ui('批量导入整理完成', 'Batch import complete')}
              </span>
            </div>
            <button
              type="button"
              onClick={() => setBatchResult(null)}
              className="text-slate-400 hover:text-slate-600 dark:hover:text-slate-200 text-xs cursor-pointer"
            >
              {ui('关闭报告', 'Dismiss')}
            </button>
          </div>

          <div className="grid grid-cols-2 sm:grid-cols-4 gap-3 text-center">
            <div className="p-2 rounded bg-slate-50 dark:bg-slate-900">
              <div className="text-slate-400 text-[11px]">{ui('处理文件', 'Files')}</div>
              <div className="font-semibold text-slate-800 dark:text-slate-200 text-sm mt-0.5">
                {batchResult.successful_files} / {batchResult.total_files}
              </div>
            </div>
            <div className="p-2 rounded bg-emerald-50/60 dark:bg-emerald-950/30">
              <div className="text-emerald-600 dark:text-emerald-400 text-[11px]">{ui('新增记录', 'Inserted')}</div>
              <div className="font-semibold text-emerald-700 dark:text-emerald-300 text-sm mt-0.5">
                +{batchResult.total_inserted.toLocaleString()}
              </div>
            </div>
            <div className="p-2 rounded bg-amber-50/60 dark:bg-amber-950/30">
              <div className="text-amber-600 dark:text-amber-400 text-[11px]">{ui('智能去重', 'Deduplicated')}</div>
              <div className="font-semibold text-amber-700 dark:text-amber-300 text-sm mt-0.5">
                {batchResult.total_duplicate.toLocaleString()}
              </div>
            </div>
            <div className="p-2 rounded bg-slate-50 dark:bg-slate-900">
              <div className="text-slate-400 text-[11px]">{ui('异常文件', 'Failed')}</div>
              <div className={`font-semibold text-sm mt-0.5 ${batchResult.failed_files > 0 ? 'text-rose-600' : 'text-slate-500'}`}>
                {batchResult.failed_files}
              </div>
            </div>
          </div>

          {batchResult.results.some((r) => !r.success) && (
            <div className="mt-1 p-2.5 rounded bg-rose-50/60 dark:bg-rose-950/30 border border-rose-200 dark:border-rose-900 text-xs flex flex-col gap-1">
              <span className="font-medium text-rose-700 dark:text-rose-300 flex items-center gap-1">
                <XCircle className="w-3.5 h-3.5" />
                {ui('部分文件处理异常：', 'Failed files:')}
              </span>
              {batchResult.results
                .filter((r) => !r.success)
                .map((r, idx) => (
                  <div key={idx} className="text-rose-600 dark:text-rose-400 pl-4 list-disc">
                    • <strong>{r.file_name}</strong>: {r.error}
                  </div>
                ))}
            </div>
          )}
        </div>
      )}

      {/* Legacy Re-consent Banner */}
      {boundSources.some((source) => source.needs_reconsent) && (
        <div
          role="alert"
          className="mt-4 p-4 rounded-lg bg-amber-50/90 dark:bg-amber-950/40 border border-amber-300 dark:border-amber-800 text-xs text-amber-900 dark:text-amber-200 flex items-start gap-2.5"
        >
          <AlertCircle className="w-4 h-4 shrink-0 mt-0.5 text-amber-600 dark:text-amber-400" />
          <div className="space-y-1">
            <div className="font-semibold">
              {ui(
                '检测到旧版隐式登记的来源，已自动暂停后台采集',
                'Legacy implicit sources detected and paused pending review',
              )}
            </div>
            <p className="text-amber-800/90 dark:text-amber-300/90 leading-relaxed">
              {ui(
                '既有历史档案与删除排除记录已完整保留。请在下方为每个来源重新明确选择采集模式（一次性导入、应用内持续采集、应用内 + 无头计划采集或保持暂停）。',
                'Existing archived visits and deletion exclusions are preserved. Please explicitly choose a collection mode (One-time, In-app, In-app + Headless, or Paused) for each legacy source below.',
              )}
            </p>
          </div>
        </div>
      )}

      {/* Discovered Profiles Table */}
      <div className="mt-5 flex items-center justify-between">
        <h2 className="archive-heading">
          {ui('已发现的浏览器配置', 'Detected browser profiles')}
        </h2>
      </div>

      <div className="mt-2 archive-card overflow-x-auto">
        <table className="source-table discovered-profiles w-full text-left border-collapse">
          <thead>
            <tr className="border-b border-slate-200 dark:border-slate-700 bg-slate-100 dark:bg-slate-800/80 text-slate-500 font-medium h-9">
              <th className="px-4">{t('sources.browser')}</th>
              <th className="px-4">{t('sources.profile')}</th>
              <th className="px-4">{t('sources.historyFile')}</th>
              <th className="px-4">{ui('大小', 'Size')}</th>
              <th className="px-4">{t('sources.status')}</th>
              <th className="px-4">{ui('采集授权', 'Collection consent')}</th>
              <th className="px-4 text-right">{t('sources.action')}</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-slate-100 dark:divide-slate-700/50">
            {profiles.length === 0 ? (
              <tr>
                <td colSpan={7} className="text-center py-8 text-slate-400">
                  {isScanning
                    ? ui('正在扫描本机浏览器...', 'Scanning local browsers...')
                    : ui('未发现支持的浏览器数据库', 'No supported browser history databases found')}
                </td>
              </tr>
            ) : (
              profiles.map((p) => {
                const rowKey = `${p.browser}-${p.profile_id}`;
                const isSyncingCurrent = syncingId === rowKey;
                const isUpdatingConsent = updatingConsentKey === rowKey;
                const currentSelectValue = p.source_id == null ? 'unregistered' : p.collection_mode || 'paused';
                return (
                  <tr
                    key={rowKey}
                    className="hover:bg-slate-50 dark:hover:bg-slate-800 transition-colors h-11"
                  >
                    <td className="px-4 font-medium text-slate-800 dark:text-slate-200 capitalize">
                      {p.browser}
                    </td>
                    <td className="px-4 text-slate-600 dark:text-slate-300">
                      {p.profile_name}
                      {p.profile_name !== p.profile_id && !p.profile_name?.endsWith('(' + p.profile_id + ')') && (
                        <span className="ml-1 text-slate-400 font-mono text-[11px]">
                          ({p.profile_id})
                        </span>
                      )}
                    </td>
                    <td className="px-4 font-mono text-[11px] text-slate-600 dark:text-slate-400 max-w-[220px] truncate" title={p.history_path}>
                      {p.history_path}
                    </td>
                    <td className="px-4 font-mono text-slate-500">
                      {formatBytes(p.history_size_bytes)}
                    </td>
                    <td className="px-4">
                      {p.is_running ? (
                        <span className="inline-flex items-center gap-1 text-amber-600 dark:text-amber-400 bg-amber-50 dark:bg-amber-950/50 px-2 py-0.5 rounded text-[11px]">
                          <AlertCircle className="w-3 h-3" />
                          {t('sources.running')}
                        </span>
                      ) : (
                        <span className="inline-flex items-center gap-1 text-emerald-600 dark:text-emerald-400 bg-emerald-50 dark:bg-emerald-950/50 px-2 py-0.5 rounded text-[11px]">
                          <CheckCircle2 className="w-3 h-3" />
                          {t('sources.closed')}
                        </span>
                      )}
                    </td>
                    <td className="px-4">
                      <span className="mb-1 block text-xs text-slate-500 dark:text-slate-400 min-[1200px]:hidden">{ui('采集授权', 'Collection consent')}</span>
                      <select
                        aria-label={ui(
                          `${p.browser} ${p.profile_id} 采集授权模式`,
                          `${p.browser} ${p.profile_id} collection consent`,
                        )}
                        value={currentSelectValue}
                        disabled={isUpdatingConsent}
                        onChange={(e) => void handleProfileConsentChange(p, e.target.value)}
                        className={`px-2 py-1 rounded border text-[11px] bg-white dark:bg-slate-900 cursor-pointer disabled:opacity-50 ${
                          p.needs_reconsent
                            ? 'border-amber-400 text-amber-800 dark:border-amber-700 dark:text-amber-300'
                            : 'border-slate-300 dark:border-slate-700 text-slate-700 dark:text-slate-200'
                        }`}
                      >
                        {p.source_id == null && (
                          <option value="unregistered">
                            {ui('仅发现（未授权）', 'Detected only')}
                          </option>
                        )}
                        <option value="one_time">{ui('一次性导入', 'One-time import')}</option>
                        <option value="in_app">{ui('应用内持续采集', 'In-app collection')}</option>
                        <option value="headless">{ui('应用内 + 无头计划采集', 'In-app + Headless')}</option>
                        <option value="paused">
                          {p.needs_reconsent
                            ? ui('待复核（已暂停）', 'Review required (Paused)')
                            : ui('已暂停', 'Paused')}
                        </option>
                      </select>
                    </td>
                    <td className="px-4 text-right whitespace-nowrap">
                      <button
                        type="button"
                        onClick={() => void tauriApi.openPathInFolder(p.history_path).catch(() =>
                          showToast(ui('无法打开所在文件夹', 'Unable to open folder'), 'error'))}
                        aria-label={ui('在资源管理器中定位', 'Reveal in folder')}
                        className="p-1 rounded hover:bg-slate-200 dark:hover:bg-slate-700 text-slate-500 hover:text-slate-800 dark:hover:text-slate-200 transition cursor-pointer"
                        title={ui('在资源管理器中定位', 'Reveal in folder')}
                      >
                        <FolderOpen className="w-3.5 h-3.5" />
                      </button>
                      <button
                        type="button"
                        onClick={() => handleSyncProfile(p)}
                        disabled={isSyncingCurrent}
                        className="ml-1.5 px-2.5 py-1.5 rounded-lg bg-slate-100 dark:bg-slate-700 hover:bg-blue-600 hover:text-white dark:hover:bg-blue-600 transition text-slate-700 dark:text-slate-200 font-medium inline-flex items-center gap-1 cursor-pointer"
                      >
                        {isSyncingCurrent ? <Loader2 className="w-3 h-3 animate-spin" /> : <Play className="w-3 h-3" />}
                        <span>{ui('导入一次', 'Import once')}</span>
                      </button>
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </div>

      {/* Registered / Bound Sources & Health Center (T23) */}
      {boundSources.length > 0 && (
        <>
          <div className="mt-6 flex items-center justify-between">
            <h2 className="archive-heading">
              {ui('数据源健康与授权', 'Source health and consent')}
            </h2>
          </div>
          <div className="mt-2 archive-card overflow-x-auto">
            <table className="source-table w-full text-left border-collapse">
              <thead>
                <tr className="border-b border-slate-200 dark:border-slate-700 bg-slate-100 dark:bg-slate-800/80 text-slate-500 font-medium h-9">
                  <th className="px-4">{t('sources.browser')}</th>
                  <th className="px-4">{t('sources.profile')}</th>
                  <th className="px-4">{ui('健康状态', 'Health')}</th>
                  <th className="px-4">{ui('覆盖与计数', 'Coverage & Counts')}</th>
                  <th className="px-4">{ui('单源操作', 'Actions')}</th>
                  <th className="px-4 text-right">{ui('采集授权', 'Collection consent')}</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-700/50">
                {boundSources.map((source) => {
                  const isOneTimeOnly =
                    source.source_type === 'takeout' ||
                    (source.source_type === 'manual' && source.browser === 'custom');
                  const isUpdating = updatingConsentKey === `source-${source.id}`;
                  const health = healthItems.find((h) => h.source_id === source.id);
                  const badge = healthStatusBadge(health?.health_status ?? (source.needs_reconsent ? 'needs_reconsent' : source.enabled ? 'unchecked' : 'paused'));
                  const canRunSingleSource =
                    source.enabled &&
                    !source.needs_reconsent &&
                    (source.collection_mode === 'in_app' || source.collection_mode === 'headless');
                  return (
                    <tr key={source.id} className="hover:bg-slate-50 dark:hover:bg-slate-800 transition-colors">
                      <td className="px-4 py-2 font-medium text-slate-800 dark:text-slate-200 capitalize">
                        <div>{source.browser}</div>
                        <div className="text-[10px] font-mono text-slate-400">
                          {source.source_type} · rev v{source.consent_rev}
                        </div>
                      </td>
                      <td className="px-4 py-2 text-slate-600 dark:text-slate-300">
                        <div>{source.profile}</div>
                        {health && (
                          <div className="text-[10px] font-mono text-slate-400">
                            epoch {health.epoch} · {health.source_uuid.slice(0, 8)}
                          </div>
                        )}
                      </td>
                      <td className="px-4 py-2">
                        <span className={`inline-flex items-center px-2 py-0.5 rounded text-[11px] font-medium ${badge.cls}`}>
                          {badge.label}
                        </span>
                        {health?.last_error && (
                          <div className="text-[10px] text-rose-600 dark:text-rose-400 max-w-[190px] truncate mt-0.5" title={health.last_error}>
                            {health.last_error}
                          </div>
                        )}
                      </td>
                      <td className="px-4 py-2 font-mono text-[11px] text-slate-500 dark:text-slate-400">
                        {health ? (
                          <div className="flex flex-col gap-0.5">
                            <span>
                              {ui(`累计 ${health.total_visits} · 排除 ${health.total_exclusions}`, `${health.total_visits} visits · ${health.total_exclusions} excl`)}
                              {health.quarantined_count > 0 ? ui(` · 隔离 ${health.quarantined_count}`, ` · ${health.quarantined_count} quar`) : ''}
                            </span>
                            {health.earliest_visit_time && health.latest_visit_time && (
                              <span className="text-[10px] text-slate-400">
                                {new Date(health.earliest_visit_time).toLocaleDateString()} – {new Date(health.latest_visit_time).toLocaleDateString()}
                              </span>
                            )}
                          </div>
                        ) : (
                          <span>-</span>
                        )}
                      </td>
                      <td className="px-4 py-2">
                        {!isOneTimeOnly && (
                          <div className="flex items-center gap-1.5">
                            <button
                              type="button"
                              disabled={!canRunSingleSource || retryingSourceId === source.id}
                              onClick={() => void handleRetryBoundSource(source.id)}
                              className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:bg-blue-50 dark:hover:bg-blue-950/40 text-[11px] text-slate-700 dark:text-slate-200 disabled:opacity-40 cursor-pointer"
                            >
                              {retryingSourceId === source.id ? ui('重试中...', 'Retrying...') : ui('重试', 'Retry')}
                            </button>
                            <button
                              type="button"
                              disabled={!canRunSingleSource || reconcilingSourceId === source.id}
                              onClick={() => void handleReconcileBoundSource(source.id)}
                              className="px-2 py-1 rounded border border-slate-200 dark:border-slate-700 hover:bg-emerald-50 dark:hover:bg-emerald-950/40 text-[11px] text-slate-700 dark:text-slate-200 disabled:opacity-40 cursor-pointer"
                              title={ui('按 ID 区段补采低 ID 历史回填', 'Reconcile ID segment for low-ID backfills')}
                            >
                              {reconcilingSourceId === source.id ? ui('对账中...', 'Scanning...') : ui('分段补采', 'Reconcile')}
                            </button>
                          </div>
                        )}
                      </td>
                      <td className="px-4 py-2 text-right">
                        <span className="mb-1 block text-xs text-slate-500 dark:text-slate-400 min-[1200px]:hidden">{ui('采集授权', 'Collection consent')}</span>
                        {isOneTimeOnly ? (
                          <span className="inline-flex items-center px-2 py-0.5 rounded bg-slate-100 dark:bg-slate-700 text-slate-600 dark:text-slate-300 text-[11px]">
                            {ui('仅一次性导入', 'One-time only')}
                          </span>
                        ) : (
                          <select
                            aria-label={ui(
                              `已登记来源 ${source.browser} ${source.profile} 授权模式`,
                              `Registered source ${source.browser} ${source.profile} consent`,
                            )}
                            value={source.collection_mode}
                            disabled={isUpdating}
                            onChange={(e) => void handleBoundConsentChange(source, e.target.value)}
                            className={`px-2 py-1 rounded border text-[11px] bg-white dark:bg-slate-900 cursor-pointer disabled:opacity-50 ${
                              source.needs_reconsent
                                ? 'border-amber-400 text-amber-800 dark:border-amber-700 dark:text-amber-300'
                                : 'border-slate-300 dark:border-slate-700 text-slate-700 dark:text-slate-200'
                            }`}
                          >
                            <option value="one_time">{ui('一次性导入', 'One-time import')}</option>
                            <option value="in_app">{ui('应用内持续采集', 'In-app collection')}</option>
                            <option value="headless">{ui('应用内 + 无头计划采集', 'In-app + Headless')}</option>
                            <option value="paused">
                              {source.needs_reconsent
                                ? ui('待复核（已暂停）', 'Review required (Paused)')
                                : ui('已暂停', 'Paused')}
                            </option>
                          </select>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </>
      )}
    </div>
  );
};
