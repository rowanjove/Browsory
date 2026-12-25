import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import vm from 'node:vm';
import test from 'node:test';
import ts from 'typescript';

const require = createRequire(import.meta.url);
const root = new URL('../', import.meta.url);

function loadModule(path, dependencies) {
  const source = readFileSync(new URL(path, root), 'utf8');
  const { outputText } = ts.transpileModule(source, {
    fileName: path,
    compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true },
  });
  const exports = {};
  vm.runInNewContext(outputText, {
    exports,
    require: (id) => dependencies[id] ?? require(id),
    console: { info() {}, error() {}, warn() {} },
    setTimeout,
  }, { filename: path });
  return exports;
}

function loadStore(api) {
  const source = readFileSync(new URL('src/stores/useHistoryStore.ts', root), 'utf8');
  const { outputText } = ts.transpileModule(source, {
    fileName: 'src/stores/useHistoryStore.ts',
    compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true },
  });
  const exports = {};
  vm.runInNewContext(outputText, {
    exports,
    require: (id) => id === '../services/tauri' ? { tauriApi: api } : require(id),
    console: { info() {}, error() {}, warn() {} },
    setTimeout,
  }, { filename: 'src/stores/useHistoryStore.ts' });
  return exports.useHistoryStore;
}

const item = (id) => ({
  id,
  url_id: id,
  url: `https://example.test/${id}`,
  title: `item ${id}`,
  domain: 'example.test',
  visit_time: id,
  browser: 'test',
  profile: 'default',
  visit_duration: 0,
  visit_count: 1,
  is_favorite: false,
});

test('history filters use saved archive sources without discovering live browsers', async () => {
  let discoveries = 0;
  let reads = 0;
  const store = loadStore({
    async scanBrowsers() {
      discoveries++;
      return [{ browser: 'chrome', profile_name: 'Unbound Profile' }];
    },
    async listHistoryFilterSources() {
      reads++;
      return [
        { browser: 'firefox', profile: 'saved.default' },
        { browser: 'firefox', profile: 'saved.work' },
      ];
    },
  });
  await store.getState().loadFilterOptions();
  assert.equal(discoveries, 0);
  assert.equal(reads, 1);
  assert.deepEqual(Array.from(store.getState().availableBrowserIds), ['firefox']);
  assert.deepEqual(Array.from(store.getState().availableProfiles), ['saved.default', 'saved.work']);
});

test('late filter sources cannot replace newer results or survive a session change', async () => {
  const pending = [];
  const store = loadStore({
    listHistoryFilterSources: () => new Promise((resolve) => { pending.push(resolve); }),
  });
  const older = store.getState().loadFilterOptions(true);
  const newer = store.getState().loadFilterOptions(true);
  pending[1]([{ browser: 'firefox', profile: 'Current' }]);
  await newer;
  pending[0]([{ browser: 'chrome', profile: 'Superseded' }]);
  await older;
  assert.deepEqual(Array.from(store.getState().availableProfiles), ['Current']);

  const beforeLock = store.getState().loadFilterOptions(true);
  store.getState().invalidateSession();
  pending[2]([{ browser: 'chrome', profile: 'Previous session' }]);
  await beforeLock;
  assert.deepEqual(Array.from(store.getState().availableProfiles), []);
});

test('deletion uses the start snapshot and preserves a selection made while waiting', async () => {
  let requestedIds;
  let resolveDelete;
  const store = loadStore({
    deleteVisits(ids) {
      requestedIds = ids;
      return new Promise((resolve) => { resolveDelete = resolve; });
    },
  });
  store.setState({ items: [item(1), item(2)], selectedIds: new Set([1]) });
  const pending = store.getState().deleteSelected();
  store.getState().toggleSelectId(2);
  resolveDelete(1);
  assert.equal(await pending, 1);
  assert.deepEqual(Array.from(requestedIds), [1]);
  assert.deepEqual(store.getState().items.map((entry) => entry.id), [2]);
  assert.deepEqual([...store.getState().selectedIds], [2]);
  assert.equal(store.getState().isDeleting, false);
});

test('a failed page load pauses pagination until an explicit retry', async () => {
  let calls = 0;
  const store = loadStore({
    getHistoryPage: async () => {
      calls += 1;
      if (calls === 1) throw new Error('temporary backend failure');
      return { items: [item(2)], next_cursor_time: null, next_cursor_id: null, has_more: false };
    },
  });
  await store.getState().fetchHistory(true);
  assert.equal(store.getState().isLoading, false);
  assert.equal(store.getState().hasMore, false);
  assert.equal(store.getState().historyError, 'temporary backend failure');
  await store.getState().fetchHistory(true);
  assert.deepEqual(store.getState().items.map((entry) => entry.id), [2]);
  assert.equal(store.getState().historyError, null);
});

