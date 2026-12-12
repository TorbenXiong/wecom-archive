import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { vi } from "vitest";
import { ExportDialog } from "./Overlays";
import type { ConversationSummary } from "../domain/types";
import { ConversationDirectoryError } from "../lib/server-api";

function conversation(id: number, overrides: Partial<ConversationSummary> = {}): ConversationSummary {
  return {
    id: `synthetic-${id}`, title: `合成会话 ${id}`, initials: "合成", accent: "blue",
    lastMessage: "合成记录", lastAt: "--", unread: 0, messageCount: 1, mediaCount: 0,
    participantCount: 0, isGroup: false, ...overrides,
  };
}

function dialogProps(choices: ConversationSummary[]) {
  return {
    token: "synthetic-token", scope: "selected_conversations" as const, format: "json" as const,
    dataRedaction: true, simplify: true, pretty: true, conversationOrder: "descending" as const,
    messageOrder: "descending" as const, onConversationOrderChange: vi.fn(), onMessageOrderChange: vi.fn(),
    onSimplifyChange: vi.fn(), onPrettyChange: vi.fn(), messageCount: 2, mediaCount: 0,
    conversations: choices, selectedConversationId: "synthetic-2", onScopeChange: vi.fn(),
    onFormatChange: vi.fn(), onDataRedactionChange: vi.fn(), onOpenDirectoryFailed: vi.fn(),
    onClose: vi.fn(), onConfirm: vi.fn(async () => undefined),
  };
}

it("keeps selected export conversations editable when the directory page is reset", async () => {
  const choices = [conversation(1), conversation(2)];
  const props = dialogProps(choices);
  const { rerender } = render(<ExportDialog {...props} />);
  rerender(<ExportDialog {...props} conversations={[choices[0]]} />);
  const retained = screen.getByText("合成会话 2").closest("label")!.querySelector("input")!;
  expect(retained).toBeChecked();
  fireEvent.click(retained);
  fireEvent.click(screen.getByText("合成会话 1").closest("label")!.querySelector("input")!);
  fireEvent.click(screen.getByText("开始导出"));
  await waitFor(() => expect(props.onConfirm).toHaveBeenCalledWith(
    { conversationIds: ["synthetic-1"], startDate: undefined, endDate: undefined },
    expect.any(AbortSignal), expect.any(Function),
  ));
});

it("combines type, name and inclusive message limits, then replaces the preselection", () => {
  const props = dialogProps([
    conversation(1, { title: "产品答疑 A", isGroup: true, messageCount: 10 }),
    conversation(2, { title: "产品答疑 B", messageCount: 15 }),
    conversation(3, { title: "产品答疑 测试", isGroup: true, messageCount: 15 }),
    conversation(4, { title: "VIP 服务", isGroup: true, messageCount: 20 }),
    conversation(5, { title: "VIP 内部", isGroup: true, messageCount: 10 }),
    conversation(6, { title: "产品答疑 C", isGroup: true, messageCount: 21 }),
    conversation(7, { title: "普通群", isGroup: true, messageCount: 18 }),
    conversation(8, { title: "VIP 体验", isGroup: true, messageCount: 9 }),
  ]);
  render(<ExportDialog {...props} />);
  fireEvent.click(screen.getByRole("button", { name: /群会话/ }));
  fireEvent.change(screen.getByLabelText("名称包含"), { target: { value: "答疑 vip" } });
  fireEvent.change(screen.getByLabelText("名称排除"), { target: { value: "测试，内部" } });
  fireEvent.change(screen.getByLabelText("最少消息数"), { target: { value: "10" } });
  fireEvent.change(screen.getByLabelText("最多消息数"), { target: { value: "20" } });
  expect(screen.getByText("匹配 2 个 · 共选 1 个")).toBeInTheDocument();
  expect(screen.getByText(/含筛选外 1 个/)).toBeInTheDocument();
  fireEvent.click(screen.getByText("仅选匹配"));
  expect(screen.queryByText(/含筛选外/)).not.toBeInTheDocument();
  fireEvent.click(screen.getByText("开始导出"));
  expect(props.onConfirm).toHaveBeenCalledWith(
    { conversationIds: ["synthetic-1", "synthetic-4"] }, expect.any(AbortSignal), expect.any(Function),
  );
});

