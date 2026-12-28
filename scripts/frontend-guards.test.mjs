import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import vm from 'node:vm';
import test from 'node:test';
import ts from 'typescript';
import { webcrypto } from 'node:crypto';

const require = createRequire(import.meta.url);
const root = new URL('../', import.meta.url);

test('vault passphrases use secure random bytes with uniform 64-character mapping', () => {
  let requests = 0;
  const { generateVaultPassphrase } = loadModule('src/services/vaultPassphrase.ts', {
    crypto: { getRandomValues(bytes) {
      requests++;
      assert.equal(bytes.length, 20);
      bytes.set(Array.from({ length: 20 }, (_, i) => 240 + i % 16));
      return bytes;
    } },
  });
  assert.equal(generateVaultPassphrase(), 'wxyz0123456789-_wxyz');
  assert.equal(requests, 1);
  const real = loadModule('src/services/vaultPassphrase.ts', { crypto: webcrypto });
  assert.match(real.generateVaultPassphrase(), /^[A-Za-z0-9_-]{20}$/);
  const unavailable = loadModule('src/services/vaultPassphrase.ts', {
    crypto: { getRandomValues() { throw new Error('unavailable'); } },
  });
  assert.throws(() => unavailable.generateVaultPassphrase(), /unavailable/);
});

function loadModule(relativePath, extraGlobals = {}) {
  const source = readFileSync(new URL(relativePath, root), 'utf8');
  const { outputText } = ts.transpileModule(source, {
    fileName: relativePath,
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
      esModuleInterop: true,
    },
  });
  const module = { exports: {} };
  vm.runInNewContext(
    outputText,
    {
      module,
      exports: module.exports,
      require,
      Promise,
      URL,
      console: { info() {}, warn() {}, error() {} },
      setTimeout,
      clearTimeout,
      ...extraGlobals,
    },
    { filename: relativePath }
  );
  return module.exports;
}

test('privacyFilter blocks non-public IPs, local domains, wildcards, and non-HTTP schemes', () => {
  const { isNonPublicUrl, filterRecordsForAi } = loadModule('src/services/privacyFilter.ts');

  assert.equal(isNonPublicUrl('http://127.0.0.1:8080/dashboard'), true);
  assert.equal(isNonPublicUrl('http://10.0.0.5/intranet'), true);
  assert.equal(isNonPublicUrl('http://172.16.4.2/admin'), true);
  assert.equal(isNonPublicUrl('http://192.168.1.1/router'), true);
  assert.equal(isNonPublicUrl('http://169.254.169.254/latest/meta-data'), true);
  assert.equal(isNonPublicUrl('http://100.64.0.1/cgnat'), true);
  assert.equal(isNonPublicUrl('http://[::1]:3000/'), true);
  assert.equal(isNonPublicUrl('http://[fd12:3456:789a::1]/'), true);
  assert.equal(isNonPublicUrl('http://[fe80::1]/'), true);
  assert.equal(isNonPublicUrl('http://[::ffff:192.168.1.1]/'), true);
  assert.equal(isNonPublicUrl('https://localhost:5173/'), true);
  assert.equal(isNonPublicUrl('https://dev.localhost/'), true);
  assert.equal(isNonPublicUrl('http://nas.local/'), true);
  assert.equal(isNonPublicUrl('http://wiki.internal/'), true);
  assert.equal(isNonPublicUrl('file:///C:/secret.txt'), true);
  assert.equal(isNonPublicUrl('https://docs.rs/tauri/latest'), false);
  assert.equal(isNonPublicUrl('https://[2606:4700:4700::1111]/'), false);

  const items = [
    { url: 'https://docs.rs/tauri', domain: 'docs.rs' },
    { url: 'https://mail.corp.example/inbox', domain: 'mail.corp.example' },
    { url: 'http://192.168.1.1/login', domain: '192.168.1.1' },
    { url: 'file:///C:/Users/demo/notes.md', domain: 'local-file' },
    { url: 'https://public.disabled-rule.example/page', domain: 'public.disabled-rule.example' },
  ];

  const rules = [
    { id: 1, pattern: 'ip:non-public', rule_type: 'private', enabled: true, created_at: 1 },
    { id: 2, pattern: '*.corp.example', rule_type: 'private', enabled: true, created_at: 2 },
    { id: 3, pattern: 'disabled-rule.example', rule_type: 'private', enabled: false, created_at: 3 },
  ];

  const filtered = filterRecordsForAi(items, rules);
  assert.deepEqual(
    filtered.map((item) => item.url),
    ['https://docs.rs/tauri', 'https://public.disabled-rule.example/page']
  );
});

