import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { StrictMode } from "react";
import { afterEach, vi } from "vitest";
import App from "../App";
import * as serverApi from "../lib/server-api";
import { ArchiveTaskPendingError, type ArchiveTaskKind, type ArchiveTaskProgress } from "../lib/long-task";

const accessToken = "0123456789abcdefghijklmnop";
const originalScrollIntoView = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView");

function installApiMock() {
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/archive/updates")) return new Promise<Response>(() => undefined);
    if (url.includes("/archive/summary")) {
      return Response.json({ conversation_count: 1, message_count: 1, media_count: 0, revision: 1, local_collection_available: true });
    }
    if (url.includes("/conversations")) {
      return Response.json([{
        conversation_id: "conversation-1",
        display_name: "真实 API 会话",
        conversation_type: "group",
        last_message_at: "2026-09-07T10:24:00Z",
        message_count: 1,
        media_count: 0,
        participant_count: 3,
      }]);
    }
    if (url.includes("/messages/count")) {
      return Response.json({ total: 1 });
    }
    if (url.includes("/messages")) {
      return Response.json([{
        stable_message_id: "message-1",
        conversation_id: "conversation-1",
        sender_id: "participant-1",
        sent_at: "2026-09-07T10:24:00Z",
        direction: "incoming",
        message_type: "text",
        body_text: "来自服务端归档的数据",
        lifecycle: "active",
        media: [],
        raw_type: "text",
      }]);
    }
    if (url.includes("/collection-targets")) {
      return Response.json({ targets: [
        {
          targetId: "server",
          kind: "server",
          displayName: "本机服务端",
          status: "online",
          plans: [{ id: "local-plan-1", name: "本机默认计划", includeMedia: false, schedule: { mode: "daily", intervalMinutes: 60, dailyTime: "02:00" }, createdAt: "2026-09-21T01:00:00Z", updatedAt: "2026-09-21T01:00:00Z" }],
        },
        {
          targetId: "collector-1",
          kind: "collector",
          displayName: "销售电脑",
          status: "offline",
          clientVersion: "0.0.4",
          configRevision: 2,
          lastAppliedRevision: 1,
          plans: [{ id: "collector-1", name: "销售电脑", includeMedia: true, schedule: { mode: "interval", intervalMinutes: 60, dailyTime: "02:00" }, createdAt: "2026-09-21T01:00:00Z", updatedAt: "2026-09-21T01:00:00Z" }],
        },
      ] });
    }
    if (url.includes("/enterprise/config")) {
      const body = init?.body ? JSON.parse(String(init.body)) as { keyId?: string } : undefined;
      return Response.json({ configured: false, organizationId: "org-1", organizationName: "", uploadUrl: "http://127.0.0.1:9812", keyId: body?.keyId || "key-1", includeMedia: false, dataRedaction: false, offlineExportEnabled: false, collectorSchedule: { mode: "disabled", intervalMinutes: 60, dailyTime: "02:00" } });
    }
    if (url.includes("/enterprise/collectors")) {
      if (!init?.method || init.method === "GET") {
        return Response.json({ collectors: [{
          collectorId: "collector-1",
          fileName: "key-1-collector.exe",
          organizationName: "本企业",
          uploadUrl: "http://127.0.0.1:9812",
          includeMedia: true,
          dataRedaction: false,
          offlineExportEnabled: false,
          schedule: { mode: "interval", intervalMinutes: 60, dailyTime: "02:00" },
          createdAt: "2026-09-21T08:00:00Z",
          lastUploadAt: "2026-09-21T09:00:00Z",
          executableAvailable: true,
        }] });
      }
      return Response.json({ fileName: "key-1.exe", directory: "D:\\serverData\\collectors", organizationId: "org-1", keyId: "key-1", collectorId: "collector-1", artifact: "{}", executableGenerated: true });
    }
    if (url.includes("/imports/enterprise")) {
      return Response.json({ exportId: "export-1", batchCount: 1, inserted: 2, unchanged: 0, revised: 0 });
    }
    if (url.includes("/imports/json")) {
      return Response.json({ exportId: "json-export-1", batchCount: 1, inserted: 2, unchanged: 0, revised: 0 });
    }
    if (url.includes("/collections/local/progress")) {
      return Response.json({ running: true, percent: 52, stage: "扫描媒体目录", detail: "正在建立图片和文件索引，不会修改源目录。" });
    }
    if (url.includes("/collections/local")) {
      const includeMedia = new URL(url, "http://localhost").searchParams.get("include_media") === "true";
      return Response.json({ exportId: "local-export-1", batchCount: 1, inserted: 3, unchanged: 1, revised: 1, mediaCount: includeMedia ? 5 : 0, missingMediaCount: includeMedia ? 1 : 0 });
    }
    if (url.includes("/exports/local")) {
      return Response.json({ exportId: "local-file-1", fileName: "local-export.csv", directory: "D:\\serverData\\exports", messageCount: 238, mediaCount: 0, missingMediaCount: 0, manifestSha256: "hash" });
    }
    if (url.includes("/exports/open-directory")) return Response.json({ opened: true });
    return Response.json({}, { status: 404 });
  }));
}

async function connect(expectedTitle = "真实 API 会话") {
  fireEvent.change(screen.getByLabelText("服务端访问令牌"), { target: { value: accessToken } });
  fireEvent.click(screen.getByRole("button", { name: "验证并进入工作台" }));
  await screen.findByRole("heading", { name: "快速导出本机记录", level: 2 });
  fireEvent.click(screen.getByRole("button", { name: "会话" }));
  await screen.findByRole("heading", { name: expectedTitle, level: 1 });
}