test('detail null and errors clear old content and settle loading state', async () => {
  const resolvers = [];
  const store = loadStore({
    getVisitDetail: () => new Promise((resolve, reject) => resolvers.push({ resolve, reject })),
  });
  const first = store.getState().openDetail(1);
  const second = store.getState().openDetail(2);
  resolvers[0].resolve({ ...item(1), nearby_visits: [], tags: [] });
  await first;
  assert.equal(store.getState().detailData, null);
  assert.equal(store.getState().isLoadingDetail, true);
  resolvers[1].resolve(null);
  await second;
  assert.equal(store.getState().isLoadingDetail, false);
  assert.equal(store.getState().detailData, null);
  assert.equal(store.getState().detailError, '未找到该历史记录');

  const failed = store.getState().openDetail(3);
  resolvers[2].reject(new Error('detail unavailable'));
  await failed;
  assert.equal(store.getState().isLoadingDetail, false);
  assert.equal(store.getState().detailData, null);
  assert.equal(store.getState().detailError, 'detail unavailable');
});

test('smart collections persist date state and reject invalid legacy custom ranges', async () => {
  let created;
  const store = loadStore({
    createSmartCollection: async (name, query, filterJson) => {
      created = { id: 7, name, query, filter_json: filterJson, created_at: 1 };
      return created;
    },
    getHistoryPage: async () => ({ items: [], next_cursor_time: null, next_cursor_id: null, has_more: false }),
  });
  store.setState({
    search: 'docs',
    timeRange: 'custom',
    customStartTime: 1000,
    customEndTime: 2000,
    selectedDate: '2025-03-08',
    selectedBrowsers: ['chrome'],
  });
  const saved = await store.getState().saveCurrentAsCollection('saved dates');
  const savedFilter = JSON.parse(created.filter_json);
  assert.equal(savedFilter.version, 2);
  assert.equal(savedFilter.customStartTime, 1000);
  assert.equal(savedFilter.customEndTime, 2000);
  assert.equal(savedFilter.selectedDate, '2025-03-08');

  store.setState({ customStartTime: 9000, customEndTime: 9999, selectedDate: null, timeRange: 'all' });
  store.getState().applyCollection(saved);
  assert.equal(store.getState().customStartTime, 1000);
  assert.equal(store.getState().customEndTime, 2000);
  assert.equal(store.getState().selectedDate, '2025-03-08');

  store.getState().applyCollection({
    id: 8,
    name: 'old invalid',
    query: '',
    filter_json: JSON.stringify({ version: 1, timeRange: 'custom' }),
    created_at: 1,
  });
  assert.equal(store.getState().timeRange, 'all');
  assert.equal(store.getState().customStartTime, null);
  assert.equal(store.getState().customEndTime, null);
});

test('pagination forwards and clears the optional sort cursor', async () => {
  const filters = [];
  let page = 0;
  const store = loadStore({
    getHistoryPage: async (filter) => {
      filters.push(filter);
      page += 1;
      return page === 1
        ? { items: [item(1)], next_cursor_time: 10, next_cursor_id: 1, next_cursor_sort_value: 12, has_more: true }
        : { items: [item(2)], next_cursor_time: null, next_cursor_id: null, has_more: false };
    },
  });
  await store.getState().fetchHistory(true);
  await store.getState().fetchHistory(false);
  assert.equal(filters[1].cursor_sort_value, 12);
  assert.equal(store.getState().cursorSortValue, null);
});

test('selected dates use local calendar boundaries and calendar stepping', async () => {
  const filters = [];
  const store = loadStore({
    getHistoryPage: async (filter) => {
      filters.push(filter);
      return { items: [], next_cursor_time: null, next_cursor_id: null, has_more: false };
    },
  });
  store.setState({ selectedDate: '2024-03-10' });
  await store.getState().fetchHistory(true);
  const start = new Date(2024, 2, 10, 0, 0, 0, 0).getTime();
  const end = new Date(2024, 2, 11, 0, 0, 0, -1).getTime();
  assert.equal(filters[0].start_time, start);
  assert.equal(filters[0].end_time, end);

  store.getState().goToNextDay();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(store.getState().selectedDate, '2024-03-11');
});

