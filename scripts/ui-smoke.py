"""Playwright smoke checks against the isolated Vite mock.

Start pnpm exec vite --host 127.0.0.1 --port 14823 --strictPort first.
Use a Playwright-managed Chromium or set BROWSORY_CHROMIUM to its executable.
"""

import os
import sys
from pathlib import Path
from playwright.sync_api import sync_playwright

pw = sync_playwright().start()
b = pw.chromium.launch(executable_path=os.getenv("BROWSORY_CHROMIUM"))
p = b.new_page(viewport={"width": 1280, "height": 800})
p.add_init_script("localStorage.setItem('browsory_onboarded_v1','1');")


def go(tab="home", lang="zh-CN", w=1280, h=800, theme="light"):
    p.set_viewport_size({"width": w, "height": h})
    p.emulate_media(color_scheme=theme)
    p.goto("http://127.0.0.1:14823/?tab=" + tab + "&lang=" + lang)
    p.locator("main h1, main header input").first.wait_for()


p.set_default_timeout(12000)
errors = []
p.on("pageerror", lambda e: errors.append(str(e)))
p.route(
    "**/*",
    lambda route: route.continue_()
    if route.request.url.startswith("http://127.0.0.1:14823/")
    else route.abort(),
)


def button(label):
    return p.get_by_role("button", name=label, exact=True)


def init():
    p.evaluate(
        """async () => {
            // Import the same Vite module instance, including its hot-reload timestamp.
            const mod = path => import(performance.getEntriesByType('resource')
                .find(entry => new URL(entry.name).pathname === path).name);
            window.api = (await mod('/src/services/tauri.ts')).tauriApi;
            window.hs = (await mod('/src/stores/useHistoryStore.ts')).useHistoryStore;
            window.app = (await mod('/src/stores/useAppStore.ts')).useAppStore;
            window.sec = (await mod('/src/stores/useSecurityStore.ts')).useSecurityStore;
            window.spy = [];
        }"""
    )


go("home", "en-US", 980, 640)
p.get_by_text("Recent visits", exact=True).wait_for()
button("Hide activity").click()
assert not p.get_by_text("Recent visits", exact=True).count()
p.reload()
button("Show activity").wait_for()
assert not p.get_by_text("Recent visits", exact=True).count()
init()
p.evaluate("""() => {
    const history = api.getHistoryPage;
    api.getHistoryPage = async f => { spy.push(f); return history(f); };
}""")
button("Show activity").click()
p.get_by_text("Recent visits", exact=True).wait_for()
p.wait_for_function("spy.length === 1")
assert p.evaluate("spy[0].limit === 6")
p.evaluate("spy.length = 0")
print("home privacy switch persists and restores local content OK")
p.evaluate(
    """()=>{hs.setState({onlyFavorites:true,selectedDate:'2022-02-20',selectedTag:'hello'});api.getHistoryPage=async f=>{spy.push(f);return {items:[],has_more:false}}}"""
)
p.locator("main input").fill("  test  ")
button("Search").click()
button("Clear filters and view all").wait_for()
assert p.evaluate("JSON.parse(JSON.stringify(spy))") == [
    {"search": "test", "sort_by": "time_desc", "limit": 100}
], p.evaluate("spy")
button("Clear filters and view all").click()
button("Open calendar and date range picker").click()
p.get_by_label("Start date").fill("2025-02-15")
p.get_by_label("End date").fill("2025-02-16")
button("Apply range").click()
button("Reset all").click()
assert not p.evaluate("spy.at(-1).start_time")
print("search, empty result, date reset OK")
go("history", "en-US", 980, 640, "dark")
init()

