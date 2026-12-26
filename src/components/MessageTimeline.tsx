import { ChevronDown, ChevronLeft, ChevronRight, ChevronUp, Download, ExternalLink, FileText, Megaphone, MessagesSquare, MoreVertical, SlidersHorizontal, Upload, X } from "lucide-react";
import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import type { ConversationSummary, MessageItem, ParticipantItem } from "../domain/types";
import { conversationKindLabel } from "../domain/conversations";
import { getMediaObjectUrl, openMediaFile, ServerApiError, supplementMedia, type MediaSupplementResult } from "../lib/server-api";
import { useRemoteWorkspace } from "../lib/remote-workspace";
import { ParticipantCard } from "./ParticipantCard";
import { ImageAttachment } from "./ImageAttachment";
import { VoiceAttachment } from "./VoiceAttachment";

interface MessageTimelineProps {
  token: string;
  conversation: ConversationSummary;
  messages: MessageItem[];
  participants: ParticipantItem[];
  status?: string;
  pageIndex?: number;
  pageSize?: number;
  totalMessages?: number;
  totalPages?: number;
  onPageChange?: (pageIndex: number) => void;
  onPageSizeChange?: (pageSize: number) => void;
  onPreviousPage?: () => void;
  onNextPage?: () => void;
  targetMessageId?: string;
  onTargetLocated?: () => void;
  onLocateQuote?: (messageId: string, signal: AbortSignal) => Promise<void>;
  onMediaSupplemented?: (messageId: string, ordinal: number, result: MediaSupplementResult) => void;
  sortAscending?: boolean;
  onSortChange?: (ascending: boolean) => void;
}

