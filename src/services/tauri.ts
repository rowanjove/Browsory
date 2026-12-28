import { invoke as rawInvoke } from '@tauri-apps/api/core';
import { sensitiveRequest } from './vaultSession';
import { validateExternalHttpUrl } from './externalUrl';
import {
  AnalyticsSummary,
  AppInfo,
  AutoSyncRunItem,
  AutoSyncStatus,
  BackupInfo,
  BackgroundJob,
  BatchImportResult,
  DiagnosticsInfo,
  DiagnosticsBundlePreview,
  DiscoveredProfile,
  PageArchiveDetail,
  PageArchiveSummary,
  SaveArchivePayload,
  DomainDetail,
  DomainDynamics,
  EmbeddingIndexingStatus,
  ExportOptions,
  ForgetPreview,
  ForgetCommitResult,
  AiCompletionRequest,
  HistoryFilter,
  HistoryFilterSource,
  HistoryPageResult,
  HybridSearchResult,
  ImportJobItem,
  IntegrityReport,
  LinkHealthStatus,
  OnThisDayResult,
  PrivacyRule,
  ResearchSession,
  ResumeSuggestion,
  SearchV2Request,
  SearchV2Response,
  SecurityState,
  SimilarPageItem,
  SmartCollection,
  Source,
  SourceCollectionMode,
  SourceHealthItem,
  SourceReconcileResult,
  StorageBreakdown,
  StorageCleanResult,
  SyncResult,
  BackupHealthStatus,
  BackupVerificationReport,
  DocumentVersionDetail,
  DocumentVersionDiff,
  DocumentVersionSummary,
  ExtensionPairingIssued,
  PairedExtensionClient,
  ResearchWorkspace,
  SaveDocumentVersionPayload,
  WorkspaceBundleReport,
  WorkspaceItemDetail,
  WorkspaceItemInput,
  TagItem,
  TakeoutImportSummary,
  TestAiPayload,
  TestAiResult,
  TestEmbeddingPayload,
  TopicItem,
  PassiveResumeResult,
  VaultStatusInfo,
  VisitDetail,
  WebDavConfig,
  SyncStatusReport,
  UpdateCheckResult,
  WebsiteRankingItem,
  InterestEvolution,
  TopicSuggestionItem,
  OutboundAiPreview,
  GroundedQaAnswer,
  SemanticIndexStatus,
  SemanticBatchIndexReport,
  SemanticSearchResponse,
  McpGrantSummary,
  McpGrantIssued,
  McpToolCallResult,
  WebDavCapabilities,
  RemoteBackupPoint,
  IsolatedRestoreReport,
  SyncDevice,
  SyncConflictRecord,
  SourceSyncAuthorization,
} from '../types';
import {
  mockProfiles,
  mockHistoryPage,
  mockAnalytics,
  mockAppInfo,
  mockSecurityState,
} from './mockData';

const isTauri = typeof window !== 'undefined' && Boolean((window as any).__TAURI_INTERNALS__);
const sessionControlCommands = new Set([
  'get_app_info', 'check_for_updates', 'quit_application',
  'get_vault_status', 'create_vault', 'unlock_vault', 'resume_passive_vault', 'unlock_vault_with_recovery_key',
  'lock_vault', 'change_vault_password', 'regenerate_vault_recovery_key',
  'regenerate_passive_vault_recovery_key', 'confirm_vault_recovery_key',
  'migrate_legacy_database', 'get_security_state', 'verify_pin', 'verify_recovery_key', 'reset_pin_with_recovery_key',
  'restore_database_backup', 'restore_database_backup_file',
  'retire_legacy_plaintext_backup',
]);