test('validateExternalHttpUrl strictly permits HTTP and HTTPS URLs only', () => {
  const { validateExternalHttpUrl } = loadModule('src/services/externalUrl.ts');

  assert.equal(validateExternalHttpUrl(' https://github.com/rowanjove/browsory '), 'https://github.com/rowanjove/browsory');
  assert.equal(validateExternalHttpUrl('http://example.com/path?a=1'), 'http://example.com/path?a=1');

  assert.throws(() => validateExternalHttpUrl(''), /Empty URL/);
  assert.throws(() => validateExternalHttpUrl('file:///C:/Windows/win.ini'), /Blocked unsupported external URL scheme/);
  assert.throws(() => validateExternalHttpUrl('javascript:alert(1)'), /Blocked unsupported external URL scheme/);
  assert.throws(() => validateExternalHttpUrl('custom://open-me'), /Blocked unsupported external URL scheme/);
  assert.throws(() => validateExternalHttpUrl('not a valid url'), /Invalid external URL/);
});

test('bindDisposableListener cleans up subscriptions that resolve after unmount', async () => {
  const { bindDisposableListener } = loadModule('src/services/disposableListener.ts');

  let resolveSubscribe;
  let unlistenCalls = 0;

  const cleanup = bindDisposableListener(
    () =>
      new Promise((resolve) => {
        resolveSubscribe = resolve;
      })
  );

  // Unmount runs before async registration settles.
  cleanup();
  resolveSubscribe(() => {
    unlistenCalls += 1;
  });

  await Promise.resolve();
  await Promise.resolve();
  assert.equal(unlistenCalls, 1);

  // Normal mount -> resolve -> unmount only calls unlisten once.
  let normalUnlisten = 0;
  const cleanupNormal = bindDisposableListener(async () => () => {
    normalUnlisten += 1;
  });
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(normalUnlisten, 0);
  cleanupNormal();
  cleanupNormal();
  assert.equal(normalUnlisten, 1);
});

test('vault session tokens invalidate native-dialog continuations after lock or re-open', () => {
  const {
    assertSensitiveSessionCurrent,
    captureSensitiveSession,
    closeSensitiveSession,
    openSensitiveSession,
  } = loadModule('src/services/vaultSession.ts');

  assert.throws(() => captureSensitiveSession(), /保险库界面已锁定/);

  openSensitiveSession();
  const token = captureSensitiveSession();
  assert.doesNotThrow(() => assertSensitiveSessionCurrent(token));

  closeSensitiveSession();
  assert.throws(() => assertSensitiveSessionCurrent(token), /保险库会话已变化/);

  openSensitiveSession();
  assert.throws(() => assertSensitiveSessionCurrent(token), /保险库会话已变化/);
});

test('createRequestSequence rejects out-of-order stale responses', () => {
  const { createRequestSequence } = loadModule('src/services/requestSequence.ts');

  const seq = createRequestSequence();
  const reqA = seq.next();
  assert.equal(seq.isCurrent(reqA), true);

  const reqB = seq.next();
  assert.equal(seq.isCurrent(reqA), false);
  assert.equal(seq.isCurrent(reqB), true);
});

test('native-dialog action guards cancel deferred work on close, unmount and session change', async () => {
  const session = loadModule('src/services/vaultSession.ts');
  session.openSensitiveSession();
  const epoch = { current: 0 };
  let cleanup;
  let lastActive;
  const { useSensitiveAction } = loadModule('src/hooks/useSensitiveAction.ts', {
    require: (name) => name === 'react' ? {
      useRef: () => epoch,
      useLayoutEffect: (setup, [active]) => {
        if (lastActive !== active) {
          cleanup?.();
          cleanup = setup();
          lastActive = active;
        }
      },
    } : session,
  });
  let writes = 0;
  const deferredDialog = (capture) => {
    const assertCurrent = capture();
    let resolve;
    const selection = new Promise((done) => { resolve = done; });
    const completed = selection.then(() => { assertCurrent(); writes++; });
    return { resolve, completed };
  };
  const closed = deferredDialog(useSensitiveAction(true));
  useSensitiveAction(false);
  useSensitiveAction(true);
  closed.resolve('/synthetic/export.json');
  await assert.rejects(closed.completed, /操作界面已变化/);

  const unmounted = deferredDialog(useSensitiveAction(true));
  cleanup();
  unmounted.resolve('/synthetic/export.json');
  await assert.rejects(unmounted.completed, /操作界面已变化/);

  const locked = deferredDialog(useSensitiveAction(true));
  session.closeSensitiveSession();
  session.openSensitiveSession();
  locked.resolve('/synthetic/export.json');
  await assert.rejects(locked.completed, /保险库会话已变化/);

  const current = deferredDialog(useSensitiveAction(true));
  current.resolve('/synthetic/export.json');
  await current.completed;
  assert.equal(writes, 1);
});

