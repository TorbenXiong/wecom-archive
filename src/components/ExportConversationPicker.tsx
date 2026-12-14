import { useEffect, useMemo, useRef, useState } from "react";
import { conversationKindLabel } from "../domain/conversations";
import type { ConversationSummary } from "../domain/types";
import { ConversationDirectoryError } from "../lib/server-api";

export type LoadExportDirectory = (
  signal: AbortSignal,
  onProgress: (loaded: number, total: number) => void,
) => Promise<ConversationSummary[]>;

interface PickerProps {
  directory: ReturnType<typeof useExportDirectory>;
  disabled: boolean;
  selected: ReadonlyMap<string, ConversationSummary>;
  onChange: (next: Map<string, ConversationSummary>) => void;
}

const pageSize = 100;
const emptyFilters = {
  kinds: [] as string[],
  include: "",
  exclude: "",
  minimum: "",
  maximum: "",
  selection: "all",
};

function keywords(value: string) {
  return value.toLowerCase().split(/[\s,，、]+/).filter(Boolean);
}

export function useExportDirectory(load: LoadExportDirectory | undefined, conversations: ConversationSummary[]) {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<{
    source: LoadExportDirectory;
    rows?: ConversationSummary[];
    error?: string;
    progress?: string;
  }>();
  useEffect(() => {
    if (!load) {
      setResult(undefined);
      return;
    }
    const controller = new AbortController();
    load(controller.signal, (loaded, total) => {
      if (!controller.signal.aborted) setResult({ source: load, progress: `${loaded} / ${total}` });
    }).then((rows) => {
      if (!controller.signal.aborted) setResult({ source: load, rows });
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) setResult({
        source: load,
        error: error instanceof ConversationDirectoryError ? error.message : "会话目录解析失败，请重新加载。",
      });
    });
    return () => controller.abort();
  }, [load, attempt]);

  const current = result?.source === load ? result : undefined;
  const rows = current?.rows ?? conversations;
  const byId = useMemo(() => new Map(rows.map((row) => [row.id, row])), [rows]);
  return {
    byId,
    loading: Boolean(load && !current?.rows && !current?.error),
    progress: current?.progress,
    error: current?.error,
    retry: () => { setResult(undefined); setAttempt((value) => value + 1); },
  };
}

