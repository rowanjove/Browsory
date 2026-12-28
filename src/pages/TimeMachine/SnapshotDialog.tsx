import { useEffect, useState } from 'react';
import { createPortal } from 'react-dom';
import { Clock3, Plus, ShieldCheck, Trash2, X } from 'lucide-react';
import { tauriApi } from '../../services/tauri';
import { useAppStore } from '../../stores/useAppStore';
import { useDialogFocus } from '../../hooks/useDialogFocus';
import type { DocumentVersionDetail, DocumentVersionSummary, VisitDetail } from '../../types';
import { SnapshotEditor, SnapshotImage, button, primary } from './SnapshotEditor';
import { validatePng } from './capture';

type Props = {
  onClose: () => void;
  onChange?: () => void;
} & ({ visit: VisitDetail; page?: never } | { page: DocumentVersionSummary; visit?: never });

function SnapshotReader({ version }: { version: DocumentVersionSummary }) {
  const language = useAppStore(s => s.language);
  const ui = (zh: string, en: string) => language === 'en-US' ? en : zh;
  const [detail, setDetail] = useState<DocumentVersionDetail>();
  const [image, setImage] = useState<ArrayBuffer>();
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let active = true;
    async function read() {
      const data = await tauriApi.getDocumentVersion(version.id);
      if (!active) return;
      if (!data?.integrity_verified || data.summary.id !== version.id ||
          data.summary.doc_uuid !== version.doc_uuid || data.summary.content_sha256 !== version.content_sha256) {
        throw new Error('integrity');
      }
      if (data.assets.some(a => a.asset_name === 'snapshot.png')) {
        const bytes = await tauriApi.readSnapshotImage(version.id);
        if (!active) return;
        validatePng(bytes);
        setImage(bytes);
      }
      setDetail(data);
    }
    void read().catch(() => { if (active) setFailed(true); });
    return () => { active = false; };
  }, [version]);

  if (failed) return <p role="alert" className="p-6 text-rose-600">{ui('无法读取或校验此版本，请尝试其他版本或备份。', 'Cannot read or verify this snapshot. Try another version or backup.')}</p>;
  if (!detail) return <p role="status" className="p-6">{ui('正在校验快照…', 'Verifying snapshot…')}</p>;
  const method = version.capture_method;
  const source = method === 'web' ? ui('公开网页', 'Public page') : method === 'file' ? ui('本地文件', 'Local file')
    : method === 'screenshot' ? ui('截图', 'Screenshot') : method === 'clip' ? ui('手动剪藏', 'Manual clip') : ui('归档', 'Archive');
  return (
    <article className="mx-auto max-w-3xl select-text space-y-5 p-6">
      <header className="flex flex-wrap items-center gap-3 text-xs text-slate-500 dark:text-slate-400">
        <span className="flex items-center gap-1 text-emerald-700 dark:text-emerald-400"><ShieldCheck size={15} />{ui('已校验', 'Verified')}</span>
        <span>{source}</span>
        <time>{new Date(version.captured_at).toLocaleString(language)}</time>
      </header>
      {image && <SnapshotImage bytes={image} />}
      <div className="whitespace-pre-wrap break-words text-[15px] leading-7 text-slate-800 dark:text-slate-200">
        {detail.markdown_text || detail.plain_text || (!image && ui('此版本没有可读正文。', 'No readable text in this version.'))}
      </div>
    </article>
  );
}

