# Browsory Active-Tab Archiver Extension (Chrome / Edge MV3)

- **Minimal permissions**: `activeTab` and `nativeMessaging` ONLY (zero background history access, zero `<all_urls>` host permission).
- **Explicit user gesture**: Captures only when the user clicks the extension popup button.
- **Hard privacy exclusions**: Rejects incognito/InPrivate tabs, `chrome://`, `edge://`, `about:`, `file://`, scripts, iframes, and all form/input/password elements before transmission.
- **Authenticated chunked delivery**: Requires an explicit paired `client_id` + `pairing_token` issued by Browsory, single-use `session_nonce`, 4 MiB total cap, and SHA-256 verification.
- **Manual installation only**: Load unpacked into an isolated test profile in Chrome or Edge; Browsory never installs into or modifies the user's daily browser automatically.
