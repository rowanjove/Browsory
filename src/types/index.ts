export type BrowserType = 'chrome' | 'edge' | 'brave' | 'vivaldi' | 'custom';

export type SourceCollectionMode = 'one_time' | 'in_app' | 'headless' | 'paused';

export interface DiscoveredProfile {
  source_id?: number | null;
  browser: string;
  profile_id: string;
  profile_name: string;
  history_path: string;
  history_size_bytes: number;
  last_modified: number | null;
  is_running: boolean;
  collection_mode?: SourceCollectionMode | null;
  consent_rev?: number | null;
  needs_reconsent?: boolean;
}

export interface Source {
  id: number;
  browser: string;
  profile: string;
  source_type: string;
  history_path: string;
  db_fingerprint: string | null;
  last_visit_id: number;
  last_visit_time: number;
  last_sync_at: number | null;
  enabled: boolean;
  collection_mode: SourceCollectionMode;
  consent_rev: number;
  needs_reconsent: boolean;
}

export type HistoryFilterSource = Pick<Source, 'browser' | 'profile'>;

export interface VisitListItem {
  id: number;
  url_id: number;
  visit_time: number;
  title: string;
  url: string;
  domain: string;
  browser: string;
  profile: string;
  visit_duration: number;
  transition: number;
  is_favorite?: boolean;
}

export interface VisitDetail {
  id: number;
  url_id: number;
  visit_time: number;
  title: string;
  url: string;
  domain: string;
  browser: string;
  profile: string;
  source_visit_id: number;
  transition: number;
  from_visit: number;
  visit_duration: number;
  event_hash: string;
  imported_at: number;
  history_path: string;
  is_favorite: boolean;
  tags: string[];
  total_url_visits: number;
  first_visit_time: number | null;
  last_visit_time: number | null;
  nearby_visits: VisitListItem[];
}

export interface HistoryFilter {
  search?: string;
  source_ids?: number[];
  browsers?: string[];
  profiles?: string[];
  start_time?: number;
  end_time?: number;
  cursor_time?: number;
  cursor_id?: number;
  /** Stable sort-key cursor for non-time history ordering. */
  cursor_sort_value?: number;
  limit?: number;
  only_favorites?: boolean;
  tag?: string;
  ai_scope?: boolean;
  sort_by?: 'time_desc' | 'time_asc' | 'visit_count' | 'duration';
  offset?: number;
}

export interface TagItem {
  id: number;
  name: string;
  color?: string | null;
  count: number;
}

export interface HistoryPageResult {
  items: VisitListItem[];
  next_cursor_time: number | null;
  next_cursor_id: number | null;
  /** Stable sort-key cursor returned by newer backends; absent on older mocks. */
  next_cursor_sort_value?: number | null;
  has_more: boolean;
}

export interface SyncResult {
  source_id: number;
  browser: string;
  profile: string;
  read_count: number;
  inserted_count: number;
  duplicate_count: number;
  failed_count: number;
  duration_ms: number;
  excluded_count?: number;
  quarantined_count?: number;
  status?: 'success' | 'skipped' | 'failed';
  error?: string | null;
}

export interface SourceHealthItem {
  source_id: number;
  source_uuid: string;
  browser: string;
  profile: string;
  source_type: string;
  history_path: string;
  enabled: boolean;
  collection_mode: SourceCollectionMode;
  consent_rev: number;
  needs_reconsent: boolean;
  epoch: number;
  high_id: number;
  high_time: number;
  total_visits: number;
  earliest_visit_time: number | null;
  latest_visit_time: number | null;
  checked_at: number | null;
  last_sync_at: number | null;
  reconciled_at: number | null;
  reconcile_cursor_id: number;
  health_status: 'unchecked' | 'no_change' | 'synced' | 'partial_success' | 'paused' | 'needs_reconsent' | 'failed' | string;
  last_error: string | null;
  last_read_count: number;
  last_inserted_count: number;
  last_duplicate_count: number;
  last_excluded_count: number;
  last_invalid_count: number;
  quarantined_count: number;
  total_exclusions: number;
  lag_ms: number | null;
}