test('virtual history keyboard navigation keeps a row target across pages and clamps the last page', () => {
  const { historyRowTarget } = loadModule('src/components/DataTable/historyRowTarget.ts');
  let index = 0;
  for (let i = 0; i < 8; i++) index = historyRowTarget('PageDown', index, 200, 647, 38);
  assert.equal(index, 136);
  assert.equal(historyRowTarget('PageUp', index, 200, 647, 38), 119);
  assert.equal(historyRowTarget('PageDown', 96, 100, 647, 38), 99);
  assert.equal(historyRowTarget('PageUp', 1, 100, 647, 38), 0);
  assert.equal(historyRowTarget('ArrowDown', 1, 100, 647, 38), 2);
  assert.equal(historyRowTarget('ArrowUp', 0, 100, 647, 38), 0);
  assert.equal(historyRowTarget('PageDown', 0, 3, 20, 38), 1);
  assert.equal(historyRowTarget('Enter', 0, 100, 647, 38), null);
});

test('extension popup splitUtf8Chunks respects UTF-8 byte budget without splitting surrogate pairs', () => {
  const popupSource = readFileSync(new URL('extension/popup.js', root), 'utf8');
  const splitMatch = popupSource.match(/function utf8CharBytes[\s\S]*?function splitUtf8Chunks[\s\S]*?\n\}/);
  assert.ok(splitMatch, 'extension/popup.js must define utf8CharBytes and splitUtf8Chunks');

  const sandbox = {};
  vm.runInNewContext(`${splitMatch[0]}\nthis.splitUtf8Chunks = splitUtf8Chunks;`, sandbox);
  const { splitUtf8Chunks } = sandbox;

  // Mix ASCII, 3-byte CJK, and 4-byte emoji (UTF-16 surrogate pairs) across tight byte boundaries.
  const sample = 'A中🚀B文🎉C字🌟'.repeat(50);
  const chunks = splitUtf8Chunks(sample, 13);
  assert.ok(chunks.length > 10);
  const encoder = new TextEncoder();
  for (const chunk of chunks) {
    assert.ok(encoder.encode(chunk).length <= 13, 'each chunk must fit within maxBytes in UTF-8');
    // No lone UTF-16 surrogates permitted
    assert.equal(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/.test(chunk), false);
  }
  assert.equal(chunks.join(''), sample);
});

test('ExportModal disables export button (not cancel button) when no columns or selection exist', () => {
  const src = readFileSync(new URL('src/components/DataTable/ExportModal.tsx', root), 'utf8');
  const cancelBtn = src.match(/<button\s+onClick=\{onClose\}[\s\S]*?>\s*\{t\('export\.cancel'\)\}/);
  const exportBtn = src.match(/<button\s+onClick=\{handleExport\}[\s\S]*?>/);
  assert.ok(cancelBtn && exportBtn);
  assert.match(cancelBtn[0], /disabled=\{isExporting\}/);
  assert.doesNotMatch(cancelBtn[0], /Object\.values\(columns\)/);
  assert.match(exportBtn[0], /!Object\.values\(columns\)\.some\(Boolean\)/);
  assert.match(exportBtn[0], /scope === 'selected' && selectedIds\.size === 0/);
});