test('HistoryDetailDrawer clears stale variant preview token when unchecking variants fails to refresh', async () => {
  const React = (await import('react')).default;
  const states = [];
  const refs = [];
  let stateCursor = 0;
  let refCursor = 0;
  const committedTokens = [];
  let previewCalls = 0;

  const detailData = {
    id: 101,
    url_id: 77,
    visit_time: Date.now(),
    title: 'Sample Doc',
    url: 'https://docs.example/page?utm=a',
    domain: 'docs.example',
    browser: 'chrome',
    profile: 'Default',
    source_visit_id: 1,
    transition: 0,
    from_visit: 0,
    visit_duration: 0,
    event_hash: 'evt-101',
    imported_at: Date.now(),
    history_path: 'synthetic',
    is_favorite: false,
    tags: [],
    total_url_visits: 1,
    first_visit_time: Date.now(),
    last_visit_time: Date.now(),
    nearby_visits: [],
  };

  const mockTauriApi = {
    getLinkHealth: async () => null,
    previewForget: async (urlId, includeVariants) => {
      previewCalls += 1;
      if (previewCalls === 1) {
        assert.equal(includeVariants, false);
        return {
          preview_token: 'tok-single-1',
          url_id: urlId,
          url: detailData.url,
          include_variants: false,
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
          delete_retained_references: true,
          expires_at: Date.now() + 300_000,
        };
      }
      if (previewCalls === 2) {
        assert.equal(includeVariants, true);
        return {
          preview_token: 'tok-variants-2',
          url_id: urlId,
          url: detailData.url,
          include_variants: true,
          url_count: 2,
          visit_count: 2,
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
          delete_retained_references: true,
          expires_at: Date.now() + 300_000,
        };
      }
      assert.equal(includeVariants, false);
      throw new Error('Synthetic preview refresh failure');
    },
    commitForget: async (token) => {
      committedTokens.push(token);
      return {
        urls_deleted: 2,
        visits_deleted: 2,
        exclusions_recorded: 2,
        archives_deleted: 0,
        embeddings_deleted: 0,
      };
    },
  };

  const { createRequestSequence } = loadModule('src/services/requestSequence.ts', {});
  const { HistoryDetailDrawer } = loadModule('src/components/DetailPanel/HistoryDetailDrawer.tsx', {
    react: {
      ...React,
      useState: (initial) => {
        const idx = stateCursor++;
        if (!(idx in states)) states[idx] = typeof initial === 'function' ? initial() : initial;
        return [
          states[idx],
          (next) => {
            states[idx] = typeof next === 'function' ? next(states[idx]) : next;
          },
        ];
      },
      useEffect: () => {},
      useRef: (initial) => {
        const idx = refCursor++;
        if (!(idx in refs)) refs[idx] = { current: initial };
        return refs[idx];
      },
    },
    '../../stores/useHistoryStore': {
      useHistoryStore: Object.assign(
        () => ({
          detailVisitId: 101,
          detailData,
          isLoadingDetail: false,
          detailError: null,
          closeDetail: () => {},
          setSearch: () => {},
          openDetail: () => {},
          toggleFavoriteUrl: async () => false,
          addTagToUrl: async () => {},
          removeTagFromUrl: async () => {},
          fetchHistory: async () => {},
        }),
        { getState: () => ({ detailData }) },
      ),
    },
    '../../stores/useAppStore': {
      useAppStore: () => ({
        showToast: () => {},
        t: (k) => k,
        setCurrentTab: () => {},
        language: 'zh-CN',
      }),
    },
    '../../services/tauri': { tauriApi: mockTauriApi },
    '../../services/openWebPage': { openWebPage() {} },
    '../../services/requestSequence': { createRequestSequence },
    '../../utils/formatters': { formatDurationCompact: () => '1s' },
    './OfflineReaderModal': { OfflineReaderModal: () => null },
    'lucide-react': new Proxy({}, { get: () => () => null }),
  });

  const renderTree = () => {
    stateCursor = 0;
    refCursor = 0;
    return HistoryDetailDrawer({});
  };

  const findElements = (node, pred, out = []) => {
    if (!node || typeof node !== 'object') return out;
    if (Array.isArray(node)) {
      for (const item of node) findElements(item, pred, out);
      return out;
    }
    if (pred(node)) out.push(node);
    if (node.props && 'children' in node.props) findElements(node.props.children, pred, out);
    return out;
  };
  const textOf = (node) => {
    if (typeof node === 'string' || typeof node === 'number') return String(node);
    if (!node || typeof node !== 'object') return '';
    if (Array.isArray(node)) return node.map(textOf).join('');
    return textOf(node.props?.children);
  };

  const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

  // Step 1: Open initial single-URL preview
  let tree = renderTree();
  const previewBtn = findElements(tree, (n) => n.type === 'button' && textOf(n).includes('彻底遗忘此页'))[0];
  assert(previewBtn, 'initial preview button should exist');
  previewBtn.props.onClick();
  await flush();

  // Step 2: Check include_variants -> produces 2-URL preview token `tok-variants-2`
  tree = renderTree();
  const checkbox1 = findElements(tree, (n) => n.type === 'input' && n.props?.type === 'checkbox')[0];
  assert(checkbox1, 'variants checkbox should exist');
  checkbox1.props.onChange({ target: { checked: true } });
  await flush();

  tree = renderTree();
  assert(textOf(tree).includes('2 个 URL'), '2-URL variant preview should render');

  // Step 3: Uncheck include_variants -> preview refresh fails
  const checkbox2 = findElements(tree, (n) => n.type === 'input' && n.props?.type === 'checkbox')[0];
  assert.equal(checkbox2.props.checked, true);
  checkbox2.props.onChange({ target: { checked: false } });
  await flush();

  // Step 4: Stale 2-URL confirm button MUST NOT be enabled / submittable!
  tree = renderTree();
  const confirmBtns = findElements(tree, (n) => n.type === 'button' && textOf(n).includes('确认彻底遗忘'));
  for (const btn of confirmBtns) {
    assert.equal(btn.props.disabled, true, 'confirm button must be disabled or unmounted after failed refresh');
    if (typeof btn.props.onClick === 'function') {
      btn.props.onClick();
      await flush();
    }
  }
  assert.deepEqual(committedTokens, [], 'stale 2-URL variant token must never be committed');
});