export interface SourceReconcileResult {
  source_id: number;
  source_uuid: string;
  segment_start_id: number;
  segment_end_id: number;
  max_source_id: number;
  completed_cycle: boolean;
  read_count: number;
  inserted_count: number;
  duplicate_count: number;
  excluded_count: number;
  failed_count: number;
  duration_ms: number;
}

export interface SourceVisitDigest {
  source_id: number;
  visit_count: number;
  sha256: string;
}

export interface VaultDataDigest {
  urls_count: number;
  total_visits: number;
  per_source_visits: SourceVisitDigest[];
  favorites_count: number;
  favorites_sha256: string;
  url_tags_count: number;
  url_tags_sha256: string;
  exclusions_count: number;
  exclusions_sha256: string;
  archives_count: number;
  archives_sha256: string;
  legacy_files_count: number;
  legacy_files_sha256: string;
  privacy_rules_count: number;
  privacy_rules_sha256: string;
}

export interface BackupVerificationReport {
  valid: boolean;
  backup_name: string;
  created_at: number;
  app_version: string;
  schema_version: number;
  db_sha256: string;
  envelope_sha256: string;
  has_dpapi_wrap: boolean;
  requires_recovery_key_on_other_device: boolean;
  digest: VaultDataDigest;
  warnings: string[];
  restore_boundary_note: string;
}

export interface BackupHealthStatus {
  total_backups: number;
  latest_backup_at: number | null;
  age_hours: number | null;
  is_overdue_24h: boolean;
  available_bytes: number;
  estimated_required_bytes: number;
  disk_low_warning: boolean;
  orphan_backup_count: number;
  missing_or_corrupt_count: number;
  warnings: string[];
}

export interface AppInfo {
  version: string;
  is_portable: boolean;
  app_dir: string;
  db_path: string;
  db_size_bytes: number;
  temp_dir: string;
  logs_dir: string;
}

export interface UpdateCheckResult {
  current_version: string;
  latest_version?: string | null;
  release_url?: string | null;
  notes?: string | null;
  update_available: boolean;
  channel?: string;
  downgrade_blocked?: boolean;
  requires_signature_verification?: boolean;
  auto_install_permitted?: boolean;
}

export type NavTab = 'home' | 'history' | 'timeMachine' | 'workspace' | 'analytics' | 'sources' | 'ai' | 'privacy' | 'settings';

export interface DomainStat {
  domain: string;
  count: number;
}

export interface BrowserStat {
  name: string;
  count: number;
  percent: number;
}

export interface HourlyStat {
  hour: number;
  count: number;
}

export interface DailyTrendStat {
  date: string;
  count: number;
}

export interface SearchQueryStat {
  query: string;
  engine: string;
  count: number;
  last_searched_at: number;
}

export interface WeeklyHeatmapPoint {
  day_of_week: number; // 0 = Sunday, 1 = Monday, ..., 6 = Saturday
  hour: number;        // 0..23
  count: number;
}

export interface ForgottenGemItem {
  url_id: number;
  title: string;
  url: string;
  domain: string;
  total_visits: number;
  last_visit_time: number;
}

export interface PeriodComparison {
  current_count: number;
  previous_count: number;
  growth_rate: number;
}

export interface ResearchSession {
  session_id: string;
  start_time: number;
  end_time: number;
  duration_secs: number;
  visit_count: number;
  dominant_domain: string;
  sample_title: string;
  browser: string;
  profile: string;
}

export interface WebMemoryCitation {
  visit_id: number;
  title: string;
  url: string;
  domain: string;
  visit_time: number;
}

export interface WebMemoryAnswer {
  answer: string;
  citations: WebMemoryCitation[];
}

export interface ResumeSuggestion {
  session: ResearchSession;
  summary: string;
  next_steps: string[];
}