afterEach(() => {
  if (originalScrollIntoView) Object.defineProperty(HTMLElement.prototype, "scrollIntoView", originalScrollIntoView);
  else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
  window.history.replaceState(null, "", "/");
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("long task result recovery", () => {
  const result: serverApi.ServerImportResult = {
    exportId: "synthetic-completed-task", batchCount: 1, inserted: 4, unchanged: 0, revised: 0, mediaCount: 0, missingMediaCount: 0,
  };

  function progress(taskId: string, kind: ArchiveTaskKind): ArchiveTaskProgress {
    return {
      taskId, kind, status: "running", stage: "合成后台任务", receivedBytes: 1024,
      startedAt: "2026-01-02T03:04:05Z", updatedAt: "2026-01-02T03:04:05Z",
    };
  }

  it("keeps an uncertain import locked and queries its original identity without uploading again", async () => {
    installApiMock();
    const taskId = "synthetic-pending-import";
    const upload = vi.spyOn(serverApi, "importClientJson").mockImplementation(async (_file, _token, onProgress) => {
      onProgress?.(progress(taskId, "import"));
      throw new ArchiveTaskPendingError(taskId, "import");
    });
    let finish!: (value: serverApi.ServerImportResult) => void;
    const resume = vi.spyOn(serverApi, "resumeArchiveTaskStatus").mockImplementation((_token, _id, _kind, onProgress) => {
      onProgress?.(progress(taskId, "import"));
      return new Promise((resolve) => { finish = resolve; });
    });
    render(<App />);
    await connect();
    fireEvent.change(screen.getByLabelText("导入会话"), { target: { files: [new File(["{}"], "synthetic.json", { type: "application/json" })] } });
    expect(await screen.findByRole("status", { name: "导入任务状态" })).toHaveTextContent("结果暂未确认");
    expect(screen.getByLabelText("导入会话")).toBeDisabled();
    expect(screen.queryByText("会话导入失败。")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "继续查询" }));
    expect(resume).toHaveBeenCalledWith(accessToken, taskId, "import", expect.any(Function));
    expect(upload).toHaveBeenCalledTimes(1);
    expect(screen.getByLabelText("导入会话")).toBeDisabled();
    await act(async () => { finish(result); });
    expect(await screen.findByText("会话导入完成：新增 4 条，更新 0 条消息。")).toBeInTheDocument();
    expect(screen.getByLabelText("导入会话")).toBeEnabled();
    expect(screen.queryByRole("status", { name: "导入任务状态" })).not.toBeInTheDocument();
    expect(upload).toHaveBeenCalledTimes(1);
  });

  it("blocks a second local collection while an unknown task can be queried to completion", async () => {
    installApiMock();
    const taskId = "synthetic-pending-collection";
    const collect = vi.spyOn(serverApi, "collectLocalArchive").mockImplementation(async (_token, _media, _root, _redaction, onProgress) => {
      onProgress?.(progress(taskId, "collection"));
      throw new ArchiveTaskPendingError(taskId, "collection");
    });
    let finish!: (value: serverApi.ServerImportResult) => void;
    const resume = vi.spyOn(serverApi, "resumeArchiveTaskStatus").mockImplementation((_token, _id, _kind, onProgress) => {
      onProgress?.(progress(taskId, "collection"));
      return new Promise((resolve) => { finish = resolve; });
    });
    render(<App />);
    await connect();
    fireEvent.click(screen.getByRole("button", { name: "采集本机" }));
    fireEvent.click(await screen.findByRole("button", { name: "仅采集文本" }));
    await waitFor(() => expect(screen.getByRole("status", { name: "本机采集任务状态" })).toHaveTextContent("结果暂未确认"));
    expect(screen.getByRole("button", { name: "采集中…" })).toBeDisabled();
    expect(screen.queryByRole("dialog", { name: "正在采集本机数据" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "继续查询" }));
    expect(resume).toHaveBeenCalledWith(accessToken, taskId, "collection", expect.any(Function));
    expect(collect).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "正在查询…" })).toBeDisabled();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await act(async () => { finish(result); });
    expect(await screen.findByText("本机采集完成：新增 4 条，更新 0 条消息。")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "会话" }));
    expect(await screen.findByRole("button", { name: "采集本机" })).toBeEnabled();
    expect(screen.queryByRole("status", { name: "本机采集任务状态" })).not.toBeInTheDocument();
    expect(collect).toHaveBeenCalledTimes(1);
  });

  it("reports a completed import separately from a directory refresh failure", async () => {
    installApiMock();
    const upload = vi.spyOn(serverApi, "importClientJson").mockResolvedValue(result);
    render(<App />);
    await connect();
    vi.spyOn(serverApi, "getArchiveSummary").mockRejectedValueOnce(new Error("synthetic refresh failure"));
    fireEvent.change(screen.getByLabelText("导入会话"), { target: { files: [new File(["{}"], "synthetic.json", { type: "application/json" })] } });
    expect(await screen.findByText("会话导入已完成，但列表暂时无法刷新，请稍后重新加载。")).toBeInTheDocument();
    expect(screen.queryByText("会话导入失败。")).not.toBeInTheDocument();
    expect(screen.getByLabelText("导入会话")).toBeEnabled();
    expect(upload).toHaveBeenCalledTimes(1);
  });
});

