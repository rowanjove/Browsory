import React, { useEffect, useState } from 'react';
import {
  ArrowRight, CalendarDays, Clock3, Compass, ExternalLink, Eye, EyeOff, History, Layers,
  Search, Star, Tags, CalendarRange, ChevronRight,
} from 'lucide-react';
import { tauriApi } from '../../services/tauri';
import { openWebPage } from '../../services/openWebPage';
import { useAppStore } from '../../stores/useAppStore';
import { useSecurityStore } from '../../stores/useSecurityStore';
import { useHistoryStore } from '../../stores/useHistoryStore';
import { formatDurationCompact, formatRelativeTimestamp } from '../../utils/formatters';

const HOME_HIDDEN = 'browsory_home_hidden';
const loadRecent = async () => (await tauriApi.getHistoryPage({ limit: 6, sort_by: 'time_desc' })).items.slice(0, 6);
const loadSessions = async () => (await tauriApi.getResearchSessions(7, 3) ?? []).slice(0, 3);
const loadTopics = async () => (await tauriApi.getAllTopics() ?? []).slice(0, 8);
const loadAnniversaries = async () => (await tauriApi.getOnThisDay(undefined, undefined, 1, 3)).items.slice(0, 3);
const loadToday = () => {
  const today = new Date();
  const startTime = today.setHours(0, 0, 0, 0);
  const endTime = today.setDate(today.getDate() + 1) - 1;
  return tauriApi.getAnalytics({ startTime, endTime, summaryOnly: true });
};

// A slow or unavailable widget must not hold back search or other results.
function useHomeData<T>(load: () => Promise<T>, revision: number, enabled = true) {
  const [data, setData] = useState<T>();
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let active = true;
    setData(undefined);
    setFailed(false);
    if (!enabled) return;
    void Promise.resolve().then(() => {
      if (!active) return;
      return load().then(value => { if (active) setData(value); });
    }).catch(() => { if (active) setFailed(true); });
    return () => { active = false; };
  }, [load, revision, enabled]);
  return { data, failed };
}

const Landscape = () => (
  <svg aria-hidden="true" className="pointer-events-none absolute right-0 top-0 h-full w-full" viewBox="0 0 1000 220" preserveAspectRatio="xMaxYMid slice">
    <defs>
      <linearGradient id="horizon" x1="0" x2="1" y1="0" y2="0.2">
        <stop stopColor="#142b54" /><stop offset=".55" stopColor="#22498b" /><stop offset="1" stopColor="#628dda" />
      </linearGradient>
      <linearGradient id="sun" x1="0" x2="0" y1="0" y2="1">
        <stop stopColor="#fff6d5" /><stop offset="1" stopColor="#ffc99c" />
      </linearGradient>
    </defs>
    <path fill="url(#horizon)" d="M0 0h1000v220H0z" />
    <g fill="none" stroke="#fff" strokeOpacity=".14">
      {[62, 98, 145, 205, 278].map(r => <circle key={r} cx="838" cy="70" r={r} />)}
    </g>
    <circle cx="838" cy="70" r="36" fill="url(#sun)" />
    <path fill="#87ace7" d="M430 208 680 97 734 107 812 61 868 88 923 43 1000 69V220H430Z" />
    <path fill="#4977bd" d="M340 220 648 137 762 87 850 120 963 57 1000 70V220Z" />
    <path fill="#2c599a" d="M400 220 692 142 812 116 875 90 938 100 1000 77V220Z" />
    <path fill="#183970" d="M400 220 748 171 870 148 1000 103V220Z" />
    <g fill="#fff" opacity=".75">
      <circle cx="580" cy="57" r="2" /><circle cx="688" cy="28" r="1.5" /><circle cx="960" cy="23" r="2" />
      <path d="M740 37h10m-5-5v10M625 80h8m-4-4v8" stroke="#fff" strokeWidth="1.5" />
    </g>
  </svg>
);