export function MessageTimeline({
  token,
  conversation,
  messages,
  participants,
  status,
  pageIndex = 0,
  pageSize = 200,
  totalMessages = conversation.messageCount,
  totalPages = Math.max(1, Math.ceil((totalMessages || conversation.messageCount) / pageSize)),
  onPageChange,
  onPageSizeChange,
  onPreviousPage,
  onNextPage,
  onLocateQuote,
  onMediaSupplemented,
  targetMessageId,
  onTargetLocated,
  sortAscending = false,
  onSortChange,
}: MessageTimelineProps) {
  const [selectedParticipant, setSelectedParticipant] = useState<ParticipantItem>();
  const [highlightedMessageId, setHighlightedMessageId] = useState<string>();
  const [showTopJump, setShowTopJump] = useState(false);
  const [showBottomJump, setShowBottomJump] = useState(false);
  const [pageInput, setPageInput] = useState(String(pageIndex + 1));
  const [locatingQuote, setLocatingQuote] = useState(false);
  const [quoteError, setQuoteError] = useState("");
  const quoteController = useRef<AbortController | undefined>(undefined);
  const highlightTimer = useRef<number | undefined>(undefined);
  const scrollRef = useRef<HTMLDivElement>(null);
  useEffect(() => () => window.clearTimeout(highlightTimer.current), []);
  useEffect(() => {
    quoteController.current?.abort();
    setLocatingQuote(false);
    setQuoteError("");
    return () => quoteController.current?.abort();
  }, [conversation.id, pageIndex, pageSize, sortAscending, token]);
  useEffect(() => {
    // A new navigation supersedes pending quotes. Clearing an acknowledged
    // highlight is not navigation and must not cancel a newer user request.
    if (!targetMessageId) return;
    quoteController.current?.abort();
    setLocatingQuote(false);
    setQuoteError("");
  }, [targetMessageId]);
  useEffect(() => {
    setPageInput(String(Math.min(pageIndex + 1, totalPages)));
  }, [pageIndex, totalPages]);
  const ordered = useMemo(() => {
    const visible = messages.filter((message) => !(message.direction === "system" && isOpaqueSystemIdentifier(message.body)));
    return !onSortChange && sortAscending ? [...visible].reverse() : visible;
  }, [messages, onSortChange, sortAscending]);
  const participantsById = useMemo(() => new Map(participants.map((participant) => [participant.id, participant])), [participants]);
  const boundaryDate = ordered[0]?.sentAt ? new Intl.DateTimeFormat("zh-CN", { year: "numeric", month: "2-digit", day: "2-digit" }).format(new Date(ordered[0].sentAt)) : "";

  const showParticipant = (message: MessageItem) => {
    setSelectedParticipant(participantsById.get(message.senderId) || { id: message.senderId, name: message.senderName });
  };

  const locateMessage = (messageId: string) => {
    quoteController.current?.abort();
    setQuoteError("");
    setLocatingQuote(false);
    const target = scrollRef.current?.querySelector<HTMLElement>(`[data-message-id="${CSS.escape(messageId)}"]`);
    if (target) {
      target.scrollIntoView({ behavior: "smooth", block: "center" });
      window.clearTimeout(highlightTimer.current);
      setHighlightedMessageId(messageId);
      highlightTimer.current = window.setTimeout(() => setHighlightedMessageId((current) => current === messageId ? undefined : current), 1800);
    } else if (onLocateQuote) {
      const controller = new AbortController();
      quoteController.current = controller;
      setLocatingQuote(true);
      const timer = window.setTimeout(() => {
        controller.abort();
        setLocatingQuote(false);
        setQuoteError("定位原消息超时，请重试。");
      }, 30000);
      void onLocateQuote(messageId, controller.signal).catch((reason) => {
        if (!controller.signal.aborted) setQuoteError(reason instanceof Error ? reason.message : "无法定位原消息，请重试。");
      }).finally(() => {
        window.clearTimeout(timer);
        if (!controller.signal.aborted) setLocatingQuote(false);
      });
      controller.signal.addEventListener("abort", () => window.clearTimeout(timer), { once: true });
    }
  };

  useEffect(() => {
    const element = scrollRef.current;
    if (!element) return;
    const updateJumpButtons = () => {
      if (!ordered.length) {
        setShowTopJump(false);
        setShowBottomJump(false);
        return;
      }
      setShowTopJump(element.scrollTop > 56);
      setShowBottomJump(element.scrollHeight - element.scrollTop - element.clientHeight > 56);
    };
    updateJumpButtons();
    element.addEventListener("scroll", updateJumpButtons, { passive: true });
    return () => element.removeEventListener("scroll", updateJumpButtons);
  }, [ordered.length]);

  const scrollToEdge = (edge: "top" | "bottom") => {
    const element = scrollRef.current;
    element?.scrollTo({ top: edge === "top" ? 0 : element.scrollHeight, behavior: "smooth" });
  };

  useEffect(() => {
    if (targetMessageId) return;
    const element = scrollRef.current;
    if (!element) return;
    if (typeof element.scrollTo === "function") element.scrollTo({ top: 0, behavior: "auto" });
    else element.scrollTop = 0;
  }, [pageIndex]);

  useEffect(() => {
    if (!targetMessageId) return;
    const target = Array.from(scrollRef.current?.querySelectorAll<HTMLElement>("[data-message-id]") || [])
      .find((item) => item.dataset.messageId === targetMessageId);
    if (!target) return;
    target.scrollIntoView({ behavior: "smooth", block: "center" });
    // An earlier navigation to the same message must not clear its new highlight.
    window.clearTimeout(highlightTimer.current);
    setHighlightedMessageId(targetMessageId);
    onTargetLocated?.();
    highlightTimer.current = window.setTimeout(() => setHighlightedMessageId((current) => current === targetMessageId ? undefined : current), 2200);
  }, [ordered, onTargetLocated, targetMessageId]);

  return (
    <section className="timeline-pane" aria-label="消息时间线">
      <header className="timeline-header">
        <div className="timeline-heading"><h1>{conversation.title}</h1><em className="conversation-kind-badge">{conversationKindLabel(conversation)}</em></div>
        <div className="timeline-actions">
          <button type="button" onClick={() => onSortChange?.(!sortAscending)}><SlidersHorizontal size={15} />按时间{sortAscending ? "升序" : "降序"}</button>
          <button className="icon-button" type="button" aria-label="更多操作"><MoreVertical size={18} /></button>
        </div>
      </header>
      {locatingQuote && <div className="timeline-location-status" role="status">正在定位原消息…<button type="button" onClick={() => { quoteController.current?.abort(); setLocatingQuote(false); }}>取消定位</button></div>}
      {quoteError && <div className="timeline-location-status error" role="alert">{quoteError}</div>}
      <div className="date-divider">{boundaryDate && <span>{sortAscending ? `较早消息在前 · ${boundaryDate}` : `最近消息 · ${boundaryDate}`}</span>}</div>
      <div className="message-scroll-frame">
        <div className="message-scroll" ref={scrollRef}>
          {ordered.length === 0 ? <div className="empty-state"><span>{status || "当前条件下没有消息"}</span></div> : ordered.map((message) => <MessageRow key={message.id} token={token} message={message} highlighted={highlightedMessageId === message.id} onShowParticipant={() => showParticipant(message)} onLocateQuote={locateMessage} onMediaSupplemented={message.conversationId === conversation.id ? onMediaSupplemented : undefined} />)}
        </div>
        {showTopJump && <button className="latest-position-button at-top" type="button" onClick={() => scrollToEdge("top")} aria-label="到最上面" title="到最上面"><ChevronUp size={17} />到最上面</button>}
        {showBottomJump && <button className="latest-position-button" type="button" onClick={() => scrollToEdge("bottom")} aria-label="到最下面" title="到最下面"><ChevronDown size={17} />到最下面</button>}
      </div>
      <footer className="timeline-footer">
        <span className="pagination-total">共 {totalMessages.toLocaleString("zh-CN")} 条消息</span>
        <div className="pagination-controls">
          <label className="page-size-select">每页
            <select aria-label="每页数量" value={pageSize} onChange={(event) => onPageSizeChange?.(Number(event.target.value))}>
              {[100, 200, 500].map((size) => <option key={size} value={size}>{size}</option>)}
            </select>条
          </label>
          <button type="button" aria-label="上一页" disabled={pageIndex === 0} onClick={onPreviousPage}><ChevronLeft size={17} /></button>
          <span className="page-jump">第 <input aria-label="跳转页码" inputMode="numeric" min={1} max={totalPages} value={pageInput} onChange={(event) => setPageInput(event.target.value.replace(/\D/g, ""))} onBlur={() => commitPageInput(pageInput, totalPages, onPageChange)} onKeyDown={(event) => { if (event.key === "Enter") { commitPageInput(pageInput, totalPages, onPageChange); event.currentTarget.blur(); } }} /> / {totalPages} 页</span>
          <button type="button" aria-label="下一页" disabled={pageIndex >= totalPages - 1} onClick={onNextPage}><ChevronRight size={17} /></button>
        </div>
      </footer>
      {selectedParticipant && <ParticipantCard participant={participantsById.get(selectedParticipant.id) || selectedParticipant} onClose={() => setSelectedParticipant(undefined)} />}
    </section>
  );
}