describe("archive workspace", () => {
  it("opens a search hit in another conversation using a page-aligned anchor", async () => {
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: vi.fn() });
    installApiMock();
    const fallback = vi.mocked(fetch).getMockImplementation()!;
    const pages: URLSearchParams[] = [];
    const result = { stable_message_id: "search-target", conversation_id: "R:search-target", conversation_name: "跨会话命中", sender_id: "participant-1", sent_at: "2026-09-07T10:24:00Z", direction: "incoming", message_type: "text", body_text: "搜索命中预览", lifecycle: "active", media: [], raw_type: "text" };
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/participants")) return Response.json([]);
      if (url.pathname === "/api/v1/search/messages") return Response.json([result]);
      if (url.pathname.endsWith("/position")) return Response.json({ conversation_id: result.conversation_id, offset_in_conversation: 450 });
      if (url.pathname === "/api/v1/messages/count") return Response.json({ total: 701 });
      if (url.pathname === "/api/v1/messages" && url.searchParams.get("conversation_id") === result.conversation_id) {
        pages.push(url.searchParams);
        return Response.json([{ ...result, body_text: "搜索命中正文" }]);
      }
      return fallback(input, init);
    });
    const { container } = render(<App />);
    await connect();
    fireEvent.change(screen.getByLabelText("打开全局搜索"), { target: { value: "命中" } });
    fireEvent.click(await screen.findByText("搜索命中预览"));
    await screen.findByText("搜索命中正文");
    await waitFor(() => expect(container.querySelector('[data-message-id="search-target"]')).toHaveClass("highlighted"));
    expect(screen.getByLabelText("跳转页码")).toHaveValue("3");
    expect(pages.at(-1)?.get("offset")).toBe("400");
    expect(pages.at(-1)?.get("anchor_message_id")).toBe("search-target");
    expect(pages.at(-1)?.get("anchor_shift")).toBe("-50");
    expect(pages.at(-1)?.get("anchor_revision")).toBe("1");
  });

  it.each([
    { sort: "desc", pageSize: 200, offset: 350, page: 2 },
    { sort: "asc", pageSize: 100, offset: 250, page: 3 },
  ])("locates quoted messages across pages with $sort order and $pageSize rows", async ({ sort, pageSize, offset, page }) => {
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: vi.fn() });
    installApiMock();
    const fallback = vi.mocked(fetch).getMockImplementation()!;
    const positions: string[] = [];
    const pages: URLSearchParams[] = [];
    const message = { stable_message_id: "quoted-source", conversation_id: "conversation-1", sender_id: "participant-1", sent_at: "2026-09-07T10:24:00.123456Z", direction: "incoming", message_type: "text", body_text: "引用消息正文", lifecycle: "active", media: [], raw_type: "text" };
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/participants")) return Response.json([]);
      if (url.pathname.endsWith("/position")) { positions.push(url.searchParams.get("sort")!); return Response.json({ conversation_id: "conversation-1", offset_in_conversation: offset }); }
      if (url.pathname.endsWith("/messages/count")) return Response.json({ total: 401 });
      if (url.pathname === "/api/v1/messages") {
        pages.push(url.searchParams);
        const start = Number(url.searchParams.get("offset"));
        return Response.json(start === 0 ? [{ ...message, quoted_message_id: "quoted-target", quoted_message: { ...message, stable_message_id: "quoted-target", body_text: "原消息预览" } }] : [{ ...message, stable_message_id: "quoted-target", body_text: "跨页原消息正文" }]);
      }
      return fallback(input, init);
    });
    const { container } = render(<App />);
    await connect();
    if (pageSize !== 200) fireEvent.change(screen.getByLabelText("每页数量"), { target: { value: String(pageSize) } });
    if (sort === "asc") fireEvent.click(screen.getByRole("button", { name: "按时间降序" }));
    fireEvent.click(await screen.findByRole("button", { name: /原消息预览/ }));
    await screen.findByText("跨页原消息正文");
    await waitFor(() => expect(container.querySelector('[data-message-id="quoted-target"]')).toHaveClass("highlighted"));
    expect(screen.getByLabelText("跳转页码")).toHaveValue(String(page));
    expect(positions).toEqual([sort]);
    expect(pages.at(-1)?.get("anchor_message_id")).toBe("quoted-target");
    expect(pages.at(-1)?.get("anchor_shift")).toBe(String(-(offset % pageSize)));
    expect(pages.at(-1)?.get("anchor_revision")).toBe("1");
  });

  it("ignores a quoted-message position response after manual navigation even if fetch ignores abort", async () => {
    installApiMock();
    const fallback = vi.mocked(fetch).getMockImplementation()!;
    let resolvePosition!: (response: Response) => void;
    let positionSignal: AbortSignal | null | undefined;
    const source = { stable_message_id: "source", conversation_id: "conversation-1", sender_id: "participant-1", sent_at: "2026-09-07T10:24:00Z", direction: "incoming", message_type: "text", body_text: "引用消息正文", lifecycle: "active", media: [], raw_type: "text", quoted_message_id: "target" };
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/position")) { positionSignal = init?.signal; return new Promise<Response>((resolve) => { resolvePosition = resolve; }); }
      if (url.pathname.endsWith("/messages/count")) return Response.json({ total: 601 });
      if (url.pathname === "/api/v1/messages") return Response.json(Number(url.searchParams.get("offset")) === 0 ? [source] : [{ ...source, stable_message_id: "other-page", body_text: "用户选择的下一页", quoted_message_id: undefined }]);
      return fallback(input, init);
    });
    render(<App />); await connect();
    fireEvent.click(await screen.findByTitle("定位到原消息"));
    await screen.findByText("正在定位原消息…");
    fireEvent.click(screen.getByRole("button", { name: "下一页" }));
    await screen.findByText("用户选择的下一页");
    expect(positionSignal?.aborted).toBe(true);
    await act(async () => resolvePosition(Response.json({ conversation_id: "conversation-1", offset_in_conversation: 500 })));
    expect(screen.getByLabelText("跳转页码")).toHaveValue("2");
    expect(screen.queryByText("正在定位原消息…")).not.toBeInTheDocument();
  });

  it("shows the first conversation page and loads later conversations for browsing and export on demand", async () => {
    installApiMock();
    const apiFetch = vi.mocked(fetch).getMockImplementation()!;
    let revision = 1;
    let resolveUpdate: ((response: Response) => void) | undefined;
    const rows = Array.from({ length: 51 }, (_, index) => ({
      conversation_id: `conversation-${index + 1}`, display_name: `分页会话 ${index + 1}`,
      last_message_at: "2026-11-01T00:00:00Z", message_count: 1, media_count: 0, participant_count: 0,
    }));
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/archive/updates")) return new Promise<Response>((resolve) => { resolveUpdate = resolve; });
      if (url.pathname.endsWith("/archive/summary")) return Response.json({ conversation_count: 51, message_count: 51, media_count: 0, revision });
      if (url.pathname === "/api/v1/conversations") {
        const offset = Number(url.searchParams.get("offset"));
        return Response.json(rows.slice(offset, offset + Number(url.searchParams.get("limit"))));
      }
      return apiFetch(input, init);
    });
    render(<App />);
    await connect("分页会话 1");
    const pane = screen.getByRole("complementary", { name: "会话列表" });
    expect(within(pane).getByText("共 51 个会话")).toBeInTheDocument();
    expect(within(pane).queryByText("分页会话 51")).not.toBeInTheDocument();
    expect(vi.mocked(fetch).mock.calls.filter(([url]) => String(url).includes("/conversations?"))).toHaveLength(1);
    fireEvent.click(within(pane).getByText("加载更多会话"));
    fireEvent.click(await within(pane).findByText("分页会话 51"));
    await screen.findByRole("heading", { name: "分页会话 51", level: 1 });
    await waitFor(() => expect(resolveUpdate).toBeDefined());
    revision = 2;
    await act(async () => { resolveUpdate?.(Response.json({ revision })); });
    await waitFor(() => expect(vi.mocked(fetch).mock.calls.filter(([url]) => String(url).includes("/conversations?limit=50&offset=0"))).toHaveLength(2));
    expect(screen.getByRole("heading", { name: "分页会话 51", level: 1 })).toBeInTheDocument();
    fireEvent.click(within(pane).getByText("导出"));
    const dialog = screen.getByRole("dialog", { name: "准备导出" });
    fireEvent.click(within(dialog).getByRole("radio", { name: "按会话（多选）" }));
    expect(within(dialog).getByText("分页会话 51").closest("label")?.querySelector("input")).toBeChecked();
    await waitFor(() => expect(within(dialog).getByText("全选匹配")).toBeEnabled());
  });

  it("exports exactly the matching groups across API and picker pages without expanding the sidebar", async () => {
    installApiMock();
    const apiFetch = vi.mocked(fetch).getMockImplementation()!;
    const rows = Array.from({ length: 405 }, (_, index) => ({
      conversation_id: index % 2 ? `S:${index}` : `R:${index}`,
      display_name: `合成服务 ${index}`, conversation_type: "direct",
      last_message_at: "2026-11-01T00:00:00Z", message_count: 1, media_count: 0, participant_count: 0,
    }));
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/archive/summary")) return Response.json({
        conversation_count: rows.length, message_count: rows.length, media_count: 0, revision: 1,
      });
      if (url.pathname.endsWith("/participants")) return Response.json([]);
      if (url.pathname === "/api/v1/conversations") {
        const offset = Number(url.searchParams.get("offset"));
        return Response.json(rows.slice(offset, offset + Number(url.searchParams.get("limit"))));
      }
      return apiFetch(input, init);
    });
    render(<App />);
    await connect("合成服务 0");
    const pane = screen.getByRole("complementary", { name: "会话列表" });
    fireEvent.click(within(pane).getByText("导出"));
    const dialog = within(screen.getByRole("dialog", { name: "准备导出" }));
    fireEvent.click(dialog.getByLabelText("按会话（多选）"));
    fireEvent.click(await dialog.findByRole("button", { name: /群会话 203/ }));
    fireEvent.click(dialog.getByText("反选匹配"));
    expect(dialog.getByText("匹配 203 个 · 共选 202 个")).toBeInTheDocument();
    fireEvent.click(dialog.getByText("下一页"));
    fireEvent.click(dialog.getByText("下一页"));
    expect(dialog.getByText("合成服务 404").closest("label")!.querySelector("input")).toBeChecked();
    expect(within(pane).queryByText("合成服务 404")).not.toBeInTheDocument();
    fireEvent.click(dialog.getByText("开始导出"));
    const sent = vi.mocked(fetch).mock.calls.find(([url]) => String(url).endsWith("/exports/start"));
    expect(JSON.parse(String(sent?.[1]?.body))).toMatchObject({
      scope: "selected_conversations",
      conversationIds: rows.filter((_, i) => i > 0 && i % 2 === 0).map((row) => row.conversation_id),
    });
    await waitFor(() => expect(dialog.getByText("开始导出")).toBeEnabled());
  });

  it("shows the export directory in the export dialog instead of the conversation toolbar", async () => {
    installApiMock();
    render(<App />);
    await connect();
    expect(screen.queryByRole("button", { name: "导出目录" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "导出" }));
    const dialog = screen.getByRole("dialog", { name: "准备导出" });
    const cornerActions = screen.getByRole("button", { name: "导出目录" }).parentElement;
    expect(cornerActions).toHaveClass("export-dialog-corner-actions");
    expect(dialog).toContainElement(cornerActions);
    fireEvent.click(screen.getByRole("button", { name: "导出目录" }));
    await waitFor(() => expect(vi.mocked(fetch).mock.calls.some(([url]) => String(url).endsWith("/exports/open-directory"))).toBe(true));
    vi.mocked(fetch).mockResolvedValueOnce(Response.json({ message: "无法打开导出目录。" }, { status: 500 }));
    fireEvent.click(screen.getByRole("button", { name: "导出目录" }));
    expect(await screen.findByText("无法打开导出目录。")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "导出目录" })).toBeEnabled();
  });

  it("shows startup progress instead of the access form while automatic authentication is pending", async () => {
    installApiMock();
    const apiFetch = vi.mocked(fetch).getMockImplementation()!;
    let releaseRequests!: () => void;
    const pending = new Promise<void>((resolve) => { releaseRequests = resolve; });
    vi.mocked(fetch).mockImplementation(async (...args) => {
      await pending;
      return apiFetch(...args);
    });
    window.history.replaceState(null, "", `/?view=archive#token=${accessToken}`);
    const storageSpy = vi.spyOn(Storage.prototype, "setItem");

    render(<StrictMode><App /></StrictMode>);
    expect(screen.getByRole("status")).toHaveTextContent("正在启动归档工作台");
    expect(screen.queryByLabelText("服务端访问令牌")).not.toBeInTheDocument();
    expect(screen.queryByText("连接归档工作台")).not.toBeInTheDocument();

    releaseRequests();
    expect(await screen.findByRole("heading", { name: "快速导出本机记录", level: 2 })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "本机" })).toHaveClass("active");
    for (const name of ["数据脱敏", "简化信息", "美化信息"]) expect(screen.getByRole("checkbox", { name })).toBeChecked();
    expect(screen.queryByText("正在启动归档工作台")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("服务端访问令牌")).not.toBeInTheDocument();
    expect(window.location.hash).toBe("");
    expect(window.location.search).toBe("?view=archive");
    expect(storageSpy).not.toHaveBeenCalled();
  });

  it("returns to manual connection after automatic authentication fails and allows retry", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => Response.json({}, { status: 401 })));
    window.history.replaceState(null, "", `/#token=${accessToken}`);
    render(<App />);

    expect(await screen.findByLabelText("服务端访问令牌")).toBeInTheDocument();
    expect(screen.queryByText("正在启动归档工作台")).not.toBeInTheDocument();
    expect(window.location.hash).toBe("");
    installApiMock();
    await connect();
  });

  it("shows manual connection immediately for an invalid startup token", () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    window.history.replaceState(null, "", "/#token=short");
    render(<App />);

    expect(screen.getByLabelText("服务端访问令牌")).toBeInTheDocument();
    expect(screen.queryByText("正在启动归档工作台")).not.toBeInTheDocument();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("loads conversations and messages from authenticated APIs without persisting the token", async () => {
    installApiMock();
    const storageSpy = vi.spyOn(Storage.prototype, "setItem");
    render(<App />);
    expect(screen.getByText("工作台")).toBeInTheDocument();
    await connect();
    expect(await screen.findByText("来自服务端归档的数据")).toBeInTheDocument();
    expect(screen.getAllByText(/已归档 1 条消息/).length).toBeGreaterThan(0);
    expect(storageSpy).not.toHaveBeenCalled();
  });

  it.each(["document", "group"])("labels M conversations correctly when the stored type is %s", async (storedType) => {
    installApiMock();
    const fallback = vi.mocked(fetch).getMockImplementation()!;
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      if (/\/conversations\?limit=\d+&offset=0$/.test(String(input))) {
        return Response.json([{ conversation_id: "M:12345", display_name: "测试工作周报", conversation_type: storedType, participant_names: ["不应替代标题的成员"], last_message_at: "2026-09-07T10:24:00Z", message_count: 1, media_count: 0, participant_count: 8 }]);
      }
      return fallback(input, init);
    });
    render(<App />);
    await connect("测试工作周报");
    expect(screen.getAllByText(storedType === "document" ? "文档会话" : "应用会话")).toHaveLength(2);
    expect(screen.queryByText("群会话")).not.toBeInTheDocument();
  });

  it("loads the next message page instead of keeping the first fixed slice", async () => {
    const messageRequests: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/archive/summary")) return Response.json({ conversation_count: 1, message_count: 201, media_count: 0, revision: 1, local_collection_available: false });
      if (url.includes("/conversations") && !url.includes("/messages")) return Response.json([{
        conversation_id: "S:person-a_person-b",
        display_name: "人员甲、人员乙",
        // A legacy archive may carry a stale group type; the S: identifier must win.
        conversation_type: "group",
        participant_names: ["人员甲", "人员乙"],
        last_message_at: "2026-09-07T10:24:00Z",
        message_count: 201,
        media_count: 0,
        participant_count: 2,
      }]);
      if (url.includes("/messages/count")) return Response.json({ total: 201 });
      if (url.includes("/messages")) {
        messageRequests.push(url);
        const offset = Number(new URL(url, "http://localhost").searchParams.get("offset") || 0);
        const limit = Number(new URL(url, "http://localhost").searchParams.get("limit") || 200);
        const count = Math.min(201 - offset, limit);
        return Response.json(Array.from({ length: count }, (_, index) => ({
          stable_message_id: `message-${offset + index}`,
          conversation_id: "S:person-a_person-b",
          sender_id: "person-a",
          sender_name: "人员甲",
          sent_at: `2026-09-07T10:${String((offset + index) % 60).padStart(2, "0")}:00Z`,
          direction: "incoming",
          message_type: "text",
          body_text: `消息 ${offset + index}`,
          lifecycle: "active",
          media: [],
          raw_type: "text",
        })));
      }
      if (url.includes("/participants")) return Response.json([]);
      return Response.json({}, { status: 404 });
    }));
    const { container } = render(<App />);
    fireEvent.change(screen.getByLabelText("服务端访问令牌"), { target: { value: accessToken } });
    fireEvent.click(screen.getByRole("button", { name: "验证并进入工作台" }));
    await screen.findByRole("heading", { name: "快速导出本机记录", level: 2 });
    fireEvent.click(screen.getByRole("button", { name: "会话" }));
    await screen.findByRole("heading", { name: "人员甲、人员乙", level: 1 });
    const pagination = within(container.querySelector<HTMLElement>(".timeline-footer")!);
    expect(screen.getAllByText("私人会话").length).toBeGreaterThan(0);
    expect(await screen.findByText(/共 201 条消息/)).toBeInTheDocument();
    expect(screen.getByLabelText("跳转页码")).toHaveValue("1");
    expect(screen.getByText((_, element) => element instanceof HTMLElement && element.classList.contains("page-jump") && element.textContent.includes("/ 2 页"))).toBeInTheDocument();
    fireEvent.click(pagination.getByRole("button", { name: "下一页" }));
    await waitFor(() => expect(messageRequests.some((url) => new URL(url, "http://localhost").searchParams.get("offset") === "200")).toBe(true));
    const nextPage = new URL(messageRequests.at(-1)!, "http://localhost").searchParams;
    expect(nextPage.get("anchor_message_id")).toBe("message-199");
    expect(nextPage.get("anchor_shift")).toBe("1");
    expect(nextPage.get("anchor_revision")).toBe("1");
    expect(await screen.findByText((_, element) => element instanceof HTMLElement && element.classList.contains("page-jump") && element.textContent.includes("/ 2 页"))).toBeInTheDocument();
    expect(pagination.getByRole("button", { name: "上一页" })).not.toBeDisabled();
    fireEvent.change(pagination.getByLabelText("每页数量"), { target: { value: "100" } });
    await waitFor(() => expect(messageRequests.some((url) => new URL(url, "http://localhost").searchParams.get("limit") === "100" && new URL(url, "http://localhost").searchParams.get("offset") === "0")).toBe(true));
    expect(new URL(messageRequests.at(-1)!, "http://localhost").searchParams.has("anchor_message_id")).toBe(false);
    expect(await screen.findByText((_, element) => element instanceof HTMLElement && element.classList.contains("page-jump") && element.textContent.includes("/ 3 页"))).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("跳转页码"), { target: { value: "99" } });
    fireEvent.blur(screen.getByLabelText("跳转页码"));
    await waitFor(() => expect(messageRequests.some((url) => new URL(url, "http://localhost").searchParams.get("offset") === "200" && new URL(url, "http://localhost").searchParams.get("limit") === "100")).toBe(true));
    expect(new URL(messageRequests.at(-1)!, "http://localhost").searchParams.has("anchor_message_id")).toBe(false);
    expect(await screen.findByText((_, element) => element instanceof HTMLElement && element.classList.contains("page-jump") && element.textContent.includes("/ 3 页"))).toBeInTheDocument();
    fireEvent.click(pagination.getByRole("button", { name: "上一页" }));
    await waitFor(() => expect(new URL(messageRequests.at(-1)!, "http://localhost").searchParams.get("offset")).toBe("100"));
    const previousPage = new URL(messageRequests.at(-1)!, "http://localhost").searchParams;
    expect(previousPage.get("anchor_message_id")).toBe("message-200");
    expect(previousPage.get("anchor_shift")).toBe("-100");
    fireEvent.click(screen.getByRole("button", { name: "按时间降序" }));
    await waitFor(() => expect(new URL(messageRequests.at(-1)!, "http://localhost").searchParams.get("sort")).toBe("asc"));
    expect(new URL(messageRequests.at(-1)!, "http://localhost").searchParams.has("anchor_message_id")).toBe(false);
  });

  it("renders missing attachment sizes from nullable API fields without null B", async () => {
    installApiMock();
    const fallback = vi.mocked(fetch).getMockImplementation()!;
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      if (String(input).includes("/messages?")) return Response.json([{
        stable_message_id: "missing-file", conversation_id: "conversation-1", sender_id: "participant-1", sent_at: "2026-09-07T10:24:00Z", direction: "incoming", message_type: "file", body_text: "missing.pdf", lifecycle: "active", raw_type: "20", media: [{ original_name: "missing.pdf", content_hash: null, size_bytes: null, mime_type: null, integrity: "missing" }],
      }]);
      return fallback(input, init);
    });
    render(<App />);
    await connect();
    expect(await screen.findByRole("button", { name: "补传文件 missing.pdf" })).toBeEnabled();
    expect(screen.getByText("点击补传文件")).toBeInTheDocument();
    expect(screen.queryByText(/null B/)).not.toBeInTheDocument();
  });

  it("can collapse and expand the conversation detail panel", async () => {
    installApiMock();
    render(<App />);
    await connect();
    expect(screen.getByRole("button", { name: "收起会话详情" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "收起会话详情" }));
    expect(screen.getByRole("button", { name: "展开会话详情" })).toBeInTheDocument();
    expect(screen.queryByText("导出范围")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "展开会话详情" }));
    expect(screen.getByText("群成员")).toBeInTheDocument();
  });

  it("keeps collector configuration in one card and exposes compact controls", async () => {
    installApiMock();
    render(<App />);
    await connect();
    fireEvent.click(screen.getByRole("button", { name: "采集端" }));
    expect(screen.getByRole("button", { name: "采集端管理" })).toHaveClass("active");
    expect(screen.getByRole("button", { name: "生成默认配置" })).toBeInTheDocument();
    expect(await screen.findByText("本机", { selector: "strong" })).toBeInTheDocument();
    expect(screen.getAllByText("销售电脑").length).toBeGreaterThan(0);
    expect(screen.queryByText(/配置 \d+\/\d+/, { exact: false })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "生成采集端" })).not.toBeInTheDocument();
    expect(screen.getByLabelText("检索采集端")).toBeInTheDocument();
    expect(screen.getByRole("switch", { name: "编辑模式" })).not.toBeChecked();
    expect(screen.getAllByRole("button", { name: "采集" })).toHaveLength(2);
    fireEvent.click(screen.getByRole("switch", { name: "编辑模式" }));
    expect(screen.queryAllByRole("button", { name: "编辑" })).toHaveLength(0);
    expect(screen.getByRole("button", { name: "还原" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "保存" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "生成默认配置" }));
    expect(screen.queryByLabelText("员工告知内容")).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue("加密传输本机企业微信聊天记录到服务端")).not.toBeInTheDocument();
    expect(screen.queryByText("采集前向员工展示，请清晰说明用途和范围。")).not.toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "采集端配置" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "生成采集端" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "采集端列表" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "采集端目录" })).toBeInTheDocument();
    const collectorActions = screen.getByRole("button", { name: "生成采集端" }).closest("footer");
    expect([...(collectorActions?.querySelectorAll("button") ?? [])].map((button) => button.textContent)).toEqual(["采集端目录", "生成采集端"]);
    expect(screen.getByLabelText("加密密钥：")).toHaveValue("key-1");
    expect(screen.getByLabelText("访问令牌：")).toHaveValue(accessToken);
    expect(screen.getByRole("button", { name: "重新生成加密密钥" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "重新生成服务端访问令牌" })).toBeInTheDocument();
    expect(screen.getByLabelText("支持离线导出")).toBeInTheDocument();
    expect(screen.getByText("采集计划", { selector: ".collector-continuous-row strong" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("radio", { name: "按间隔" }));
    expect(vi.mocked(fetch).mock.calls.some(([url, init]) => String(url).includes("/enterprise/config") && init?.method === "PUT")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "生成采集端" }));
    await waitFor(() => {
      const configCall = vi.mocked(fetch).mock.calls.find(([url, init]) => String(url).includes("/enterprise/config") && init?.method === "PUT");
      expect(JSON.parse(String(configCall?.[1]?.body))).toMatchObject({ collectorSchedule: { mode: "interval", intervalMinutes: 60, dailyTime: "02:00" } });
    });
    expect(screen.getByRole("button", { name: "生成采集端" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "保存配置" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "导出记录" })).not.toBeInTheDocument();
    expect(screen.queryByText("企微归档")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "会话" }));
    expect(screen.getByLabelText("导入会话")).toBeInTheDocument();
  });

  it("imports an encrypted package from the conversation page", async () => {
    installApiMock();
    render(<App />);
    await connect();
    const input = screen.getByLabelText("导入会话");
    expect(input).toHaveAttribute("accept", ".wca,.json");
    fireEvent.change(input, { target: { files: [new File(["wca"], "archive.wca", { type: "application/octet-stream" })] } });
    expect(await screen.findByText("会话导入完成：新增 2 条消息。"),).toBeInTheDocument();
  });

  it("keeps local collection running once while the user navigates and reports completion on the current page", async () => {
    installApiMock();
    const fallback = vi.mocked(fetch).getMockImplementation()!;
    let finishCollection!: () => void;
    const collection = new Promise<void>((resolve) => { finishCollection = resolve; });
    const submissions: string[] = [];
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.includes("/collections/local?") && init?.method === "POST") {
        submissions.push(url);
        await collection;
      }
      return fallback(input, init);
    });
    render(<App />);
    await connect();
    fireEvent.click(screen.getByRole("button", { name: "采集本机" }));
    expect(await screen.findByRole("dialog", { name: "本机采集" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "仅采集文本" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "采集中…" })).toBeDisabled();
    expect(await screen.findByText("扫描媒体目录")).toBeVisible();
    expect(screen.getByRole("progressbar", { name: "本机采集进度" })).toHaveAttribute("value", "52");
    fireEvent.click(screen.getByRole("button", { name: "采集端" }));
    expect(await screen.findByRole("button", { name: "采集中…" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "本机" }));
    expect(await screen.findByRole("heading", { name: "快速导出本机记录" })).toBeVisible();
    expect(screen.getByRole("status", { name: "本机采集任务状态" })).toHaveTextContent("52%");
    await act(async () => { finishCollection(); });
    expect(await screen.findByText("本机采集完成：新增 3 条，更新 1 条消息。")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "快速导出本机记录" })).toBeVisible();
    expect(screen.queryByRole("progressbar", { name: "本机采集进度" })).not.toBeInTheDocument();
    expect(submissions).toHaveLength(1);
    expect(submissions[0]).toContain("include_media=false");
    expect(submissions[0]).toContain("data_redaction=false");
  });

  it("can include images and files in a local collection", async () => {
    installApiMock();
    render(<App />);
    await connect();
    fireEvent.click(screen.getByRole("button", { name: "采集本机" }));
    const redaction = await screen.findByRole("checkbox", { name: "数据脱敏" });
    expect(redaction).not.toBeChecked();
    fireEvent.click(redaction);
    fireEvent.click(await screen.findByRole("button", { name: "包含全内容" }));
    expect(await screen.findByText("本机全内容采集完成：新增 3 条，图片和附件已处理。")).toBeInTheDocument();
    expect(vi.mocked(fetch).mock.calls.some(([url]) => String(url).includes("/collections/local?include_media=true"))).toBe(true);
    expect(vi.mocked(fetch).mock.calls.some(([url]) => String(url).includes("data_redaction=true"))).toBe(true);
  });

  it.each(["collection", "export"] as const)("preserves the custom directory across failed %s retries and sends it to the API", async (mode) => {
    installApiMock();
    const fallback = vi.mocked(fetch).getMockImplementation()!;
    const roots: Array<string | undefined> = [];
    const redactions: Array<string | null> = [];
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = String(input);
      if (mode === "export" ? url.endsWith("/exports/local") : url.includes("/collections/local?") && init?.method === "POST") {
        roots.push(mode === "export" ? JSON.parse(String(init?.body)).sourceRoot : new URL(url, "http://localhost").searchParams.get("source_root") ?? undefined);
        if (mode === "collection") redactions.push(new URL(url, "http://localhost").searchParams.get("data_redaction"));
        if (roots.length <= 2) return Response.json({ code: "LOCAL_SOURCE_NOT_FOUND", message: `未发现数据源（第 ${roots.length} 次）` }, { status: 422 });
      }
      return fallback(input, init);
    });
    render(<App />);
    await connect();
    if (mode === "export") {
      fireEvent.click(screen.getByRole("button", { name: "本机" }));
      fireEvent.click(screen.getByRole("button", { name: "开始导出" }));
    } else {
      fireEvent.click(screen.getByRole("button", { name: "采集本机" }));
      fireEvent.click(await screen.findByRole("checkbox", { name: "数据脱敏" }));
      fireEvent.click(await screen.findByRole("button", { name: "包含全内容" }));
    }
    fireEvent.change(await screen.findByLabelText("企业微信数据目录"), { target: { value: "D:\\FixtureWXWork" } });
    fireEvent.click(screen.getByRole("button", { name: "用这个目录重试" }));
    expect(await screen.findByLabelText("企业微信数据目录")).toHaveValue("D:\\FixtureWXWork");
    expect(screen.getByRole("dialog", { name: "没有找到企业微信数据" })).toHaveTextContent("未发现数据源（第 2 次）");
    fireEvent.click(screen.getByRole("button", { name: "用这个目录重试" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "没有找到企业微信数据" })).not.toBeInTheDocument());
    expect(await screen.findByText(mode === "export" ? /本机导出完成：local-export.csv/ : /采集完成：新增 3 条/)).toBeInTheDocument();
    expect(roots).toEqual([undefined, "D:\\FixtureWXWork", "D:\\FixtureWXWork"]);
    if (mode === "collection") expect(redactions).toEqual(["true", "true", "true"]);
  });

  it.each(["collection", "export"] as const)("does not reopen the directory dialog after a %s retry fails for another reason", async (mode) => {
    installApiMock();
    const fallback = vi.mocked(fetch).getMockImplementation()!;
    let attempts = 0;
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = String(input);
      if (mode === "export" ? url.endsWith("/exports/local") : url.includes("/collections/local?") && init?.method === "POST") {
        attempts += 1;
        return Response.json(attempts === 1 ? { code: "LOCAL_SOURCE_NOT_FOUND", message: "未发现数据源" } : { code: "LOCAL_COLLECTION_FAILED", message: "读取授权失败。" }, { status: 422 });
      }
      return fallback(input, init);
    });
    render(<App />);
    await connect();
    if (mode === "export") {
      fireEvent.click(screen.getByRole("button", { name: "本机" }));
      fireEvent.click(screen.getByRole("button", { name: "开始导出" }));
    } else {
      fireEvent.click(screen.getByRole("button", { name: "采集本机" }));
      fireEvent.click(await screen.findByRole("button", { name: "仅采集文本" }));
    }
    fireEvent.change(await screen.findByLabelText("企业微信数据目录"), { target: { value: "D:\\FixtureWXWork" } });
    fireEvent.click(screen.getByRole("button", { name: "用这个目录重试" }));
    expect(await screen.findByText("读取授权失败。")).toBeInTheDocument();
    expect(screen.queryByRole("dialog", { name: "没有找到企业微信数据" })).not.toBeInTheDocument();
  });

  it("keeps a fast local export flow with format and redaction controls", async () => {
    installApiMock();
    render(<App />);
    await connect();
    const navigation = screen.getByRole("navigation", { name: "主导航" });
    expect([...navigation.querySelectorAll("button")].map((button) => button.textContent)).toEqual(["本机", "会话", "采集端", "归档健康", "任务中心", "设置"]);
    expect(screen.queryByText("离线运行")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "本机" }));
    expect(await screen.findByRole("heading", { name: "快速导出本机记录", level: 2 })).toBeInTheDocument();
    expect(screen.queryByText("本机数据")).not.toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "本机导出", level: 1 })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "MD" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "PDF" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "CSV" }));
    const redaction = screen.getByRole("checkbox", { name: "数据脱敏" });
    const simplify = screen.getByRole("checkbox", { name: "简化信息" });
    const pretty = screen.getByRole("checkbox", { name: "美化信息" });
    expect(redaction).toBeChecked();
    expect(simplify).toBeChecked();
    expect(pretty).toBeChecked();
    expect(redaction.closest("label")?.getAttribute("title")).toContain("疑似凭据片段");
    expect(simplify.closest("label")?.getAttribute("title")).toContain("去掉系统 ID");
    expect(pretty.closest("label")?.getAttribute("title")).toContain("易读排版");
    expect(redaction.closest(".export-presentation-options")?.querySelectorAll("label")).toHaveLength(3);
    const configRow = redaction.closest(".local-export-config-row");
    expect(configRow).not.toBeNull();
    expect(configRow).toContainElement(screen.getByRole("combobox", { name: "会话时间排序" }));
    expect(configRow).toContainElement(screen.getByRole("combobox", { name: "会话内容时间排序" }));
    expect(screen.getByRole("combobox", { name: "会话时间排序" })).toHaveValue("descending");
    expect(screen.getByRole("combobox", { name: "会话内容时间排序" })).toHaveValue("descending");
    expect(screen.queryByText(/简化 JSON 仅供阅读/)).not.toBeInTheDocument();
    expect(screen.queryByText(/关闭时紧凑输出/)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "开始导出" }));
    expect(await screen.findByText(/本机导出完成：local-export.csv/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "打开导出目录" })).toBeInTheDocument();
    const exportCall = vi.mocked(fetch).mock.calls.find(([url]) => String(url).endsWith("/exports/local"));
    expect(JSON.parse(String(exportCall?.[1]?.body))).toEqual({ format: "csv", dataRedaction: true, simplify: true, pretty: true, conversationOrder: "descending", messageOrder: "descending" });
  });

  it.each([[false, false], [true, false], [false, true], [true, true]])("sends independent server export options simplify=%s pretty=%s", async (simplify, pretty) => {
    installApiMock();
    render(<App />);
    await connect();
    fireEvent.click(screen.getByRole("button", { name: "导出" }));
    expect(screen.getByRole("button", { name: "MD" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "PDF" })).not.toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "简化信息" })).toBeChecked();
    expect(screen.getByRole("checkbox", { name: "美化信息" })).toBeChecked();
    if (!simplify) fireEvent.click(screen.getByRole("checkbox", { name: "简化信息" }));
    if (!pretty) fireEvent.click(screen.getByRole("checkbox", { name: "美化信息" }));
    fireEvent.click(screen.getByRole("button", { name: "开始导出" }));
    await waitFor(() => {
      const exportCall = vi.mocked(fetch).mock.calls.find(([url]) => String(url).endsWith("/exports"));
      expect(exportCall).toBeDefined();
      expect(JSON.parse(String(exportCall?.[1]?.body))).toMatchObject({ simplify, pretty, dataRedaction: true });
      expect(JSON.parse(String(exportCall?.[1]?.body))).toMatchObject({ conversationOrder: "descending", messageOrder: "descending" });
    });
  });

  it("sends independent conversation and message time orders", async () => {
    installApiMock();
    render(<App />);
    await connect();
    fireEvent.click(screen.getByRole("button", { name: "导出" }));
    fireEvent.change(screen.getByLabelText("会话内容时间排序"), { target: { value: "ascending" } });
    fireEvent.click(screen.getByRole("button", { name: "开始导出" }));
    await waitFor(() => {
      const exportCall = vi.mocked(fetch).mock.calls.find(([url]) => String(url).endsWith("/exports"));
      expect(JSON.parse(String(exportCall?.[1]?.body))).toMatchObject({ conversationOrder: "descending", messageOrder: "ascending" });
    });
  });

  it("imports a local JSON archive from the conversation page", async () => {
    installApiMock();
    render(<App />);
    await connect();
    const input = screen.getByLabelText("导入会话");
    fireEvent.change(input, { target: { files: [new File(["{}"], "local-export.json", { type: "application/json" })] } });
    expect(await screen.findByText("会话导入完成：新增 2 条消息。"),).toBeInTheDocument();
    expect(vi.mocked(fetch).mock.calls.some(([url]) => String(url).includes("/imports/json"))).toBe(true);
  });

  it("reloads the selected conversation when a collector upload changes the archive revision", async () => {
    let revision = 1;
    let messageRequests = 0;
    const pageQueries: URLSearchParams[] = [];
    let resolveUpdate: ((response: Response) => void) | undefined;
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/archive/updates")) {
        return new Promise<Response>((resolve) => { resolveUpdate = resolve; });
      }
      if (url.includes("/archive/summary")) return Response.json({ conversation_count: 1, message_count: revision, media_count: 0, revision, local_collection_available: false });
      if (url.includes("/conversations")) return Response.json([{ conversation_id: "conversation-1", display_name: "自动刷新会话", conversation_type: "group", last_message_at: "2026-09-15T10:00:00Z", message_count: revision, media_count: 0, participant_count: 3 }]);
      if (url.includes("/messages/count")) return Response.json({ total: revision });
      if (url.includes("/messages")) {
        messageRequests += 1;
        pageQueries.push(new URL(url, "http://localhost").searchParams);
        return Response.json([{ stable_message_id: `message-${revision}`, conversation_id: "conversation-1", sender_id: "participant-1", sent_at: "2026-09-15T10:00:00Z", direction: "incoming", message_type: "text", body_text: revision === 1 ? "刷新前消息" : "采集端上传后的消息", lifecycle: "active", media: [], raw_type: "text" }]);
      }
      if (url.includes("/participants")) return Response.json([]);
      return Response.json({}, { status: 404 });
    }));
    render(<App />);
    fireEvent.change(screen.getByLabelText("服务端访问令牌"), { target: { value: accessToken } });
    fireEvent.click(screen.getByRole("button", { name: "验证并进入工作台" }));
    await screen.findByRole("heading", { name: "快速导出本机记录", level: 2 });
    fireEvent.click(screen.getByRole("button", { name: "会话" }));
    await screen.findByRole("heading", { name: "自动刷新会话", level: 1 });
    expect(await screen.findByText("刷新前消息")).toBeInTheDocument();
    await waitFor(() => expect(resolveUpdate).toBeDefined());
    revision = 2;
    await act(async () => { resolveUpdate?.(Response.json({ revision: 2 })); });
    await waitFor(() => expect(messageRequests).toBeGreaterThan(1));
    expect(await screen.findByText("采集端上传后的消息")).toBeInTheDocument();
    expect(pageQueries.at(-1)?.has("anchor_message_id")).toBe(false);
  });

  it("rejects imports outside the supported archive formats", async () => {
    installApiMock();
    render(<App />);
    await connect();
    const input = screen.getByLabelText("导入会话");
    fireEvent.change(input, { target: { files: [new File(["text"], "archive.txt", { type: "text/plain" })] } });
    expect(await screen.findByText("只支持导入采集端生成的 .wca 加密包或本机导出的 JSON。"),).toBeInTheDocument();
    expect(vi.mocked(fetch).mock.calls.some(([url]) => String(url).includes("/imports/enterprise"))).toBe(false);
  });

  it("saves a user-provided enterprise encryption key identifier", async () => {
    installApiMock();
    render(<App />);
    await connect();
    fireEvent.click(screen.getByRole("button", { name: "采集端" }));
    fireEvent.click(screen.getByRole("button", { name: "生成默认配置" }));
    const customKey = "custom-enterprise-key-20260914";
    fireEvent.change(screen.getByLabelText("加密密钥："), { target: { value: customKey } });
    fireEvent.click(screen.getByRole("button", { name: "保存加密密钥" }));
    expect(await screen.findByDisplayValue(customKey)).toBeInTheDocument();
    expect(await screen.findByText("加密密钥已更新；新生成的采集端会使用该密钥。"),).toBeInTheDocument();
  });

  it("requires a second confirmation for entire archive export", async () => {
    installApiMock();
    render(<App />);
    await connect();
    fireEvent.click(screen.getByRole("button", { name: "导出" }));
    expect(screen.getByRole("checkbox", { name: "数据脱敏" })).toBeChecked();
    fireEvent.click(screen.getByRole("checkbox", { name: "数据脱敏" }));
    expect(screen.getByRole("checkbox", { name: "数据脱敏" })).not.toBeChecked();
    fireEvent.click(screen.getByText("全部档案"));
    fireEvent.click(screen.getByText("开始导出"));
    expect(screen.getByRole("heading", { name: "确认导出全部档案" })).toBeInTheDocument();
    expect(screen.getByText("单个文件")).toBeInTheDocument();
  });

  it("does not expose service shutdown to browser sessions", async () => {
    installApiMock();
    render(<App />);
    await connect();
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(await screen.findByRole("heading", { name: "关于" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "退出工作台" })).not.toBeInTheDocument();
  });
});
