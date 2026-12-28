import { useEffect, useState } from 'react';
import { Camera, FileText, Globe, Loader2 } from 'lucide-react';
import { tauriApi } from '../../services/tauri';
import { useAppStore } from '../../stores/useAppStore';
import type { DocumentVersionSummary, VisitDetail } from '../../types';
import { decodePage, extractSnapshotText, MAX_IMAGE_BYTES, MAX_PAGE_BYTES, validClip, validatePng } from './capture';

export const button = 'inline-flex items-center justify-center gap-1.5 rounded-lg border border-slate-200 px-3 py-2 text-xs font-medium hover:bg-slate-100 disabled:opacity-50 dark:border-slate-700 dark:hover:bg-slate-800';
export const primary = 'inline-flex items-center justify-center gap-1.5 rounded-lg bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50';

export function SnapshotImage({ bytes }: { bytes: ArrayBuffer }) {
  const [src, setSrc] = useState('');
  useEffect(() => {
    const url = URL.createObjectURL(new Blob([bytes], { type: 'image/png' }));
    setSrc(url);
    return () => URL.revokeObjectURL(url);
  }, [bytes]);
  return src ? <img src={src} alt="PNG" className="mx-auto max-w-full rounded-lg" /> : null;
}

type Props = {
  visit: Pick<VisitDetail, 'url' | 'url_id' | 'title'>;
  saved: (item: DocumentVersionSummary) => void;
  cancel: () => void;
};

export function SnapshotEditor({ visit, saved, cancel }: Props) {
  const language = useAppStore(s => s.language);
  const ui = (zh: string, en: string) => language === 'en-US' ? en : zh;
  const [body, setBody] = useState('');
  const [method, setMethod] = useState('clip');
  const [image, setImage] = useState<ArrayBuffer>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const valid = validClip(body, !!image);

  async function load(file?: File) {
    if (busy) return;
    setBusy(true);
    setError('');
    const png = file?.type === 'image/png' || file?.name.toLowerCase().endsWith('.png');
    try {
      if (file && file.size > (png ? MAX_IMAGE_BYTES : MAX_PAGE_BYTES)) throw new Error('size');
      const bytes = file ? await file.arrayBuffer() : await tauriApi.previewSnapshotPage(visit.url_id, visit.url);
      if (png) {
        validatePng(bytes);
        const bitmap = await createImageBitmap(new Blob([bytes], { type: 'image/png' }));
        bitmap.close();
        setImage(bytes);
        return;
      }
      const source = decodePage(bytes);
      const text = file && /\.(txt|md)$/i.test(file.name) ? source : extractSnapshotText(source);
      if (!text.trim()) throw new Error('empty');
      setMethod(file ? 'file' : 'web');
      setBody(text);
    } catch {
      setError(png ? ui('请使用 2 MiB 以内、最多 3200 万像素的 PNG 截图。', 'Use a PNG up to 2 MiB and 32 megapixels.')
        : file ? ui('请选择有正文的 UTF-8 文件，最大 4 MiB。', 'Choose a UTF-8 file with readable text, up to 4 MiB.')
        : ui('未能读取公开正文。页面可能已失效、跳转或需要登录。可直接粘贴文字或截图。', 'No public text retrieved. The page may redirect, require login or be offline. Paste text or a screenshot instead.'));
    } finally {
      setBusy(false);
    }
  }

  async function save() {
    if (busy || !valid) return;
    setBusy(true);
    setError('');
    try {
      const item = await tauriApi.saveDocumentVersion({
        url_id: visit.url_id,
        canonical_url: visit.url,
        title: visit.title || visit.url,
        markdown: body.trim() ? body : null,
        capture_method: body.trim() ? method : 'screenshot',
        extractor_version: 'browsory-time-machine-v1',
        assets: image ? [{ asset_name: 'snapshot.png', mime_type: 'image/png', bytes: Array.from(new Uint8Array(image)) }] : [],
      });
      if (!item?.id || item.url_id !== visit.url_id) throw new Error('save');
      saved(item);
    } catch {
      setError(ui('保存失败。请检查保险库状态、隐私规则与可用空间。', 'Save failed. Check vault status, privacy rules and available space.'));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="mx-auto flex w-full max-w-3xl flex-col gap-4 p-6">
      <h3 className="text-lg font-semibold">{ui('保存新快照', 'Save a snapshot')}</h3>
      <p className="text-sm leading-relaxed text-slate-500 dark:text-slate-400">
        {ui('「读取当前网页」会直接访问上方网址（含查询参数），不携带浏览器登录状态。只提取当前正文，无法还原访问当天的页面。', 'Fetch sends the URL above, including its query, directly to the site without browser cookies. It retrieves today’s text, not the page from your visit.')}
      </p>
      <div className="flex flex-wrap items-center gap-2">
        <button type="button" className={button} disabled={busy || !!body || !/^https?:\/\//i.test(visit.url)} onClick={() => void load()}>
          <Globe size={15} />{ui('读取当前网页', 'Fetch current page')}
        </button>
        {(['text', 'png'] as const).map(kind => (
          <label key={kind} className={button + ' relative cursor-pointer focus-within:ring-2 has-[:disabled]:opacity-50'}>
            {kind === 'png' ? <Camera size={15} /> : <FileText size={15} />}
            {kind === 'png' ? ui('附加 PNG 截图', 'Attach PNG') : ui('导入 HTML / TXT / MD', 'Import HTML / TXT / MD')}
            <input className="absolute inset-0 w-full cursor-pointer opacity-0" type="file"
              disabled={busy || (kind === 'text' ? !!body : !!image)}
              accept={kind === 'png' ? '.png' : '.html,.htm,.txt,.md'}
              onChange={event => {
                const file = event.target.files?.[0];
                event.target.value = '';
                if (file) void load(file);
              }} />
          </label>
        ))}
        {busy && <Loader2 size={16} className="animate-spin" />}
      </div>
      <textarea className="min-h-52 w-full resize-y rounded-xl border border-slate-200 bg-transparent p-4 text-sm leading-7 outline-blue-500 dark:border-slate-700"
        aria-label={ui('快照正文', 'Snapshot text')} disabled={busy} value={body}
        placeholder={ui('在这里粘贴文字或按 Ctrl+V 粘贴截图。确认内容后再保存。', 'Paste text or a screenshot here. Review before saving.')}
        onPaste={event => {
          const file = event.clipboardData.files[0];
          if (!file || file.type !== 'image/png') return;
          event.preventDefault();
          if (!image) void load(file);
        }}
        onChange={event => { setBody(event.target.value); setMethod('clip'); }} />
      {image && <div className="space-y-2">
        <button type="button" disabled={busy} className={button} onClick={() => setImage(undefined)}>{ui('移除截图', 'Remove image')}</button>
        <SnapshotImage bytes={image} />
      </div>}
      {error && <p role="alert" className="text-sm text-rose-600 dark:text-rose-300">{error}</p>}
      <div className="flex flex-wrap items-center gap-3">
        <span className="mr-auto text-xs text-slate-500 dark:text-slate-400">
          {body.trim() && !valid ? ui('正文超过 4 MiB', 'Text exceeds 4 MiB') : ui('仅保存框内文字和所附截图', 'Only the text above and attached PNG are saved')}
        </span>
        <button type="button" className={button} disabled={busy} onClick={cancel}>{ui('取消', 'Cancel')}</button>
        <button type="button" className={primary} disabled={busy || !valid} onClick={() => void save()}>{ui('保存到保险库', 'Save to vault')}</button>
      </div>
    </div>
  );
}