export interface AnalyticsSummary {
  total_visits: number;
  unique_urls: number;
  unique_domains: number;
  active_days: number;
  revisit_rate: number;
  domain_ranking: DomainStat[];
  browser_breakdown: BrowserStat[];
  hourly_distribution: HourlyStat[];
  daily_trend: DailyTrendStat[];
  top_search_queries: SearchQueryStat[];
  weekly_heatmap: WeeklyHeatmapPoint[];
  forgotten_gems: ForgottenGemItem[];
  period_comparison: PeriodComparison;
  policy_revision?: number;
  from_cache?: boolean;
  sampled?: boolean;
  coverage_note?: string | null;
}

export interface SearchV2Request {
  query: string;
  source_ids?: number[];
  browsers?: string[];
  profiles?: string[];
  from_ms?: number;
  until_ms?: number;
  sort?: 'relevance' | 'time_desc' | 'time_asc';
  page_size?: number;
  cursor?: string;
  local_only?: boolean;
  deep_search?: boolean;
  budget_ms?: number;
}

export interface SearchV2Item {
  visit_id: number;
  url_id: number;
  visit_time: number;
  title: string;
  url: string;
  domain: string;
  source_id: number;
  browser: string;
  profile: string;
  visit_duration: number;
  is_favorite: boolean;
  score: number;
  matched_fields: string[];
  truncated: boolean;
}

export interface SearchCoverage {
  candidate_urls_evaluated: number;
  deep_search_used: boolean;
  typo_expansion_used: boolean;
  archive_fts_used: boolean;
  elapsed_ms: number;
}

export interface SearchV2Response {
  items: SearchV2Item[];
  next_cursor: string | null;
  has_more: boolean;
  coverage: SearchCoverage;
  degradation: string | null;
  index_generation: string;
  policy_revision: number;
}

export interface ExportOptions {
  format: 'csv' | 'xlsx' | 'json';
  file_path: string;
  filter?: HistoryFilter;
  visit_ids?: number[];
  columns?: string[];
}

export interface TestAiPayload {
  base_url: string;
  api_key?: string;
  model: string;
}

export interface TestEmbeddingPayload {
  base_url?: string;
  api_key?: string;
  model: string;
}

export interface TestAiResult {
  success: boolean;
  latency_ms: number;
  message: string;
}

export interface BatchImportFileResult {
  file_path: string;
  file_name: string;
  success: boolean;
  inserted_count: number;
  duplicate_count: number;
  failed_count: number;
  error?: string;
}

export interface BatchImportResult {
  total_files: number;
  successful_files: number;
  failed_files: number;
  total_inserted: number;
  total_duplicate: number;
  results: BatchImportFileResult[];
}

export type VaultStatus =
  | 'unconfigured'
  | 'legacy_plaintext'
  | 'locked'
  | 'locking'
  | 'unlocking'
  | 'unlocked'
  | 'migrating'
  | { error: string };

export interface VaultStatusInfo {
  recovery_key_pending: boolean;
  status: VaultStatus;
  has_envelope: boolean;
  has_dpapi_wrap?: boolean;
  has_plaintext_db: boolean;
  is_portable: boolean;
}

export interface PassiveResumeResult {
  unlocked: boolean;
  pin_required: boolean;
  is_locked_out: boolean;
  lockout_remaining_secs: number;
  error_message?: string | null;
}

export interface SecurityState {
  pin_enabled: boolean;
  pin_migration_needed?: boolean;
  auto_lock_minutes: number;
  lock_on_minimize: boolean;
  lock_on_sleep: boolean;
  native_sleep_lock_supported?: boolean;
  is_locked_out: boolean;
  lockout_remaining_secs: number;
}

export interface PrivacyRule {
  id: number;
  pattern: string;
  rule_type: 'private' | 'hidden';
  enabled: boolean;
  created_at: number;
}

export interface BackupInfo {
  id: number;
  file_name: string;
  file_path: string;
  file_size_bytes: number;
  created_at: number;
  notes?: string | null;
}

export interface IntegrityReport {
  is_healthy: boolean;
  integrity_message: string;
  quick_check_message: string;
  total_sources: number;
  total_urls: number;
  total_visits: number;
  fts_synced: boolean;
}

