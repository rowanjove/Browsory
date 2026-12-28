export const MAX_PAGE_BYTES = 4 * 1024 * 1024;
export const MAX_IMAGE_BYTES = 2 * 1024 * 1024;

export function decodePage(bytes: ArrayBuffer) {
  if (bytes.byteLength > MAX_PAGE_BYTES) throw new Error('size');
  return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
}

// Never attach remote nodes to the document. A template has an inert owner
// document, unlike a parser that can load subresources during extraction.
export function extractSnapshotText(html: string): string {
  const template = document.createElement('template');
  template.innerHTML = html;
  const content = template.content;
  content.querySelectorAll([
    'head', 'title', 'script', 'style', 'noscript', 'template', 'svg', 'math',
    'form', 'input', 'select', 'textarea', 'button', 'iframe', 'object', 'embed',
    'canvas', 'audio', 'video', '[hidden]', '[aria-hidden="true"]', '[contenteditable]',
  ].join(',')).forEach(node => node.remove());
  const root = content.querySelector('main, [role="main"]') ?? content;
  const lines: string[] = [];
  const inline: string[] = [];
  function endLine() {
    const line = inline.join('').replace(/\s+/g, ' ').trim();
    if (line) lines.push(line);
    inline.length = 0;
  }
  function visit(node: Node) {
    if (node.nodeType === Node.TEXT_NODE) {
      inline.push(node.textContent ?? '');
      return;
    }
    const tag = node.nodeName;
    const block = /^(ARTICLE|ASIDE|SECTION|HEADER|FOOTER|DIV|P|H[1-6]|LI|BLOCKQUOTE|BR|HR|FIGURE|TR|PRE|DT|DD)$/.test(tag);
    if (block) endLine();
    if (tag === 'TD' || tag === 'TH') inline.push(' ');
    if (tag === 'IMG') {
      const alt = (node as Element).getAttribute('alt');
      if (alt) inline.push(' [' + alt + '] ');
    }
    if (tag === 'PRE') lines.push(node.textContent ?? '');
    else node.childNodes.forEach(visit);
    if (block) endLine();
  }
  visit(root);
  endLine();
  return lines.join('\n\n').trim();
}

export function validatePng(bytes: ArrayBuffer) {
  const header = new Uint8Array(bytes);
  const signature = [137, 80, 78, 71, 13, 10, 26, 10];
  if (bytes.byteLength > MAX_IMAGE_BYTES || bytes.byteLength < 33 ||
      !signature.every((byte, i) => byte === header[i])) throw new Error('png');
  const view = new DataView(bytes);
  const pixels = view.getUint32(16) * view.getUint32(20);
  if (!pixels || pixels > 32_000_000) throw new Error('pixels');
}

export function validClip(text: string, hasImage: boolean): boolean {
  return (hasImage || Boolean(text.trim())) && text.length <= MAX_PAGE_BYTES &&
    new TextEncoder().encode(text).length <= MAX_PAGE_BYTES;
}