function handleMock(cmd: string, _args?: any): any {
  switch (cmd) {
    case 'scan_browsers': return mockProfiles;
    case 'list_bound_sources': return [];
    case 'check_browser_running': return false;
    case 'sync_all': return [];
    case 'get_history_page': return mockHistoryPage;
    case 'get_analytics': return mockAnalytics;
    case 'get_app_info': return mockAppInfo;
    case 'get_security_state': return mockSecurityState;
    case 'get_vault_status': return { status: 'unlocked', has_envelope: true, has_dpapi_wrap: true, has_plaintext_db: false, is_portable: false, recovery_key_pending: false };
    case 'resume_passive_vault': return { unlocked: true, pin_required: false, is_locked_out: false, lockout_remaining_secs: 0, error_message: null };
    case 'get_website_ranking':
      return mockAnalytics.domain_ranking.slice(0, _args?.limit ?? 20).map(({ domain, count }, index) => ({
        domain, visits: count, unique_urls: Math.round(count * 0.32),
        active_days: 25 - index * 2, revisit_rate: 68,
        first_visit_time: Date.now() - 28 * 86400000,
        last_visit_time: Date.now() - (index + 1) * 3600000,
      }));
    case 'get_domain_dynamics': return { new_domains: [], dormant_domains: [] };
    case 'get_interest_evolution': return { rising_topics: [], declining_topics: [], new_topics: [], stable_topics: [] };
    case 'list_smart_collections':
    case 'get_smart_collections': return [];
    case 'get_recent_import_jobs': return [];
    case 'list_privacy_rules': return [];
    case 'list_backups': return [];
    case 'list_tags': return [];
    case 'get_research_sessions': return [];
    case 'get_on_this_day': return { items: [], total_count: 0 };
    case 'get_embedding_status':
    case 'get_embedding_indexing_status': return { total_urls: 100, indexed_urls: 100, pending_urls: 0, model: 'text-embedding-3-small' };
    case 'test_ai_connection': return { success: true, latency_ms: 120, message: 'AI 服务端点连接测试通过（Mock）' };
    case 'get_auto_sync_status':
    case 'repair_auto_sync_task':
      return {
        enabled: false,
        interval_days: 30,
        last_run_at: null,
        last_success_at: null,
        next_run_at: null,
        bound_sources_count: 2,
        scheduler_status: 'disabled',
        task_name: 'Browsory_AutoHistorySync',
        scheduler_error: null,
        headless_capable: true,
        is_running: false,
        is_portable: false,
        last_run: null,
        headless_notice: null,
      };
    case 'update_auto_sync_config':
      return {
        enabled: Boolean(_args?.enabled),
        interval_days: Number(_args?.intervalDays ?? 30),
        last_run_at: null,
        last_success_at: null,
        next_run_at: _args?.enabled ? Date.now() + Number(_args?.intervalDays ?? 30) * 86_400_000 : null,
        bound_sources_count: 2,
        scheduler_status: _args?.enabled ? 'registered' : 'disabled',
        task_name: 'Browsory_AutoHistorySync',
        scheduler_error: null,
        headless_capable: true,
        is_running: false,
        is_portable: false,
        last_run: null,
        headless_notice: null,
      };
    case 'run_auto_sync_now':
      return {
        id: 1,
        run_uuid: 'mock-run',
        trigger_type: 'manual',
        started_at: Date.now(),
        finished_at: Date.now(),
        status: 'success',
        sources_total: 2,
        sources_succeeded: 2,
        sources_skipped: 0,
        sources_failed: 0,
        total_read: 0,
        total_inserted: 0,
        total_duplicate: 0,
        duration_ms: 0,
        error_summary: null,
        details: [],
      };
    case 'list_auto_sync_runs': return [];
    default: return null;
  }
}

const invoke = async <T>(cmd: string, args?: Record<string, unknown>): Promise<T> => {
  if (!isTauri) {
    return handleMock(cmd, args) as unknown as T;
  }
  try {
    return await (sessionControlCommands.has(cmd)
      ? rawInvoke<T>(cmd, args)
      : sensitiveRequest(() => rawInvoke<T>(cmd, args)));
  } catch (err: any) {
    const errStr = typeof err === 'string' ? err : err?.message || '';
    if (
      errStr.includes('数据库保险库未解锁') ||
      errStr.includes('VaultLocked') ||
      errStr.toLowerCase().includes('vault locked')
    ) {
      if (typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent('browsory://vault-locked'));
      }
    }
    throw err;
  }
};