export interface ImportJobItem {
  id: number;
  source_id: number | null;
  browser: string | null;
  profile: string | null;
  started_at: number;
  finished_at: number | null;
  read_count: number;
  inserted_count: number;
  duplicate_count: number;
  failed_count: number;
  status: string;
  error: string | null;
}

export interface SmartCollection {
  id: number;
  name: string;
  query: string;
  filter_json?: string | null;
  created_at: number;
}

export interface WebsiteRankingItem {
  domain: string;
  visits: number;
  unique_urls: number;
  active_days: number;
  revisit_rate: number;
  first_visit_time: number;
  last_visit_time: number;
}

export interface PathTreeNode {
  name: string;
  full_path: string;
  visits: number;
  unique_urls: number;
  children: PathTreeNode[];
}

export interface DomainTopUrl {
  url: string;
  title: string;
  visits: number;
  last_visit_time: number;
}

export interface DomainDetail {
  domain: string;
  total_visits: number;
  unique_urls: number;
  first_visit_time: number;
  last_visit_time: number;
  hourly_distribution: HourlyStat[];
  top_urls: DomainTopUrl[];
  path_tree: PathTreeNode[];
}

export interface NewDomainItem {
  domain: string;
  first_visit_time: number;
  sample_title: string;
  sample_url: string;
  visits_in_period: number;
}

export interface DormantDomainItem {
  domain: string;
  total_historical_visits: number;
  last_visit_time: number;
  days_dormant: number;
}

export interface DomainDynamics {
  new_domains: NewDomainItem[];
  dormant_domains: DormantDomainItem[];
}

export interface OnThisDayItem {
  id: number;
  url: string;
  title: string;
  domain: string;
  visit_time: number;
  years_ago: number;
}

export interface OnThisDayResult {
  items: OnThisDayItem[];
  total_count: number;
  available_years: number[];
  page: number;
  page_size: number;
  total_pages: number;
}

// Milestone D: Semantic Memory & Hybrid Search
export interface EmbeddingIndexingStatus {
  total_urls: number;
  indexed_urls: number;
  pending_urls: number;
  model: string;
}

export interface HybridSearchResult {
  url_id: number;
  url: string;
  title: string;
  domain: string;
  visit_count: number;
  last_visit_time: number;
  fts_rank?: number | null;
  vec_rank?: number | null;
  similarity_score: number;
  rrf_score: number;
}

export interface SimilarPageItem {
  url_id: number;
  url: string;
  title: string;
  domain: string;
  visit_count: number;
  last_visit_time: number;
  similarity: number;
}

// Milestone E: Interest Intelligence & Evolution
export interface TopicItem {
  id: number;
  name: string;
  category: string;
  icon?: string | null;
  color?: string | null;
  visit_count: number;
  url_count: number;
}

export interface TopicTrend {
  topic_id: number;
  name: string;
  category: string;
  icon?: string | null;
  color?: string | null;
  current_visits: number;
  previous_visits: number;
  growth_rate: number;
}

export interface InterestEvolution {
  rising_topics: TopicTrend[];
  declining_topics: TopicTrend[];
  new_topics: TopicTrend[];
  stable_topics: TopicTrend[];
}

// Milestone F: Universal Archive & Preservation
export interface FirefoxProfile {
  profile_name: string;
  profile_path: string;
  places_db_path: string;
  places_size_bytes: number;
  is_default: boolean;
}

export interface TakeoutImportSummary {
  total_records_parsed: number;
  urls_inserted: number;
  visits_inserted: number;
  duplicates_skipped: number;
  excluded_skipped?: number;
  invalid_records_skipped?: number;
  unknown_time_records?: number;
  duration_ms: number;
}

export interface LinkHealthStatus {
  url_id: number;
  url: string;
  status_code?: number | null;
  is_alive: boolean;
  last_checked_at: number;
  error_message?: string | null;
  wayback_url: string;
}

export interface SourceDiagnostic {
  id: number;
  browser: string;
  profile: string;
  source_type: string;
  enabled: boolean;
  last_visit_time: number;
  last_sync_at: number | null;
}

