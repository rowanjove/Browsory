import { openWebPage } from '../../services/openWebPage';
import React, { useEffect, useRef, useState } from 'react';
import {
  Sparkles,
  Bot,
  Loader2,
  AlertCircle,
  MessageSquare,
  FileText,
  ExternalLink,
  Clock,
  ArrowRight,
  Send,
  Search,
  Database,
  Layers,
  Repeat,
  RefreshCw,
  Compass,
  ShieldCheck,
  Tags,
  KeyRound,
  Undo2,
  XCircle,
  Check,
  Trash2,
  Eye,
  Copy,
} from 'lucide-react';
import { useHistoryStore } from '../../stores/useHistoryStore';
import { useAppStore } from '../../stores/useAppStore';
import { tauriApi } from '../../services/tauri';
import { filterRecordsForAi } from '../../services/privacyFilter';
import { useDialogFocus } from '../../hooks/useDialogFocus';
import { createRequestSequence } from '../../services/requestSequence';
import {
  EmbeddingIndexingStatus,
  GroundedQaAnswer,
  HistoryFilter,
  McpGrantIssued,
  McpGrantSummary,
  OutboundAiPreview,
  ResearchWorkspace,
  ResumeSuggestion,
  SemanticIndexStatus,
  SemanticSearchResponse,
  SimilarPageItem,
  TopicSuggestionItem,
  VisitListItem,
} from '../../types';