export function ExportConversationPicker({ directory, disabled, selected, onChange }: PickerProps) {
  const [filters, setFilters] = useState(emptyFilters);
  const [page, setPage] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const update = (changes: Partial<typeof filters>) => {
    if (list.current) list.current.scrollTop = 0;
    setPage(0);
    setFilters({ ...filters, ...changes });
  };
  const choices = useMemo(() => {
    // A sidebar refresh can drop selected rows from the visible page. Keep them editable.
    const rows = Array.from(directory.byId.values());
    for (const [id, row] of selected) if (!directory.byId.has(id)) rows.push(row);
    return rows;
  }, [directory.byId, selected]);
  const kinds = useMemo(() => {
    const counts = new Map<string, number>();
    for (const row of choices) {
      const label = conversationKindLabel(row);
      counts.set(label, (counts.get(label) ?? 0) + 1);
    }
    return counts;
  }, [choices]);
  const include = keywords(filters.include);
  const exclude = keywords(filters.exclude);
  const min = Number(filters.minimum);
  const max = filters.maximum ? Number(filters.maximum) : Infinity;
  const invalidRange = min > max || [filters.minimum, filters.maximum].some(
    (value) => value !== "" && (!/^\d+$/.test(value) || !Number.isSafeInteger(Number(value))),
  );
  const matches = invalidRange ? [] : choices.filter((row) => {
    if (filters.kinds.length && !filters.kinds.includes(conversationKindLabel(row))) return false;
    if (row.messageCount < min || row.messageCount > max) return false;
    if (filters.selection !== "all" && selected.has(row.id) !== (filters.selection === "selected")) return false;
    const name = row.title.toLowerCase();
    return (!include.length || include.some((word) => name.includes(word))) && !exclude.some((word) => name.includes(word));
  });
  const matchedSelected = matches.reduce((count, row) => count + Number(selected.has(row.id)), 0);
  const outside = selected.size - matchedSelected;
  const pages = Math.ceil(matches.length / pageSize);
  const currentPage = Math.min(page, Math.max(0, pages - 1));
  const incomplete = directory.loading || Boolean(directory.error);
  const noBatch = incomplete || matches.length === 0;

  function select(action: "replace" | "add" | "invert" | "remove", rows: ConversationSummary[]) {
    const next = action === "replace" ? new Map<string, ConversationSummary>() : new Map(selected);
    for (const row of rows) {
      if (action === "remove" || (action === "invert" && next.has(row.id))) next.delete(row.id);
      else next.set(row.id, row);
    }
    onChange(next);
  }

  return <fieldset className="export-conversation-picker" disabled={disabled}>
    <legend>选择会话（已选 {selected.size} 个）</legend>
    <div className="picker-kinds" role="group" aria-label="会话类型（可多选）">
      <button type="button" aria-pressed={!filters.kinds.length} onClick={() => update({ kinds: [] })}>全部类型</button>
      {Array.from(kinds, ([label, count]) => {
        const active = filters.kinds.includes(label);
        return <button key={label} type="button" aria-pressed={active} onClick={() => update({
          kinds: active ? filters.kinds.filter((item) => item !== label) : [...filters.kinds, label],
        })}>{label} <small>{count}</small></button>;
      })}
    </div>
    <div className="picker-keywords">
      <label>名称包含
        <input type="search" placeholder="群名或联系人，多个词用空格分隔" value={filters.include} onChange={(event) => update({ include: event.target.value })} />
      </label>
      <label>名称排除
        <input type="search" placeholder="如 内部 通知" value={filters.exclude} onChange={(event) => update({ exclude: event.target.value })} />
      </label>
    </div>
    <div className="picker-filters">
      消息数
      <input inputMode="numeric" aria-label="最少消息数" placeholder="最少" value={filters.minimum} onChange={(event) => update({ minimum: event.target.value })} />
      至
      <input inputMode="numeric" aria-label="最多消息数" placeholder="最多" value={filters.maximum} onChange={(event) => update({ maximum: event.target.value })} />
      <select aria-label="选择状态" value={filters.selection} onChange={(event) => update({ selection: event.target.value })}>
        <option value="all">全部状态</option>
        <option value="selected">只看已选</option>
        <option value="unselected">只看未选</option>
      </select>
      <button type="button" onClick={() => update(emptyFilters)}>重置筛选</button>
    </div>
    {directory.loading && <div role="status">正在加载会话目录 {directory.progress}，完成后可批量选择…</div>}
    {directory.error && <div role="alert">{directory.error} 批量选择已暂停。<button type="button" onClick={directory.retry}>重新加载</button></div>}
    <div className="picker-actions">
      <button type="button" className="picker-replace" disabled={noBatch} onClick={() => select("replace", matches)} title="替换已有选择，只导出符合当前条件的会话">仅选匹配</button>
      <button type="button" disabled={noBatch || matchedSelected === matches.length} onClick={() => select("add", matches)} title="保留原有选择，追加所有匹配会话">全选匹配</button>
      <button type="button" disabled={noBatch} onClick={() => select("invert", matches)}>反选匹配</button>
      <button type="button" disabled={incomplete || !matchedSelected} onClick={() => select("remove", matches)}>取消匹配</button>
      <button type="button" disabled={!selected.size} onClick={() => onChange(new Map())}>清空已选</button>
    </div>
    <div className="picker-summary" aria-live="polite">
      <span>{incomplete ? "当前已加载" : "匹配"} {matches.length} 个 · 共选 {selected.size} 个</span>
      {outside > 0 && <strong>含筛选外 {outside} 个，也会导出</strong>}
    </div>
    <div className="picker-rows" ref={list} key={currentPage}>
      {matches.slice(currentPage * pageSize, (currentPage + 1) * pageSize).map((row) =>
        <label key={row.id}>
          <input type="checkbox" checked={selected.has(row.id)} onChange={() => select("invert", [row])} />
          <span title={row.title}>{row.title}</span>
          <small>{conversationKindLabel(row)}</small>
          <small>{row.messageCount.toLocaleString("zh-CN")} 条</small>
        </label>
      )}
      {invalidRange ? <div role="alert">请填写非负整数，最少消息数不能超过最多消息数。</div>
        : !matches.length && !incomplete && <div>没有符合条件的会话</div>}
    </div>
    {pages > 1 && <div className="picker-pages">
      <span>批量选择涵盖所有匹配页</span>
      <button type="button" disabled={!currentPage} onClick={() => setPage(currentPage - 1)}>上一页</button>
      <span>{currentPage + 1} / {pages}</span>
      <button type="button" disabled={currentPage + 1 >= pages} onClick={() => setPage(currentPage + 1)}>下一页</button>
    </div>}
  </fieldset>;
}