function commitPageInput(value: string, totalPages: number, onPageChange?: (pageIndex: number) => void): void {
  const parsed = Number.parseInt(value, 10);
  const page = Number.isFinite(parsed) ? Math.min(Math.max(parsed, 1), totalPages) : 1;
  onPageChange?.(page - 1);
}

function isOpaqueSystemIdentifier(value?: string): boolean {
  const compact = value?.trim() || "";
  return /^\d{8,}$/.test(compact) || /^[0-9a-f-]{24,}$/i.test(compact);
}

function MessageRow({ token, message, highlighted, onShowParticipant, onLocateQuote, onMediaSupplemented }: {
  token: string;
  message: MessageItem;
  highlighted: boolean;
  onShowParticipant: () => void;
  onLocateQuote: (messageId: string) => void;
  onMediaSupplemented?: MessageTimelineProps["onMediaSupplemented"];
}) {
  if (message.lifecycle === "recalled") {
    return <article className={highlighted ? "message-row highlighted" : "message-row"} data-message-id={message.id}>
      <div className="message-content">
        <div className="message-meta"><button className="sender-name" type="button" onClick={onShowParticipant}>{message.senderName}</button><time className="message-time">{formatFullTimestamp(message.sentAt)}</time></div>
        <div className="message-bubble recalled-message">消息已撤回</div>
      </div>
    </article>;
  }
  if (message.direction === "system" && !message.forwardedChat) {
    const announcement = message.rawType === "group_announcement" || message.body?.includes("公告");
    return <article className={highlighted ? "message-row system-message-row highlighted" : "message-row system-message-row"} data-message-id={message.id}>
      <div className="message-content">
        <div className="message-meta"><span className="system-sender-name">{message.senderName || "系统"}</span><time className="message-time">{formatFullTimestamp(message.sentAt)}</time></div>
        <div className={announcement ? "message-bubble announcement-message" : "message-bubble"}>{announcement && <Megaphone size={14} />}<RichMessageText body={message.body || "系统消息"} segments={message.richSegments} /></div>
      </div>
    </article>;
  }
  const body = message.body?.trim();
  const attachmentOnly = Boolean(
    message.attachment
      && !message.quote
      && (message.type === "image" || message.type === "file")
      && (!body || body === (message.attachment.originalName || message.attachment.name).trim()),
  );
  const attachment = message.attachment && <Attachment key={JSON.stringify([token, message.attachment.kind, message.attachment.contentHash, message.attachment.supplementOrdinal, Boolean(onMediaSupplemented)])} token={token} messageId={message.id} attachment={message.attachment} transcript={message.attachment.kind === "audio" && message.body ? <RichMessageText body={message.body} segments={message.richSegments} /> : undefined} onMediaSupplemented={onMediaSupplemented} />;
  return (
    <article className={highlighted ? "message-row highlighted" : "message-row"} data-message-id={message.id}>
      <div className="message-content">
        <div className="message-meta"><button className="sender-name" type="button" onClick={onShowParticipant}>{message.senderName}</button><time className="message-time">{formatFullTimestamp(message.sentAt)}</time></div>
        {message.forwardedChat
          ? <ForwardedChat token={token} messageId={message.id} chat={message.forwardedChat} />
          : attachmentOnly
          ? <div className="message-attachment-only">{attachment}</div>
          : <div className={message.attachment?.kind === "audio" ? "message-bubble voice-message" : "message-bubble"}>
            {message.quote && <button className="quote-block" type="button" onClick={() => onLocateQuote(message.quote!.id)} title="定位到原消息"><span><strong>{message.quote.sender}</strong>{message.quote.time && <> · {message.quote.time}</>}</span><p>{message.quote.body}</p></button>}
            {message.body && message.attachment?.kind !== "audio" && <RichMessageText body={message.body} segments={message.richSegments} />}
            {attachment}
          </div>}
      </div>
    </article>
  );
}