rows = p.locator("[aria-rowindex]")
rows.first.wait_for()
rows.first.focus()
p.keyboard.press("ArrowDown")
assert p.evaluate("document.activeElement.getAttribute('aria-rowindex')") == "3"
rows.first.get_by_role("checkbox").click()
button("Delete selected history records").click()
button("Confirm").wait_for()
rows.nth(1).get_by_role("checkbox").click()
assert button("Confirm").count() == 0
assert p.locator("header").evaluate("e=>e.scrollWidth<=e.clientWidth")
print("keyboard, changed deletion scope OK")
search = p.locator("header input[type=text]").first
search.fill("unapplied")
button("Export").click()
assert (
    p.get_by_role("dialog").count() == 0
    and p.evaluate("hs.getState().selectedIds.size") == 2
)
search.fill("")
button("Export").click()
p.get_by_role("dialog").wait_for()
assert p.get_by_role("radio", name="Selected items (2)").is_checked()
p.keyboard.press("Escape")
print("pending search protects selected export scope OK")
p.evaluate("()=>{api.openExternalUrl=async url=>spy.push(url)}")
p.keyboard.press("Control+k")
q = p.locator("[role=combobox][aria-controls=quick-search-listbox]")
q.fill("test")
p.locator("[role=option]").first.wait_for()
q.evaluate(
    "e=>e.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true,isComposing:true}))"
)
assert p.evaluate("spy.length") == 0
p.keyboard.press("Tab")
p.keyboard.press("Enter")
assert p.evaluate("spy.length") == 0 and q.input_value() == ""
p.keyboard.press("Escape")
print("IME and clear button OK")
p.evaluate("""()=>{const ex=hs.getState().items[0];let i=0;
const row=id=>({...ex,id,title:'visit '+id});
api.getHistoryPage=async f=>{spy.push(f); i=spy.length-1;return {items:Array.from({length:100},(_,k)=>row(5001+k+100*i)),has_more:true}};
hs.setState({items:Array.from({length:5000},(_,k)=>row(k+1)),hasMore:true,isLoading:false,selectedIds:new Set([1])})}""")
p.wait_for_function('document.querySelector("[role=rowgroup]").scrollHeight >= 190000')
p.locator("[role=rowgroup]").evaluate("e=>e.scrollTop=e.scrollHeight")
p.wait_for_function("hs.getState().items[0]?.id===101")
p.wait_for_function("document.querySelector('[role=rowgroup]').scrollTop < 189000")
status = p.evaluate(
    """()=>{const body=document.querySelector('[role=rowgroup]');return [spy.length,hs.getState().items.length,hs.getState().items[0].id,hs.getState().selectedIds.size,body.scrollHeight-body.scrollTop-body.clientHeight]}"""
)
print("scroll", status)
assert status[:4] == [1, 5000, 101, 0] and abs(status[4] - 3800) <= 2
go("ai", "zh-CN")
init()
p.evaluate(
    """() => {
        window.preview = [];
        api.previewAiOutbound = async (question, ids, include_urls) => new Promise(done => {
            preview.push(() => done({
                include_urls, policy_revision: 1, preview_token: 'fake',
                evidence: [{visit_id: ids[0], title: 'Test', domain: 'example.org',
                    excerpt: 'hello', citation_index: 1}],
                payload_sha256: '00000000', stripped_fields: [], skipped_sensitive_count: 0,
                estimated_tokens: 10, target_endpoint: 'http://localhost', target_model: 'fixture'
            }));
        });
        api.askGroundedQa = async (...args) => {
            spy.push(args);
            return {answer: 'sample', citations: [], refused: false};
        };
    }"""
)
p.get_by_text("我最近看过的关于 Tauri", exact=False).first.click()
assert not p.evaluate("spy.length+preview.length")
q = p.locator("main textarea").first
q.fill("A")
btn = button("1. 预览外发字段")
btn.click()
p.wait_for_function("preview.length===1")
q.fill("B")
assert btn.is_enabled()
p.evaluate("preview[0]()")
assert not button("2. 确认发送并核验").count()
btn.click()
p.wait_for_function("preview.length===2")
p.evaluate("preview[1]()")
button("2. 确认发送并核验").click()
assert p.evaluate('spy.length===1 && spy[0][0]==="B"')
print("example, stale preview, explicit confirmation OK")
go("analytics", "en-US", 980, 640)
init()
p.evaluate(
    """()=>{api.getOnThisDay=async(...args)=>{spy.push(args);return {items:[],total_count:0,available_years:[]}}}"""
)
button("On this day").click()
p.get_by_label("Select date").fill("2025-02-02")
button("Refresh analytics").click()
p.wait_for_function("spy.length >= 3")
assert p.evaluate("spy.length") == 3, p.evaluate("spy")
print("analytics date and refresh requests OK")
go("settings", "en-US", 980, 640)
button("Diagnostics").click()
assert p.evaluate("document.activeElement.id") == "settings-diagnostics"
p.get_by_label("Appearance", exact=True).select_option("dark")
assert p.evaluate('document.documentElement.classList.contains("dark")')
p.get_by_label("Appearance", exact=True).select_option("system")
print("theme, section focus OK")
go("home", "zh-CN")
init()
p.evaluate(
    """()=>{api.getAnalytics=async()=>{throw Error('synthetic')};app.getState().setCurrentTab('history')}"""
)
p.locator("main header input").first.wait_for()
p.locator("[aria-rowindex]").first.wait_for()
p.evaluate("app.getState().setCurrentTab('home')")
button("重试").wait_for()
assert p.get_by_text("最近访问").is_visible()
p.evaluate("sec.setState({isLocked:true})")
p.locator("main input").first.wait_for(state="detached")
assert (
    "GitHub" not in p.locator("body").inner_text()
    and not p.locator("main input").count()
)
assert not errors, errors
print("partial failure and lock unmount OK")
go("home", "en-US")
init()
p.evaluate("""()=>{window.spaces=['Alpha','Beta','Gamma'].map((name,k)=>({id:k+1,name,item_count:1,workspace_uuid:name}));
window.pending={}; api.listWorkspaces=async()=>spaces;
api.listWorkspaceItems=id=>new Promise(ok=>pending[id]=()=>ok([{id,note:spaces.find(w=>w.id===id)?.name+' note'}]));
api.deleteWorkspace=async id=>{spy.push(['delete',id]);spaces=spaces.filter(w=>w.id!==id);return true};
api.mergeWorkspaces=async (a,b)=>{spy.push(['merge',a,b]);spaces=spaces.filter(w=>w.id!==a);return 1};
app.getState().setCurrentTab('workspace')}""")
p.wait_for_function("pending[1]!==undefined")
p.get_by_text("Beta", exact=True).first.click()
p.wait_for_function("pending[2]!==undefined")
p.evaluate("pending[2]()")
p.get_by_text("Beta note", exact=True).wait_for()
p.evaluate("pending[1]()")
p.evaluate(
    "()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(()=>resolve())))"
)
assert (
    "Beta note" in p.locator("main section").inner_text()
    and "Alpha note" not in p.locator("main section").inner_text()
)
p.get_by_label("Research note").fill("beta draft")
p.get_by_text("Gamma", exact=True).first.click()
p.wait_for_function("pending[3]!==undefined")
p.evaluate("pending[3]()")
assert p.get_by_label("Research note").input_value() == ""
p.get_by_text("Beta", exact=True).first.click()
assert p.get_by_label("Research note").input_value() == "beta draft"
p.evaluate("pending[2]()")
p.get_by_title("Delete workspace", exact=True).first.click()
p.get_by_role("dialog").wait_for()
p.keyboard.press("Control+k")
assert p.get_by_role("dialog").count() == 1
p.keyboard.press("Escape")
assert not p.evaluate("spy")
p.get_by_title("Merge into another workspace").first.click()
assert button("Confirm merge").is_disabled()
p.locator("[role=dialog] select").select_option("3")