export const tauriApi = {
  getPlaintextResidue: (): Promise<{ legacy_backup_bytes: number | null; blocked: boolean }> =>
    invoke('get_plaintext_residue'),
  retireLegacyPlaintextBackup: (password: string, confirmation: string): Promise<string> =>
    invoke('retire_legacy_plaintext_backup', { password, confirmation }),
  restoreDatabaseBackupFile: (filePath: string, password?: string, recoveryKey?: string): Promise<string> =>
    invoke<string>('restore_database_backup_file', { filePath, password, recoveryKey }),
  scanBrowsers: async (): Promise<DiscoveredProfile[]> => {
    if (!isTauri) return mockProfiles;
    return invoke<DiscoveredProfile[]>('scan_browsers');
  },

  listBoundSources: async (): Promise<Source[]> => {
    if (!isTauri) return [];
    return invoke<Source[]>('list_bound_sources');
  },

  bindDiscoveredSource: (
    profile: DiscoveredProfile,
    mode: SourceCollectionMode,
  ): Promise<Source> =>
    invoke<Source>('bind_discovered_source', {
      browser: profile.browser,
      profileId: profile.profile_id,
      historyPath: profile.history_path,
      mode,
    }),

  setSourceConsent: (sourceId: number, mode: SourceCollectionMode): Promise<Source> =>
    invoke<Source>('set_source_consent', { sourceId, mode }),

  importDiscoveredHistory: (profile: DiscoveredProfile): Promise<SyncResult> =>
    invoke('import_discovered_history', {
      browser: profile.browser,
      profileId: profile.profile_id,
      historyPath: profile.history_path,
    }),

  checkBrowserRunning: async (browser: string): Promise<boolean> => {
    if (!isTauri) return false;
    return invoke<boolean>('check_browser_running', { browser });
  },

  syncSource: async (sourceId: number): Promise<SyncResult> => {
    return invoke<SyncResult>('sync_source', { sourceId });
  },

  syncAll: async (): Promise<SyncResult[]> => {
    if (!isTauri) return [];
    return invoke<SyncResult[]>('sync_all');
  },

  getSourceHealthReport: async (): Promise<SourceHealthItem[]> => {
    if (!isTauri) return [];
    return invoke<SourceHealthItem[]>('get_source_health_report');
  },

  reconcileSource: async (sourceId: number, segmentSize?: number): Promise<SourceReconcileResult> => {
    return invoke<SourceReconcileResult>('reconcile_source', { sourceId, segmentSize });
  },

  verifyBackupCopy: async (params: {
    backupId?: number;
    filePath?: string;
    password?: string;
    recoveryKey?: string;
  }): Promise<BackupVerificationReport> => {
    return invoke<BackupVerificationReport>('verify_backup_copy', {
      backupId: params.backupId ?? null,
      filePath: params.filePath ?? null,
      password: params.password ?? null,
      recoveryKey: params.recoveryKey ?? null,
    });
  },

  getBackupHealthStatus: async (): Promise<BackupHealthStatus> => {
    if (!isTauri) {
      return {
        total_backups: 0,
        latest_backup_at: null,
        age_hours: null,
        is_overdue_24h: true,
        available_bytes: 0,
        estimated_required_bytes: 0,
        disk_low_warning: false,
        orphan_backup_count: 0,
        missing_or_corrupt_count: 0,
        warnings: [],
      };
    }
    return invoke<BackupHealthStatus>('get_backup_health_status');
  },

  getHistoryPage: async (filter: HistoryFilter): Promise<HistoryPageResult> => {
    if (!isTauri) return mockHistoryPage;
    return invoke<HistoryPageResult>('get_history_page', { filter });
  },

  searchV2: async (request: SearchV2Request): Promise<SearchV2Response> => {
    if (!isTauri) {
      return {
        items: [],
        next_cursor: null,
        has_more: false,
        coverage: {
          candidate_urls_evaluated: 0,
          deep_search_used: false,
          typo_expansion_used: false,
          archive_fts_used: false,
          elapsed_ms: 0,
        },
        degradation: null,
        index_generation: '1',
        policy_revision: 0,
      };
    }
    return invoke<SearchV2Response>('search_v2', { request });
  },

  listHistoryFilterSources: async (): Promise<HistoryFilterSource[]> => {
    if (!isTauri) return [];
    return invoke('list_history_filter_sources');
  },

  getVisitDetail: async (visitId: number): Promise<VisitDetail | null> => {
    if (!isTauri) return null;
    return invoke<VisitDetail | null>('get_visit_detail', { visitId });
  },

  deleteVisits: async (visitIds: number[]): Promise<number> => {
    if (!isTauri) return 0;
    return invoke<number>('delete_visits', { visitIds });
  },

  previewForget: async (
    urlId: number,
    includeVariants = false,
    deleteRetainedReferences = true
  ): Promise<ForgetPreview> => {
    if (!isTauri) {
      return {
        preview_token: 'mock-preview-token',
        url_id: urlId,
        url: 'https://example.com',
        include_variants: includeVariants,
        url_count: 1,
        visit_count: 1,
        tag_link_count: 0,
        favorite_count: 0,
        archive_count: 0,
        embedding_count: 0,
        topic_link_count: 0,
        link_health_count: 0,
        document_version_count: 0,
        asset_blob_count: 0,
        topic_suggestion_count: 0,
        embedding_v2_count: 0,
        workspace_item_count: 0,
        qa_reference_count: 0,
        delete_retained_references: deleteRetainedReferences,
        expires_at: Date.now() + 300_000,
      };
    }
    return invoke<ForgetPreview>('preview_forget', {
      urlId,
      includeVariants,
      deleteRetainedReferences,
    });
  },

  commitForget: async (
    previewToken: string,
    expectedUrlId: number,
    expectedIncludeVariants: boolean,
    expectedDeleteRetainedReferences = true
  ): Promise<ForgetCommitResult> => {
    if (!isTauri) {
      return {
        urls_deleted: 1,
        visits_deleted: 1,
        exclusions_recorded: 1,
        archives_deleted: 0,
        embeddings_deleted: 0,
        document_versions_deleted: 0,
        workspace_items_affected: 0,
        qa_sessions_deleted: 0,
      };
    }
    return invoke<ForgetCommitResult>('commit_forget', {
      previewToken,
      expectedUrlId,
      expectedIncludeVariants,
      expectedDeleteRetainedReferences,
    });
  },

  getAppInfo: async (): Promise<AppInfo> => {
    if (!isTauri) return mockAppInfo;
    return invoke<AppInfo>('get_app_info');
  },

  checkForUpdates: async (): Promise<UpdateCheckResult> => {
    return invoke<UpdateCheckResult>('check_for_updates');
  },

  quitApplication: async (): Promise<void> => {
    return invoke<void>('quit_application');
  },

  getSetting: async (key: string): Promise<string | null> => {
    if (!isTauri) return null;
    return invoke<string | null>('get_setting', { key });
  },

  setSetting: async (key: string, value: string): Promise<void> => {
    if (!isTauri) return;
    return invoke<void>('set_setting', { key, value });
  },

  getAnalytics: async (
    daysOrOptions?: number | { days?: number; startTime?: number; endTime?: number; summaryOnly?: boolean },
    startTime?: number,
    endTime?: number,
    summaryOnly?: boolean
  ): Promise<AnalyticsSummary> => {
    let payload: { days?: number; startTime?: number; endTime?: number; summaryOnly?: boolean } = {};
    if (typeof daysOrOptions === 'object' && daysOrOptions !== null) {
      payload = daysOrOptions;
    } else if (typeof daysOrOptions === 'number' && daysOrOptions > 3650) {
      // If a large number (timestamp in ms) was passed as first argument, map to startTime
      payload = { startTime: daysOrOptions, endTime: startTime, summaryOnly };
    } else {
      payload = { days: daysOrOptions, startTime, endTime, summaryOnly };
    }
    if (!isTauri) {
      if (!payload.summaryOnly) return mockAnalytics;
      const visits = mockHistoryPage.items.filter(row =>
        row.visit_time >= (payload.startTime ?? 0) && row.visit_time <= (payload.endTime ?? Infinity));
      return {
        ...mockAnalytics, total_visits: visits.length,
        unique_domains: new Set(visits.map(row => row.domain)).size,
        unique_urls: new Set(visits.map(row => row.url_id)).size,
      };
    }
    return invoke<AnalyticsSummary>('get_analytics', payload);
  },

  exportHistory: async (options: ExportOptions): Promise<number> => {
    if (!isTauri) return 0;
    return invoke<number>('export_history', { options });
  },

  toggleSourceEnabled: async (sourceId: number, enabled: boolean): Promise<void> => {
    if (!isTauri) return;
    return invoke<void>('toggle_source_enabled', { sourceId, enabled });
  },

  openPathInFolder: async (path: string): Promise<void> => {
    if (!isTauri) {
      console.log('Open path in folder (mock):', path);
      return;
    }
    return invoke<void>('open_path_in_folder', { path });
  },

  importHistoryFile: async (filePath: string, browserName?: string, profileName?: string): Promise<SyncResult> => {
    return invoke<SyncResult>('import_history_file', { filePath, browserName, profileName });
  },

  importHistoryBatch: async (filePaths: string[]): Promise<BatchImportResult> => {
    return invoke<BatchImportResult>('import_history_batch', { filePaths });
  },

  testAiConnection: async (payload: TestAiPayload): Promise<TestAiResult> => {
    if (!isTauri) return { success: true, latency_ms: 120, message: 'AI 服务端点连接测试通过（Mock）' };
    return invoke<TestAiResult>('test_ai_connection', { payload });
  },

  testEmbeddingConnection: async (payload: TestEmbeddingPayload): Promise<TestAiResult> => {
    if (!isTauri) return { success: true, latency_ms: 95, message: '向量端点测试通过 (Mock 维度: 1536)' };
    return invoke<TestAiResult>('test_embedding_connection', { payload });
  },

  callAiCompletion: async (request: AiCompletionRequest): Promise<string> => {
    if (!isTauri) return '根据您的历史浏览足迹，您近期深入查阅了 Rust、Tauri 2 以及 SQLite 相关的架构设计与文档。';
    return invoke<string>('call_ai_completion', { payload: request });
  },

  openExternalUrl: async (url: string): Promise<void> => {
    const safeUrl = validateExternalHttpUrl(url);
    if (!isTauri) {
      window.open(safeUrl, '_blank', 'noopener,noreferrer');
      return;
    }
    await invoke<void>('open_external_http_url', { url: safeUrl });
  },

  // Database Security Vault
  regenerateVaultRecoveryKey: (password: string): Promise<string> => invoke<string>('regenerate_vault_recovery_key', { password }),
  regeneratePassiveVaultRecoveryKey: (): Promise<string> => invoke<string>('regenerate_passive_vault_recovery_key'),
  confirmVaultRecoveryKey: (recoveryKey: string): Promise<void> => invoke<void>('confirm_vault_recovery_key', { recoveryKey }),
  getVaultStatus: async (): Promise<VaultStatusInfo> => {
    return invoke<VaultStatusInfo>('get_vault_status');
  },

  createVault: async (password: string): Promise<string> => {
    return invoke<string>('create_vault', { password });
  },

  unlockVault: async (password: string): Promise<boolean> => {
    return invoke<boolean>('unlock_vault', { password });
  },

  resumePassiveVault: async (pin?: string): Promise<PassiveResumeResult> => {
    return invoke<PassiveResumeResult>('resume_passive_vault', pin ? { pin } : {});
  },

  unlockVaultWithRecoveryKey: async (recoveryKey: string): Promise<boolean> => {
    return invoke<boolean>('unlock_vault_with_recovery_key', { recoveryKey });
  },

  lockVault: async (): Promise<void> => {
    return invoke<void>('lock_vault');
  },

  changeVaultPassword: async (oldPassword: string, newPassword: string): Promise<void> => {
    return invoke<void>('change_vault_password', { oldPassword, newPassword });
  },

  migrateLegacyDatabase: async (password: string): Promise<string> => {
    return invoke<string>('migrate_legacy_database', { password });
  },

  // Security & App Lock
  getSecurityState: async (): Promise<SecurityState> => {
    if (!isTauri) return mockSecurityState;
    return invoke<SecurityState>('get_security_state');
  },

  verifyPin: async (pin: string): Promise<boolean> => {
    return invoke<boolean>('verify_pin', { pin });
  },

  setOrChangePin: async (oldPin: string | null, newPin: string): Promise<string | null> => {
    return invoke<string | null>('set_or_change_pin', { oldPin, newPin });
  },

  verifyRecoveryKey: async (recoveryKey: string): Promise<boolean> => {
    return invoke<boolean>('verify_recovery_key', { recoveryKey });
  },

  resetPinWithRecoveryKey: async (recoveryKey: string, newPin: string): Promise<void> => {
    return invoke<void>('reset_pin_with_recovery_key', { recoveryKey, newPin });
  },

  disablePin: async (currentPin: string): Promise<void> => {
    return invoke<void>('disable_pin', { currentPin });
  },

  updateSecurityOptions: async (autoLockMinutes: number, lockOnMinimize: boolean, lockOnSleep: boolean): Promise<void> => {
    return invoke<void>('update_security_options', { autoLockMinutes, lockOnMinimize, lockOnSleep });
  },

  // Privacy Rules
  listPrivacyRules: async (): Promise<PrivacyRule[]> => {
    return invoke<PrivacyRule[]>('list_privacy_rules');
  },

  addPrivacyRule: async (pattern: string, ruleType: 'private' | 'hidden'): Promise<PrivacyRule> => {
    return invoke<PrivacyRule>('add_privacy_rule', { pattern, ruleType });
  },

  togglePrivacyRule: async (id: number, enabled: boolean): Promise<void> => {
    return invoke<void>('toggle_privacy_rule', { id, enabled });
  },

  deletePrivacyRule: async (id: number): Promise<void> => {
    return invoke<void>('delete_privacy_rule', { id });
  },

  // Backups & Maintenance
  createDatabaseBackup: async (notes?: string): Promise<BackupInfo> => {
    return invoke<BackupInfo>('create_database_backup', { notes });
  },

  listBackups: async (): Promise<BackupInfo[]> => {
    return invoke<BackupInfo[]>('list_backups');
  },

  deleteBackup: async (id: number): Promise<void> => {
    return invoke<void>('delete_backup', { id });
  },

  restoreDatabaseBackup: async (backupId: number, password?: string, recoveryKey?: string): Promise<string> => {
    return invoke<string>('restore_database_backup', { backupId, password, recoveryKey });
  },

  exportDatabaseBackup: async (backupId: number, targetFilePath: string): Promise<void> => {
    return invoke<void>('export_database_backup', { backupId, targetFilePath });
  },

  checkDatabaseIntegrity: async (): Promise<IntegrityReport> => {
    return invoke<IntegrityReport>('check_database_integrity');
  },

  vacuumDatabase: async (): Promise<void> => {
    return invoke<void>('vacuum_database');
  },

  // Sync Center
  getRecentImportJobs: async (limit?: number): Promise<ImportJobItem[]> => {
    return invoke<ImportJobItem[]>('get_recent_import_jobs', { limit });
  },

  // Favorites & Tags
  toggleFavorite: async (urlId: number): Promise<boolean> => {
    return invoke<boolean>('toggle_favorite', { urlId });
  },

  listTags: async (): Promise<TagItem[]> => {
    return invoke<TagItem[]>('list_tags');
  },

  addTagToUrl: async (urlId: number, tagName: string): Promise<void> => {
    return invoke<void>('add_tag_to_url', { urlId, tagName });
  },

  removeTagFromUrl: async (urlId: number, tagName: string): Promise<void> => {
    return invoke<void>('remove_tag_from_url', { urlId, tagName });
  },

  // Research Sessions
  getResearchSessions: async (days?: number, limit?: number): Promise<ResearchSession[]> => {
    return invoke<ResearchSession[]>('get_research_sessions', { days, limit });
  },

  // AI Web Memory & Resume
  getResumeSuggestion: async (): Promise<ResumeSuggestion> => {
    return invoke<ResumeSuggestion>('get_resume_suggestion');
  },

  // Milestone C: Website Ranking, Domain Detail, Dynamics, On This Day & Smart Collections
  getWebsiteRanking: async (startTime?: number, endTime?: number, limit?: number): Promise<WebsiteRankingItem[]> => {
    return invoke<WebsiteRankingItem[]>('get_website_ranking', { startTime, endTime, limit });
  },

  getDomainDetail: async (domain: string, startTime?: number, endTime?: number): Promise<DomainDetail> => {
    return invoke<DomainDetail>('get_domain_detail', { domain, startTime, endTime });
  },

  getDomainDynamics: async (startTime?: number, endTime?: number): Promise<DomainDynamics> => {
    return invoke<DomainDynamics>('get_domain_dynamics', { startTime, endTime });
  },

  getOnThisDay: async (targetDate?: string, year?: number, page?: number, pageSize?: number): Promise<OnThisDayResult> => {
    return invoke<OnThisDayResult>('get_on_this_day', { targetDate, year, page, pageSize });
  },

  listSmartCollections: async (): Promise<SmartCollection[]> => {
    return invoke<SmartCollection[]>('list_smart_collections');
  },

  createSmartCollection: async (name: string, query: string, filterJson?: string): Promise<SmartCollection> => {
    return invoke<SmartCollection>('create_smart_collection', { name, query, filterJson });
  },

  deleteSmartCollection: async (id: number): Promise<void> => {
    return invoke<void>('delete_smart_collection', { id });
  },

  // Milestone D: Semantic Memory & Hybrid Search
  getEmbeddingStatus: async (model?: string): Promise<EmbeddingIndexingStatus> => {
    return invoke<EmbeddingIndexingStatus>('get_embedding_status', { model });
  },

  generateEmbeddingsBatch: async (model?: string, batchSize?: number): Promise<number> => {
    return invoke<number>('generate_embeddings_batch', { model, batchSize });
  },

  hybridSearch: async (query: string, limit?: number): Promise<HybridSearchResult[]> => {
    return invoke<HybridSearchResult[]>('hybrid_search', { query, limit });
  },

  getSimilarPages: async (urlId: number, model?: string, limit?: number): Promise<SimilarPageItem[]> => {
    return invoke<SimilarPageItem[]>('get_similar_pages', { urlId, model, limit });
  },

  // Milestone E: Interest Intelligence & Evolution
  getInterestEvolution: async (days?: number): Promise<InterestEvolution> => {
    return invoke<InterestEvolution>('get_interest_evolution', { days });
  },

  getAllTopics: async (): Promise<TopicItem[]> => {
    return invoke<TopicItem[]>('get_all_topics');
  },

  generateAiPeriodComparison: async (days?: number): Promise<string> => {
    return invoke<string>('generate_ai_period_comparison', { days });
  },

  // Milestone F: Universal Archive & Preservation
  importTakeoutFile: async (filePath: string): Promise<TakeoutImportSummary> => {
    return invoke<TakeoutImportSummary>('import_takeout_file', { filePath });
  },

  checkLinkHealth: async (urlId: number): Promise<LinkHealthStatus> => {
    return invoke<LinkHealthStatus>('check_link_health', { urlId });
  },

  getLinkHealth: async (urlId: number): Promise<LinkHealthStatus | null> => {
    return invoke<LinkHealthStatus | null>('get_link_health', { urlId });
  },

  // Milestone D: Diagnostics & Health Center
  getDiagnosticsInfo: async (): Promise<DiagnosticsInfo> => {
    return invoke<DiagnosticsInfo>('get_diagnostics_info');
  },

  previewDiagnosticsBundle: async (includeLogs = false): Promise<DiagnosticsBundlePreview> => {
    return invoke<DiagnosticsBundlePreview>('preview_diagnostics_bundle', { includeLogs });
  },

  exportDiagnosticsBundle: async (targetPath?: string, includeLogs = false): Promise<string> => {
    return invoke<string>('export_diagnostics_bundle', { targetPath, includeLogs });
  },

  // Milestone E: Storage Manager
  getStorageBreakdown: async (): Promise<StorageBreakdown> => {
    return invoke<StorageBreakdown>('get_storage_breakdown');
  },

  cleanStorageCache: async (): Promise<StorageCleanResult> => {
    return invoke<StorageCleanResult>('clean_storage_cache');
  },

  // Milestone G: Offline Page Archives & Background Jobs
  saveOfflineArchive: async (payload: SaveArchivePayload): Promise<PageArchiveSummary> => {
    return invoke<PageArchiveSummary>('save_offline_archive', { payload });
  },

  getOfflineArchive: async (urlId: number): Promise<PageArchiveDetail | null> => {
    return invoke<PageArchiveDetail | null>('get_offline_archive', { urlId });
  },

  listOfflineArchives: async (limit?: number, offset?: number): Promise<PageArchiveSummary[]> => {
    return invoke<PageArchiveSummary[]>('list_offline_archives', { limit, offset });
  },

  deleteOfflineArchive: async (pageUuid: string): Promise<void> => {
    return invoke<void>('delete_offline_archive', { pageUuid });
  },

  listBackgroundJobs: async (limit?: number): Promise<BackgroundJob[]> => {
    return invoke<BackgroundJob[]>('list_background_jobs', { limit });
  },

  cancelBackgroundJob: async (jobId: string): Promise<void> => {
    return invoke<void>('cancel_background_job', { jobId });
  },

  // Milestone H: E2EE Multi-Device Sync
  testWebDavSync: async (config: WebDavConfig): Promise<void> => {
    return invoke<void>('test_webdav_sync', { config });
  },

  executeWebDavSync: async (config: WebDavConfig): Promise<SyncStatusReport> => {
    return invoke<SyncStatusReport>('execute_webdav_sync', { config });
  },

  // Auto History Sync (Scheduled Incremental)
  getAutoSyncStatus: async (): Promise<AutoSyncStatus> => {
    return invoke<AutoSyncStatus>('get_auto_sync_status');
  },

  updateAutoSyncConfig: async (enabled: boolean, intervalDays: number): Promise<AutoSyncStatus> => {
    return invoke<AutoSyncStatus>('update_auto_sync_config', { enabled, intervalDays });
  },

  runAutoSyncNow: async (): Promise<AutoSyncRunItem> => {
    return invoke<AutoSyncRunItem>('run_auto_sync_now');
  },

  repairAutoSyncTask: async (): Promise<AutoSyncStatus> => {
    return invoke<AutoSyncStatus>('repair_auto_sync_task');
  },

  listAutoSyncRuns: async (limit?: number): Promise<AutoSyncRunItem[]> => {
    return invoke<AutoSyncRunItem[]>('list_auto_sync_runs', { limit });
  },

  // G4: Versioned Offline Documents, Research Workspaces & Extension Pairing
  previewSnapshotPage: (urlId: number, url: string) =>
    invoke<ArrayBuffer>('preview_snapshot_page', { urlId, url }),

  listSnapshotCatalog: async (query: string, offset: number): Promise<DocumentVersionSummary[]> => {
    if (!isTauri) return [];
    return invoke<DocumentVersionSummary[]>('list_snapshot_catalog', { query, offset });
  },

  readSnapshotImage: (versionId: number) =>
    invoke<ArrayBuffer>('read_snapshot_image', { versionId }),

  saveDocumentVersion: async (payload: SaveDocumentVersionPayload): Promise<DocumentVersionSummary> => {
    return invoke<DocumentVersionSummary>('save_document_version', { payload });
  },

  listDocumentVersions: async (urlId?: number, docUuid?: string): Promise<DocumentVersionSummary[]> => {
    if (!isTauri) return [];
    return invoke<DocumentVersionSummary[]>('list_document_versions', { urlId: urlId ?? null, docUuid: docUuid ?? null });
  },

  getDocumentVersion: async (versionId: number): Promise<DocumentVersionDetail | null> => {
    if (!isTauri) return null;
    return invoke<DocumentVersionDetail | null>('get_document_version', { versionId });
  },

  diffDocumentVersions: async (fromVersionId: number, toVersionId: number): Promise<DocumentVersionDiff> => {
    return invoke<DocumentVersionDiff>('diff_document_versions', { fromVersionId, toVersionId });
  },

  deleteDocumentVersion: async (versionId: number): Promise<boolean> => {
    return invoke<boolean>('delete_document_version', { versionId });
  },

  listWorkspaces: async (): Promise<ResearchWorkspace[]> => {
    if (!isTauri) return [];
    return invoke<ResearchWorkspace[]>('list_workspaces');
  },

  createWorkspace: async (name: string, description?: string): Promise<ResearchWorkspace> => {
    return invoke<ResearchWorkspace>('create_workspace', { name, description: description ?? null });
  },

  deleteWorkspace: async (workspaceId: number): Promise<boolean> => {
    return invoke<boolean>('delete_workspace', { workspaceId });
  },

  addWorkspaceItem: async (input: WorkspaceItemInput): Promise<WorkspaceItemDetail> => {
    return invoke<WorkspaceItemDetail>('add_workspace_item', { input });
  },

  listWorkspaceItems: async (workspaceId: number): Promise<WorkspaceItemDetail[]> => {
    if (!isTauri) return [];
    return invoke<WorkspaceItemDetail[]>('list_workspace_items', { workspaceId });
  },

  mergeWorkspaces: async (sourceWorkspaceId: number, targetWorkspaceId: number): Promise<number> => {
    return invoke<number>('merge_workspaces', { sourceWorkspaceId, targetWorkspaceId });
  },

  splitWorkspace: async (newName: string, itemIds: number[]): Promise<ResearchWorkspace> => {
    return invoke<ResearchWorkspace>('split_workspace', { newName, itemIds });
  },

  exportWorkspaceBundle: async (workspaceId: number, targetPath: string): Promise<WorkspaceBundleReport> => {
    return invoke<WorkspaceBundleReport>('export_workspace_bundle', { workspaceId, targetPath });
  },

  pairExtensionClient: async (browserFamily: string, extensionId: string, label: string): Promise<ExtensionPairingIssued> => {
    return invoke<ExtensionPairingIssued>('pair_extension_client', { browserFamily, extensionId, label });
  },

  listExtensionClients: async (): Promise<PairedExtensionClient[]> => {
    if (!isTauri) return [];
    return invoke<PairedExtensionClient[]>('list_extension_clients');
  },

  revokeExtensionClient: async (clientId: string): Promise<boolean> => {
    return invoke<boolean>('revoke_extension_client', { clientId });
  },

  // G5: Knowledge Suggestions (T50), Grounded Q&A (T51), Semantic v2 (T52), Local MCP Bridge (T53)
  generateTopicSuggestions: async (limit?: number): Promise<TopicSuggestionItem[]> => {
    if (!isTauri) return [];
    return invoke<TopicSuggestionItem[]>('generate_topic_suggestions', { limit: limit ?? null });
  },

  listTopicSuggestions: async (status?: string, limit?: number): Promise<TopicSuggestionItem[]> => {
    if (!isTauri) return [];
    return invoke<TopicSuggestionItem[]>('list_topic_suggestions', {
      status: status ?? null,
      limit: limit ?? null,
    });
  },

  respondTopicSuggestion: async (
    suggestionId: number,
    decision: 'accept' | 'reject' | 'revert',
  ): Promise<TopicSuggestionItem> => {
    return invoke<TopicSuggestionItem>('respond_topic_suggestion', { suggestionId, decision });
  },

  previewAiOutbound: async (
    question: string,
    evidenceVisitIds: number[],
    includeUrls = false,
  ): Promise<OutboundAiPreview> => {
    return invoke<OutboundAiPreview>('preview_ai_outbound', { question, evidenceVisitIds, includeUrls });
  },

  askGroundedQa: async (
    question: string,
    evidenceVisitIds: number[],
    includeUrls: boolean,
    expectedPolicyRevision: number,
    previewToken: string,
  ): Promise<GroundedQaAnswer> => {
    return invoke<GroundedQaAnswer>('ask_grounded_qa', {
      question,
      evidenceVisitIds,
      includeUrls,
      expectedPolicyRevision,
      previewToken,
    });
  },

  getSemanticIndexStatus: async (): Promise<SemanticIndexStatus> => {
    if (!isTauri) {
      return {
        model_fingerprint_prefix: 'mock',
        endpoint_host: '',
        model: 'text-embedding-3-small',
        redaction_version: 'g5-redaction-v1',
        active_dimension: null,
        total_eligible_urls: 0,
        indexed_current_fingerprint: 0,
        stale_fingerprint_vectors: 0,
        pending_urls: 0,
      };
    }
    return invoke<SemanticIndexStatus>('get_semantic_index_status');
  },

  indexEmbeddingsV2Batch: async (batchSize?: number): Promise<SemanticBatchIndexReport> => {
    return invoke<SemanticBatchIndexReport>('index_embeddings_v2_batch', {
      batchSize: batchSize ?? null,
    });
  },

  purgeStaleSemanticVectors: async (): Promise<number> => {
    return invoke<number>('purge_stale_semantic_vectors');
  },

  semanticSearchV2: async (
    query: string,
    limit?: number,
    useSemantic = false,
  ): Promise<SemanticSearchResponse> => {
    if (!isTauri) {
      return {
        items: [],
        model_fingerprint: 'mock',
        semantic_used: false,
        degraded_to_lexical: true,
        degradation_reason: 'Mock environment',
        policy_revision: 0,
      };
    }
    return invoke<SemanticSearchResponse>('semantic_search_v2', {
      query,
      limit: limit ?? null,
      useSemantic,
    });
  },

  createMcpGrant: async (params: {
    clientName: string;
    workspaceId?: number | null;
    allowedActions: string[];
    ttlSeconds?: number;
    maxResultsPerCall?: number;
    maxExcerptBytes?: number;
    maxSessionBytes?: number;
  }): Promise<McpGrantIssued> => {
    return invoke<McpGrantIssued>('create_mcp_grant', {
      clientName: params.clientName,
      workspaceId: params.workspaceId ?? null,
      allowedActions: params.allowedActions,
      ttlSeconds: params.ttlSeconds ?? 600,
      maxResultsPerCall: params.maxResultsPerCall ?? 20,
      maxExcerptBytes: params.maxExcerptBytes ?? 2048,
      maxSessionBytes: params.maxSessionBytes ?? 102400,
    });
  },

  listMcpGrants: async (): Promise<McpGrantSummary[]> => {
    if (!isTauri) return [];
    return invoke<McpGrantSummary[]>('list_mcp_grants');
  },

  revokeMcpGrant: async (grantId: string): Promise<boolean> => {
    return invoke<boolean>('revoke_mcp_grant', { grantId });
  },

  executeMcpToolCall: async (
    grantToken: string,
    action: 'search' | 'read_excerpt',
    argumentsObj: Record<string, unknown>,
  ): Promise<McpToolCallResult> => {
    return invoke<McpToolCallResult>('execute_mcp_tool_call', {
      grantToken,
      action,
      arguments: argumentsObj,
    });
  },

  // G6: WebDAV Capabilities, Encrypted Remote Backups, Sync Devices & Conflicts
  probeWebDavCapabilities: async (config: WebDavConfig): Promise<WebDavCapabilities> => {
    return invoke<WebDavCapabilities>('probe_webdav_capabilities', { config });
  },

  uploadRemoteEncryptedBackup: async (
    config: WebDavConfig,
    syncPassphrase?: string | null,
    label?: string | null,
  ): Promise<RemoteBackupPoint> => {
    return invoke<RemoteBackupPoint>('upload_remote_encrypted_backup', {
      config,
      syncPassphrase: syncPassphrase ?? null,
      label: label ?? null,
    });
  },

  listRemoteEncryptedBackups: async (
    config: WebDavConfig,
    syncPassphrase?: string | null,
  ): Promise<RemoteBackupPoint[]> => {
    if (!isTauri) return [];
    return invoke<RemoteBackupPoint[]>('list_remote_encrypted_backups', {
      config,
      syncPassphrase: syncPassphrase ?? null,
    });
  },

  restoreRemoteEncryptedBackup: async (
    config: WebDavConfig,
    backupId: string,
    targetDir: string,
    syncPassphrase?: string | null,
  ): Promise<IsolatedRestoreReport> => {
    return invoke<IsolatedRestoreReport>('restore_remote_encrypted_backup', {
      config,
      syncPassphrase: syncPassphrase ?? null,
      backupId,
      targetDir,
    });
  },

  listSyncDevices: async (): Promise<SyncDevice[]> => {
    if (!isTauri) return [];
    return invoke<SyncDevice[]>('list_sync_devices_cmd');
  },

  pairSyncDevice: async (
    deviceId: string,
    label: string,
    publicFingerprint: string,
  ): Promise<SyncDevice> => {
    return invoke<SyncDevice>('pair_sync_device', { deviceId, label, publicFingerprint });
  },

  revokeSyncDevice: async (deviceId: string): Promise<number> => {
    return invoke<number>('revoke_sync_device', { deviceId });
  },

  listSyncConflicts: async (): Promise<SyncConflictRecord[]> => {
    if (!isTauri) return [];
    return invoke<SyncConflictRecord[]>('list_sync_conflicts_cmd');
  },

  resolveSyncConflict: async (conflictId: string, resolution: string): Promise<boolean> => {
    return invoke<boolean>('resolve_sync_conflict', { conflictId, resolution });
  },

  setSourceSyncAuthorization: async (
    sourceId: number,
    enabled: boolean,
  ): Promise<SourceSyncAuthorization> => {
    return invoke<SourceSyncAuthorization>('set_source_sync_authorization', { sourceId, enabled });
  },
};


