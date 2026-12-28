<div align="center">

<img src="./public/icon-192.png" alt="Browsory icon" width="88" height="88" />

# Browsory

**Archive, search, and organize browser history locally on Windows.**

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](./LICENSE)
[![Release](https://img.shields.io/github/v/release/rowanjove/Browsory)](https://github.com/rowanjove/Browsory/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20x64-lightgrey.svg)

**English** · [简体中文](./README.md)

</div>

---

Browsory is a Windows desktop app that gathers browsing history from multiple browsers into one encrypted local archive for fast retrieval, research organization, and analytics. There is no user account system, and browsing history is never sent to a developer server by default.

## Features

- **Recall Home**: Search titles, URLs, or keywords right from launch, jump to Today, Last 7 Days, or Favorites, and review recent visits, sessions, topics, and On This Day entries. Toggle "Hide activity" before screen sharing while keeping today's visit and site totals visible.
- **Multi-browser collection with per-source consent**: Read-only discovery for Chrome, Edge, Brave, Vivaldi, Opera, Arc, Firefox, and Zen profiles. Set each source independently to `One-time import`, `In-app`, `Headless scheduled`, or `Paused`. Browsory reads temporary copies only and never modifies or force-closes your browsers.
- **Manual, in-app, and scheduled sync**: Sync on demand, monitor changes while the app is open, or optionally register a Windows Task Scheduler job that runs only for sources approved for headless collection. Disabling scheduled sync removes the system task. Includes a Source Health view and segmented reconciliation.
- **Multi-branch search & analytics**: Combines SQLite FTS5, trigram, short-CJK, and typo-tolerant matching across titles, URLs, and local archived text. Filter by browser, source, exact domain (`site:`), time range, or favorites, and inspect trends, hourly activity, and domain rankings.
- **Time Machine** — Open a visit in History and choose Time Machine to preview and save current public page text. You can also paste text, import UTF-8 HTML/TXT/MD (up to 4 MiB), or attach/paste one PNG (up to 2 MiB and 32 megapixels). Search by title or URL in the sidebar and revisit versions offline by save time. Only Fetch contacts the original URL, including its query, directly without browser cookies or redirects. No background crawler. Snapshots retain text and your attached image, excluding scripts, styles and remote assets. A history entry cannot recover an unsaved past version. Back up your vault to protect important snapshots. Forget Page removes associated snapshots.
- **Research workspaces & versioned offline archives**: Save immutable offline page snapshots sanitized through a strict HTML parser whitelist (blocking scripts and remote fetches), with content-addressed blob deduplication, version diffs, workspace notes, pinned references, and bundle export (`hidden` and `private` URLs excluded by default). The `extension/` directory also includes Chrome/Edge MV3 clipper source code (manual unpacked installation only; a standalone Native Messaging host is not bundled with the desktop installer).
- **Encrypted vault & verified recovery**: Encrypts the local database with SQLCipher using Windows DPAPI or an independent passphrase, paired with mandatory recovery key confirmation, verified pre-upgrade backups, and isolated trial restore. Restoring a backup replays forget tombstones and freezes previously granted external permissions until re-confirmed.
- **Import, export & atomic forget**: Import Google Takeout JSON or external SQLite history databases (checked against deletion exclusions first), export CSV, JSON, or Excel, and preview all affected visits, archives, vectors, and citations before atomically forgetting a page to prevent re-import resurrection.
- **Opt-in advanced features (off by default)**:
  - **Local topic suggestions**: Explainable, revertible topic suggestions that preserve your manually added or removed tags.
  - **Preview-confirmed AI Q&A & semantic search**: Connect a local or OpenAI-compatible endpoint. Every Q&A request requires inspecting the outbound payload preview and confirming a single-use local token; optional URL sharing sends origins only (no path or query), excludes private/hidden/intranet records, and verifies citation indexes. Semantic search isolates vectors by model fingerprint and falls back to lexical search when no match meets the threshold.
  - **Local read-only MCP grants**: Manage short-lived, read-only local grants (`search` and `read_excerpt` only; fail-closed when locked; revoked when a workspace is deleted or merged; a standalone external MCP stdio host process is not yet bundled).
  - **Encrypted HTTPS WebDAV backup**: Probe WebDAV capabilities and upload locally verified full encrypted vault bundles using an independent sync key separate from your WebDAV password, with isolated restore support. Multi-device two-way sync remains disabled in the UI.

## Screenshots

All screenshots below use synthetic sample data.

![Recall Home](./docs/screenshots/home-en.png)

![History](./docs/screenshots/history-en.png)

![Research Workspace](./docs/screenshots/workspace-en.png)

![Analytics](./docs/screenshots/analytics-en.png)

![Sources](./docs/screenshots/sources-en.png)

![AI Assistant](./docs/screenshots/ai-en.png)

![Settings](./docs/screenshots/settings-en.png)

## Download

Download the Windows x64 installer or portable archive from [GitHub Releases](https://github.com/rowanjove/Browsory/releases). Microsoft Edge WebView2 Runtime is required.

- **Installer**: Run `Browsory_<version>_x64-setup.exe`. App data is stored in the current Windows user's local data folder.
- **Portable**: Keep `portable.txt` beside `Browsory.exe`. App data is stored in the sibling `data` folder.

## Build from source

Requirements: Node.js 20.19+, pnpm 12.30.1+, Rust 1.90+, and the Windows C++ build tools.

```powershell
git clone https://github.com/rowanjove/Browsory.git
cd Browsory
pnpm install --frozen-lockfile
pnpm tauri dev
```

Build the Windows installer and portable package:

```powershell
pnpm build:windows
```

## Privacy and security boundaries

- The optional **4-digit PIN** locks the app interface only; it does not replace database encryption. The vault is protected by Windows DPAPI or an independent passphrase and recovery key, and passphrase-only vaults are never implicitly enrolled into DPAPI auto-unseal.
- Migrating an older plaintext database retains a plaintext backup until you explicitly retire it in Settings. Deleting files does not guarantee physical erasure from an SSD.
- CSV, JSON, and Excel exports are not encrypted by the vault. Diagnostics bundles exclude raw logs by default and can be previewed before export.
- Browsory never modifies, deletes, or force-closes your browser processes. See [Privacy and Security](./docs/PRIVACY.md) for details.

## License

Browsory is licensed under Apache License 2.0 ([LICENSE](./LICENSE)). Third-party component and bundled native library notices are in [NOTICE](./NOTICE) and [Third-Party Notices](./docs/THIRD_PARTY_NOTICES.md).