const marks = [
  'bg-blue-50 text-blue-700 dark:bg-blue-950 dark:text-blue-300',
  'bg-teal-50 text-teal-700 dark:bg-teal-950 dark:text-teal-300',
  'bg-violet-50 text-violet-700 dark:bg-violet-950 dark:text-violet-300',
  'bg-amber-50 text-amber-800 dark:bg-amber-950 dark:text-amber-300',
];

export const RecallHomePage: React.FC = () => {
  const { setCurrentTab, language, t, showToast } = useAppStore();
  const ui = (zh: string, en: string) => language === 'en-US' ? en : zh;
  const [query, setQuery] = useState('');
  const [retry, setRetry] = useState(0);
  const [hidden, setHidden] = useState(() => {
    try { return localStorage.getItem(HOME_HIDDEN) === '1'; }
    catch { return true; }
  });
  const toggleActivity = () => {
    setHidden(!hidden);
    try { localStorage.setItem(HOME_HIDDEN, hidden ? '0' : '1'); }
    catch { showToast(ui('未能保存首页显示偏好，此设置仅本次有效。', 'Could not save the preference. This change applies only to this view.'), 'warning'); }
  };
  const syncedAt = useSecurityStore(state => state.lastSyncCount > 0 ? state.lastSyncTime : null);
  const revision = (syncedAt ?? 0) + retry;
  const recent = useHomeData(loadRecent, revision, !hidden);
  const today = useHomeData(loadToday, revision);
  const sessions = useHomeData(loadSessions, revision, !hidden);
  const topics = useHomeData(loadTopics, revision, !hidden);
  const anniversaries = useHomeData(loadAnniversaries, revision, !hidden);
  const error = [today, recent, sessions, topics, anniversaries].some(section => section.failed);
  const now = new Date();
  const hour = now.getHours();
  const greeting = hour >= 5 && hour < 12 ? ui('早上好', 'Good morning')
    : hour >= 12 && hour < 19 ? ui('下午好', 'Good afternoon') : ui('晚上好', 'Good evening');

  const browse = (keyword = '', preset: 'today' | 'last7Days' | 'favorites' | 'all' = 'all') => {
    useHistoryStore.getState().searchArchive(keyword, preset);
    setCurrentTab('history');
  };
  const hint = (failed: boolean, empty?: string) => (
    <p className="py-3 text-[13px] leading-6 text-slate-600 dark:text-slate-400">
      {failed ? ui('暂时无法加载', 'Unavailable') : empty ?? t('history.loading')}
    </p>
  );

  return (
    <div className="recall-home h-full overflow-y-auto bg-slate-50 dark:bg-slate-950">
      <div className="mx-auto max-w-[1160px] space-y-5 px-5 py-6 lg:px-8 lg:py-8">
        <header data-tauri-drag-region="deep" className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-baseline gap-3">
            <h1 className="text-xl font-bold tracking-tight">{t('nav.home')}</h1>
            <span className="text-xs text-slate-600 dark:text-slate-400">{now.toLocaleDateString(language, { month: 'long', day: 'numeric', weekday: 'short' })}</span>
          </div>
          <div className="flex flex-wrap items-center gap-4 text-[13px] text-slate-600 dark:text-slate-300 tabular-nums">
            <span className="flex items-center gap-1.5"><Clock3 size={15} className="text-blue-500" />{ui('今日访问', 'Visits today')} <strong>{today.data?.total_visits.toLocaleString(language) ?? '—'}</strong></span>
            <span className="flex items-center gap-1.5"><Compass size={15} className="text-teal-600 dark:text-teal-400" />{ui('站点', 'Sites')} <strong>{today.data?.unique_domains.toLocaleString(language) ?? '—'}</strong></span>
            <button type="button" onClick={toggleActivity}
              className="inline-flex items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs hover:text-blue-700 dark:border-slate-700 dark:bg-slate-900 dark:hover:text-blue-300">
              {hidden ? <Eye size={14} /> : <EyeOff size={14} />}
              {hidden ? ui('显示动态', 'Show activity') : ui('隐藏动态', 'Hide activity')}
            </button>
          </div>
        </header>

        <section className="relative isolate overflow-hidden rounded-[22px] bg-[#142b54] text-white">
          <Landscape />
          <div className="relative bg-gradient-to-r from-[#142b54]/80 via-[#142b54]/20 to-transparent p-5 sm:px-8 sm:py-6">
            <h2 className="mb-5 text-2xl font-semibold tracking-tight">{greeting}</h2>
            <form role="search" onSubmit={e => { e.preventDefault(); browse(query); }}
              className="flex items-center gap-3 rounded-xl bg-white p-1.5 pl-4 text-slate-900 shadow-lg focus-within:ring-4 focus-within:ring-blue-300/70">
              <Search size={19} className="shrink-0 text-slate-500" />
              <input value={query} onChange={e => setQuery(e.target.value)} aria-label={t('history.searchPlaceholder')}
                placeholder={ui('搜索网页标题、网址或关键词', 'Search titles, URLs or keywords')}
                className="min-w-0 flex-1 bg-transparent py-2 text-[15px] outline-none placeholder:text-slate-500" />
              <button type="submit" className="flex items-center gap-2 rounded-lg bg-blue-600 px-4 py-2.5 text-sm font-medium text-white hover:bg-blue-700">
                {ui('搜索', 'Search')} <ArrowRight size={16} />
              </button>
            </form>
            <div className="mt-4 flex flex-wrap items-center gap-x-5 gap-y-2 text-[13px]">
              <button className="flex items-center gap-1.5 hover:underline" onClick={() => browse('', 'today')}><CalendarDays size={15} />{t('history.timeRange.today')}</button>
              <button className="flex items-center gap-1.5 hover:underline" onClick={() => browse('', 'last7Days')}><CalendarRange size={15} />{t('history.timeRange.last7Days')}</button>
              <button className="flex items-center gap-1.5 hover:underline" onClick={() => browse('', 'favorites')}><Star size={15} />{ui('我的收藏', 'Favorites')}</button>
            </div>
          </div>
        </section>

        {error && <div role="status" className="flex justify-between gap-3 rounded-xl bg-amber-50 p-3 text-sm text-amber-900 dark:bg-amber-950 dark:text-amber-200">
          {ui('部分内容加载失败，仍可搜索历史记录。', 'Some sections failed to load. Search is still available.')}
          <button className="underline" onClick={() => setRetry(v => v + 1)}>{t('common.retry')}</button>
        </div>}

        {hidden ? (
          <div className="flex items-center justify-center gap-2 py-8 text-sm text-slate-500 dark:text-slate-400" role="status">
            <EyeOff size={16} />
            {ui('首页动态已隐藏，仍可搜索历史记录。', 'Activity is hidden. You can still search your history.')}
          </div>
        ) : (
          <div className="grid items-start gap-5 min-[900px]:grid-cols-[minmax(0,1.7fr)_minmax(270px,1fr)]">
            <section className="archive-card px-5 py-4">
              <div className="mb-2 flex items-center justify-between">
                <h2 className="archive-heading"><History size={17} className="text-blue-600 dark:text-blue-400" />{ui('最近访问', 'Recent visits')}</h2>
                <button className="archive-link" onClick={() => browse()}>{ui('查看全部', 'View all')} <ArrowRight size={14} /></button>
              </div>
              {!recent.data ? hint(recent.failed) : !recent.data.length ? (
                <div className="py-8 text-center">
                  {hint(false, ui('还没有浏览记录。添加数据源后，最近访问的网页会显示在这里。', 'Add a browser or import history to see recent pages here.'))}
                  <button className="archive-link mx-auto" onClick={() => setCurrentTab('sources')}>{ui('添加数据源', 'Add a source')} <ArrowRight size={14} /></button>
                </div>
              ) : recent.data.map(item => {
                const name = item.domain?.replace(/^www\./, '') || '·';
                return (
                  <button key={item.id} type="button" title={item.url} onClick={() => {
                    browse();
                    void useHistoryStore.getState().openDetail(item.id);
                  }} className="group flex w-full items-center gap-3 border-b border-slate-100 py-3 text-left last:border-0 dark:border-slate-800">
                    <span aria-hidden="true" className={`grid size-9 shrink-0 place-items-center rounded-xl text-base font-semibold uppercase ${marks[name.charCodeAt(0) % marks.length]}`}>{name[0]}</span>
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-sm font-medium group-hover:text-blue-600 dark:group-hover:text-blue-300">{item.title || item.url}</span>
                      <span className="mt-0.5 block truncate text-xs text-slate-500 dark:text-slate-400">{name} · <span className="capitalize">{item.browser}</span></span>
                    </span>
                    <span className="shrink-0 text-xs text-slate-500 dark:text-slate-400">{formatRelativeTimestamp(item.visit_time, language, t('history.unknownTime'))}</span>
                  </button>
                );
              })}
            </section>
            <div className="archive-card divide-y divide-slate-100 px-5 dark:divide-slate-800">
              <section className="py-4">
                <h2 className="archive-heading"><Layers size={17} className="text-blue-600 dark:text-blue-400" />{ui('近期会话', 'Recent sessions')}</h2>
                {!sessions.data ? hint(sessions.failed) : !sessions.data.length
                  ? hint(false, ui('近 7 天没有连续浏览会话。', 'No browsing sessions in the last 7 days.'))
                  : sessions.data.map(session => (
                    <button key={session.session_id} title={ui('查找该站点的访问记录', 'Find visits to this site')}
                      onClick={() => browse(session.dominant_domain ? 'site:' + session.dominant_domain : session.sample_title, 'last7Days')}
                      className="mt-3 flex w-full items-center gap-2 text-left hover:text-blue-600 dark:hover:text-blue-300">
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-[13px] font-medium">{session.sample_title || session.dominant_domain}</span>
                        <span className="block truncate text-xs text-slate-500 dark:text-slate-400">{session.dominant_domain} · {session.visit_count} {ui('页', 'pages')} · {formatDurationCompact(session.duration_secs, language)}</span>
                      </span>
                      <ChevronRight size={14} />
                    </button>
                  ))}
                <button className="archive-link mt-1" onClick={() => setCurrentTab('analytics')}>{ui('查看数据洞察', 'Explore analytics')} <ArrowRight size={14} /></button>
              </section>
              <section className="py-4">
                <h2 className="archive-heading"><Tags size={17} className="text-teal-600 dark:text-teal-400" />{ui('关注主题', 'Topics')}</h2>
                {!topics.data ? hint(topics.failed) : !topics.data.length ? hint(false, ui('暂无可用主题。', 'No topics yet.')) :
                  <div className="mt-3 flex flex-wrap gap-2">{topics.data.map(topic => (
                    <button key={topic.id} title={topic.category} onClick={() => browse(topic.name)} className="max-w-full truncate rounded-lg bg-slate-100 px-2.5 py-1.5 text-xs hover:text-blue-600 dark:bg-slate-800 dark:hover:text-blue-300">{topic.name}</button>
                  ))}</div>}
              </section>
              <section className="py-4">
                <h2 className="archive-heading"><CalendarDays size={17} className="text-amber-600 dark:text-amber-400" />{ui('那年今日', 'On this day')}</h2>
                {!anniversaries.data ? hint(anniversaries.failed) : !anniversaries.data.length ? hint(false, ui('往年今天没有访问记录。', 'No visits on this day in past years.')) :
                  anniversaries.data.map(item => (
                    <button key={item.id} title={item.url} onClick={() => openWebPage(item.url)}
                      className="mt-3 flex w-full items-center gap-2 text-left text-[13px] hover:text-blue-600 dark:hover:text-blue-300">
                      <span className="text-xs text-slate-500 dark:text-slate-400">{new Date(item.visit_time).getFullYear()}</span>
                      <span className="flex-1 truncate">{item.title || item.url}</span><ExternalLink size={14} />
                    </button>
                  ))}
              </section>
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
