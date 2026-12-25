import { Image, Upload, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { MessageItem } from "../domain/types";
import { getMediaObjectUrl } from "../lib/server-api";

export function ImageAttachment({ token, attachment, supplement }: {
  token: string;
  attachment: NonNullable<MessageItem["attachment"]>;
  supplement?: { onChoose: () => void; uploading: boolean };
}) {
  const [objectUrl, setObjectUrl] = useState<string>();
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string>();
  const [previewOpen, setPreviewOpen] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const controller = useRef<AbortController | undefined>(undefined);
  const pending = useRef<Promise<string> | undefined>(undefined);
  const loaded = useRef<string | undefined>(undefined);

  const load = () => {
    const signal = controller.current!.signal;
    if (!pending.current) {
      setLoading(true);
      setError(undefined);
      pending.current = getMediaObjectUrl(token, attachment.contentHash!, signal).then((url) => {
        if (signal.aborted) {
          URL.revokeObjectURL(url);
          signal.throwIfAborted();
        }
        loaded.current = url;
        setObjectUrl(url);
        return url;
      }).catch((cause) => {
        if (!signal.aborted) {
          pending.current = undefined;
          setError("图片读取失败，请点击重试。");
        }
        throw cause;
      }).finally(() => {
        if (!signal.aborted) setLoading(false);
      });
    }
    // Visibility and user clicks share the same request and successful result.
    return pending.current;
  };

  useEffect(() => {
    const abort = new AbortController();
    controller.current = abort;
    const element = button.current;
    let observer: IntersectionObserver | undefined;
    if (attachment.contentHash && element && typeof IntersectionObserver !== "undefined") {
      observer = new IntersectionObserver((entries) => {
        if (abort.signal.aborted || !entries.some((entry) => entry.isIntersecting)) return;
        observer?.disconnect();
        void load().catch(() => undefined);
      }, { root: element.closest(".forwarded-dialog ol, .message-scroll"), rootMargin: "120px 0px" });
      observer.observe(element);
    }
    return () => {
      abort.abort();
      observer?.disconnect();
      pending.current = undefined;
      if (loaded.current) URL.revokeObjectURL(loaded.current);
      loaded.current = undefined;
    };
  }, [token, attachment.contentHash]);

  const open = async () => {
    const signal = controller.current!.signal;
    try {
      await load();
      if (!signal.aborted) setPreviewOpen(true);
    } catch { /* The shared load reports errors; cancellation stays silent. */ }
  };

  return <>
    <button ref={button} className={`image-preview${supplement ? " supplementable" : ""}`} type="button" aria-label={`${supplement ? "补传图片" : "查看图片"} ${attachment.name}`} aria-busy={loading || supplement?.uploading} onClick={() => supplement ? supplement.onChoose() : void open()} disabled={!attachment.contentHash && (!supplement || supplement.uploading)}>
      {objectUrl ? <img src={objectUrl} alt={attachment.name} decoding="async" /> : <div className="mini-layout"><span /><span /><span /><span /></div>}
      <div>{supplement ? <Upload size={15} /> : <Image size={15} />}{supplement ? supplement.uploading ? "正在上传…" : "点击补传图片" : loading ? "正在读取…" : error || (!attachment.contentHash ? "未采集图片内容" : objectUrl || attachment.supplemented ? attachment.meta : "点击加载图片")}</div>
    </button>
    {previewOpen && objectUrl && <ImagePreview name={attachment.name} url={objectUrl} onClose={() => setPreviewOpen(false)} />}
  </>;
}

function ImagePreview({ name, url, onClose }: { name: string; url: string; onClose: () => void }) {
  const preview = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = preview.current!;
    if (dialog.showModal) dialog.showModal();
    else dialog.open = true;
  }, []);
  const close = () => {
    if (preview.current?.close) preview.current.close();
    else onClose();
  };
  return <dialog ref={preview} className="media-preview-dialog" aria-label={`图片预览 ${name}`} onClose={onClose}
    onClick={(event) => { if (event.target === event.currentTarget) close(); }}>
    <button type="button" aria-label="关闭图片预览" onClick={close}><X size={20} /></button>
    <img src={url} alt={name} />
    <span>{name}</span>
  </dialog>;
}
