// T42 Explicit User-Gesture Active-Tab Capture (Chrome / Edge MV3)
// Never captures incognito, chrome://, edge://, about:, file://, password inputs, or cross-origin iframes.

const NATIVE_HOST = 'com.browsory.archiver';
const CHUNK_SIZE = 128 * 1024;
const MAX_TOTAL_BYTES = 4 * 1024 * 1024;

function utf8CharBytes(ch) {
  const cp = ch.codePointAt(0);
  if (cp <= 0x7f) return 1;
  if (cp <= 0x7ff) return 2;
  if (cp <= 0xffff) return 3;
  return 4;
}

// Splits UTF-16 JS string into chunks whose UTF-8 byte size never exceeds `maxBytes`
// and never bisects UTF-16 surrogate pairs.
function splitUtf8Chunks(text, maxBytes) {
  const chunks = [];
  let current = '';
  let currentBytes = 0;
  for (const ch of text) {
    const bytes = utf8CharBytes(ch);
    if (currentBytes + bytes > maxBytes && current.length > 0) {
      chunks.push(current);
      current = ch;
      currentBytes = bytes;
    } else {
      current += ch;
      currentBytes += bytes;
    }
  }
  if (current.length > 0 || chunks.length === 0) {
    chunks.push(current);
  }
  return chunks;
}

async function sha256Hex(text) {
  const buf = new TextEncoder().encode(text);
  const hash = await crypto.subtle.digest('SHA-256', buf);
  return Array.from(new Uint8Array(hash))
    .map((b) => b.toString(16).padStart(2, '0'))
    .join('');
}

function extractSafeActiveDocument() {
  const clone = document.documentElement.cloneNode(true);
  // Strip executable tags, iframes, and all form/input values (never capture credentials/form entries)
  for (const sel of ['script', 'iframe', 'object', 'embed', 'form', 'input', 'textarea', 'select']) {
    clone.querySelectorAll(sel).forEach((el) => el.remove());
  }
  return {
    url: window.location.href,
    title: document.title || window.location.href,
    html: '<!doctype html>\n' + clone.outerHTML,
  };
}

document.getElementById('captureBtn').addEventListener('click', async () => {
  const statusEl = document.getElementById('status');
  const clientId = document.getElementById('clientId').value.trim();
  const pairingToken = document.getElementById('pairingToken').value.trim();
  if (!clientId || !pairingToken) {
    statusEl.textContent = 'Please enter the paired Client ID and Pairing Token from Browsory.';
    return;
  }

  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (!tab || !tab.id || !tab.url) {
      statusEl.textContent = 'No active tab available.';
      return;
    }
    if (tab.incognito) {
      statusEl.textContent = 'Blocked: incognito/InPrivate tabs are never captured.';
      return;
    }
    if (!/^https?:\/\//i.test(tab.url)) {
      statusEl.textContent = 'Blocked: only public http(s) pages can be captured.';
      return;
    }

    const [{ result }] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: extractSafeActiveDocument,
    });
    if (!result || !result.html) {
      statusEl.textContent = 'Unable to extract page content.';
      return;
    }
    const byteLen = new TextEncoder().encode(result.html).length;
    if (byteLen > MAX_TOTAL_BYTES) {
      statusEl.textContent = `Blocked: page exceeds 4 MiB safety limit (${byteLen} bytes).`;
      return;
    }

    const payloadSha = await sha256Hex(result.html);
    const sessionNonce = crypto.randomUUID();
    const chunks = splitUtf8Chunks(result.html, CHUNK_SIZE);
    const totalChunks = chunks.length;
    const extId = chrome.runtime.id;

    let finalAck = null;
    for (let i = 0; i < totalChunks; i++) {
      const chunkData = chunks[i];
      const ack = await chrome.runtime.sendNativeMessage(NATIVE_HOST, {
        client_id: clientId,
        extension_id: extId,
        pairing_token: pairingToken,
        session_nonce: sessionNonce,
        chunk_index: i,
        total_chunks: totalChunks,
        payload_sha256: payloadSha,
        url: result.url,
        title: result.title,
        is_incognito: false,
        chunk_data: chunkData,
      });
      if (!ack || ack.ok !== true) {
        const reason = ack?.error || 'Missing or negative host acknowledgment';
        throw new Error(`Chunk ${i + 1}/${totalChunks} rejected: ${reason}`);
      }
      finalAck = ack;
    }
    if (!finalAck || finalAck.committed !== true || finalAck.payload_sha256 !== payloadSha) {
      throw new Error('Native host did not confirm final SHA-256 commit.');
    }
    statusEl.textContent = `Captured and verified (${totalChunks} chunk(s), SHA-256 ${payloadSha.slice(0, 12)}...).`;
  } catch (err) {
    statusEl.textContent = `Capture rejected or host unavailable: ${err?.message || String(err)}`;
  }
});