export interface DiagnosticsInfo {
  app_version: string;
  os_name: string;
  os_version: string;
  arch: string;
  total_memory_mb: number;
  db_path: string;
  db_size_bytes: number;
  db_schema_version: number;
  sqlite_version?: string;
  sqlcipher_version?: string | null;
  total_visits: number;
  total_urls: number;
  total_sources: number;
  integrity_status: string;
  fts_status: string;
  sources: SourceDiagnostic[];
}

export interface DiagnosticsPreviewFile {
  name: string;
  size_bytes: number;
  content: string;
}

export interface DiagnosticsBundlePreview {
  bundle_id: string;
  includes_logs: boolean;
  estimated_bytes: number;
  max_bytes: number;
  files: DiagnosticsPreviewFile[];
}

export interface StorageBreakdown {
  database_bytes: number;
  wal_bytes: number;
  backups_bytes: number;
  backups_count: number;
  logs_bytes: number;
  temp_bytes: number;
  total_bytes: number;
}

export interface StorageCleanResult {
  bytes_freed: number;
  temp_files_deleted: number;
  old_logs_deleted: number;
}

export interface PageArchiveSummary {
  id: number;
  url_id: number;
  page_uuid: string;
  url: string;
  title: string;
  domain: string;
  archive_level: string;
  relative_path: string;
  has_markdown: boolean;
  has_snapshot_html: boolean;
  has_screenshot: boolean;
  size_bytes: number;
  archived_at: number;
}

export interface PageArchiveDetail {
  summary: PageArchiveSummary;
  markdown_content?: string | null;
  snapshot_html?: string | null;
}

export interface SaveArchivePayload {
  url_id: number;
  archive_level: string;
  markdown?: string;
  html?: string;
  title?: string;
  author?: string;
}

export interface BackgroundJob {
  id: string;
  job_type: string;
  title: string;
  status: string;
  progress_current: number;
  progress_total: number;
  message?: string | null;
  created_at: number;
  updated_at: number;
}

// Milestone H: E2EE Multi-Device Sync
export interface WebDavConfig {
  enabled: boolean;
  server_url: string;
  username: string;
  password: string;
  remote_dir: string;
}

export interface SyncStatusReport {
  success: boolean;
  uploaded_items: number;
  downloaded_items: number;
  message: string;
  timestamp: number;
}

export type SchedulerHealthStatus =
  | 'registered'
  | 'disabled'
  | 'cleanup_pending'
  | 'missing'
  | 'outdated_path'
  | 'unsupported'
  | 'error';

export interface AutoSyncSourceSummary {
  source_id: number;
  browser: string;
  profile: string;
  status: 'success' | 'skipped' | 'failed';
  read_count: number;
  inserted_count: number;
  duplicate_count: number;
  duration_ms: number;
  error?: string | null;
}

export interface AutoSyncRunItem {
  id: number;
  run_uuid: string;
  trigger_type: string;
  started_at: number;
  finished_at?: number | null;
  status: string;
  sources_total: number;
  sources_succeeded: number;
  sources_skipped: number;
  sources_failed: number;
  total_read: number;
  total_inserted: number;
  total_duplicate: number;
  duration_ms: number;
  error_summary?: string | null;
  details: AutoSyncSourceSummary[];
}

export interface AutoSyncStatus {
  enabled: boolean;
  interval_days: number;
  last_run_at?: number | null;
  last_success_at?: number | null;
  next_run_at?: number | null;
  bound_sources_count: number;
  scheduler_status: SchedulerHealthStatus;
  task_name: string;
  scheduler_error?: string | null;
  headless_capable: boolean;
  is_running: boolean;
  is_portable: boolean;
  last_run?: AutoSyncRunItem | null;
  headless_notice?: string | null;
}

export interface ForgetPreview {
  preview_token: string;
  url_id: number;
  url: string;
  include_variants: boolean;
  url_count: number;
  visit_count: number;
  tag_link_count: number;
  favorite_count: number;
  archive_count: number;
  embedding_count: number;
  topic_link_count: number;
  link_health_count: number;
  document_version_count: number;
  asset_blob_count: number;
  topic_suggestion_count: number;
  embedding_v2_count: number;
  workspace_item_count: number;
  qa_reference_count: number;
  delete_retained_references: boolean;
  expires_at: number;
}