export const AIPage: React.FC = () => {
  const { showToast, language } = useAppStore();
  const ui = (zh: string, en: string) => (language === 'en-US' ? en : zh);

  const [activeTab, setActiveTab] = useState<'chat' | 'topics' | 'hybrid' | 'resume' | 'index' | 'mcp' | 'summary'>('chat');

  // T51 Grounded Outbound AI Q&A State
  const [evidenceSearch, setEvidenceSearch] = useState('');
  const [groundedQuestion, setGroundedQuestion] = useState('');
  const [groundedScope, setGroundedScope] = useState<'current' | 'recent'>('recent');
  const [groundedIncludeUrls, setGroundedIncludeUrls] = useState(false);
  const [outboundPreview, setOutboundPreview] = useState<OutboundAiPreview | null>(null);
  const [isPreviewingOutbound, setIsPreviewingOutbound] = useState(false);
  const [groundedAnswer, setGroundedAnswer] = useState<GroundedQaAnswer | null>(null);
  const [isAskingGrounded, setIsAskingGrounded] = useState(false);
  const outboundPreviewSeq = useRef(createRequestSequence());

  // T50 Local Explainable Topic Suggestions State
  const [topicFilter, setTopicFilter] = useState<'pending' | 'accepted' | 'rejected' | 'reverted'>('pending');
  const [topicSuggestions, setTopicSuggestions] = useState<TopicSuggestionItem[]>([]);
  const [isLoadingTopics, setIsLoadingTopics] = useState(false);
  const [isGeneratingTopics, setIsGeneratingTopics] = useState(false);

  // T52 Hybrid Semantic v2 Search State (semantic off by default per G5 policy)
  const [hybridQuery, setHybridQuery] = useState('');
  const [useSemanticRerank, setUseSemanticRerank] = useState(false);
  const [semanticSearchResp, setSemanticSearchResp] = useState<SemanticSearchResponse | null>(null);
  const [isSearchingHybrid, setIsSearchingHybrid] = useState(false);

  // Similar Pages Drawer/Modal
  const [similarTarget, setSimilarTarget] = useState<{ urlId: number; title: string } | null>(null);
  const [similarPages, setSimilarPages] = useState<SimilarPageItem[]>([]);
  const [isLoadingSimilar, setIsLoadingSimilar] = useState(false);
  const similarDialogRef = useDialogFocus<HTMLDivElement>({
    isOpen: Boolean(similarTarget),
    onClose: () => setSimilarTarget(null),
  });

  // Embedding Indexing State (v1 + v2 fingerprinted status)
  const [embeddingStatus, setEmbeddingStatus] = useState<EmbeddingIndexingStatus | null>(null);
  const [semanticStatus, setSemanticStatus] = useState<SemanticIndexStatus | null>(null);
  const [isIndexing, setIsIndexing] = useState(false);
  const [isIndexingV2, setIsIndexingV2] = useState(false);
  const [isPurgingStale, setIsPurgingStale] = useState(false);

  // T53 Local Read-Only MCP Grants State
  const [mcpGrants, setMcpGrants] = useState<McpGrantSummary[]>([]);
  const [workspaces, setWorkspaces] = useState<ResearchWorkspace[]>([]);
  const [mcpClientName, setMcpClientName] = useState('');
  const [mcpWorkspaceId, setMcpWorkspaceId] = useState<string>('');
  const [mcpAllowSearch, setMcpAllowSearch] = useState(true);
  const [mcpAllowExcerpt, setMcpAllowExcerpt] = useState(true);
  const [mcpTtlSeconds, setMcpTtlSeconds] = useState(600);
  const [isLoadingMcp, setIsLoadingMcp] = useState(false);
  const [isCreatingMcp, setIsCreatingMcp] = useState(false);
  const [issuedMcpGrant, setIssuedMcpGrant] = useState<McpGrantIssued | null>(null);

  // Resume State
  const [resumeData, setResumeData] = useState<ResumeSuggestion | null>(null);
  const [isLoadingResume, setIsLoadingResume] = useState(false);

  // Summary State
  const [includeUrls, setIncludeUrls] = useState(false);
  const [summaryMode, setSummaryMode] = useState<'current' | 'today' | 'recent'>('current');
  const [aiResponse, setAiResponse] = useState<string | null>(null);
  const [isGenerating, setIsGenerating] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [aiEndpointInfo, setAiEndpointInfo] = useState<{
    mode: 'local' | 'cloud' | 'unconfigured';
    host: string;
    model: string;
  } | null>(null);
  const quickPrompts = language === 'en-US'
    ? [
        'What did I read recently about the Tauri v2 plugin system?',
        'How did I solve that SQLite WAL locking issue?',
        'Summarize the open-source repositories I followed on GitHub recently',
      ]
    : [
        '我最近看过的关于 Tauri v2 插件系统的内容',
        '上次我查的那个 SQLite WAL 锁问题怎么解决的？',
        '总结我最近在 GitHub 上关注的开源仓库',
      ];

  const classifyEndpointMode = (baseUrl: string | null): { mode: 'local' | 'cloud' | 'unconfigured'; host: string } => {
    const trimmed = baseUrl?.trim() || '';
    if (!trimmed) {
      return { mode: 'unconfigured', host: '' };
    }
    try {
      const parsed = new URL(trimmed);
      const hostname = parsed.hostname.toLowerCase();
      const bareHost = hostname.replace(/^\[|\]$/g, '');
      const ipv4Parts = bareHost.split('.');
      const isLoopbackIpv4 =
        ipv4Parts.length === 4 &&
        ipv4Parts.every((part) => /^\d{1,3}$/.test(part) && Number(part) <= 255) &&
        Number(ipv4Parts[0]) === 127;
      // Align strictly with Rust backend `is_local_ai_endpoint`: only loopback addresses are local.
      const isLocal = bareHost === 'localhost' || bareHost === '::1' || isLoopbackIpv4;
      return {
        mode: isLocal ? 'local' : 'cloud',
        host: parsed.host || trimmed,
      };
    } catch {
      return { mode: 'cloud', host: trimmed };
    }
  };

  const fetchEmbeddingStatus = async () => {
    try {
      const [status, semV2] = await Promise.all([
        tauriApi.getEmbeddingStatus(),
        tauriApi.getSemanticIndexStatus().catch(() => null),
      ]);
      setEmbeddingStatus(status);
      if (semV2) setSemanticStatus(semV2);
    } catch (e) {
      console.warn('获取向量索引状态失败:', e);
    }
  };

  const fetchTopicSuggestions = async (status: 'pending' | 'accepted' | 'rejected' | 'reverted' = topicFilter) => {
    setIsLoadingTopics(true);
    try {
      const list = await tauriApi.listTopicSuggestions(status, 100);
      setTopicSuggestions(list);
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('加载主题建议失败', 'Failed to load topic suggestions'), 'error');
    } finally {
      setIsLoadingTopics(false);
    }
  };

  const fetchMcpData = async () => {
    setIsLoadingMcp(true);
    try {
      const [grants, ws] = await Promise.all([
        tauriApi.listMcpGrants(),
        tauriApi.listWorkspaces().catch(() => []),
      ]);
      setMcpGrants(grants);
      setWorkspaces(ws);
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('加载 MCP 授权列表失败', 'Failed to load MCP grants'), 'error');
    } finally {
      setIsLoadingMcp(false);
    }
  };

  useEffect(() => {
    if (activeTab === 'topics') {
      void fetchTopicSuggestions(topicFilter);
    } else if (activeTab === 'mcp') {
      void fetchMcpData();
    } else if (activeTab === 'index') {
      void fetchEmbeddingStatus();
    }
  }, [activeTab, topicFilter]);

  useEffect(() => {
    let cancelled = false;
    void fetchEmbeddingStatus();
    Promise.all([
      tauriApi.getSetting('ai_base_url').catch(() => null),
      tauriApi.getSetting('ai_model').catch(() => null),
    ]).then(([baseUrl, model]) => {
      if (cancelled) return;
      const endpoint = classifyEndpointMode(baseUrl);
      setAiEndpointInfo({
        ...endpoint,
        model: model?.trim() || '',
      });
    });
    return () => {
      cancelled = true;
    };
  }, []);

  const handleHybridSearch = async (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    const q = hybridQuery.trim();
    if (!q) return;

    setIsSearchingHybrid(true);
    try {
      const resp = await tauriApi.semanticSearchV2(q, 30, useSemanticRerank);
      setSemanticSearchResp(resp);
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('混合语义检索失败', 'Hybrid search failed'), 'error');
    } finally {
      setIsSearchingHybrid(false);
    }
  };

  const handleGenerateTopicSuggestions = async () => {
    setIsGeneratingTopics(true);
    try {
      const items = await tauriApi.generateTopicSuggestions(100);
      setTopicFilter('pending');
      setTopicSuggestions(items);
      showToast(ui(`已本地生成 ${items.length} 条可解释主题建议`, `Generated ${items.length} explainable local topic suggestions`), 'success');
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('生成主题建议失败', 'Failed to generate topic suggestions'), 'error');
    } finally {
      setIsGeneratingTopics(false);
    }
  };

  const handleTopicDecision = async (suggestionId: number, decision: 'accept' | 'reject' | 'revert') => {
    try {
      await tauriApi.respondTopicSuggestion(suggestionId, decision);
      showToast(
        decision === 'accept'
          ? ui('已接受建议并附加标签（未覆盖原有用户标签）', 'Suggestion accepted and tag added (existing user tags preserved)')
          : decision === 'reject'
            ? ui('已拒绝该主题建议', 'Suggestion rejected')
            : ui('已撤销该建议附加的标签', 'Reverted tag added by suggestion'),
        'success',
      );
      await fetchTopicSuggestions(topicFilter);
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('处理建议失败', 'Failed to update suggestion'), 'error');
    }
  };

  const invalidateOutboundPreview = () => {
    outboundPreviewSeq.current.next();
    setIsPreviewingOutbound(false);
    setOutboundPreview(null);
    setGroundedAnswer(null);
  };

  const handlePreviewGroundedOutbound = async () => {
    if (!groundedQuestion.trim() || isAskingGrounded || isPreviewingOutbound) return;
    const req = outboundPreviewSeq.current.next();
    const targetIncludeUrls = groundedIncludeUrls;
    const targetScope = groundedScope;
    setIsPreviewingOutbound(true);
    setOutboundPreview(null);
    setGroundedAnswer(null);
    try {
      const records = await prepareHistoryRecords(targetScope, evidenceSearch.trim());
      if (!outboundPreviewSeq.current.isCurrent(req)) return;
      if (records.length === 0) {
        showToast(ui('当前范围内未检索到可公开引用的历史记录', 'No eligible history records found in current scope'), 'info');
        return;
      }
      const preview = await tauriApi.previewAiOutbound(
        groundedQuestion.trim(),
        records.slice(0, 20).map((r) => r.id),
        targetIncludeUrls,
      );
      if (!outboundPreviewSeq.current.isCurrent(req)) return;
      if (!preview?.preview_token || !preview.evidence.length || preview.include_urls !== targetIncludeUrls) {
        throw new Error(ui('未获得有效预览，请检查范围和模型设置。', 'No valid preview. Check your scope and model settings.'));
      }
      setOutboundPreview(preview);
    } catch (err: any) {
      if (outboundPreviewSeq.current.isCurrent(req)) {
        showToast(typeof err === 'string' ? err : err?.message || ui('生成外发预览失败', 'Failed to build outbound preview'), 'error');
      }
    } finally {
      if (outboundPreviewSeq.current.isCurrent(req)) {
        setIsPreviewingOutbound(false);
      }
    }
  };

  const handleAskGroundedSubmit = async () => {
    const q = groundedQuestion.trim();
    if (!q || !outboundPreview?.preview_token || isAskingGrounded || isPreviewingOutbound) return;
    const activePreview = outboundPreview;
    setIsAskingGrounded(true);
    setGroundedAnswer(null);
    try {
      const ans = await tauriApi.askGroundedQa(
        q,
        activePreview.evidence.map((ev) => ev.visit_id),
        activePreview.include_urls,
        activePreview.policy_revision,
        activePreview.preview_token,
      );
      setGroundedAnswer(ans);
      setOutboundPreview(null);
    } catch (err: any) {
      const msg = typeof err === 'string' ? err : err?.message || ui('受控引用问答失败', 'Grounded Q&A failed');
      showToast(msg, 'error');
      setOutboundPreview(null);
    } finally {
      setIsAskingGrounded(false);
    }
  };

  const handleIndexV2Batch = async () => {
    setIsIndexingV2(true);
    try {
      const report = await tauriApi.indexEmbeddingsV2Batch(30);
      showToast(
        ui(
          `指纹向量构建完成：新增 ${report.indexed_count}，去重跳过 ${report.skipped_unchanged_count}，隐私跳过 ${report.skipped_sensitive_count}`,
          `Fingerprinted embeddings built: ${report.indexed_count} indexed, ${report.skipped_unchanged_count} unchanged, ${report.skipped_sensitive_count} sensitive skipped`,
        ),
        'success',
      );
      await fetchEmbeddingStatus();
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('指纹向量构建失败', 'Fingerprinted embedding build failed'), 'error');
    } finally {
      setIsIndexingV2(false);
    }
  };

  const handlePurgeStaleVectors = async () => {
    setIsPurgingStale(true);
    try {
      const deleted = await tauriApi.purgeStaleSemanticVectors();
      showToast(ui(`已清理 ${deleted} 条过期模型指纹向量`, `Purged ${deleted} stale fingerprint vectors`), 'success');
      await fetchEmbeddingStatus();
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('清理过期向量失败', 'Failed to purge stale vectors'), 'error');
    } finally {
      setIsPurgingStale(false);
    }
  };

  const handleCreateMcpGrant = async (e: React.FormEvent) => {
    e.preventDefault();
    const actions: string[] = [];
    if (mcpAllowSearch) actions.push('search');
    if (mcpAllowExcerpt) actions.push('read_excerpt');
    if (!mcpClientName.trim() || actions.length === 0) {
      showToast(ui('请填写客户端名称并至少选择一个只读动作', 'Enter a client name and select at least one read-only action'), 'error');
      return;
    }
    setIsCreatingMcp(true);
    try {
      const issued = await tauriApi.createMcpGrant({
        clientName: mcpClientName.trim(),
        workspaceId: mcpWorkspaceId ? Number(mcpWorkspaceId) : null,
        allowedActions: actions,
        ttlSeconds: mcpTtlSeconds,
      });
      setIssuedMcpGrant(issued);
      setMcpClientName('');
      showToast(ui('已签发短时只读 MCP 令牌（仅显示一次）', 'Issued short-lived read-only MCP token (shown once)'), 'success');
      await fetchMcpData();
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('签发 MCP 授权失败', 'Failed to issue MCP grant'), 'error');
    } finally {
      setIsCreatingMcp(false);
    }
  };

  const handleRevokeMcpGrant = async (grantId: string) => {
    try {
      await tauriApi.revokeMcpGrant(grantId);
      showToast(ui('已立即撤回该 MCP 授权', 'MCP grant revoked immediately'), 'success');
      await fetchMcpData();
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('撤回 MCP 授权失败', 'Failed to revoke MCP grant'), 'error');
    }
  };

  const handleOpenSimilar = async (urlId: number, title: string) => {
    setSimilarTarget({ urlId, title });
    setIsLoadingSimilar(true);
    try {
      const pages = await tauriApi.getSimilarPages(urlId);
      setSimilarPages(pages);
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('获取相似页面失败', 'Failed to load similar pages'), 'error');
    } finally {
      setIsLoadingSimilar(false);
    }
  };

  const handleGenerateEmbeddings = async () => {
    setIsIndexing(true);
    try {
      const count = await tauriApi.generateEmbeddingsBatch(undefined, 30);
      showToast(ui(`已增量生成并保存 ${count} 个页面的嵌入向量`, `Generated and saved embeddings for ${count} pages`), 'success');
      await fetchEmbeddingStatus();
    } catch (err: any) {
      showToast(typeof err === 'string' ? err : err?.message || ui('生成向量索引失败，请检查设置中的 AI 配置', 'Failed to generate embeddings; check your AI settings'), 'error');
    } finally {
      setIsIndexing(false);
    }
  };

  const handleFetchResume = async () => {
    setIsLoadingResume(true);
    try {
      const res = await tauriApi.getResumeSuggestion();
      setResumeData(res);
    } catch (err: any) {
      const msg = typeof err === 'string' ? err : err?.message || ui('获取续研建议失败', 'Failed to load research suggestions');
      showToast(msg, 'error');
    } finally {
      setIsLoadingResume(false);
    }
  };

  const prepareHistoryRecords = async (mode: 'current' | 'today' | 'recent', keywords = ''): Promise<VisitListItem[]> => {
    let rules;
    try {
      rules = await tauriApi.listPrivacyRules();
    } catch (e) {
      console.error('Failed to fetch privacy rules for AI filtering:', e);
      throw new Error(ui(
        '获取隐私规则失败，已终止 AI 数据汇总以保护隐私安全 (Fail-Closed)',
        'Failed to load privacy rules; AI summary aborted to protect privacy (Fail-Closed)',
      ));
    }

    const now = new Date();
    const endOfDay = now.getTime();
    let filter: HistoryFilter;

    if (mode === 'current') {
      const currentFilter = useHistoryStore.getState().getCurrentFilter();
      filter = { ...currentFilter, ai_scope: true, limit: 150 };
    } else if (mode === 'today') {
      const startOfDay = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
      filter = { start_time: startOfDay, end_time: endOfDay, ai_scope: true, limit: 150 };
    } else {
      const start30Days = endOfDay - 30 * 24 * 60 * 60 * 1000;
      filter = { start_time: start30Days, end_time: endOfDay, ai_scope: true, limit: 150 };
    }

    if (mode === 'recent' && keywords) filter.search = keywords;
    const res = await tauriApi.getHistoryPage(filter);
    return filterRecordsForAi(res.items, rules);
  };

  const handleGenerate = async () => {
    setIsGenerating(true);
    setErrorMessage(null);
    setAiResponse(null);

    try {
      const records = await prepareHistoryRecords(summaryMode);
      if (records.length === 0) {
        throw new Error(ui('未检索到符合条件的浏览记录', 'No matching browsing records found'));
      }

      const resp = await tauriApi.callAiCompletion({
        evidence_visit_ids: records.map((r) => r.id),
        include_urls: includeUrls,
        language,
      });
      setAiResponse(resp);
    } catch (err: any) {
      setErrorMessage(err?.message || ui('生成失败，请检查 AI 接口或网络连接', 'Generation failed; check the AI endpoint or network connection'));
    } finally {
      setIsGenerating(false);
    }
  };

  return (
    <div className="flex-1 flex flex-col h-full bg-slate-50 dark:bg-slate-950 overflow-y-auto p-6 text-xs select-none">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 pb-4 border-b border-slate-200 dark:border-slate-800">
        <div className="flex items-center gap-2">
          <Sparkles className="w-5 h-5 text-blue-600 dark:text-blue-400" />
          <h1 className="text-base font-semibold text-slate-800 dark:text-slate-100">
            {ui('历史分析与智能问答', 'History intelligence and Q&A')}
          </h1>
        </div>

        {/* Tab Switcher */}
        <div className="flex flex-wrap items-center bg-slate-200/80 dark:bg-slate-800 p-0.5 rounded-lg text-xs gap-0.5">
          <button
            onClick={() => setActiveTab('chat')}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-md transition font-medium ${
              activeTab === 'chat'
                ? 'bg-white dark:bg-slate-700 text-blue-600 dark:text-blue-400 shadow-sm'
                : 'text-slate-600 dark:text-slate-400 hover:text-slate-900'
            }`}
          >
            <MessageSquare className="w-3.5 h-3.5" />
            <span>{ui('智能问答', 'Q&A')}</span>
          </button>
          <button
            onClick={() => setActiveTab('topics')}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-md transition font-medium ${
              activeTab === 'topics'
                ? 'bg-white dark:bg-slate-700 text-blue-600 dark:text-blue-400 shadow-sm'
                : 'text-slate-600 dark:text-slate-400 hover:text-slate-900'
            }`}
          >
            <Tags className="w-3.5 h-3.5" />
            <span>{ui('主题建议', 'Topic suggestions')}</span>
          </button>
          <button
            onClick={() => setActiveTab('hybrid')}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-md transition font-medium ${
              activeTab === 'hybrid'
                ? 'bg-white dark:bg-slate-700 text-blue-600 dark:text-blue-400 shadow-sm'
                : 'text-slate-600 dark:text-slate-400 hover:text-slate-900'
            }`}
          >
            <Search className="w-3.5 h-3.5" />
            <span>{ui('混合语义检索', 'Hybrid search')}</span>
          </button>
          <button
            onClick={() => setActiveTab('resume')}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-md transition font-medium ${
              activeTab === 'resume'
                ? 'bg-white dark:bg-slate-700 text-blue-600 dark:text-blue-400 shadow-sm'
                : 'text-slate-600 dark:text-slate-400 hover:text-slate-900'
            }`}
          >
            <Compass className="w-3.5 h-3.5" />
            <span>{ui('断点续研', 'Resume research')}</span>
          </button>
          <button
            onClick={() => setActiveTab('index')}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-md transition font-medium ${
              activeTab === 'index'
                ? 'bg-white dark:bg-slate-700 text-blue-600 dark:text-blue-400 shadow-sm'
                : 'text-slate-600 dark:text-slate-400 hover:text-slate-900'
            }`}
          >
            <Database className="w-3.5 h-3.5" />
            <span>{ui('向量索引库', 'Vector index')}</span>
          </button>
          <button
            onClick={() => setActiveTab('mcp')}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-md transition font-medium ${
              activeTab === 'mcp'
                ? 'bg-white dark:bg-slate-700 text-blue-600 dark:text-blue-400 shadow-sm'
                : 'text-slate-600 dark:text-slate-400 hover:text-slate-900'
            }`}
          >
            <KeyRound className="w-3.5 h-3.5" />
            <span>{ui('本地 MCP 授权', 'Local MCP')}</span>
          </button>
          <button
            onClick={() => setActiveTab('summary')}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-md transition font-medium ${
              activeTab === 'summary'
                ? 'bg-white dark:bg-slate-700 text-blue-600 dark:text-blue-400 shadow-sm'
                : 'text-slate-600 dark:text-slate-400 hover:text-slate-900'
            }`}
          >
            <FileText className="w-3.5 h-3.5" />
            <span>{ui('历史总结', 'History summary')}</span>
          </button>
        </div>
      </div>

      {/* Compact AI endpoint & privacy strip */}
      <div className="mt-3 px-3 py-2 rounded border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-800/80 flex flex-wrap items-center justify-between gap-2 text-[11px] text-slate-600 dark:text-slate-300">
        <div className="flex items-center gap-2 min-w-0">
          <ShieldCheck className="w-3.5 h-3.5 text-emerald-600 dark:text-emerald-400 shrink-0" />
          <span className="font-medium">
            {aiEndpointInfo?.mode === 'local'
              ? ui('本地端点模式', 'Local endpoint')
              : aiEndpointInfo?.mode === 'cloud'
                ? ui('云端 API 模式', 'Cloud API')
                : aiEndpointInfo
                  ? ui('未配置 AI 端点', 'AI endpoint not configured')
                  : ui('正在读取端点配置...', 'Checking endpoint...')}
          </span>
          {aiEndpointInfo?.host && (
            <span className="font-mono text-slate-500 dark:text-slate-400 truncate max-w-[220px]">
              {aiEndpointInfo.host}
            </span>
          )}
          {aiEndpointInfo?.model && (
            <span className="px-1.5 py-0.5 rounded bg-slate-100 dark:bg-slate-700 font-mono text-[10px] text-slate-600 dark:text-slate-300">
              {aiEndpointInfo.model}
            </span>
          )}
        </div>
        <span className="text-slate-500 dark:text-slate-400">
          {ui(
            '隐私边界：AI 分析自动排除 Private / Hidden 与非公网记录',
            'Privacy scope: excludes Private, Hidden, and non-public hosts',
          )}
        </span>
      </div>

      {/* TAB 1: Grounded Memory Q&A */}
      {activeTab === 'chat' && (
        <div className="mt-5">
          <div className="archive-card flex flex-col gap-4 p-5">
            <h2 className="archive-heading">
              <Bot size={18} className="text-blue-600 dark:text-blue-400" />
              {ui('基于历史记录提问', 'Ask about your history')}
            </h2>
            <p className="text-[13px] text-slate-600 dark:text-slate-300">
              {ui('先在本机筛选并预览参考网页。确认后，问题和预览中的证据将发送给所选模型。',
                'Review matching pages locally. Confirm to send your question and the previewed evidence to the selected model.')}
            </p>
            <textarea
              rows={2}
              aria-label={ui('你的问题', 'Your question')}
              value={groundedQuestion}
              disabled={isAskingGrounded}
              onChange={e => { setGroundedQuestion(e.target.value); invalidateOutboundPreview(); }}
              placeholder={ui('你想从浏览记录里了解什么？', 'What would you like to find out?')}
              className="w-full rounded-xl border border-slate-300 bg-slate-50 p-3 text-sm dark:border-slate-700 dark:bg-slate-800"
            />
            <div className="flex flex-wrap gap-2">
              {quickPrompts.map(q => (
                <button key={q} disabled={isAskingGrounded}
                  onClick={() => { setGroundedQuestion(q); invalidateOutboundPreview(); }}
                  className="rounded-lg bg-slate-100 px-2.5 py-1.5 text-left text-slate-700 hover:text-blue-700 dark:bg-slate-800 dark:text-slate-300 dark:hover:text-blue-300">
                  {q}
                </button>
              ))}
            </div>
            <div className="flex flex-wrap items-center gap-3 text-[11px]">
              <label className="flex flex-wrap items-center gap-1.5 text-slate-600 dark:text-slate-300">
                <span>{ui('证据范围：', 'Evidence scope:')}</span>
                <select
                  value={groundedScope}
                  disabled={isAskingGrounded}
                  onChange={(e) => {
                    setGroundedScope(e.target.value as 'current' | 'recent');
                    invalidateOutboundPreview();
                  }}
                  className="px-2 py-1 rounded bg-slate-50 dark:bg-slate-900 border border-slate-300 dark:border-slate-700 text-xs"
                >
                  <option value="recent">{ui('最近 30 天公开记录（最多 20 条）', 'Last 30 days public records (max 20)')}</option>
                  <option value="current">{ui('当前历史筛选结果（最多 20 条）', 'Current history filter (max 20)')}</option>
                </select>
              </label>
              {groundedScope === 'recent' && (
                <input type="search" value={evidenceSearch} disabled={isAskingGrounded}
                  aria-label={ui('筛选证据关键词', 'Filter evidence by keyword')}
                  placeholder={ui('关键词或站点（可选）', 'Keyword or site (optional)')}
                  className="w-56 max-w-full rounded-lg border border-slate-300 px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-800"
                  onChange={e => { setEvidenceSearch(e.target.value); invalidateOutboundPreview(); }} />
              )}
              <label className="flex items-center gap-1.5 cursor-pointer text-slate-600 dark:text-slate-300">
                <input
                  type="checkbox"
                  checked={groundedIncludeUrls}
                  disabled={isAskingGrounded}
                  onChange={(e) => {
                    setGroundedIncludeUrls(e.target.checked);
                    invalidateOutboundPreview();
                  }}
                  className="rounded border-slate-300 text-blue-600"
                />
                <span>{ui('附带源站字段（仅协议+域名，剥离路径/参数/锚点）', 'Include origin only (scheme+host, path/query/fragment stripped)')}</span>
              </label>
              <button
                type="button"
                onClick={handlePreviewGroundedOutbound}
                disabled={isPreviewingOutbound || isAskingGrounded || !groundedQuestion.trim()}
                className="rounded-lg bg-blue-600 px-4 py-2 text-xs text-white hover:bg-blue-700 font-medium flex items-center gap-1.5 transition disabled:opacity-50"
              >
                {isPreviewingOutbound ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Eye className="w-3.5 h-3.5" />}
                <span>{ui('1. 预览外发字段', '1. Preview outbound fields')}</span>
              </button>
            </div>

            {outboundPreview && (
              <div className="p-3 rounded bg-slate-50 dark:bg-slate-900/70 border border-slate-200 dark:border-slate-700 flex flex-col gap-2">
                <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-slate-600 dark:text-slate-300">
                  <span>
                    {ui(
                      `将外发 ${outboundPreview.evidence.length} 条脱敏证据 · 已过滤敏感记录 ${outboundPreview.skipped_sensitive_count} 条 · 估算 ${outboundPreview.estimated_tokens} tokens`,
                      `${outboundPreview.evidence.length} redacted items · ${outboundPreview.skipped_sensitive_count} sensitive skipped · ~${outboundPreview.estimated_tokens} tokens`,
                    )}
                  </span>
                  <span className="font-mono text-[10px] text-slate-400">
                    policy rev #{outboundPreview.policy_revision}
                  </span>
                </div>
                <div className="text-[10px] text-emerald-700 dark:text-emerald-300">
                  {ui('已自动剥离字段：', 'Stripped fields: ')}{outboundPreview.stripped_fields.join(', ')}
                </div>
                <div className="text-[10px] text-slate-500 dark:text-slate-400 font-mono break-all">
                  {ui('目标端点/模型：', 'Target endpoint/model: ')}
                  {outboundPreview.target_endpoint || '(unconfigured)'} · {outboundPreview.target_model || '(default)'} · SHA-256: {outboundPreview.payload_sha256.slice(0, 16)}
                </div>
                <div className="max-h-60 overflow-y-auto flex flex-col gap-1.5 pr-1">
                  {outboundPreview.evidence.map((ev) => (
                    <div key={ev.visit_id} className="text-[11px] px-2.5 py-2 rounded bg-white dark:bg-slate-800 border border-slate-200/70 dark:border-slate-700 flex flex-col gap-1">
                      <div className="flex items-center justify-between gap-2">
                        <span className="font-medium text-slate-700 dark:text-slate-200 break-all">
                          <strong className="font-mono text-blue-600 dark:text-blue-400">[{ev.citation_index}]</strong> {ev.title}
                        </span>
                        <span className="font-mono text-[10px] text-slate-400 shrink-0">{ev.domain}</span>
                      </div>
                      {ev.redacted_url && (
                        <div className="font-mono text-[10px] text-blue-600 dark:text-blue-400 break-all">
                          {ui('将发送源站：', 'Outbound origin: ')}{ev.redacted_url}
                        </div>
                      )}
                      <pre className="text-[10px] text-slate-600 dark:text-slate-300 whitespace-pre-wrap break-words bg-slate-50 dark:bg-slate-900/60 p-1.5 rounded border border-slate-200/60 dark:border-slate-700/60 font-sans">
                        {ev.excerpt}
                      </pre>
                    </div>
                  ))}
                </div>
                <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
                  <span className="min-w-0 flex-1 break-words text-xs">{ui('问题', 'Question')} · {groundedQuestion.trim()}</span>
                  <button
                    type="button"
                    onClick={handleAskGroundedSubmit}
                    disabled={isAskingGrounded || !groundedQuestion.trim()}
                    className="px-3 py-1.5 rounded bg-emerald-600 hover:bg-emerald-700 text-white font-medium flex items-center gap-1.5 transition disabled:opacity-50"
                  >
                    {isAskingGrounded ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Send className="w-3.5 h-3.5" />}
                    <span>{ui('2. 确认发送并核验', '2. Confirm & verify')}</span>
                  </button>
                </div>
              </div>
            )}

            {groundedAnswer && (
              <div className={`p-3 rounded border flex flex-col gap-2 ${
                groundedAnswer.refused
                  ? 'bg-amber-50/70 dark:bg-amber-950/30 border-amber-200 dark:border-amber-800'
                  : 'bg-emerald-50/50 dark:bg-emerald-950/20 border-emerald-200 dark:border-emerald-800'
              }`}>
                <div className="flex items-center justify-between text-[11px] font-medium">
                  <span className={groundedAnswer.refused ? 'text-amber-800 dark:text-amber-300' : 'text-emerald-800 dark:text-emerald-300'}>
                    {groundedAnswer.refused
                      ? ui(`已触发无依据拒答/降级 (${groundedAnswer.refusal_reason || 'refused'})`, `Refused / degraded (${groundedAnswer.refusal_reason || 'refused'})`)
                      : ui(`已通过后端引用核验 (${groundedAnswer.citations.length} 条有效引用)`, `Verified citations (${groundedAnswer.citations.length})`)}
                  </span>
                  <button type="button" className="archive-link" onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(groundedAnswer.answer);
                      showToast(ui('已复制回答', 'Answer copied'), 'success');
                    } catch {
                      showToast(ui('复制失败', 'Copy failed'), 'error');
                    }
                  }}><Copy size={14} />{ui('复制回答', 'Copy answer')}</button>
                  {groundedAnswer.fallback_to_local_search && (
                    <span className="text-[10px] px-1.5 py-0.5 rounded bg-amber-100 dark:bg-amber-900/50 text-amber-800 dark:text-amber-200">
                      {ui('建议改用本地检索', 'Fallback to local search')}
                    </span>
                  )}
                </div>
                <div className="text-xs text-slate-800 dark:text-slate-100 whitespace-pre-wrap select-text">
                  {groundedAnswer.answer}
                </div>
                {groundedAnswer.citations.length > 0 && (
                  <div className="flex flex-wrap gap-1.5 pt-1">
                    {groundedAnswer.citations.map((c) => (
                      <button key={c.citation_index} type="button"
                        onClick={() => {
                          useHistoryStore.getState().searchArchive('');
                          useAppStore.getState().setCurrentTab('history');
                          void useHistoryStore.getState().openDetail(c.visit_id);
                        }}
                        className="rounded-lg bg-white px-2 py-1 text-xs text-blue-700 hover:underline dark:bg-slate-800 dark:text-blue-300">
                        [{c.citation_index}] {c.title} ({c.domain})
                      </button>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      )}

      {/* TAB T50: Local Explainable Topic Suggestions */}
      {activeTab === 'topics' && (
        <div className="flex flex-col gap-4 mt-5">
          <div className="archive-card p-4 flex flex-col gap-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-col gap-0.5">
                <span className="font-semibold text-slate-800 dark:text-slate-100 flex items-center gap-2">
                  <Tags className="w-4 h-4 text-blue-600 dark:text-blue-400" />
                  <span>{ui('本地主题建议', 'Local topic suggestions')}</span>
                </span>
                <span className="text-[11px] text-slate-500">
                  {ui('基于确定性规则与关键词在本地生成建议；接受或撤销绝不会覆盖或删除你原有的自定义标签。', 'Generated locally from deterministic rules & keywords; accept/revert never overwrites or removes your existing tags.')}
                </span>
              </div>
              <button
                type="button"
                onClick={handleGenerateTopicSuggestions}
                disabled={isGeneratingTopics}
                className="px-3 py-1.5 rounded bg-blue-600 hover:bg-blue-700 text-white font-medium flex items-center gap-1.5 transition disabled:opacity-50"
              >
                {isGeneratingTopics ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Sparkles className="w-3.5 h-3.5" />}
                <span>{ui('扫描生成建议', 'Generate suggestions')}</span>
              </button>
            </div>

            <div className="flex flex-wrap items-center gap-1.5 pt-1">
              {(['pending', 'accepted', 'rejected', 'reverted'] as const).map((st) => (
                <button
                  key={st}
                  type="button"
                  onClick={() => setTopicFilter(st)}
                  className={`px-2.5 py-1 rounded text-[11px] font-medium transition ${
                    topicFilter === st
                      ? 'bg-blue-600 text-white'
                      : 'bg-slate-100 dark:bg-slate-700 text-slate-600 dark:text-slate-300 hover:bg-slate-200 dark:hover:bg-slate-600'
                  }`}
                >
                  {st === 'pending'
                    ? ui('待处理', 'Pending')
                    : st === 'accepted'
                      ? ui('已接受', 'Accepted')
                      : st === 'rejected'
                        ? ui('已拒绝', 'Rejected')
                        : ui('已撤销', 'Reverted')}
                </button>
              ))}
            </div>
          </div>

          {isLoadingTopics ? (
            <div className="py-12 flex items-center justify-center text-slate-400 gap-2">
              <Loader2 className="w-4 h-4 animate-spin text-blue-600" />
              <span>{ui('正在加载主题建议...', 'Loading topic suggestions...')}</span>
            </div>
          ) : topicSuggestions.length === 0 ? (
            <div className="py-12 text-center text-slate-400 bg-white dark:bg-slate-800 rounded border border-slate-200 dark:border-slate-700">
              {ui('当前状态下暂无主题建议，点击上方“扫描生成建议”即可在本地分析最近历史。', 'No topic suggestions in this state. Click "Generate suggestions" to analyze local history.')}
            </div>
          ) : (
            <div className="flex flex-col gap-2">
              {topicSuggestions.map((item) => (
                <div
                  key={item.id}
                  className="bg-white dark:bg-slate-800 p-3 rounded border border-slate-200 dark:border-slate-700 shadow-sm flex flex-wrap items-center justify-between gap-3"
                >
                  <div className="flex flex-col gap-1 min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="px-2 py-0.5 rounded bg-blue-50 dark:bg-blue-950/60 text-blue-700 dark:text-blue-300 font-medium text-[11px]">
                        {item.topic_name}
                      </span>
                      <span className="font-mono text-[10px] text-slate-400">
                        {ui('置信度', 'Confidence')} {Math.round(item.confidence * 100)}%
                      </span>
                      <span className="text-[11px] font-medium text-slate-800 dark:text-slate-100 truncate">
                        {item.title || item.url}
                      </span>
                    </div>
                    <div className="text-[11px] text-slate-500 dark:text-slate-400">
                      {ui('依据：', 'Reason: ')}{item.reason} · <span className="font-mono">{item.domain}</span>
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5 shrink-0">
                    {item.status === 'pending' && (
                      <>
                        <button
                          type="button"
                          onClick={() => handleTopicDecision(item.id, 'accept')}
                          className="px-2.5 py-1 rounded bg-emerald-600 hover:bg-emerald-700 text-white text-[11px] flex items-center gap-1"
                        >
                          <Check className="w-3 h-3" />
                          <span>{ui('接受', 'Accept')}</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => handleTopicDecision(item.id, 'reject')}
                          className="px-2.5 py-1 rounded bg-slate-200 hover:bg-slate-300 dark:bg-slate-700 dark:hover:bg-slate-600 text-slate-700 dark:text-slate-200 text-[11px] flex items-center gap-1"
                        >
                          <XCircle className="w-3 h-3" />
                          <span>{ui('拒绝', 'Reject')}</span>
                        </button>
                      </>
                    )}
                    {item.status === 'accepted' && (
                      <button
                        type="button"
                        onClick={() => handleTopicDecision(item.id, 'revert')}
                        className="px-2.5 py-1 rounded bg-amber-100 hover:bg-amber-200 dark:bg-amber-900/50 text-amber-800 dark:text-amber-200 text-[11px] flex items-center gap-1"
                      >
                        <Undo2 className="w-3 h-3" />
                        <span>{ui('撤销标签', 'Revert tag')}</span>
                      </button>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {/* TAB 2: Hybrid Semantic Search */}
      {activeTab === 'hybrid' && (
        <div className="flex flex-col gap-4 mt-5">
          <div className="archive-card p-4 flex flex-col gap-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-slate-800 dark:text-slate-100 flex items-center gap-2">
                <Search className="w-4 h-4 text-blue-600 dark:text-blue-400" />
                <span>{ui('混合语义检索 (Hybrid Semantic Search · RRF Fusion)', 'Hybrid semantic search (RRF fusion)')}</span>
              </span>
              <span className="text-[11px] text-slate-400 font-mono">
                {ui('BM25 全文分词 + 向量余弦相似度双轨排名', 'BM25 full text + vector cosine ranking')}
              </span>
            </div>

            <form onSubmit={handleHybridSearch} className="flex flex-col gap-2">
              <div className="flex items-center gap-2">
                <input
                  type="text"
                  value={hybridQuery}
                  onChange={(e) => setHybridQuery(e.target.value)}
                  placeholder={ui('输入搜索词（默认走本地词法，勾选语义重排后按模型指纹执行 RRF 融合）...', 'Enter a query (local lexical by default; enable semantic rerank for fingerprinted RRF fusion)...')}
                  className="flex-1 px-3 py-2 bg-slate-50 dark:bg-slate-900 border border-slate-300 dark:border-slate-700 rounded text-xs focus:outline-none focus:ring-1 focus:ring-blue-500"
                />
                <button
                  type="submit"
                  disabled={isSearchingHybrid || !hybridQuery.trim()}
                  className="px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded font-medium flex items-center gap-1.5 transition disabled:opacity-50"
                >
                  {isSearchingHybrid ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Search className="w-3.5 h-3.5" />}
                  <span>{ui('混合检索', 'Search')}</span>
                </button>
              </div>
              <label className="flex items-center gap-2 text-[11px] text-slate-600 dark:text-slate-300 cursor-pointer">
                <input
                  type="checkbox"
                  checked={useSemanticRerank}
                  onChange={(e) => setUseSemanticRerank(e.target.checked)}
                  className="rounded border-slate-300 text-blue-600"
                />
                <span>
                  {ui(
                    '启用语义向量 RRF 重排（默认关闭；若向量不可用或模型指纹不匹配将明确回退至词法排序）',
                    'Enable semantic vector RRF reranking (off by default; degrades explicitly to lexical if unavailable)',
                  )}
                </span>
              </label>
            </form>
          </div>

          {/* Results List */}
          {isSearchingHybrid ? (
            <div className="py-16 flex items-center justify-center text-slate-400 gap-2">
              <Loader2 className="w-4 h-4 animate-spin text-blue-600 dark:text-blue-400" />
              <span>{ui('正在融合全文关键词与语义向量计算...', 'Combining full-text and semantic scores...')}</span>
            </div>
          ) : semanticSearchResp && semanticSearchResp.items.length > 0 ? (
            <div className="flex flex-col gap-2">
              <div className="flex flex-wrap items-center justify-between gap-2 text-slate-400 text-[11px] px-1">
                <span>{ui(`检索命中 ${semanticSearchResp.items.length} 条记录`, `${semanticSearchResp.items.length} matching pages`)}</span>
                <span className="font-mono text-[10px]">
                  {semanticSearchResp.model_fingerprint} · {semanticSearchResp.semantic_used ? ui('RRF 语义已启用', 'Semantic RRF active') : ui('词法模式', 'Lexical mode')}
                </span>
              </div>
              {semanticSearchResp.degraded_to_lexical && semanticSearchResp.degradation_reason && (
                <div className="px-3 py-2 rounded bg-amber-50 dark:bg-amber-950/30 border border-amber-200 dark:border-amber-800/60 text-amber-800 dark:text-amber-300 text-[11px] flex items-center gap-2">
                  <AlertCircle className="w-3.5 h-3.5 shrink-0" />
                  <span>{semanticSearchResp.degradation_reason}</span>
                </div>
              )}
              {semanticSearchResp.items.map((item, idx) => (
                <div
                  key={item.url_id}
                  className="bg-white dark:bg-slate-800 p-3 rounded border border-slate-200 dark:border-slate-700 shadow-sm flex items-center justify-between hover:border-blue-300 dark:hover:border-blue-600 transition group"
                >
                  <div className="flex items-center gap-3 truncate pr-3 flex-1">
                    <span className="font-mono text-slate-400 w-5 text-center shrink-0">#{idx + 1}</span>
                    <div className="flex flex-col gap-1 truncate flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span
                          className="font-semibold text-slate-800 dark:text-slate-100 group-hover:text-blue-600 truncate cursor-pointer"
                          onClick={() => openWebPage(item.url)}
                        >
                          {item.title || item.url}
                        </span>
                        <span className="px-1.5 py-0.5 rounded text-[9px] bg-blue-50 text-blue-700 dark:bg-blue-950/60 dark:text-blue-300 shrink-0">
                          {item.match_reason}
                        </span>
                      </div>
                      <div className="flex items-center gap-2 text-[10px] text-slate-400 font-mono truncate">
                        <span>{item.domain}</span>
                        <span>·</span>
                        <span>RRF {item.rrf_score.toFixed(4)}</span>
                        <span>·</span>
                        <span>{new Date(item.visit_time).toLocaleDateString()}</span>
                      </div>
                    </div>
                  </div>

                  <div className="flex items-center gap-2 shrink-0">
                    <button
                      onClick={() => handleOpenSimilar(item.url_id, item.title || item.url)}
                      className="px-2 py-1 rounded bg-blue-50 hover:bg-blue-100 text-blue-600 dark:bg-blue-950/60 dark:hover:bg-blue-900 dark:text-blue-300 text-[10px] font-medium transition"
                    >
                      {ui('相似挖掘', 'Find similar')}
                    </button>
                    <button
                      onClick={() => openWebPage(item.url)}
                      className="p-1 text-slate-400 hover:text-blue-600"
                      title={ui('打开网页', 'Open page')}
                    >
                      <ExternalLink className="w-3.5 h-3.5" />
                    </button>
                  </div>
                </div>
              ))}
            </div>
          ) : semanticSearchResp ? (
            <div className="py-12 text-center text-slate-400">{ui('未检索到相关记录，尝试更换描述或增量建立向量索引', 'No matching records. Try another description or build the vector index.')}</div>
          ) : null}
        </div>
      )}

      {/* TAB 3: Resume Research */}
      {activeTab === 'resume' && (
        <div className="flex flex-col gap-4 mt-5">
          <div className="archive-card p-4 flex flex-col gap-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-slate-800 dark:text-slate-100 flex items-center gap-2">
                <Compass className="w-4 h-4 text-blue-500" />
                <span>{ui('断点续研', 'Resume research')}</span>
              </span>
              <button
                onClick={handleFetchResume}
                disabled={isLoadingResume}
                className="px-3 py-1 bg-blue-600 hover:bg-blue-700 text-white rounded font-medium flex items-center gap-1.5 transition disabled:opacity-50 text-[11px] cursor-pointer"
              >
                {isLoadingResume ? <Loader2 className="w-3 h-3 animate-spin" /> : <RefreshCw className="w-3 h-3" />}
                <span>{ui('分析最近研究会话', 'Analyze recent session')}</span>
              </button>
            </div>
            <p className="text-slate-500">
              {ui('根据最近一次连续探索的研究会话，分析当时关注的议题，并给出进一步阅读参考。', 'Analyze your latest continuous research session and get suggestions for further reading.')}
            </p>
          </div>

          {resumeData && (
            <div className="archive-card p-4 flex flex-col gap-4">
              <div className="flex items-center justify-between pb-2 border-b border-slate-100 dark:border-slate-700">
                <div className="flex items-center gap-2">
                  <Clock className="w-4 h-4 text-blue-500" />
                  <span className="font-semibold text-slate-800 dark:text-slate-100">
                    {ui(`${new Date(resumeData.session.start_time).toLocaleString()} 的研究议题`, `Research topic from ${new Date(resumeData.session.start_time).toLocaleString()}`)}
                  </span>
                </div>
                <span className="px-2 py-0.5 rounded bg-blue-50 text-blue-600 dark:bg-blue-950/60 dark:text-blue-300 font-mono text-[10px]">
                  {ui(`共 ${resumeData.session.visit_count} 个页面 · ${resumeData.session.dominant_domain}`, `${resumeData.session.visit_count} pages · ${resumeData.session.dominant_domain}`)}
                </span>
              </div>

              <div className="text-xs text-slate-700 dark:text-slate-200 leading-relaxed font-sans">
                {resumeData.summary}
              </div>

              <div className="flex flex-col gap-2 pt-2 border-t border-slate-100 dark:border-slate-700">
                <span className="font-medium text-slate-600 dark:text-slate-300 text-[11px]">
                  {ui('建议后续参考：', 'Suggested next steps:')}
                </span>
                <div className="flex flex-col gap-1.5">
                  {resumeData.next_steps.map((step, i) => (
                    <div
                      key={i}
                      className="p-2 rounded bg-slate-50 dark:bg-slate-700/50 border border-slate-100 dark:border-slate-700 flex items-center gap-2"
                    >
                      <ArrowRight className="w-3.5 h-3.5 text-blue-500 shrink-0" />
                      <span className="text-slate-700 dark:text-slate-200">{step}</span>
                    </div>
                  ))}
                </div>
              </div>
            </div>
          )}
        </div>
      )}

      {/* TAB 4: Embedding Index Library */}
      {activeTab === 'index' && (
        <div className="flex flex-col gap-4 mt-5">
          <div className="archive-card p-4 flex flex-col gap-4">
            <div className="flex items-center justify-between pb-2 border-b border-slate-100 dark:border-slate-700">
              <span className="font-semibold text-slate-800 dark:text-slate-100 flex items-center gap-2">
                <Database className="w-4 h-4 text-blue-600 dark:text-blue-400" />
                <span>{ui('语义向量库与索引管理 (Semantic Vector Index)', 'Semantic vector index')}</span>
              </span>
              <button
                onClick={fetchEmbeddingStatus}
                className="p-1 text-slate-400 hover:text-slate-700 dark:hover:text-slate-200"
                title={ui('刷新状态', 'Refresh status')}
              >
                <RefreshCw className="w-3.5 h-3.5" />
              </button>
            </div>

            <div className="grid grid-cols-3 gap-3">
              <div className="p-3 rounded bg-slate-50 dark:bg-slate-700/50 flex flex-col gap-1">
                <span className="text-slate-500 dark:text-slate-400 text-[11px]">{ui('可参与索引的网页数', 'Eligible pages for indexing')}</span>
                <span className="text-lg font-bold font-mono text-slate-800 dark:text-slate-100">
                  {embeddingStatus?.total_urls ?? 0}
                </span>
              </div>
              <div className="p-3 rounded bg-blue-50 dark:bg-blue-950/40 flex flex-col gap-1">
                <span className="text-blue-600 dark:text-blue-300 text-[11px]">{ui('已完成向量索引', 'Indexed pages')}</span>
                <span className="text-lg font-bold font-mono text-blue-700 dark:text-blue-200">
                  {embeddingStatus?.indexed_urls ?? 0}
                </span>
              </div>
              <div className="p-3 rounded bg-amber-50 dark:bg-amber-950/40 flex flex-col gap-1">
                <span className="text-amber-600 dark:text-amber-300 text-[11px]">{ui('待索引网页', 'Pending pages')}</span>
                <span className="text-lg font-bold font-mono text-amber-700 dark:text-amber-200">
                  {embeddingStatus?.pending_urls ?? 0}
                </span>
              </div>
            </div>

            <div className="flex items-center justify-between pt-2 border-t border-slate-100 dark:border-slate-700">
              <div className="flex flex-col gap-0.5 text-[11px] text-slate-500">
                <span>{ui('默认模型：', 'Default model: ')}{embeddingStatus?.model || 'text-embedding-3-small'}</span>
                <span>{ui('支持在“系统设置”中配置本地 Ollama 或 OpenAI 兼容向量端点', 'Configure a local Ollama or OpenAI-compatible endpoint in Settings')}</span>
              </div>

              <button
                onClick={handleGenerateEmbeddings}
                disabled={isIndexing || (embeddingStatus?.pending_urls || 0) === 0}
                className="px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded font-medium flex items-center gap-2 transition disabled:opacity-50 shadow-sm"
              >
                {isIndexing ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Layers className="w-3.5 h-3.5" />}
                <span>{isIndexing ? ui('正在批量生成向量嵌入...', 'Generating embeddings...') : ui('一键增量生成向量索引', 'Build vector index')}</span>
              </button>
            </div>
          </div>

          {/* T52: Model-Fingerprinted Embedding Store v2 */}
          <div className="archive-card p-4 flex flex-col gap-3">
            <div className="flex flex-wrap items-center justify-between gap-2 pb-2 border-b border-slate-100 dark:border-slate-700">
              <span className="font-semibold text-slate-800 dark:text-slate-100 flex items-center gap-2">
                <ShieldCheck className="w-4 h-4 text-emerald-600 dark:text-emerald-400" />
                <span>{ui('按模型隔离的向量库', 'Vector store by model')}</span>
              </span>
              {semanticStatus && (
                <span className="font-mono text-[10px] text-slate-400">
                  {semanticStatus.model_fingerprint_prefix}
                  {semanticStatus.active_dimension ? ` · ${semanticStatus.active_dimension}d` : ''}
                </span>
              )}
            </div>
            <div className="grid grid-cols-2 sm:grid-cols-4 gap-2">
              <div className="p-2.5 rounded bg-slate-50 dark:bg-slate-700/50">
                <div className="text-[10px] text-slate-500">{ui('可索引公开页面', 'Eligible public')}</div>
                <div className="text-base font-bold font-mono text-slate-800 dark:text-slate-100">{semanticStatus?.total_eligible_urls ?? 0}</div>
              </div>
              <div className="p-2.5 rounded bg-emerald-50 dark:bg-emerald-950/40">
                <div className="text-[10px] text-emerald-700 dark:text-emerald-300">{ui('当前指纹已索引', 'Current fingerprint')}</div>
                <div className="text-base font-bold font-mono text-emerald-800 dark:text-emerald-200">{semanticStatus?.indexed_current_fingerprint ?? 0}</div>
              </div>
              <div className="p-2.5 rounded bg-amber-50 dark:bg-amber-950/40">
                <div className="text-[10px] text-amber-700 dark:text-amber-300">{ui('待索引', 'Pending')}</div>
                <div className="text-base font-bold font-mono text-amber-800 dark:text-amber-200">{semanticStatus?.pending_urls ?? 0}</div>
              </div>
              <div className="p-2.5 rounded bg-rose-50 dark:bg-rose-950/40">
                <div className="text-[10px] text-rose-700 dark:text-rose-300">{ui('过期/旧模型向量', 'Stale fingerprint')}</div>
                <div className="text-base font-bold font-mono text-rose-800 dark:text-rose-200">{semanticStatus?.stale_fingerprint_vectors ?? 0}</div>
              </div>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
              <span className="text-[11px] text-slate-500">
                {ui('更换端点、模型、维度或脱敏版本会自动切换指纹，绝不混用旧向量。', 'Changing endpoint, model, dimension, or redaction switches fingerprint automatically.')}
              </span>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={handlePurgeStaleVectors}
                  disabled={isPurgingStale || (semanticStatus?.stale_fingerprint_vectors ?? 0) === 0}
                  className="px-3 py-1.5 rounded bg-slate-100 hover:bg-slate-200 dark:bg-slate-700 dark:hover:bg-slate-600 text-slate-700 dark:text-slate-200 font-medium flex items-center gap-1.5 transition disabled:opacity-50"
                >
                  {isPurgingStale ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Trash2 className="w-3.5 h-3.5" />}
                  <span>{ui('清理过期指纹', 'Purge stale')}</span>
                </button>
                <button
                  type="button"
                  onClick={handleIndexV2Batch}
                  disabled={isIndexingV2}
                  className="px-3 py-1.5 rounded bg-emerald-600 hover:bg-emerald-700 text-white font-medium flex items-center gap-1.5 transition disabled:opacity-50"
                >
                  {isIndexingV2 ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Layers className="w-3.5 h-3.5" />}
                  <span>{isIndexingV2 ? ui('正在构建 v2 向量...', 'Indexing v2...') : ui('增量构建指纹向量 v2', 'Build v2 batch')}</span>
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      {/* TAB T53: Local Read-Only MCP Grants */}
      {activeTab === 'mcp' && (
        <div className="flex flex-col gap-4 mt-5">
          <div className="p-3 rounded bg-amber-50/80 dark:bg-amber-950/30 border border-amber-200 dark:border-amber-800 text-amber-900 dark:text-amber-200 flex items-start gap-2">
            <AlertCircle className="w-4 h-4 shrink-0 mt-0.5" />
            <div className="flex flex-col gap-0.5 text-[11px]">
              <span className="font-semibold">
                {ui('外部 Agent / MCP 只读授权风险提示 (ADR 10)', 'External Agent / MCP read-only risk notice (ADR 10)')}
              </span>
              <span>
                {ui(
                  '外部 Agent 可能将返回的历史标题与摘要发送给其云端模型服务商。Browsory 仅开放 search 与 read_excerpt 只读动作，默认 10 分钟过期、单次 ≤20 条、单摘要 ≤2 KiB、会话总量 ≤100 KiB；锁定保险库或点击撤回后立即拒绝访问。',
                  'External agents may forward returned titles and excerpts to their cloud model providers. Browsory allows read-only search and read_excerpt only, capped at 10 min TTL, <=20 results/call, <=2 KiB/excerpt, and <=100 KiB/session; locking or revoking denies access immediately.',
                )}
              </span>
            </div>
          </div>

          <form
            onSubmit={handleCreateMcpGrant}
            className="archive-card p-4 flex flex-col gap-3"
          >
            <span className="font-semibold text-slate-800 dark:text-slate-100 flex items-center gap-2">
              <KeyRound className="w-4 h-4 text-blue-600 dark:text-blue-400" />
              <span>{ui('签发短时只读 MCP 令牌', 'Issue short-lived read-only MCP token')}</span>
            </span>
            <div className="grid grid-cols-1 sm:grid-cols-3 gap-2">
              <input
                type="text"
                value={mcpClientName}
                onChange={(e) => setMcpClientName(e.target.value)}
                placeholder={ui('客户端名称（如 Claude Desktop）', 'Client name (e.g. Claude Desktop)')}
                className="px-3 py-1.5 bg-slate-50 dark:bg-slate-900 border border-slate-300 dark:border-slate-700 rounded text-xs"
              />
              <select
                value={mcpWorkspaceId}
                onChange={(e) => setMcpWorkspaceId(e.target.value)}
                className="px-3 py-1.5 bg-slate-50 dark:bg-slate-900 border border-slate-300 dark:border-slate-700 rounded text-xs"
              >
                <option value="">{ui('全部公开历史（不限工作区）', 'All public history (any workspace)')}</option>
                {workspaces.map((ws) => (
                  <option key={ws.id} value={ws.id}>
                    {ui(`仅工作区：${ws.name}`, `Workspace only: ${ws.name}`)}
                  </option>
                ))}
              </select>
              <select
                value={mcpTtlSeconds}
                onChange={(e) => setMcpTtlSeconds(Number(e.target.value))}
                className="px-3 py-1.5 bg-slate-50 dark:bg-slate-900 border border-slate-300 dark:border-slate-700 rounded text-xs"
              >
                <option value={300}>{ui('有效期 5 分钟', '5 minutes TTL')}</option>
                <option value={600}>{ui('有效期 10 分钟（推荐）', '10 minutes TTL (recommended)')}</option>
                <option value={1800}>{ui('有效期 30 分钟', '30 minutes TTL')}</option>
                <option value={3600}>{ui('有效期 60 分钟（上限）', '60 minutes TTL (max)')}</option>
              </select>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-4 text-[11px] text-slate-600 dark:text-slate-300">
                <label className="flex items-center gap-1.5 cursor-pointer">
                  <input type="checkbox" checked={mcpAllowSearch} onChange={(e) => setMcpAllowSearch(e.target.checked)} />
                  <span>search</span>
                </label>
                <label className="flex items-center gap-1.5 cursor-pointer">
                  <input type="checkbox" checked={mcpAllowExcerpt} onChange={(e) => setMcpAllowExcerpt(e.target.checked)} />
                  <span>read_excerpt</span>
                </label>
              </div>
              <button
                type="submit"
                disabled={isCreatingMcp || !mcpClientName.trim()}
                className="px-3 py-1.5 rounded bg-blue-600 hover:bg-blue-700 text-white font-medium flex items-center gap-1.5 transition disabled:opacity-50"
              >
                {isCreatingMcp ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <KeyRound className="w-3.5 h-3.5" />}
                <span>{ui('生成只读授权令牌', 'Create read-only grant')}</span>
              </button>
            </div>
          </form>

          {issuedMcpGrant && (
            <div className="p-3 rounded bg-emerald-50 dark:bg-emerald-950/30 border border-emerald-200 dark:border-emerald-800 flex flex-col gap-2">
              <div className="flex items-center justify-between text-[11px] font-semibold text-emerald-800 dark:text-emerald-200">
                <span>{ui('一次性 MCP 令牌（关闭后不可再次查看）', 'One-time MCP bearer token (cannot be viewed again)')}</span>
                <button
                  type="button"
                  onClick={() => setIssuedMcpGrant(null)}
                  className="text-slate-500 hover:text-slate-800 dark:hover:text-slate-200"
                >
                  {ui('隐藏', 'Dismiss')}
                </button>
              </div>
              <div className="flex items-center gap-2">
                <code className="flex-1 px-2.5 py-1.5 rounded bg-white dark:bg-slate-900 border border-emerald-200 dark:border-emerald-800 font-mono text-[11px] select-all truncate">
                  {issuedMcpGrant.bearer_token}
                </code>
                <button
                  type="button"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(issuedMcpGrant.bearer_token);
                      showToast(ui('已复制一次性 MCP 令牌', 'Copied one-time MCP token'), 'success');
                    } catch {
                      showToast(ui('复制失败', 'Copy failed'), 'error');
                    }
                  }}
                  className="px-2.5 py-1.5 rounded bg-emerald-600 hover:bg-emerald-700 text-white text-[11px] flex items-center gap-1"
                >
                  <Copy className="w-3 h-3" />
                  <span>{ui('复制', 'Copy')}</span>
                </button>
              </div>
            </div>
          )}

          <div className="archive-card p-4 flex flex-col gap-2">
            <div className="flex items-center justify-between pb-1">
              <span className="font-semibold text-slate-800 dark:text-slate-100">
                {ui('MCP 授权记录', 'MCP grant records')} ({mcpGrants.length})
              </span>
              <button
                type="button"
                onClick={fetchMcpData}
                className="p-1 text-slate-400 hover:text-slate-700 dark:hover:text-slate-200"
                title={ui('刷新授权列表', 'Refresh grants')}
              >
                <RefreshCw className="w-3.5 h-3.5" />
              </button>
            </div>
            {isLoadingMcp ? (
              <div className="py-8 flex items-center justify-center text-slate-400 gap-2">
                <Loader2 className="w-4 h-4 animate-spin" />
                <span>{ui('加载授权列表...', 'Loading grants...')}</span>
              </div>
            ) : mcpGrants.length === 0 ? (
              <div className="py-8 text-center text-slate-400">
                {ui('尚未签发任何 MCP 授权。默认处于关闭状态。', 'No MCP grants issued. Access is disabled by default.')}
              </div>
            ) : (
              <div className="flex flex-col gap-2">
                {mcpGrants.map((g) => (
                  <div
                    key={g.grant_id}
                    className="p-2.5 rounded border border-slate-200/80 dark:border-slate-700 flex flex-wrap items-center justify-between gap-2"
                  >
                    <div className="flex flex-col gap-0.5 min-w-0">
                      <div className="flex items-center gap-2">
                        <span className="font-semibold text-slate-800 dark:text-slate-100">{g.client_name}</span>
                        <span className={`px-1.5 py-0.5 rounded text-[10px] font-medium ${
                          g.active
                            ? 'bg-emerald-50 text-emerald-700 dark:bg-emerald-950/60 dark:text-emerald-300'
                            : 'bg-slate-100 text-slate-500 dark:bg-slate-700 dark:text-slate-400'
                        }`}>
                          {g.active
                            ? ui('有效', 'Active')
                            : g.revoked_at
                              ? ui('已撤回', 'Revoked')
                              : ui('已过期', 'Expired')}
                        </span>
                        <span className="font-mono text-[10px] text-slate-400">{g.allowed_actions.join(', ')}</span>
                      </div>
                      <div className="text-[10px] text-slate-500 font-mono">
                        {ui('已用配额', 'Used')}: {g.bytes_returned} / {g.max_session_bytes} B · {ui('过期时间', 'Expires')}: {new Date(g.expires_at).toLocaleString()}
                      </div>
                    </div>
                    {g.active && (
                      <button
                        type="button"
                        onClick={() => handleRevokeMcpGrant(g.grant_id)}
                        className="px-2.5 py-1 rounded bg-rose-600 hover:bg-rose-700 text-white text-[11px] font-medium"
                      >
                        {ui('立即撤回', 'Revoke now')}
                      </button>
                    )}
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      )}

      {/* TAB 5: AI Summarizer */}
      {activeTab === 'summary' && (
        <div className="flex flex-col gap-4 mt-5">
          <div className="p-3 bg-blue-50/60 dark:bg-blue-950/20 border border-blue-100 dark:border-blue-900/50 rounded flex flex-col gap-1">
            <span className="font-semibold text-blue-900 dark:text-blue-300">
              {ui('数据范围与隐私策略', 'Data scope and privacy')}
            </span>
            <p className="text-blue-700/80 dark:text-blue-400">
              {ui('系统将严格遵守安全配置，自动过滤内网、本地及隐私规则标记的域名，仅提取代表性记录供模型归纳。', 'Security settings are enforced: private, local, and rule-matched domains are filtered before representative records are summarized.')}
            </p>
            <label className="flex items-center gap-2 cursor-pointer mt-1">
              <input
                type="checkbox"
                checked={includeUrls}
                onChange={(e) => setIncludeUrls(e.target.checked)}
                className="rounded border-slate-300 text-blue-600 focus:ring-0"
              />
              <span className="text-slate-700 dark:text-slate-300">
                {ui('包含完整 URL（关闭时仅发送访问时间和网页标题，增强隐私保护）', 'Include full URLs (off sends only visit times and page titles for stronger privacy)')}
              </span>
            </label>
          </div>

          <div className="flex gap-2">
            <button
              onClick={() => setSummaryMode('current')}
              className={`flex-1 py-2.5 px-3 rounded border text-left flex flex-col gap-1 transition ${
                summaryMode === 'current'
                  ? 'border-blue-500 bg-white dark:bg-slate-800 text-blue-600 dark:text-blue-400 font-medium'
                  : 'border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-800 text-slate-600'
              }`}
            >
              <span>{ui('分析当前筛选结果', 'Analyze current filters')}</span>
              <span className="text-[10px] opacity-75">{ui('针对历史页当前搜索与筛选的项目深入总结', 'Summarize the current History search and filters')}</span>
            </button>
            <button
              onClick={() => setSummaryMode('today')}
              className={`flex-1 py-2.5 px-3 rounded border text-left flex flex-col gap-1 transition ${
                summaryMode === 'today'
                  ? 'border-blue-500 bg-white dark:bg-slate-800 text-blue-600 dark:text-blue-400 font-medium'
                  : 'border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-800 text-slate-600'
              }`}
            >
              <span>{ui('今日浏览速览', 'Today')}</span>
              <span className="text-[10px] opacity-75">{ui('总结今天从早到晚的浏览轨迹与重点内容', 'Summarize today’s browsing trail and highlights')}</span>
            </button>
            <button
              onClick={() => setSummaryMode('recent')}
              className={`flex-1 py-2.5 px-3 rounded border text-left flex flex-col gap-1 transition ${
                summaryMode === 'recent'
                  ? 'border-blue-500 bg-white dark:bg-slate-800 text-blue-600 dark:text-blue-400 font-medium'
                  : 'border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-800 text-slate-600'
              }`}
            >
              <span>{ui('最近30天主题提炼', 'Recent 30 days')}</span>
              <span className="text-[10px] opacity-75">{ui('提炼近一个月主要的研究方向与知识焦点', 'Extract the month’s main research themes')}</span>
            </button>
          </div>

          <button
            onClick={handleGenerate}
            disabled={isGenerating}
            className="self-start flex items-center gap-2 px-4 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded font-medium transition shadow-sm disabled:opacity-50"
          >
            {isGenerating ? <Loader2 className="w-4 h-4 animate-spin" /> : <Bot className="w-4 h-4" />}
            <span>{isGenerating ? ui('AI 正在分析提炼中...', 'AI is analyzing...') : ui('开始 AI 总结', 'Generate summary')}</span>
          </button>

          {errorMessage && (
            <div className="p-3 rounded bg-rose-50 border border-rose-200 text-rose-700 flex items-start gap-2">
              <AlertCircle className="w-4 h-4 shrink-0 mt-0.5" />
              <span>{errorMessage}</span>
            </div>
          )}

          {aiResponse && (
            <div className="p-4 bg-white dark:bg-slate-800 border border-slate-200 dark:border-slate-700 rounded shadow-sm flex flex-col gap-2">
              <div className="flex items-center justify-between pb-2 border-b border-slate-100 dark:border-slate-700">
                <span className="font-semibold text-slate-800 dark:text-slate-100 flex items-center gap-1.5">
                  <Sparkles className="w-3.5 h-3.5 text-blue-600 dark:text-blue-400" />
                  <span>{ui('AI 分析总结报告', 'AI summary report')}</span>
                </span>
                <button
                  type="button"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(aiResponse);
                      showToast(ui('已复制 AI 报告至剪贴板', 'AI report copied'), 'success');
                    } catch {
                      showToast(ui('复制到剪贴板失败', 'Failed to copy to clipboard'), 'error');
                    }
                  }}
                  className="text-blue-600 dark:text-blue-400 hover:underline cursor-pointer"
                >
                  {ui('复制全文', 'Copy all')}
                </button>
              </div>
              <pre className="text-xs text-slate-700 dark:text-slate-200 font-sans whitespace-pre-wrap leading-relaxed select-text pt-1">
                {aiResponse}
              </pre>
            </div>
          )}
        </div>
      )}

      {/* Similar Pages Modal */}
      {similarTarget && (
        <div className="fixed inset-0 z-50 bg-slate-900/50 backdrop-blur-xs flex items-center justify-center p-4">
          <div ref={similarDialogRef} role="dialog" aria-modal="true" aria-labelledby="similar-pages-title" tabIndex={-1} className="bg-white dark:bg-slate-800 rounded-lg shadow-xl border border-slate-200 dark:border-slate-700 w-full max-w-2xl max-h-[80vh] flex flex-col overflow-hidden">
            <div className="flex items-center justify-between p-4 border-b border-slate-200 dark:border-slate-700">
              <div className="flex items-center gap-2">
                <Repeat className="w-4 h-4 text-blue-600 dark:text-blue-400" />
                <span id="similar-pages-title" className="font-semibold text-slate-800 dark:text-slate-100 truncate max-w-md">
                  {ui('相似历史网页挖掘: ', 'Similar history pages: ')}{similarTarget.title}
                </span>
              </div>
              <button
                type="button"
                onClick={() => setSimilarTarget(null)}
                aria-label={ui('关闭相似页面', 'Close similar pages')}
                className="text-slate-400 hover:text-slate-700 dark:hover:text-slate-200"
              >
                ✕
              </button>
            </div>

            <div className="p-4 overflow-y-auto modal-scroll flex flex-col gap-2">
              {isLoadingSimilar ? (
                <div className="py-12 flex items-center justify-center text-slate-400 gap-2">
                  <Loader2 className="w-4 h-4 animate-spin text-blue-600 dark:text-blue-400" />
                <span>{ui('正在检索近期最多 4,000 条已索引页面向量...', 'Comparing up to 4,000 recent indexed page vectors...')}</span>
                </div>
              ) : similarPages.length === 0 ? (
                <div className="py-8 text-center text-slate-400">{ui('未检索到相似度高于 0.25 的其他历史页面', 'No other history pages exceed 0.25 similarity')}</div>
              ) : (
                similarPages.map((sp) => (
                  <div
                    key={sp.url_id}
                    className="p-3 rounded border border-slate-100 dark:border-slate-700 hover:bg-slate-50 dark:hover:bg-slate-700/50 flex items-center justify-between transition group"
                  >
                    <div className="flex flex-col gap-0.5 truncate pr-2 flex-1">
                      <span className="font-medium text-slate-800 dark:text-slate-200 group-hover:text-blue-600 truncate">
                        {sp.title || sp.url}
                      </span>
                      <div className="flex items-center gap-2 text-[10px] text-slate-400 font-mono">
                        <span>{sp.domain}</span>
                        <span>·</span>
                        <span>{ui(`访问 ${sp.visit_count} 次`, `${sp.visit_count} visits`)}</span>
                        <span>·</span>
                        <span>{ui('上次 ', 'Last ')}{new Date(sp.last_visit_time).toLocaleDateString()}</span>
                      </div>
                    </div>
                    <div className="flex items-center gap-2 shrink-0">
                      <span className="px-2 py-0.5 rounded bg-blue-50 text-blue-600 dark:bg-blue-950/60 dark:text-blue-300 font-mono text-[10px] font-semibold">
                        {ui('相似度 ', 'Similarity ')}{Math.round(sp.similarity * 100)}%
                      </span>
                      <button
                        onClick={() => openWebPage(sp.url)}
                        className="p-1 text-slate-400 hover:text-blue-600"
                        title={ui('打开网页', 'Open page')}
                      >
                        <ExternalLink className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>
                ))
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