type ForwardedChatData = NonNullable<MessageItem["forwardedChat"]>;

function ForwardedChat({ token, messageId, chat }: { token: string; messageId: string; chat: ForwardedChatData }) {
  const [open, setOpen] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  return <>
    <button className="message-bubble forwarded-card" type="button" aria-haspopup="dialog"
      aria-label={`查看合并转发 ${chat.title}，共 ${chat.items.length} 条`}
      onClick={() => { setOpen(true); dialog.current?.showModal(); }}>
      <strong>{chat.title}</strong>
      {chat.items.slice(0, 3).map((item, index) =>
        <span className="forwarded-preview" key={index}>{item.sender && `${item.sender}：`}{item.text}</span>
      )}
      <span className="forwarded-count"><MessagesSquare size={14} />合并转发 · {chat.items.length} 条<ChevronRight size={15} /></span>
    </button>
    <dialog className="forwarded-dialog" ref={dialog} aria-label={chat.title}
      onClose={(event) => { if (event.target === event.currentTarget) setOpen(false); }}
      onClick={(event) => { if (event.target === event.currentTarget) event.currentTarget.close(); }}>
      <header>
        <h2>{chat.title}</h2>
        <button className="icon-button" type="button" aria-label="关闭聊天记录" onClick={() => dialog.current?.close()}><X size={18} /></button>
      </header>
      {open && <ol>{chat.items.map((item, index) => <li key={index}>
        {(item.sender || item.sent_at_utc) && <div className="message-meta">
          <strong>{item.sender}</strong>
          {item.sent_at_utc && <time className="message-time">{formatFullTimestamp(item.sent_at_utc)}</time>}
        </div>}
        <ForwardedBody token={token} messageId={messageId} item={item} />
      </li>)}</ol>}
    </dialog>
  </>;
}