it("adds, inverts and removes only matches, retaining other types and manual choices", () => {
  const props = dialogProps([
    conversation(1, { kind: "application" }), conversation(2), conversation(3, { kind: "assistant" }),
    conversation(4, { kind: "document" }), conversation(5, { kind: "temporary" }), conversation(6, { kind: "system" }),
  ]);
  render(<ExportDialog {...props} />);
  fireEvent.click(screen.getByRole("button", { name: /应用会话 2/ }));
  fireEvent.click(screen.getByRole("button", { name: /文档会话/ }));
  fireEvent.click(screen.getByText("全选匹配"));
  expect(screen.getByText("匹配 3 个 · 共选 4 个")).toBeInTheDocument();
  fireEvent.click(screen.getByText("合成会话 3"));
  fireEvent.click(screen.getByText("反选匹配"));
  expect(screen.getByText("匹配 3 个 · 共选 2 个")).toBeInTheDocument();
  fireEvent.click(screen.getByText("重置筛选"));
  fireEvent.change(screen.getByLabelText("选择状态"), { target: { value: "selected" } });
  expect(screen.getByText("合成会话 3")).toBeInTheDocument();
  expect(screen.getByText("合成会话 2")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /私人会话/ }));
  fireEvent.click(screen.getByText("取消匹配"));
  expect(screen.getByText("没有符合条件的会话")).toBeInTheDocument();
  expect(screen.getByText("仅选匹配")).toBeDisabled();
  fireEvent.click(screen.getByText("开始导出"));
  expect(props.onConfirm).toHaveBeenCalledWith(
    { conversationIds: ["synthetic-3"] }, expect.any(AbortSignal), expect.any(Function),
  );
});

it("will not batch select partial results and can retry a failed directory request", async () => {
  const props = dialogProps([conversation(2)]);
  const load = vi.fn().mockImplementationOnce(async (_signal, progress) => {
    progress(1, 2);
    throw new ConversationDirectoryError("第 2 个会话读取失败（HTTP 502）。");
  }).mockResolvedValueOnce([conversation(1), conversation(2)]);
  render(<ExportDialog {...props} loadDirectory={load} />);
  expect(screen.getByRole("status")).toHaveTextContent("1 / 2");
  expect(await screen.findByRole("alert")).toHaveTextContent("HTTP 502");
  expect(screen.getByText("反选匹配")).toBeDisabled();
  fireEvent.change(screen.getByLabelText("名称包含"), { target: { value: "合成" } });
  fireEvent.click(await screen.findByText("重新加载"));
  expect(await screen.findByText("合成会话 1")).toBeInTheDocument();
  expect(screen.getByLabelText("名称包含")).toHaveValue("合成");
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  fireEvent.click(screen.getByText("反选匹配"));
  fireEvent.click(screen.getByText("开始导出"));
  expect(props.onConfirm).toHaveBeenCalledWith(
    { conversationIds: ["synthetic-1"] }, expect.any(AbortSignal), expect.any(Function),
  );
});

it("cancels pending directory requests on unmount", () => {
  const load = vi.fn((_signal: AbortSignal) => new Promise<ConversationSummary[]>(() => undefined));
  const { unmount } = render(<ExportDialog {...dialogProps([conversation(2)])} loadDirectory={load} />);
  unmount();
  expect(load.mock.calls[0][0].aborted).toBe(true);
});

it("keeps the checked set but leaves hidden date filters out after switching scopes", () => {
  const props = dialogProps([conversation(1), conversation(2)]);
  const { rerender } = render(<ExportDialog {...props} />);
  fireEvent.click(screen.getByText("全选匹配"));
  rerender(<ExportDialog {...props} scope="date_range" />);
  fireEvent.change(screen.getByLabelText("开始日期"), { target: { value: "2026-01-01" } });
  rerender(<ExportDialog {...props} />);
  expect(screen.getByText("匹配 2 个 · 共选 2 个")).toBeInTheDocument();
  fireEvent.click(screen.getByText("开始导出"));
  expect(props.onConfirm).toHaveBeenCalledWith(
    { conversationIds: ["synthetic-2", "synthetic-1"], startDate: undefined, endDate: undefined },
    expect.any(AbortSignal), expect.any(Function),
  );
});

it("rejects invalid bounds and never submits an empty selection", async () => {
  const props = dialogProps([conversation(2)]);
  render(<ExportDialog {...props} />);
  fireEvent.change(screen.getByLabelText("最少消息数"), { target: { value: "10" } });
  fireEvent.change(screen.getByLabelText("最多消息数"), { target: { value: "9" } });
  expect(screen.getByRole("alert")).toHaveTextContent("最少消息数不能超过最多消息数");
  expect(screen.getByText("全选匹配")).toBeDisabled();
  fireEvent.click(screen.getByText("清空已选"));
  fireEvent.click(screen.getByText("开始导出"));
  expect(await screen.findByText("请至少选择一个会话。")).toBeInTheDocument();
  expect(props.onConfirm).not.toHaveBeenCalled();
});