export interface ForgetCommitResult {
  urls_deleted: number;
  visits_deleted: number;
  exclusions_recorded: number;
  archives_deleted: number;
  embeddings_deleted: number;
  document_versions_deleted: number;
  workspace_items_affected: number;
  qa_sessions_deleted: number;
}

export interface AiCompletionRequest {
  evidence_visit_ids: number[];
  include_urls?: boolean;
  language?: string;
}

// G4: Versioned Offline Archives, Research Workspaces & Extension Pairing (T40-T43)
export interface DocumentVersionSummary {
  id: number;
  doc_uuid: string;
  url_id?: number | null;
  canonical_url: string;
  title: string;
  version_number: number;
  content_sha256: string;
  word_count: number;
  capture_method: string;
  extractor_version: string;
  captured_at: number;
  integrity_status: string;
  asset_count: number;
}

export interface VersionAssetInfo {
  asset_name: string;
  blob_sha256: string;
  mime_type: string;
  size_bytes: number;
  status: string;
  missing_reason?: string | null;
}

export interface DocumentVersionDetail {
  summary: DocumentVersionSummary;
  markdown_text?: string | null;
  plain_text: string;
  sanitized_html?: string | null;
  assets: VersionAssetInfo[];
  integrity_verified: boolean;
}

export interface VersionDiffLine {
  kind: 'added' | 'removed' | 'context' | string;
  text: string;
}

export interface DocumentVersionDiff {
  from_version_id: number;
  to_version_id: number;
  added_lines: number;
  removed_lines: number;
  unchanged_lines: number;
  lines: VersionDiffLine[];
}

export interface SaveDocumentVersionPayload {
  url_id?: number | null;
  canonical_url: string;
  title?: string | null;
  domain?: string | null;
  markdown?: string | null;
  raw_html?: string | null;
  capture_method: string;
  extractor_version?: string | null;
  assets?: Array<{ asset_name: string; mime_type: string; bytes: number[] }>;
}

export interface ResearchWorkspace {
  id: number;
  workspace_uuid: string;
  name: string;
  description?: string | null;
  item_count: number;
  created_at: number;
  updated_at: number;
}

export interface WorkspaceItemInput {
  workspace_id: number;
  url_id?: number | null;
  doc_uuid?: string | null;
  pinned_version_id?: number | null;
  quote_anchor?: string | null;
  quote_text?: string | null;
  note?: string | null;
  tags?: string[];
}

export interface WorkspaceItemDetail {
  id: number;
  workspace_id: number;
  url_id?: number | null;
  url?: string | null;
  title?: string | null;
  doc_uuid?: string | null;
  pinned_version_id?: number | null;
  pinned_version_number?: number | null;
  pinned_version_sha256?: string | null;
  quote_anchor?: string | null;
  quote_text?: string | null;
  note?: string | null;
  tags: string[];
  reference_status: 'valid' | 'url_deleted_version_pinned' | 'reference_missing' | string;
  created_at: number;
  updated_at: number;
}

export interface WorkspaceBundleReport {
  workspace_name: string;
  exported_items: number;
  broken_references: number;
  output_path: string;
}

export interface PairedExtensionClient {
  client_id: string;
  browser_family: string;
  extension_id: string;
  label: string;
  created_at: number;
  revoked_at?: number | null;
  active: boolean;
}

export interface ExtensionPairingIssued {
  client: PairedExtensionClient;
  pairing_token: string;
}

// G5: Local Knowledge Suggestions (T50), Grounded Q&A (T51), Semantic v2 (T52), MCP Bridge (T53)
export interface TopicSuggestionItem {
  id: number;
  url_id: number;
  url: string;
  title: string;
  domain: string;
  topic_name: string;
  reason: string;
  confidence: number;
  status: 'pending' | 'accepted' | 'rejected' | 'reverted' | string;
  applied_tag_id?: number | null;
  created_at: number;
  updated_at: number;
}