export default function SnapshotDialog({ visit, page, onClose, onChange }: Props) {
  const language = useAppStore(s => s.language);
  const ui = (zh: string, en: string) => language === 'en-US' ? en : zh;
  const [versions, setVersions] = useState<DocumentVersionSummary[]>([]);
  const [selected, setSelected] = useState(0);
  const [editing, setEditing] = useState(false);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [revision, setRevision] = useState(0);
  const dialog = useDialogFocus<HTMLDivElement>({ isOpen: true, onClose });
  const source = visit ?? (page?.url_id ? { url_id: page.url_id, url: page.canonical_url, title: page.title } : null);
  const url = visit?.url ?? page?.canonical_url ?? '';
  const title = visit?.title || page?.title || url;
  const current = versions.find(v => v.id === selected);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setFailed(false);
    tauriApi.listDocumentVersions(visit?.url_id, page?.doc_uuid).then(items => {
      if (!active) return;
      setVersions(items);
      setSelected(items[0]?.id ?? 0);
      setEditing(!items.length && !!visit);
    }).catch(() => { if (active) setFailed(true); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [visit?.url_id, page?.doc_uuid, revision]);

  function saved(item: DocumentVersionSummary) {
    setVersions(prev => [item, ...prev]);
    setSelected(item.id);
    setEditing(false);
    onChange?.();
  }

  async function remove() {
    if (!current || deleting || !window.confirm(ui(
      '永久删除这个版本及其截图？工作区中对此版本的固定引用也会失效。',
      'Permanently delete this version and its screenshot? Workspace references to it will be lost.'
    ))) return;
    setDeleting(true);
    try {
      if (!await tauriApi.deleteDocumentVersion(current.id)) throw new Error('delete');
      const remaining = versions.filter(v => v.id !== current.id);
      setVersions(remaining);
      setSelected(remaining[0]?.id ?? 0);
      onChange?.();
      if (!remaining.length) onClose();
    } catch {
      setFailed(true);
    } finally {
      setDeleting(false);
    }
  }

  return createPortal(
    <div className="fixed inset-0 z-[100] grid place-items-center bg-slate-950/45 p-6">
      <div ref={dialog} tabIndex={-1} role="dialog" aria-modal="true" aria-labelledby="snapshot-heading"
        className="flex h-[86vh] w-full max-w-5xl flex-col overflow-hidden rounded-2xl bg-white text-sm text-slate-900 shadow-2xl outline-none dark:bg-slate-900 dark:text-slate-100">
        <div className="flex shrink-0 items-start gap-4 border-b border-slate-200 p-5 dark:border-slate-700">
          <div className="min-w-0 flex-1 space-y-1">
            <div className="flex items-center gap-2 text-xs text-blue-600 dark:text-blue-400">
              <Clock3 size={15} />{ui('网页时光机', 'Time Machine')}
              {visit && <span className="text-slate-500 dark:text-slate-400">{ui('访问于 ', 'Visited ')}{new Date(visit.visit_time).toLocaleString(language)}</span>}
            </div>
            <h2 id="snapshot-heading" className="truncate text-lg font-semibold" title={title}>{title}</h2>
            <p className="max-h-16 select-text overflow-auto break-all text-xs text-slate-500 dark:text-slate-400">{url}</p>
          </div>
          <button type="button" className={button} aria-label={ui('关闭', 'Close')} onClick={onClose}><X size={17} /></button>
        </div>
        {loading ? <p role="status" className="p-6">{ui('读取中…', 'Loading…')}</p> : failed ?
          <div role="alert" className="space-x-3 p-6">{ui('操作失败', 'Action failed')}
            <button type="button" className={button} onClick={() => setRevision(n => n + 1)}>{ui('重新读取', 'Reload')}</button>
          </div> :
          <div className="flex min-h-0 flex-1">
            {!editing && <aside className="w-52 shrink-0 space-y-3 overflow-auto border-r border-slate-200 bg-slate-50 p-3 dark:border-slate-700 dark:bg-slate-950/40">
              {source && <button type="button" disabled={deleting} className={primary + ' w-full'} onClick={() => setEditing(true)}>
                <Plus size={15} />{ui('保存新快照', 'New snapshot')}
              </button>}
              <p className="px-2 text-xs text-slate-500 dark:text-slate-400">{ui('保存时间', 'Saved on')} · {versions.length}</p>
              <div className="space-y-1">
                {versions.map(v => (
                  <button type="button" key={v.id} disabled={deleting} aria-pressed={selected === v.id} onClick={() => setSelected(v.id)}
                    className="block w-full rounded-lg p-2 text-left hover:bg-slate-200 aria-pressed:bg-blue-100 aria-pressed:text-blue-800 dark:hover:bg-slate-800 dark:aria-pressed:bg-blue-950 dark:aria-pressed:text-blue-200">
                    <span className="block text-xs font-semibold">v{v.version_number}</span>
                    <span className="text-xs">{new Date(v.captured_at).toLocaleString(language)}</span>
                  </button>
                ))}
              </div>
            </aside>}
            <section key={editing ? 'editor' : selected} className="min-w-0 flex-1 overflow-auto">
              {editing && source ? <SnapshotEditor visit={source} saved={saved} cancel={() => current ? setEditing(false) : onClose()} />
                : current ? <>
                  <SnapshotReader version={current} />
                  <div className="mx-auto max-w-3xl p-6 text-right">
                    <button type="button" disabled={deleting} className={button + ' text-rose-600 dark:text-rose-400'} onClick={() => void remove()}>
                      <Trash2 size={14} />{ui('删除此版本', 'Delete this version')}
                    </button>
                  </div>
                </> : <p className="p-6">{ui('快照已不可用。', 'Snapshot no longer available.')}</p>}
            </section>
          </div>}
      </div>
    </div>,
    document.body
  );
}
