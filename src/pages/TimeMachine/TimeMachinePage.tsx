import { useEffect, useState } from 'react';
import { ArrowRight, Clock3, FileText, Image, Search } from 'lucide-react';
import { tauriApi } from '../../services/tauri';
import { useAppStore } from '../../stores/useAppStore';
import type { DocumentVersionSummary } from '../../types';
import SnapshotDialog from './SnapshotDialog';
import { button, primary } from './SnapshotEditor';

const PAGE_SIZE = 50;

export default function TimeMachinePage() {
  const { language, setCurrentTab, t } = useAppStore();
  const ui = (zh: string, en: string) => language === 'en-US' ? en : zh;
  const [query, setQuery] = useState('');
  const [offset, setOffset] = useState(0);
  const [revision, setRevision] = useState(0);
  const [pages, setPages] = useState<DocumentVersionSummary[]>();
  const [selected, setSelected] = useState<DocumentVersionSummary>();
  const [error, setError] = useState(false);

  useEffect(() => {
    let active = true;
    setPages(undefined);
    setError(false);
    const timer = window.setTimeout(() => {
      tauriApi.listSnapshotCatalog(query, offset).then(result => {
        if (!active) return;
        if (!result.length && offset) setOffset(Math.max(0, offset - PAGE_SIZE));
        else setPages(result);
      }).catch(() => { if (active) setError(true); });
    }, query ? 200 : 0);
    return () => { active = false; window.clearTimeout(timer); };
  }, [query, offset, revision]);

  const search = ui('搜索标题或网址', 'Search title or URL');
  return (
    <div className="flex min-h-0 flex-1 flex-col bg-slate-50 dark:bg-slate-950">
      <header className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 bg-white px-6 py-4 dark:border-slate-800 dark:bg-slate-900">
        <div className="flex items-center gap-3">
          <Clock3 size={21} className="text-blue-600 dark:text-blue-400" />
          <div>
            <h1 className="text-base font-semibold">{t('nav.timeMachine')}</h1>
            <p className="text-xs text-slate-500 dark:text-slate-400">{ui('按最近保存时间排序，离线回看每个版本。', 'Revisit saved versions offline, newest first.')}</p>
          </div>
        </div>
        <label className="flex items-center gap-2 rounded-lg border border-slate-200 px-3 py-2 focus-within:ring-2 dark:border-slate-700">
          <Search size={15} />
          <input type="search" className="w-48 bg-transparent text-sm outline-none" aria-label={search}
            placeholder={search} value={query} onChange={event => { setQuery(event.target.value); setOffset(0); }} />
        </label>
      </header>
      <div className="min-h-0 flex-1 overflow-auto p-6">
        <div className="mx-auto max-w-4xl space-y-4 text-sm">
          {error ? <div role="alert">{ui('读取快照失败。', 'Could not load snapshots. ')}
            <button className={button} onClick={() => setRevision(n => n + 1)}>{t('common.retry')}</button>
          </div> : !pages ? <p role="status">{t('history.loading')}</p> :
          !pages.length && query ? <p>{ui('没有匹配的网页。', 'No matching pages.')}</p> : <>
            <div className={'flex items-center gap-4 ' + (pages.length ? 'justify-between' : 'flex-col py-20 text-center')}>
              {!pages.length && <Clock3 size={44} className="text-blue-500" />}
              <p className="max-w-lg leading-6 text-slate-600 dark:text-slate-300">
                {ui('在「浏览足迹」中点开一条记录，选择「网页时光机」保存正文或截图。', 'Open a visit in History and choose Time Machine to save text or a screenshot.')}
              </p>
              <button className={primary + ' shrink-0'} onClick={() => setCurrentTab('history')}>{ui('浏览足迹', 'History')}<ArrowRight size={15} /></button>
            </div>
            {!!pages.length && <div className="divide-y divide-slate-100 overflow-hidden rounded-xl border border-slate-200 bg-white dark:divide-slate-800 dark:border-slate-800 dark:bg-slate-900">
              {pages.slice(0, PAGE_SIZE).map(page => {
                const Icon = page.asset_count ? Image : FileText;
                return <button key={page.doc_uuid} type="button" onClick={() => setSelected(page)}
                  className="flex w-full items-center gap-4 p-4 text-left hover:bg-blue-50 focus-visible:ring-2 focus-visible:ring-inset dark:hover:bg-slate-800">
                  <Icon size={19} className="shrink-0 text-blue-500" />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate font-medium">{page.title || page.canonical_url}</span>
                    <span className="mt-1 block truncate text-xs text-slate-500 dark:text-slate-400">{page.canonical_url}</span>
                  </span>
                  <span className="shrink-0 text-right text-xs text-slate-500 dark:text-slate-400">
                    <span className="block font-medium text-blue-600 dark:text-blue-400">v{page.version_number}</span>
                    <time>{new Date(page.captured_at).toLocaleString(language)}</time>
                  </span>
                </button>;
              })}
            </div>}
            {(offset > 0 || pages.length > PAGE_SIZE) && <div className="flex items-center justify-center gap-4">
              <button className={button} disabled={!offset} onClick={() => setOffset(offset - PAGE_SIZE)}>{ui('上一页', 'Previous')}</button>
              {offset / PAGE_SIZE + 1}
              <button className={button} disabled={pages.length <= PAGE_SIZE} onClick={() => setOffset(offset + PAGE_SIZE)}>{ui('下一页', 'Next')}</button>
            </div>}
          </>}
        </div>
      </div>
      {selected && <SnapshotDialog page={selected} onClose={() => setSelected(undefined)} onChange={() => setRevision(n => n + 1)} />}
    </div>
  );
}