export interface RedactedEvidenceField {
  citation_index: number;
  visit_id: number;
  url_id: number;
  title: string;
  domain: string;
  redacted_url?: string | null;
  excerpt: string;
}

export interface OutboundAiPreview {
  policy_revision: number;
  evidence: RedactedEvidenceField[];
  skipped_sensitive_count: number;
  estimated_tokens: number;
  stripped_fields: string[];
  preview_token: string;
  payload_sha256: string;
  target_endpoint: string;
  target_model: string;
  include_urls: boolean;
  expires_at: number;
}

export interface GroundedCitation {
  citation_index: number;
  visit_id: number;
  url_id: number;
  title: string;
  domain: string;
}

export interface GroundedQaAnswer {
  question: string;
  answer: string;
  refused: boolean;
  refusal_reason?: string | null;
  policy_revision: number;
  citations: GroundedCitation[];
  fallback_to_local_search: boolean;
}

export interface SemanticIndexStatus {
  model_fingerprint_prefix: string;
  endpoint_host: string;
  model: string;
  redaction_version: string;
  active_dimension?: number | null;
  total_eligible_urls: number;
  indexed_current_fingerprint: number;
  stale_fingerprint_vectors: number;
  pending_urls: number;
}

export interface SemanticBatchIndexReport {
  model_fingerprint: string;
  indexed_count: number;
  skipped_unchanged_count: number;
  skipped_sensitive_count: number;
  cancelled: boolean;
}

export interface SemanticSearchItem {
  url_id: number;
  visit_id: number;
  url: string;
  title: string;
  domain: string;
  visit_time: number;
  lexical_rank?: number | null;
  semantic_rank?: number | null;
  cosine_similarity?: number | null;
  rrf_score: number;
  match_reason: string;
}

export interface SemanticSearchResponse {
  items: SemanticSearchItem[];
  model_fingerprint: string;
  semantic_used: boolean;
  degraded_to_lexical: boolean;
  degradation_reason?: string | null;
  policy_revision: number;
}

export interface McpGrantSummary {
  grant_id: string;
  client_name: string;
  workspace_id?: number | null;
  allowed_actions: string[];
  expires_at: number;
  max_results_per_call: number;
  max_excerpt_bytes: number;
  max_session_bytes: number;
  bytes_returned: number;
  revoked_at?: number | null;
  created_at: number;
  active: boolean;
}

export interface McpGrantIssued {
  grant: McpGrantSummary;
  bearer_token: string;
  warning_notice: string;
}

export interface McpToolCallResult {
  action: string;
  grant_id: string;
  bytes_charged: number;
  bytes_remaining: number;
  data: unknown;
}

// G6: Encrypted Remote Backup (G6a), Device Pairing & Replication Conflicts (G6b), Per-Source Auth (G6c)
export interface WebDavCapabilities {
  server_url: string;
  dav_header: string;
  allow_methods: string[];
  supports_propfind: boolean;
  supports_mkcol: boolean;
  supports_etag: boolean;
  supports_if_match: boolean;
  server_banner: string;
}

export interface RemoteBackupPoint {
  backup_id: string;
  label: string;
  created_at: number;
  key_generation: number;
  plaintext_sha256: string;
  ciphertext_sha256: string;
  plaintext_bytes: number;
  ciphertext_bytes: number;
  verified_readback: boolean;
}

export interface IsolatedRestoreReport {
  backup_id: string;
  target_file: string;
  restored_bytes: number;
  verified_plaintext_sha256: string;
  key_generation: number;
}

export interface SyncDevice {
  device_id: string;
  label: string;
  public_fingerprint: string;
  key_generation: number;
  is_local: boolean;
  created_at: number;
  revoked_at?: number | null;
  active: boolean;
}

export interface SyncConflictRecord {
  conflict_id: string;
  entity_type: string;
  entity_uuid: string;
  local_json: string;
  remote_json: string;
  detected_at: number;
  resolved_at?: number | null;
  resolution?: string | null;
}

export interface SourceSyncAuthorization {
  source_id: number;
  remote_source_uuid: string;
  enabled: boolean;
  updated_at: number;
}