test('CloseConfirmModal hides remember-choice and skips persistence while vault is locked', () => {
  const src = readFileSync(new URL('src/components/Layout/CloseConfirmModal.tsx', root), 'utf8');
  assert.match(src, /useSecurityStore\(\(s\) => !s\.isLocked && s\.vaultStatus === 'unlocked'\)/);
  assert.match(src, /if \(!remember \|\| !canRememberChoice\) return;/);
  assert.match(src, /\{canRememberChoice && \(/);
});

test('AIPage endpoint classifier matches Rust backend loopback-only local boundary', () => {
  const src = readFileSync(new URL('src/pages/AI/AIPage.tsx', root), 'utf8');
  const fnMatch = src.match(/const classifyEndpointMode = [\s\S]*?\n  \};/);
  assert.ok(fnMatch, 'classifyEndpointMode must exist in AIPage.tsx');
  const { outputText } = ts.transpileModule(
    `${fnMatch[0]}\nexport { classifyEndpointMode };`,
    { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }
  );
  const mod = { exports: {} };
  vm.runInNewContext(outputText, { module: mod, exports: mod.exports, URL });
  const { classifyEndpointMode } = mod.exports;

  assert.equal(classifyEndpointMode('http://localhost:11434/v1').mode, 'local');
  assert.equal(classifyEndpointMode('http://127.0.0.1:11434/v1').mode, 'local');
  assert.equal(classifyEndpointMode('http://127.0.0.2:11434/v1').mode, 'local');
  assert.equal(classifyEndpointMode('http://[::1]:11434/v1').mode, 'local');
  assert.equal(classifyEndpointMode('http://192.168.1.5:11434/v1').mode, 'cloud');
  assert.equal(classifyEndpointMode('http://10.0.0.2:11434/v1').mode, 'cloud');
  assert.equal(classifyEndpointMode('http://172.16.0.5:11434/v1').mode, 'cloud');
  assert.equal(classifyEndpointMode('http://ollama.local:11434/v1').mode, 'cloud');
  assert.equal(classifyEndpointMode('https://api.openai.com/v1').mode, 'cloud');
  assert.equal(classifyEndpointMode('').mode, 'unconfigured');
});

test('time machine accepts real text or a screenshot, not empty bookmarks or oversized content', () => {
  const { validClip, decodePage, MAX_PAGE_BYTES } = loadModule('src/pages/TimeMachine/capture.ts', { TextEncoder, TextDecoder });
  assert.equal(validClip('   ', false), false);
  assert.equal(validClip('', true), true);
  assert.equal(validClip('想留下的记忆', false), true);
  assert.equal(validClip('记'.repeat(Math.ceil(MAX_PAGE_BYTES / 3)), true), false);
  assert.equal(decodePage(new TextEncoder().encode('旧页面').buffer), '旧页面');
  assert.throws(() => decodePage(new Uint8Array([0xff]).buffer));
  assert.throws(() => decodePage(new ArrayBuffer(MAX_PAGE_BYTES + 1)));
});

test('time machine rejects disguised, oversized or excessive pixel count PNGs before decoding', () => {
  const { validatePng, MAX_IMAGE_BYTES } = loadModule('src/pages/TimeMachine/capture.ts');
  const bytes = new Uint8Array(33);
  bytes.set([137, 80, 78, 71, 13, 10, 26, 10]);
  const view = new DataView(bytes.buffer);
  view.setUint32(16, 1280);
  view.setUint32(20, 720);
  assert.doesNotThrow(() => validatePng(bytes.buffer));
  view.setUint32(20, 30000);
  assert.throws(() => validatePng(bytes.buffer));
  assert.throws(() => validatePng(new TextEncoder().encode('<svg onload="alert(1)"/>').buffer));
  assert.throws(() => validatePng(new ArrayBuffer(MAX_IMAGE_BYTES + 1)));
});

// The Ubuntu Actions image has Chrome. Local development does not require it.
test('time machine extracts readable paragraphs in an inert browser template', async t => {
  const { existsSync, mkdtempSync, rmSync, writeFileSync } = await import('node:fs');
  const { join } = await import('node:path');
  const { tmpdir } = await import('node:os');
  const { pathToFileURL } = await import('node:url');
  const { execFileSync } = await import('node:child_process');
  const chrome = '/usr/bin/google-chrome';
  if (!existsSync(chrome)) return t.skip('Google Chrome not installed');
  const dir = mkdtempSync(join(tmpdir(), 'browsory-snapshot-'));
  try {
    const file = join(dir, 'test.html');
    const source = readFileSync(new URL('src/pages/TimeMachine/capture.ts', root), 'utf8');
    const { outputText } = ts.transpileModule(source, {
      compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
    });
    const input = '<head><title>Ignore</title></head><nav>menu</nav><main><h1>旧时光</h1>' +
      '<p>想<b>留下</b> &amp; 回看</p><img src="pixel.png" alt="photo">' +
      '<iframe src="frame.html"></iframe><script>window.ran = true</script>' +
      '<form>private<input value="secret"></form><p hidden>hidden</p>' +
      '<style>body{background:url(bg.png)}</style><div contenteditable>editing</div></main>';
    writeFileSync(file, `<!doctype html><meta charset="utf-8"><body><script>
      const exports = {};
      ${outputText}
      const result = exports.extractSnapshotText(${JSON.stringify(input).replaceAll('<', '\\u003c')});
      setTimeout(() => {
        document.body.textContent = JSON.stringify([result, !!window.ran,
          performance.getEntriesByType('resource').map(r => r.name)]);
      }, 300);
    </script></body>`);
    const dom = execFileSync(chrome, [
      '--headless', '--disable-background-networking', '--disable-gpu',
      '--user-data-dir=' + dir, '--dump-dom', '--virtual-time-budget=1200', pathToFileURL(file).href,
    ], { encoding: 'utf8', timeout: 20000, stdio: ['ignore', 'pipe', 'pipe'] });
    assert.ok(dom.includes(JSON.stringify(['旧时光\n\n想留下 &amp; 回看\n\n[photo]', false, []])), dom);
  } finally {
    rmSync(dir, { recursive: true, force: true, maxRetries: 3 });
  }
});