test('useHistoryStore caps in-memory items at MAX_CACHED_HISTORY_ITEMS across long pagination (T33)', async () => {
  let pageNum = 0;
  const store = loadStore({
    getHistoryPage: async () => {
      pageNum += 1;
      const items = Array.from({ length: 100 }, (_, idx) => {
        const id = pageNum * 1000 + idx;
        return {
          id,
          url_id: id,
          visit_time: 1700000000000 - id,
          title: `Page ${id}`,
          url: `https://example.com/${id}`,
          domain: 'example.com',
          browser: 'chrome',
          profile: 'Default',
          visit_duration: 100,
          transition: 0,
        };
      });
      return {
        items,
        next_cursor_time: items[items.length - 1].visit_time,
        next_cursor_id: items[items.length - 1].id,
        next_cursor_sort_value: items[items.length - 1].visit_time,
        has_more: true,
      };
    },
  });

  // Load 60 pages (= 6,000 rows > 5,000 cap)
  await store.getState().fetchHistory(true);
  for (let i = 0; i < 59; i++) {
    await store.getState().fetchHistory(false);
  }
  const state = store.getState();
  assert.equal(state.items.length, 5000);
});

test('Item 10: privacy policy invalidation immediately clears cached rows, selection, and in-flight responses even if refetch fails', async () => {
  let failNext = false;
  const store = loadStore({
    getHistoryPage: async () => {
      if (failNext) {
        throw new Error('synthetic privacy refresh failure');
      }
      return {
        items: [item(42)],
        next_cursor_time: 100,
        next_cursor_id: 42,
        has_more: true,
      };
    },
  });

  await store.getState().fetchHistory(true);
  store.getState().toggleSelectId(42);
  assert.deepEqual(store.getState().items.map((r) => r.id), [42]);
  assert.deepEqual([...store.getState().selectedIds], [42]);

  // Simulate PrivacyPage rule change -> invalidateForPolicyChange + failing fetchHistory(true)
  failNext = true;
  store.getState().invalidateForPolicyChange();
  assert.equal(store.getState().items.length, 0);
  assert.equal(store.getState().selectedIds.size, 0);

  await store.getState().fetchHistory(true);
  const after = store.getState();
  assert.equal(after.items.length, 0, 'stale rows must never remain after failed privacy refresh');
  assert.equal(after.selectedIds.size, 0, 'stale selection must never remain after failed privacy refresh');
  assert.match(after.historyError || '', /synthetic privacy refresh failure/);
});

