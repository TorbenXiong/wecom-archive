import { afterEach, vi } from "vitest";
import { createServerExport, getMediaObjectUrl, listConversations, listMessages, type ServerConversation } from "./server-api";
import { clearMediaCache } from "./media-cache";

afterEach(() => {
  clearMediaCache();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("forwards media cancellation and avoids creating a URL after the body read was aborted", async () => {
  const controller = new AbortController();
  const blob = new Blob(["synthetic image"]);
  let resolve!: (value: Blob) => void;
  const mock = vi.fn(async () => ({ ok: true, blob: () => new Promise<Blob>((done) => { resolve = done; }) }));
  vi.stubGlobal("fetch", mock);
  const create = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:unexpected");
  const pending = getMediaObjectUrl("synthetic-token", "synthetic-hash", controller.signal);
  await vi.waitFor(() => expect(resolve).toBeDefined());
  expect(mock).toHaveBeenCalledWith("/api/v1/media/synthetic-hash", { headers: { Authorization: "Bearer synthetic-token" }, signal: expect.any(AbortSignal), cache: "no-store" });
  controller.abort();
  resolve(blob);
  await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  expect(create).not.toHaveBeenCalled();
});

it("serializes revision-bound anchors while retaining the legacy offset request", async () => {
  const mock = vi.fn(async (_input: RequestInfo | URL) => Response.json([]));
  vi.stubGlobal("fetch", mock);
  await listMessages("token", { conversationId: "synthetic", limit: 100, offset: 9000 });
  let parameters = new URL(String(mock.mock.calls[0][0]), "http://localhost").searchParams;
  expect(parameters.get("offset")).toBe("9000");
  expect(parameters.has("anchor_message_id")).toBe(false);
  await listMessages("token", { conversationId: "synthetic", limit: 100, offset: 9000, anchorMessageId: "message & #?", anchorShift: 0, anchorRevision: 0 });
  parameters = new URL(String(mock.mock.calls[1][0]), "http://localhost").searchParams;
  expect(parameters.get("anchor_message_id")).toBe("message & #?");
  expect(parameters.get("anchor_shift")).toBe("0");
  expect(parameters.get("anchor_revision")).toBe("0");
  expect(parameters.get("offset")).toBe("9000");
});

it("waits for confirmed cleanup after cancellation and preserves a completed publication", async () => {
  const controller = new AbortController();
  let polls = 0;
  const statuses: string[] = [];
  const mock = vi.fn(async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith("/start")) return Response.json({ taskId: "synthetic-task" });
    if (url.endsWith("/cancel")) return Response.json({ status: "cancelling", stage: "清理中", percent: 20 });
    polls += 1;
    return Response.json({ status: polls === 1 ? "running" : "cancelled", stage: "测试阶段", percent: 20 });
  });
  vi.stubGlobal("fetch", mock);
  const promise = createServerExport("synthetic-token", { scope: "entire_archive", format: "json" }, controller.signal, (progress) => {
    statuses.push(progress.status);
    if (progress.status === "running") controller.abort();
  });
  await expect(promise).rejects.toMatchObject({ code: "EXPORT_CANCELLED" });
  expect(statuses).toEqual(["running", "cancelling", "cancelled"]);
  expect(mock.mock.calls.filter(([url]) => String(url).endsWith("/cancel"))).toHaveLength(1);
  expect(polls).toBe(2);
});

it("retains the task identity when cancellation happens before start responds", async () => {
  const controller = new AbortController();
  const completed = { exportId: "synthetic", fileName: "synthetic.json", messageCount: 1 };
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
    if (String(input).endsWith("/start")) { controller.abort(); return Response.json({ taskId: "synthetic-task" }); }
    if (String(input).endsWith("/cancel")) return Response.json({ status: "completed", result: completed });
    return Response.json({ status: "completed", result: completed });
  }));
  await expect(createServerExport("synthetic-token", { scope: "entire_archive", format: "json" }, controller.signal)).resolves.toEqual(completed);
});

it("allows a smaller selection after the server rejects an oversized export before registration", async () => {
  const mock = vi.fn(async () => new Response("request body too large", { status: 413 }));
  vi.stubGlobal("fetch", mock);
  const request = {
    scope: "selected_conversations" as const, format: "json" as const,
    conversationIds: Array.from({ length: 6000 }, (_, i) => `synthetic-conversation-${i}`),
  };
  await expect(createServerExport("synthetic-token", request)).rejects.toMatchObject({
    code: "EXPORT_REQUEST_TOO_LARGE", status: 413, message: expect.stringContaining("分批导出"),
  });
  expect(mock).toHaveBeenCalledTimes(1);
});

