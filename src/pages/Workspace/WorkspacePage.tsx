import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  FolderKanban,
  Plus,
  Trash2,
  FileText,
  AlertTriangle,
  Link2,
  Puzzle,
  ShieldOff,
  GitMerge,
  RefreshCw,
} from 'lucide-react';
import { useDialogFocus } from '../../hooks/useDialogFocus';
import { createRequestSequence } from '../../services/requestSequence';
import { tauriApi } from '../../services/tauri';
import { useAppStore } from '../../stores/useAppStore';
import {
  PairedExtensionClient,
  ResearchWorkspace,
  WorkspaceItemDetail,
} from '../../types';

export const WorkspacePage: React.FC = () => {
  const { language, showToast } = useAppStore();
  const ui = (zh: string, en: string) => (language === 'en-US' ? en : zh);

  const [workspaces, setWorkspaces] = useState<ResearchWorkspace[]>([]);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [page, setPage] = useState<{ id: number; rows: WorkspaceItemDetail[]; failed?: boolean }>();
  const [revision, setRevision] = useState(0);
  const listSequence = useRef(createRequestSequence());
  const [operation, setOperation] = useState<{ kind: 'delete' | 'merge'; source: ResearchWorkspace } | null>(null);
  const [targetId, setTargetId] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const dialogRef = useDialogFocus<HTMLDivElement>({
    isOpen: !!operation,
    onClose: () => { if (!busy) setOperation(null); },
  });
  const target = workspaces.find(ws => ws.id === targetId && ws.id !== operation?.source.id);
  const [clients, setClients] = useState<PairedExtensionClient[]>([]);
  const [loading, setLoading] = useState(false);

  const [newName, setNewName] = useState('');
  const [newDesc, setNewDesc] = useState('');
  const [drafts, setDrafts] = useState<Record<number, { note: string; quote: string }>>({});
  const draft = selectedId === null ? undefined : drafts[selectedId];
  const noteInput = draft?.note ?? '';
  const quoteInput = draft?.quote ?? '';
  const updateDraft = (note: string, quote: string) => {
    if (selectedId === null) return;
    if (!note && !quote) return discardDraft(selectedId);
    setDrafts(prev => ({ ...prev, [selectedId]: { note, quote } }));
  };
  const discardDraft = (id: number) => setDrafts(prev => {
    const next = { ...prev };
    delete next[id];
    return next;
  });

  const [showExtPanel, setShowExtPanel] = useState(false);
  const [extBrowser, setExtBrowser] = useState<'chrome' | 'edge'>('chrome');
  const [extId, setExtId] = useState('');
  const [extLabel, setExtLabel] = useState('');
  const [lastIssuedSecret, setLastIssuedSecret] = useState<string | null>(null);

  const loadWorkspaces = useCallback(async () => {
    const seq = listSequence.current.next();
    setLoading(true);
    try {
      const [wsList, extList] = await Promise.allSettled([
        tauriApi.listWorkspaces(),
        tauriApi.listExtensionClients(),
      ]);
      if (!listSequence.current.isCurrent(seq)) return;
      if (wsList.status === 'fulfilled') {
        const list = wsList.value;
        setWorkspaces(list);
        setSelectedId(id => list.some(ws => ws.id === id) ? id : list[0]?.id ?? null);
      } else showToast(String(wsList.reason), 'error');
      if (extList.status === 'fulfilled') setClients(extList.value);
      else showToast(String(extList.reason), 'error');
    } finally {
      if (listSequence.current.isCurrent(seq)) setLoading(false);
    }
  }, [showToast]);

  useEffect(() => {
    void loadWorkspaces();
    return () => { listSequence.current.next(); };
  }, [loadWorkspaces]);

  useEffect(() => {
    if (selectedId === null) return;
    let active = true;
    setPage(undefined);
    void tauriApi.listWorkspaceItems(selectedId).then(
      rows => { if (active) setPage({ id: selectedId, rows }); },
      () => { if (active) setPage({ id: selectedId, rows: [], failed: true }); },
    );
    return () => { active = false; };
  }, [selectedId, revision]);

  const items = page?.id === selectedId ? page.rows : [];

  const handleCreateWorkspace = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busy || !newName.trim()) return;
    setBusy(true);
    try {
      const created = await tauriApi.createWorkspace(newName.trim(), newDesc.trim() || undefined);
      setNewName('');
      setNewDesc('');
      await loadWorkspaces();
      setSelectedId(created.id);
      showToast(ui('研究工作区已创建', 'Workspace created'), 'success');
    } catch (err) {
      showToast(String(err), 'error');
    } finally {
      setBusy(false);
    }
  };

  const confirmOperation = async () => {
    if (!operation || busy) return;
    const { source, kind } = operation;
    if (!workspaces.some(ws => ws.id === source.id && ws.workspace_uuid === source.workspace_uuid)) return;
    setBusy(true);
    try {
      if (kind === 'merge') {
        if (!target) return;
        const moved = await tauriApi.mergeWorkspaces(source.id, target.id);
        setSelectedId(target.id);
        showToast(ui('已合并 ' + moved + ' 项资料', 'Merged ' + moved + ' items'), 'success');
      } else {
        if (!await tauriApi.deleteWorkspace(source.id)) throw new Error(ui('工作区已不存在', 'Workspace no longer exists'));
        setSelectedId(id => id === source.id ? null : id);
        showToast(ui('已删除工作区', 'Workspace deleted'), 'info');
      }
      setOperation(null);
      discardDraft(source.id);
      setWorkspaces(list => list.filter(ws => ws.id !== source.id));
      setRevision(v => v + 1);
      await loadWorkspaces();
    } catch (err) {
      showToast(String(err), 'error');
    } finally {
      setBusy(false);
    }
  };

  const handleAddNoteItem = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busy || selectedId === null || (!noteInput.trim() && !quoteInput.trim())) return;
    setBusy(true);
    try {
      await tauriApi.addWorkspaceItem({
        workspace_id: selectedId,
        note: noteInput.trim() || null,
        quote_text: quoteInput.trim() || null,
      });
      discardDraft(selectedId);
      setRevision(v => v + 1);
      await loadWorkspaces();
      showToast(ui('已添加研究笔记条目', 'Research note added'), 'success');
    } catch (err) {
      showToast(String(err), 'error');
    } finally {
      setBusy(false);
    }
  };

  const handlePairExtension = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!extId.trim()) return;
    try {
      const issued = await tauriApi.pairExtensionClient(
        extBrowser,
        extId.trim(),
        extLabel.trim() || `${extBrowser.toUpperCase()} Clipper`
      );
      setLastIssuedSecret(issued.pairing_token);
      setExtId('');
      setExtLabel('');
      await loadWorkspaces();
      showToast(ui('扩展配对成功，请妥善复制一次性密钥', 'Extension paired; copy the one-time secret'), 'success');
    } catch (err) {
      showToast(String(err), 'error');
    }
  };

  const handleRevokeExtension = async (clientId: string) => {
    try {
      await tauriApi.revokeExtensionClient(clientId);
      await loadWorkspaces();
      showToast(ui('已撤销扩展客户端授权', 'Extension authorization revoked'), 'info');
    } catch (err) {
      showToast(String(err), 'error');
    }
  };

  const activeWorkspace = workspaces.find((w) => w.id === selectedId) ?? null;

  return (
    <div className="flex-1 flex flex-col h-full overflow-hidden bg-slate-50 dark:bg-slate-950">
      <header className="px-6 py-4 bg-white dark:bg-slate-900 border-b border-slate-200 dark:border-slate-800 flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-2.5">
          <FolderKanban className="w-5 h-5 text-blue-600 dark:text-blue-400" />
          <div>
            <h1 className="text-base font-semibold text-slate-900 dark:text-slate-100">
              {ui('研究工作区', 'Research workspaces')}
            </h1>
            <p className="text-xs text-slate-500 dark:text-slate-400">
              {ui(
                '在本地整理网页、固定版本和笔记。',
                'Organize pages, pinned versions and notes locally.'
              )}
            </p>
          </div>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => setShowExtPanel((v) => !v)}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-800 text-xs font-medium text-slate-700 dark:text-slate-200 hover:bg-slate-50 dark:hover:bg-slate-700"
          >
            <Puzzle className="w-3.5 h-3.5" />
            {ui('扩展配对管理', 'Extension Pairing')} ({clients.filter((c) => !c.revoked_at).length})
          </button>
          <button
            type="button"
            onClick={() => { setRevision(v => v + 1); void loadWorkspaces(); }}
            disabled={loading || busy}
            className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 text-xs text-slate-600 dark:text-slate-300 hover:bg-slate-100 dark:hover:bg-slate-800"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} />
            {ui('刷新', 'Refresh')}
          </button>
        </div>
      </header>

      {showExtPanel && (
        <section className="max-h-[40vh] overflow-y-auto px-6 py-4 bg-blue-50/60 dark:bg-slate-900/90 border-b border-blue-200/70 dark:border-slate-800 space-y-3">
          <div className="flex items-center justify-between">
            <h2 className="text-xs font-semibold text-slate-800 dark:text-slate-200">
              {ui('显式手势网页剪藏扩展（Chrome / Edge Native Messaging）', 'Explicit-Gesture Web Clipper Pairing (Chrome / Edge)')}
            </h2>
            <span className="text-[11px] text-slate-500">
              {ui('仅允许 activeTab 显式点击采集，拒绝无痕窗口与内置页面', 'activeTab click-only; incognito & internal URLs rejected')}
            </span>
          </div>
          <form onSubmit={handlePairExtension} className="flex flex-wrap items-center gap-2">
            <select
              value={extBrowser}
              onChange={(e) => setExtBrowser(e.target.value as 'chrome' | 'edge')}
              className="px-2.5 py-1.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-800 text-xs"
              aria-label={ui('浏览器类型', 'Browser family')}
            >
              <option value="chrome">Chrome</option>
              <option value="edge">Edge</option>
            </select>
            <input
              type="text"
              value={extId}
              onChange={(e) => setExtId(e.target.value)}
              placeholder={ui('32 位扩展 ID (a-p)', '32-char extension ID (a-p)')}
              className="w-64 px-2.5 py-1.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-800 text-xs"
            />
            <input
              type="text"
              value={extLabel}
              onChange={(e) => setExtLabel(e.target.value)}
              placeholder={ui('备注名称（可选）', 'Label (optional)')}
              className="w-44 px-2.5 py-1.5 rounded border border-slate-300 dark:border-slate-700 bg-white dark:bg-slate-800 text-xs"
            />
            <button
              type="submit"
              className="px-3 py-1.5 rounded bg-blue-600 text-white text-xs font-medium hover:bg-blue-700"
            >
              {ui('生成配对密钥', 'Pair Client')}
            </button>
          </form>
          {lastIssuedSecret && (
            <div className="p-2.5 rounded bg-amber-50 dark:bg-amber-950/40 border border-amber-200 dark:border-amber-800 text-xs">
              <span className="font-medium text-amber-800 dark:text-amber-200">
                {ui('一次性配对密钥（仅显示本次）：', 'One-time pairing secret (shown once): ')}
              </span>
              <code className="font-mono break-all text-slate-900 dark:text-slate-100">{lastIssuedSecret}</code>
            </div>
          )}
          {clients.length > 0 && (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-2">
              {clients.map((c) => (
                <div
                  key={c.client_id}
                  className="flex items-center justify-between px-3 py-2 rounded border border-slate-200 dark:border-slate-700 bg-white dark:bg-slate-800 text-xs"
                >
                  <div className="min-w-0">
                    <div className="font-medium text-slate-800 dark:text-slate-100 truncate">
                      [{c.browser_family}] {c.label}
                    </div>
                    <div className="text-[11px] font-mono text-slate-500 truncate">{c.extension_id}</div>
                  </div>
                  {c.revoked_at ? (
                    <span className="text-[11px] text-rose-500">{ui('已撤销', 'Revoked')}</span>
                  ) : (
                    <button
                      type="button"
                      onClick={() => void handleRevokeExtension(c.client_id)}
                      className="inline-flex items-center gap-1 px-2 py-1 rounded text-[11px] text-rose-600 hover:bg-rose-50 dark:hover:bg-rose-950/40"
                    >
                      <ShieldOff className="w-3 h-3" />
                      {ui('撤销', 'Revoke')}
                    </button>
                  )}
                </div>
              ))}
            </div>
          )}
        </section>
      )}

      <div className="flex-1 flex overflow-hidden max-[720px]:flex-col max-[720px]:overflow-y-auto">
        {/* Left column: Workspaces list */}
        <aside className="w-64 xl:w-72 max-[720px]:w-full max-[720px]:max-h-[290px] shrink-0 border-r border-slate-200 dark:border-slate-800 bg-white dark:bg-slate-900 flex flex-col overflow-hidden">
          <form onSubmit={handleCreateWorkspace} className="p-3 border-b border-slate-200 dark:border-slate-800 space-y-2">
            <input
              type="text"
              disabled={busy}
              aria-label={ui('工作区名称', 'Workspace name')}
              value={newName}
              onChange={(e) => setNewName(e.target.value)}
              placeholder={ui('新建工作区名称...', 'New workspace name...')}
              className="w-full px-2.5 py-1.5 rounded border border-slate-300 dark:border-slate-700 bg-slate-50 dark:bg-slate-800 text-xs"
            />
            <input
              type="text"
              disabled={busy}
              aria-label={ui('描述', 'Description')}
              value={newDesc}
              onChange={(e) => setNewDesc(e.target.value)}
              placeholder={ui('简短描述（可选）', 'Description (optional)')}
              className="w-full px-2.5 py-1.5 rounded border border-slate-300 dark:border-slate-700 bg-slate-50 dark:bg-slate-800 text-xs"
            />
            <button
              type="submit"
              disabled={busy || !newName.trim()}
              className="w-full inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-lg disabled:opacity-50 bg-blue-600 text-white text-xs font-medium hover:bg-blue-700"
            >
              <Plus className="w-3.5 h-3.5" />
              {ui('创建工作区', 'Create Workspace')}
            </button>
          </form>

          <div className="flex-1 overflow-y-auto p-2 space-y-1">
            {workspaces.length === 0 ? (
              <div className="p-4 text-center text-xs text-slate-400">
                {ui('暂无研究工作区，先创建一个开始整理资料', 'No workspaces yet. Create one to organize research.')}
              </div>
            ) : (
              workspaces.map((ws) => (
                <div
                  key={ws.id}
                  className={`group p-2.5 rounded-lg cursor-pointer border transition ${
                    selectedId === ws.id
                      ? 'bg-blue-50 dark:bg-blue-950/40 border-blue-200 dark:border-blue-800'
                      : 'border-transparent hover:bg-slate-100 dark:hover:bg-slate-800'
                  }`}
                >
                  <button type="button" className="w-full text-left" aria-pressed={selectedId === ws.id} onClick={() => setSelectedId(ws.id)}>
                    <span className="flex items-center justify-between gap-2">
                      <span className="text-[13px] font-medium text-slate-900 dark:text-slate-100 truncate">
                        {ws.name}
                      </span>
                      <span className="text-[10px] px-1.5 py-0.5 rounded bg-slate-200/70 dark:bg-slate-700 text-slate-600 dark:text-slate-300 font-mono">
                        {ws.item_count}
                      </span>
                    </span>
                    {ws.description && (
                      <span className="block mt-1 text-xs text-slate-500 dark:text-slate-400 truncate">
                        {ws.description}
                      </span>
                    )}
                  </button>
                  <div className="mt-1.5 flex items-center justify-end gap-1 opacity-75 group-hover:opacity-100 focus-within:opacity-100 transition">
                    {workspaces.length > 1 && (
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          setTargetId(null);
                          setOperation({ kind: 'merge', source: ws });
                        }}
                        disabled={busy || loading} title={ui('合并到其它工作区', 'Merge into another workspace')}
                        className="p-1 rounded text-slate-500 hover:text-blue-600 hover:bg-blue-50 dark:hover:bg-slate-700"
                      >
                        <GitMerge className="w-3 h-3" />
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        setOperation({ kind: 'delete', source: ws });
                      }}
                      disabled={busy || loading} title={ui('删除工作区', 'Delete workspace')}
                      className="p-1 rounded text-slate-500 hover:text-rose-600 hover:bg-rose-50 dark:hover:bg-slate-700"
                    >
                      <Trash2 className="w-3 h-3" />
                    </button>
                  </div>
                </div>
              ))
            )}
          </div>
        </aside>

        {/* Right column: Selected workspace items */}
        <section className="flex-1 min-w-0 overflow-y-auto max-[720px]:overflow-visible max-[720px]:flex-none p-5 space-y-4">
          {!activeWorkspace ? (
            <div className="archive-card flex flex-col items-center justify-center gap-3 px-5 py-16 text-sm text-slate-600 dark:text-slate-300">
              <FolderKanban size={34} className="text-blue-500" />
              <h2 className="archive-heading">{loading ? ui('加载中…', 'Loading…') : ui('整理一组相关网页', 'Organize related pages')}</h2>
              {!loading && <p>{ui('选择或创建工作区，即可添加笔记和摘录。', 'Select or create a workspace to add notes and excerpts.')}</p>}
            </div>
          ) : (
            <>
              <div className="flex items-start justify-between gap-4">
                <div>
                  <h2 className="text-sm font-semibold text-slate-900 dark:text-slate-100">
                    {activeWorkspace.name}
                  </h2>
                  {activeWorkspace.description && (
                    <p className="text-xs text-slate-500 dark:text-slate-400 mt-0.5">
                      {activeWorkspace.description}
                    </p>
                  )}
                </div>
                <span className="text-[11px] font-mono text-slate-400">
                  {page?.id === selectedId && !page.failed ? items.length : '—'} {ui('项资料', 'items')}
                </span>
              </div>

              <form
                onSubmit={handleAddNoteItem}
                className="archive-card p-4 space-y-2"
              >
                <textarea
                  rows={2}
                  disabled={busy}
                  aria-label={ui('研究笔记', 'Research note')}
                  value={noteInput}
                  onChange={(e) => updateDraft(e.target.value, quoteInput)}
                  placeholder={ui('添加研究批注或总结（Markdown）...', 'Add a research note or summary (Markdown)...')}
                  className="w-full px-2.5 py-1.5 rounded border border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-800 text-xs"
                />
                <div className="flex items-center gap-2">
                  <input
                    type="text"
                    disabled={busy}
                    aria-label={ui('摘录', 'Excerpt')}
                    value={quoteInput}
                    onChange={(e) => updateDraft(noteInput, e.target.value)}
                    placeholder={ui('摘录片段（可选）', 'Quoted excerpt (optional)')}
                    className="min-w-0 flex-1 px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 bg-slate-50 dark:bg-slate-800 text-xs"
                  />
                  <button
                    type="submit"
                    disabled={busy || (!quoteInput.trim() && !noteInput.trim())}
                    className="px-3 py-2 rounded-lg disabled:opacity-50 bg-blue-600 text-white text-xs font-medium hover:bg-blue-700"
                  >
                    {ui('添加条目', 'Add Item')}
                  </button>
                </div>
              </form>

              <div className="flex-1 overflow-y-auto space-y-2.5">
                {page?.id !== selectedId ? (
                  <p role="status" className="text-sm">{ui('正在读取资料…', 'Loading items…')}</p>
                ) : page.failed ? (
                  <button type="button" className="archive-link" onClick={() => setRevision(v => v + 1)}>{ui('读取失败，点击重试', 'Could not load items. Retry')}</button>
                ) : items.length === 0 ? (
                  <div className="p-8 text-center text-xs text-slate-400 border border-dashed border-slate-300 dark:border-slate-700 rounded-lg">
                    {ui('工作区暂无条目，可在上方添加笔记或从历史详情页收藏固定版本。', 'No items yet. Add a note above or pin a page version from History.')}
                  </div>
                ) : (
                  items.map((item) => (
                    <article
                      key={item.id}
                      className="archive-card p-4 space-y-2 break-words"
                    >
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex items-center gap-2 min-w-0">
                          <FileText className="w-3.5 h-3.5 text-slate-400 shrink-0" />
                          <span className="text-xs font-medium text-slate-800 dark:text-slate-100 truncate">
                            {item.title || item.url || ui('研究笔记', 'Research note')}
                          </span>
                        </div>
                        <div className="flex items-center gap-1.5 shrink-0">
                          {item.pinned_version_number != null && (
                            <span className="px-1.5 py-0.5 rounded bg-emerald-50 dark:bg-emerald-950/40 text-emerald-700 dark:text-emerald-300 text-[10px] font-mono">
                              v{item.pinned_version_number}
                            </span>
                          )}
                          {item.reference_status === 'url_deleted_version_pinned' && (
                            <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-amber-50 dark:bg-amber-950/40 text-amber-700 dark:text-amber-300 text-[10px]">
                              <AlertTriangle className="w-3 h-3" />
                              {ui('原记录已删，保留固定版本', 'Source deleted; pinned version intact')}
                            </span>
                          )}
                          {/* Deleted sources use SET NULL, so a row without references
                              can also be an intentionally standalone note. */}
                          {item.reference_status === 'reference_missing' && (
                            item.url_id == null && !item.url && !item.doc_uuid &&
                            item.pinned_version_id == null && !item.quote_anchor ? (
                              <span className="text-[11px] text-slate-500 dark:text-slate-400">
                                {ui('未关联来源', 'No linked source')}
                              </span>
                            ) : (
                            <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-rose-50 dark:bg-rose-950/40 text-rose-700 dark:text-rose-300 text-[10px]">
                              <AlertTriangle className="w-3 h-3" />
                              {ui('来源不可用', 'Source unavailable')}
                            </span>
                            )
                          )}
                        </div>
                      </div>
                      {item.url && (
                        <div className="flex items-center gap-1 text-[11px] text-slate-500 truncate">
                          <Link2 className="w-3 h-3 shrink-0" />
                          <span className="truncate">{item.url}</span>
                        </div>
                      )}
                      {item.quote_text && (
                        <blockquote className="pl-2.5 border-l-2 border-blue-400 text-xs italic text-slate-600 dark:text-slate-300">
                          {item.quote_text}
                        </blockquote>
                      )}
                      {item.note && (
                        <p className="text-xs text-slate-700 dark:text-slate-200 whitespace-pre-wrap">
                          {item.note}
                        </p>
                      )}
                    </article>
                  ))
                )}
              </div>
            </>
          )}
        </section>
      </div>
      {operation && (
        <div className="fixed inset-0 z-50 grid place-items-center bg-slate-950/50 p-4">
          <div ref={dialogRef} role="dialog" aria-modal="true" aria-labelledby="workspace-confirm" tabIndex={-1}
            className="archive-card w-full max-w-md max-h-[90vh] overflow-y-auto p-6 space-y-4 text-sm">
            <h2 id="workspace-confirm" className="archive-heading break-all">
              {operation.kind === 'merge' ? ui('合并工作区', 'Merge workspace') : ui('删除工作区', 'Delete workspace')} · {operation.source.name} (#{operation.source.id})
            </h2>
            <p className="leading-6">
              {operation.kind === 'merge'
                ? ui('所有条目将移到所选目标，原工作区将被删除。目标工作区的授权可能允许访问移入的资料。', 'All items will move to the destination and the source workspace will be deleted. Destination permissions may grant access to the moved items.')
                : ui('此工作区及其中的笔记、摘录和引用将被删除。', 'This workspace and its notes, excerpts and references will be deleted.')}
              {ui('原工作区的 MCP 授权会被撤销。此操作无法撤销。', ' Source MCP grants will be revoked. This cannot be undone.')}
            </p>
            {drafts[operation.source.id] && <p className="text-amber-700 dark:text-amber-300">{ui('此工作区还有未保存的草稿，继续会丢弃草稿。', 'Continuing discards the unsaved draft in this workspace.')}</p>}
            {operation.kind === 'merge' && (
              <label className="block">{ui('目标工作区', 'Destination workspace')}
                <select disabled={busy} value={targetId ?? ''} onChange={e => setTargetId(Number(e.target.value) || null)}
                  className="mt-2 w-full rounded-lg border border-slate-300 bg-white p-2 dark:border-slate-700 dark:bg-slate-800">
                  <option value="">{ui('请选择目标', 'Choose destination')}</option>
                  {workspaces.filter(ws => ws.id !== operation.source.id).map(ws => <option key={ws.id} value={ws.id}>{ws.name} (#{ws.id})</option>)}
                </select>
              </label>
            )}
            <div className="flex justify-end gap-3">
              <button type="button" disabled={busy} onClick={() => setOperation(null)} className="rounded-lg border border-slate-300 px-4 py-2 dark:border-slate-700">{ui('取消', 'Cancel')}</button>
              <button type="button" disabled={busy || (operation.kind === 'merge' && !target)}
                onClick={() => void confirmOperation()} className="rounded-lg bg-rose-600 px-4 py-2 text-white hover:bg-rose-700 disabled:opacity-50">
                {busy ? ui('处理中…', 'Working…') : operation.kind === 'merge' ? ui('确认合并', 'Confirm merge') : ui('确认删除', 'Confirm delete')}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