button("Confirm merge").click()
p.get_by_role("dialog").wait_for(state="hidden")
assert p.evaluate("spy") == [["merge", 1, 3]]
p.get_by_title("Delete workspace", exact=True).last.click()
button("Confirm delete").click()
p.get_by_role("dialog").wait_for(state="hidden")
assert p.evaluate("spy") == [["merge", 1, 3], ["delete", 3]]
p.evaluate("pending[2]()")
p.get_by_text("Beta note", exact=True).wait_for()
assert p.get_by_label("Research note").input_value() == "beta draft"
print("workspace stale load, draft isolation, cancel, destination, delete OK")
assert not errors, errors
go("sources", "en-US", 980, 640)
init()
p.locator(".source-table select").first.wait_for()
p.evaluate("""() => {
    api.syncAll = () => new Promise(resolve => {
        spy.push('sync');
        window.finishSync = () => resolve([{
            source_id: 1, browser: 'chrome', profile: 'Work', status: 'failed',
            inserted_count: 0, duplicate_count: 0, failed_count: 0, error: 'Synthetic failure'
        }]);
    });
}""")
button("Sync All").click()
assert p.evaluate("sec.getState().isSyncing") and button("Sync All").is_disabled()
p.evaluate("finishSync()")
p.get_by_text("Synthetic failure", exact=False).first.wait_for()
assert p.evaluate("!sec.getState().isSyncing && spy.length===1")
p.evaluate("app.getState().openRunningModal('Chrome')")
button("Retry sync").click()
p.wait_for_function("spy.length === 2")
p.evaluate("finishSync()")
p.wait_for_function("!sec.getState().isSyncing")
assert p.get_by_role("dialog").is_visible()
assert not errors, errors
print("shared sync status and failure feedback OK")
if "--layouts" in sys.argv:
    targets = [
        ("zh-CN", 1280, 800, "light"),
        ("en-US", 980, 640, "dark"),
        ("en-US", 490, 320, "light"),
    ]
    preview_dir = os.getenv("BROWSORY_PREVIEW_DIR")
    if preview_dir:
        Path(preview_dir).mkdir(parents=True, exist_ok=True)
        targets.append(("en-US", 1280, 800, "light"))
    for lang, width, height, theme in targets:
        for tab in (
            "home",
            "history",
            "settings",
            "workspace",
            "ai",
            "analytics",
            "privacy",
            "sources",
        ):
            go(tab, lang, width, height, theme)
            if tab == "home":
                # Exercise all optional sections without network activity.
                init()
                p.get_by_text(
                    "最近访问" if lang == "zh-CN" else "Recent visits", exact=True
                ).wait_for()
                button("隐藏动态" if lang == "zh-CN" else "Hide activity").click()
                p.evaluate("""() => {
                    const now = Date.now();
                    const past = new Date(now);
                    past.setFullYear(past.getFullYear() - 1);
                    api.getResearchSessions = async () => [
                        {session_id:'a',dominant_domain:'sqlite.org',sample_title:'SQLite FTS5 Extension',visit_count:8,duration_secs:1080},
                        {session_id:'b',dominant_domain:'v2.tauri.app',sample_title:'Tauri · Window Management',visit_count:5,duration_secs:720}
                    ];
                    api.getAllTopics = async () => ['Rust','SQLite','React','Tauri'].map((name,id)=>({name,id,category:'Development'}));
                    api.getOnThisDay = async () => ({items:[{id:8,title:'MDN · Web APIs',url:'https://developer.mozilla.org/',visit_time:past.getTime()}]});
                }""")
                button("显示动态" if lang == "zh-CN" else "Show activity").click()
                p.get_by_text("MDN · Web APIs", exact=True).wait_for()
            elif tab == "analytics":
                p.locator(".site-ranking tbody tr").first.wait_for()
            elif tab == "history":
                p.locator("[aria-rowindex]").first.wait_for()
            elif tab == "sources":
                p.locator(".source-table select").first.wait_for()
            elif tab == "ai":
                p.locator("main textarea").first.wait_for()
                # All AI panels should follow the same gutters as the endpoint strip.
                tabs = p.locator("main h1").locator("../..").get_by_role("button")
                assert tabs.count() == 7
                for item in tabs.all():
                    item.click()
                    edges = p.locator("main h1").evaluate("""heading => {
                        const header = heading.parentElement.parentElement;
                        const strip = header.nextElementSibling;
                        const panel = strip.nextElementSibling;
                        return [strip, panel, panel.firstElementChild].map(el => {
                            const {left, right} = el.getBoundingClientRect();
                            return [left, right];
                        });
                    }""")
                    assert edges[0] == edges[1] == edges[2], (
                        lang, width, item.inner_text(), edges
                    )
                tabs.first.click()
            p.evaluate("document.fonts.ready")
            p.evaluate(
                "()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(()=>resolve())))"
            )
            assert p.evaluate(
                "document.documentElement.classList.contains('dark')"
            ) == (theme == "dark")
            overflow = p.locator("main").evaluate("""main => {
                const controls = main.querySelectorAll('header, nav, section, button, input, textarea, select, [role=button], h1, h2');
                const left = main.getBoundingClientRect().left;
                return [...controls].filter(control=>{
                    const rect=control.getBoundingClientRect();
                    return rect.width>0 && (rect.right>innerWidth+2 || rect.x<left-1);
                }).map(control=>[control.tagName, control.innerText?.slice(0,40)]);
            }""")
            assert not overflow, (tab, width, overflow)
            if preview_dir and width == 1280:
                p.screenshot(
                    path=Path(preview_dir) / f"{tab}-{lang[:2]}.png",
                    animations="disabled",
                )
            if tab == "home":
                p.get_by_text("SQLite FTS5 Extension", exact=True).click()
                p.locator("main header input").first.wait_for()
                assert p.evaluate(
                    "hs.getState().search==='site:sqlite.org' && hs.getState().timeRange==='last7Days'"
                )
        print("Layout checks passed", lang, width, height, theme, flush=True)
    # Exercise the Windows layout without enabling IPC or accessing real data.
    assert not p.locator(".window-bar").count()
    p.add_init_script("window.isTauri = true; window.windowActions = []")
    p.route("**/deps/@tauri-apps_api_window.js*", lambda route: route.fulfill(
        content_type="application/javascript",
        body="""
        let maximized = false, resize;
        export const getCurrentWindow = () => ({
            isDecorated: async () => false,
            isMaximized: async () => maximized,
            onResized: async cb => { resize = cb; return () => {}; },
            minimize: async () => windowActions.push('minimize'),
            toggleMaximize: async () => {
                windowActions.push('toggle'); maximized = !maximized; resize();
            },
            close: async () => windowActions.push('close')
        });
        """,
    ))
    for lang, width, height, theme in targets:
        go("home", lang, width, height, theme)
        controls = p.locator(".window-bar button")
        controls.first.wait_for()
        p.evaluate("document.fonts.ready")
        bounds = p.evaluate("""() => {
            const rect = s => document.querySelector(s).getBoundingClientRect();
            const bar = rect('.window-bar'), activity = rect('main header button');
            return [bar.left, bar.bottom, activity.right, activity.top,
                    rect('aside > button').top, rect('main section').top];
        }""")
        left, bottom, right, top, search, hero = bounds
        assert right <= left or top >= bottom, (lang, width, bounds)
        if width >= 961:
            assert search == hero == bottom, (lang, width, bounds)
        controls.first.click()
        controls.nth(1).click()
        p.get_by_title("还原" if lang == "zh-CN" else "Restore", exact=True).wait_for()
        controls.nth(1).click()
        controls.last.click()
        assert p.evaluate("windowActions") == ["minimize", "toggle", "toggle", "close"]
        p.locator("main header button").click()
        p.locator(".recall-home").evaluate("el => el.scrollTop = 400")
        assert p.locator(".window-bar").bounding_box()["y"] == 0
    print("Window layout and control dispatch passed", flush=True)
    assert not errors, errors

b.close()
pw.stop()