it("loads every conversation page beyond the server page limit", async () => {
  const rows = Array.from({ length: 201 }, (_, index): ServerConversation => ({
    conversation_id: `conversation-${index + 1}`,
    last_message_at: "2026-09-20T00:00:00Z",
    message_count: 1,
    media_count: 0,
    participant_count: 2,
  }));
  const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
    const url = new URL(String(input), "http://localhost");
    const offset = Number(url.searchParams.get("offset") || 0);
    return Response.json(rows.slice(offset, offset + 200));
  });
  vi.stubGlobal("fetch", fetchMock);

  const result = await listConversations("token");

  expect(result).toHaveLength(201);
  expect(fetchMock).toHaveBeenCalledTimes(2);
  expect(fetchMock.mock.calls[1][0]).toContain("offset=200");
});

function directoryRows(count: number): ServerConversation[] {
  return Array.from({ length: count }, (_, i) => ({
    conversation_id: `synthetic-${i}`, last_message_at: "2026-10-01T00:00:00Z",
    message_count: 1, media_count: 0, participant_count: 2,
  }));
}

it("continues after short pages using the number actually returned when the total is known", async () => {
  const rows = directoryRows(5665);
  const offsets: number[] = [];
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
    const offset = Number(new URL(String(input), "http://localhost").searchParams.get("offset"));
    offsets.push(offset);
    return Response.json(rows.slice(offset, offset + 50));
  }));
  const onProgress = vi.fn();
  const result = await listConversations("synthetic", undefined, { total: rows.length, onProgress });
  expect(result).toEqual(rows);
  expect(offsets).toHaveLength(114);
  expect(offsets.at(-1)).toEqual(5650);
  expect(onProgress).toHaveBeenLastCalledWith(5665, 5665);
});

it("retries a failed page at its original offset instead of starting the directory over", async () => {
  const rows = directoryRows(265);
  const mock = vi.fn()
    .mockResolvedValueOnce(Response.json(rows.slice(0, 200)))
    .mockResolvedValueOnce(new Response(null, { status: 502 }))
    .mockResolvedValueOnce(Response.json(rows.slice(200, 250)))
    .mockResolvedValueOnce(Response.json(rows.slice(250)));
  vi.stubGlobal("fetch", mock);
  const result = await listConversations("synthetic", undefined, { total: rows.length, onProgress: vi.fn() });
  expect(result).toEqual(rows);
  expect(mock.mock.calls.map(([url]) => String(url).split("?")[1])).toEqual([
    "limit=200&offset=0", "limit=200&offset=200", "limit=50&offset=200", "limit=50&offset=250",
  ]);
});

it("reports incomplete repeated pages without returning a partial directory or looping", async () => {
  const mock = vi.fn(async () => Response.json(directoryRows(50)));
  vi.stubGlobal("fetch", mock);
  await expect(listConversations("synthetic", undefined, { total: 100, onProgress: vi.fn() }))
    .rejects.toThrow("读到 50 个，预计 100 个");
  expect(mock).toHaveBeenCalledTimes(2);
});

it("reports access problems without retrying or exposing server details", async () => {
  const mock = vi.fn(async () => Response.json({ message: "synthetic private details" }, { status: 401 }));
  vi.stubGlobal("fetch", mock);
  await expect(listConversations("synthetic", undefined, { total: 51, onProgress: vi.fn() }))
    .rejects.toThrow("归档服务拒绝访问，请检查访问令牌和工作台权限。");
  expect(mock).toHaveBeenCalledTimes(1);
});

it("identifies where a persistent gateway failure stopped loading", async () => {
  const mock = vi.fn().mockResolvedValueOnce(Response.json(directoryRows(200)))
    .mockImplementation(async () => new Response(null, { status: 502 }));
  vi.stubGlobal("fetch", mock);
  await expect(listConversations("synthetic", undefined, { total: 201, onProgress: vi.fn() }))
    .rejects.toThrow("第 201 个会话开始读取失败（HTTP 502）。请保持桌面版");
  expect(mock).toHaveBeenCalledTimes(4);
});