function ForwardedBody({ token, messageId, item }: { token: string; messageId: string; item: ForwardedChatData["items"][number] }) {
  if (!item.images.size && !item.files.size) return <RichMessageText body={item.text} />;
  const lines = item.text.split("\n");
  const nodes: ReactNode[] = [];
  let start = 0;
  lines.forEach((line, index) => {
    const file = item.files.get(index);
    const media = file ?? item.images.get(index);
    const marker = file ? `[文件] ${file.name}` : "[图片]";
    if (!media || !line.endsWith(marker)) return;
    // A nested chat can prefix an attachment with its author's name.
    const text = lines.slice(start, index);
    if (line !== marker) text.push(line.slice(0, -marker.length));
    if (text.length) nodes.push(<RichMessageText key={index} body={text.join("\n")} />);
    const key = JSON.stringify([token, index, media.contentHash, media.name]);
    if (media.kind === "image") nodes.push(<ImageAttachment key={key} token={token} attachment={media} />);
    if (file) nodes.push(<Attachment key={`file-${key}`} token={token} messageId={messageId} attachment={{ ...file, kind: "document" }} />);
    start = index + 1;
  });
  if (start < lines.length) nodes.push(<RichMessageText key={lines.length} body={lines.slice(start).join("\n")} />);
  return <div className="forwarded-body">{nodes}</div>;
}

const knownWeComEmoji: Record<string, string> = {
  "便便": "💩",
  "微笑": "🙂",
  "撇嘴": "🙁",
  "色": "😍",
  "发呆": "😳",
  "得意": "😎",
  "流泪": "😢",
  "害羞": "😊",
  "闭嘴": "🤐",
  "睡": "😴",
  "大哭": "😭",
  "发怒": "😡",
  "调皮": "😜",
  "龇牙": "😁",
  "惊讶": "😲",
  "难过": "😞",
  "酷": "😎",
  "偷笑": "🤭",
  "可爱": "🥰",
  "白眼": "🙄",
  "鼓掌": "👏",
  "疑问": "❓",
  "再见": "👋",
  "强": "👍",
  "弱": "👎",
};

function RichMessageText({ body, segments }: { body: string; segments?: MessageItem["richSegments"] }) {
  const card = parseWeComCard(body);
  if (card) {
    return <div className="wecom-rich-card"><h3>{renderInline(card.title)}</h3><div className="wecom-card-lines">{card.lines.map((line, index) => <div className="wecom-card-line" key={`${line}-${index}`}>{renderInline(line)}</div>)}</div></div>;
  }
  if (segments?.length) {
    return <div className="message-rich-text">{segments.map((segment, index) => segment.kind === "emoji"
      ? <WeComEmoji key={`${segment.text}-${index}`} label={segment.text} />
      : <span key={`${segment.text}-${index}`}>{segment.text}</span>)}</div>;
  }
  const tokenPattern = /\[([^\]\r\n]{1,24})\]/g;
  const nodes: ReactNode[] = [];
  let cursor = 0;
  let match: RegExpExecArray | null;
  while ((match = tokenPattern.exec(body))) {
    if (match.index > cursor) nodes.push(body.slice(cursor, match.index));
    const token = match[1];
    nodes.push(knownWeComEmoji[token] ? <WeComEmoji key={`${match.index}-${token}`} label={token} /> : match[0]);
    cursor = match.index + match[0].length;
  }
  if (cursor < body.length) nodes.push(body.slice(cursor));
  return <div className="message-rich-text">{nodes}</div>;
}