test('archive search starts without stale filters, collection or pending detail, in one read', async () => {
  const calls = [];
  let finish;
  const store = loadStore({
    getHistoryPage: async filter => { calls.push(filter); return { items: [], has_more: false }; },
    getVisitDetail: () => new Promise(resolve => { finish = resolve; }),
  });
  store.setState({ selectedBrowsers: ['a'], selectedProfiles: ['b'], onlyFavorites: true,
    selectedDate: '2025-01-01', timeRange: 'custom', customStartTime: 1, customEndTime: 2,
    activeCollectionId: 3, selectedTag: 'old', sortBy: 'duration', selectedIds: new Set([9]) });
  const pending = store.getState().openDetail(9);
  store.getState().searchArchive(' docs ');
  finish(item(9));
  await pending;
  assert.equal(calls.length, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(calls[0])), { search: 'docs', sort_by: 'time_desc', limit: 100 });
  assert.equal(store.getState().detailData, null);
  assert.equal(store.getState().detailVisitId, null);
  assert.equal(store.getState().selectedIds.size, 0);
  assert.equal(store.getState().activeCollectionId, null);
  store.getState().searchArchive('', 'today');
  assert.ok(calls[1].start_time <= Date.now() && calls[1].end_time >= Date.now());
  store.getState().searchArchive('', 'favorites');
  store.getState().setSearch('within');
  assert.equal(calls[3].only_favorites, true);
});

test('changing or clearing a saved filter cannot leave a misleading collection or inherited fields', () => {
  const calls = [];
  const store = loadStore({ getHistoryPage: async f => { calls.push(f); return {items: [], has_more: false}; } });
  store.setState({ selectedTag: 'old', selectedProfiles: ['x'], onlyFavorites: true });
  store.getState().applyCollection({id: 3, query: 'plain', filter_json: null});
  assert.equal(calls[0].tag, undefined);
  assert.equal(calls[0].profiles, undefined);
  assert.equal(calls[0].only_favorites, undefined);
  store.getState().setTimeRange('today');
  assert.equal(store.getState().activeCollectionId, null);
  store.getState().applyCollection(null);
  assert.equal(store.getState().search, '');
  assert.equal(store.getState().timeRange, 'all');
});

test('rows evicted from the bounded window are no longer selected', async () => {
  const store = loadStore({ getHistoryPage: async () => ({items: [item(5001)], has_more: true}) });
  store.setState({items: Array.from({length:5000}, (_,i) => item(i+1)), selectedIds: new Set([1, 2])});
  await store.getState().fetchHistory();
  assert.equal(store.getState().items.length, 5000);
  assert.deepEqual([...store.getState().selectedIds], [2]);
});

test('a deleted detail cannot return from an earlier pending read', async () => {
  let resolve;
  const store = loadStore({getVisitDetail: () => new Promise(r => { resolve = r; }), deleteVisits: async () => 1});
  store.setState({items:[item(1)], selectedIds:new Set([1])});
  const pending = store.getState().openDetail(1);
  await store.getState().deleteSelected();
  resolve(item(1));
  await pending;
  assert.equal(store.getState().detailData, null);
  assert.equal(store.getState().isLoadingDetail, false);
});

test('unfavoriting removes every visit to that URL from a favorites-only view and selection', async () => {
  const store = loadStore({toggleFavorite: async () => false});
  store.setState({
    items: [item(1), item(2), {...item(3), url_id: 1}], onlyFavorites: true,
    selectedIds: new Set([1, 2, 3]), detailData: {...item(1), is_favorite: true},
  });
  await store.getState().toggleFavoriteUrl(1);
  assert.deepEqual([...store.getState().selectedIds], [2]);
  assert.deepEqual(store.getState().items.map(row => row.id), [2]);
  assert.equal(store.getState().detailData.is_favorite, false);
});

test('an earlier page read cannot reintroduce a deleted visit after the search changes', async () => {
  let finishDelete, finishRead;
  const requests = [];
  const store = loadStore({
    deleteVisits: () => new Promise(resolve => { finishDelete = resolve; }),
    getHistoryPage: filter => {
      requests.push(filter);
      if (requests.length === 1) return new Promise(resolve => { finishRead = resolve; });
      return Promise.resolve({ items: [item(2)], has_more: false });
    },
  });
  store.setState({ items: [item(1)], selectedIds: new Set([1]) });
  const deletion = store.getState().deleteSelected();
  store.setState({ search: 'new' });
  const page = store.getState().fetchHistory(true);
  finishDelete(1);
  await deletion;
  finishRead({ items: [item(1), item(2)], has_more: false });
  await page;
  assert.deepEqual(store.getState().items.map(row => row.id), [2]);
  assert.deepEqual(requests.map(f => f.search), ['new', 'new']);
  assert.equal(store.getState().isLoading, false);
});