function parseWeComCard(body: string): { title: string; lines: string[] } | undefined {
  const lines = body.replace(/\r\n?/g, "\n").split("\n");
  const title = lines[0]?.match(/^#{1,6}\s+(.+)$/)?.[1]?.trim();
  if (!title) return undefined;
  const nonEmpty = lines.slice(1).filter((line) => line.trim());
  const cardLines = nonEmpty.map((line) => line.match(/^>\s?(.*)$/)?.[1]);
  return cardLines.length > 0 && cardLines.every((line): line is string => line !== undefined)
    ? { title, lines: cardLines }
    : undefined;
}

function renderInline(value: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  const pattern = /<font\b([^>]*)>([\s\S]*?)<\/font>|\[([^\]\r\n]{1,24})\]/gi;
  let cursor = 0;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(value))) {
    if (match.index > cursor) nodes.push(value.slice(cursor, match.index));
    if (match[1] !== undefined) {
      const color = match[1].match(/\bcolor=["'](info|warning|comment)["']/i)?.[1]?.toLowerCase();
      nodes.push(color
        ? <span className={`wecom-card-${color}`} key={`${match.index}-${color}`}>{renderInline(match[2])}</span>
        : <Fragment key={`${match.index}-font`}>{renderInline(match[2])}</Fragment>);
    } else nodes.push(knownWeComEmoji[match[3]] ? <WeComEmoji key={`${match.index}-${match[3]}`} label={match[3]} /> : match[0]);
    cursor = match.index + match[0].length;
  }
  if (cursor < value.length) nodes.push(value.slice(cursor));
  return nodes;
}

function WeComEmoji({ label }: { label: string }) {
  const normalized = label.replace(/^\[|\]$/g, "");
  const emoji = knownWeComEmoji[normalized];
  return <span className="wecom-emoji" role="img" aria-label={`企业微信表情：${normalized}`} title={`企业微信表情：${normalized}`}>{emoji || label}</span>;
}

function formatFullTimestamp(value: string): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  const pad = (part: number) => String(part).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function Attachment({ token, messageId, attachment, transcript, onMediaSupplemented }: {
  token: string;
  messageId: string;
  attachment: NonNullable<MessageItem["attachment"]>;
  transcript?: ReactNode;
  onMediaSupplemented?: MessageTimelineProps["onMediaSupplemented"];
}) {
  const [objectUrl, setObjectUrl] = useState<string>();
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string>();
  const [confirmRun, setConfirmRun] = useState(false);
  const remote = useRemoteWorkspace();
  const active = useRef(true);
  const fileInput = useRef<HTMLInputElement>(null);
  const uploadRequest = useRef<AbortController | undefined>(undefined);
  const canSupplement = attachment.supplementOrdinal !== undefined && !attachment.contentHash && Boolean(onMediaSupplemented);
  const isImage = attachment.kind === "image";
  const uploadLabel = `${isImage ? "补传图片" : "补传文件"} ${attachment.name}`;
  useEffect(() => {
    active.current = true;
    return () => { active.current = false; uploadRequest.current?.abort(); };
  }, []);
  useEffect(() => () => {
    if (objectUrl) URL.revokeObjectURL(objectUrl);
  }, [objectUrl]);
  const open = async (save = false) => {
    if (!attachment.contentHash || loading) return;
    setLoading(true);
    setError(undefined);
    try {
      if (save || remote) {
        const url = objectUrl || await getMediaObjectUrl(token, attachment.contentHash);
        if (!active.current) { if (!objectUrl) URL.revokeObjectURL(url); return; }
        if (!objectUrl) setObjectUrl(url);
        const link = document.createElement("a");
        link.href = url;
        link.download = attachment.name;
        document.body.appendChild(link);
        link.click();
        link.remove();
      } else {
        await openMediaFile(token, attachment.contentHash, attachment.name);
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "附件操作失败，请重试。");
    } finally {
      setLoading(false);
    }
  };
  const upload = async (file: File) => {
    const ordinal = attachment.supplementOrdinal;
    if (ordinal === undefined || !canSupplement || !onMediaSupplemented || uploadRequest.current) return;
    setError(undefined);
    if (file.size > 2 * 1024 * 1024 * 1024) {
      setError("文件大小不能超过 2 GB。");
      return;
    }
    if (isImage && file.size === 0) {
      setError("图片内容为空，请重新选择。");
      return;
    }
    const controller = new AbortController();
    uploadRequest.current = controller;
    setLoading(true);
    try {
      const result = await supplementMedia(token, messageId, ordinal, file, controller.signal);
      if (!controller.signal.aborted) onMediaSupplemented(messageId, ordinal, result);
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause instanceof ServerApiError ? cause.message : "补传失败，请重试。");
    } finally {
      uploadRequest.current = undefined;
      if (!controller.signal.aborted) setLoading(false);
    }
  };
  const chooseSupplement = () => {
    if (canSupplement && !loading && !uploadRequest.current) fileInput.current?.click();
  };
  const supplementInput = canSupplement && <input ref={fileInput} type="file" hidden aria-label={`选择${uploadLabel}`} accept={isImage ? "image/png,image/jpeg,image/gif,image/webp,image/bmp" : undefined} onChange={(event) => {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (file) void upload(file);
  }} />;
  if (attachment.kind === "image") {
    // A changed credential or content hash owns a fresh request and URL lifetime.
    return <><ImageAttachment key={JSON.stringify([token, attachment.contentHash])} token={token} attachment={attachment} supplement={canSupplement ? { onChoose: chooseSupplement, uploading: loading } : undefined} />{supplementInput}{error && <p className="attachment-status" role="alert">{error}</p>}</>;
  }
  if (attachment.kind === "audio") {
    return <VoiceAttachment key={`${token}:${attachment.contentHash || attachment.name}`} token={token} attachment={attachment} transcript={transcript} />;
  }
  const executable = /\.(exe|msi|msp|com|bat|cmd|ps1|vbs|vbe|js|jse|wsf|wsh|scr|hta|lnk|reg|cpl)$/i.test(attachment.name);
  return <div className="file-attachment">
    <button className={`file-card${canSupplement ? " supplementable" : ""}${error ? " unavailable" : ""}`} type="button" onClick={() => canSupplement ? chooseSupplement() : executable && !remote ? setConfirmRun(true) : void open()} disabled={(!attachment.contentHash && !canSupplement) || loading} aria-busy={loading} aria-label={canSupplement ? uploadLabel : `${remote ? "下载" : "打开"}附件 ${attachment.name}`} title={canSupplement ? "点击补传文件" : attachment.contentHash ? `${remote ? "下载" : "打开"} ${attachment.name}` : "未采集附件内容"}>
      <span className="file-icon"><FileText size={20} /></span>
      <span><strong>{attachment.name}</strong><small>{canSupplement ? loading ? "正在上传…" : "点击补传文件" : loading ? "正在处理…" : attachment.meta}</small></span>
      {canSupplement ? <Upload size={17} /> : remote ? <Download size={17} /> : <ExternalLink size={17} />}
    </button>
    {attachment.contentHash
      ? !remote && <button className="attachment-save" type="button" disabled={loading} onClick={() => void open(true)} aria-label={`保存附件 ${attachment.name}`}><Download size={13} />保存附件</button>
      : !canSupplement && <p className="attachment-status" role="status">未采集附件内容。请在企业微信中下载源文件，再使用“包含全内容”重新采集。</p>}
    {supplementInput}
    {error && <p className="attachment-status" role="alert">{error}</p>}
    {confirmRun && <div className="modal-backdrop" role="presentation"><section className="modal-card" role="dialog" aria-modal="true" aria-label="确认运行附件" onKeyDown={(event) => { if (event.key === "Escape") setConfirmRun(false); }}><h2>确认运行附件</h2><p>即将运行 {attachment.name}，可能启动安装程序或修改系统。请确认文件来源可信。</p><div className="modal-actions"><button className="secondary-button" type="button" autoFocus onClick={() => setConfirmRun(false)}>取消</button><button className="primary-button" type="button" onClick={() => { setConfirmRun(false); void open(); }}>确认运行</button></div></section></div>}
  </div>;
}
