import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { clearMediaCache, loadMediaBlob } from "./media-cache";

beforeEach(() => clearMediaCache());
afterEach(() => { clearMediaCache(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it("shares concurrent and subsequent loads by hash without coupling cancellation", async () => {
  const blob = new Blob(["synthetic media"]);
  let complete!: (blob: Blob) => void;
  const fetcher = vi.fn(async (_input: string, _init: RequestInit) => ({ ok: true, blob: () => new Promise<Blob>((resolve) => { complete = resolve; }) }));
  vi.stubGlobal("fetch", fetcher);
  const first = new AbortController();
  const a = loadMediaBlob("token", "hash", first.signal);
  const b = loadMediaBlob("token", "hash");
  await vi.waitFor(() => expect(complete).toBeDefined());
  const sharedSignal = fetcher.mock.calls[0][1].signal!;
  first.abort();
  await expect(a).rejects.toMatchObject({ name: "AbortError" });
  expect(sharedSignal.aborted).toBe(false);
  complete(blob);
  await expect(b).resolves.toBe(blob);
  await expect(loadMediaBlob("token", "hash")).resolves.toBe(blob);
  expect(fetcher).toHaveBeenCalledTimes(1);
});

it("isolates credentials, expires cache entries, and clears cached data", async () => {
  const now = vi.spyOn(Date, "now").mockReturnValue(0);
  const fetcher = vi.fn(async () => ({ ok: true, blob: async () => new Blob(["synthetic"]) }));
  vi.stubGlobal("fetch", fetcher);
  const a = await loadMediaBlob("token-a", "hash");
  expect(await loadMediaBlob("token-a", "hash")).toBe(a);
  expect(await loadMediaBlob("token-b", "hash")).not.toBe(a);
  now.mockReturnValue(5 * 60 * 1000 + 1);
  expect(await loadMediaBlob("token-a", "hash")).not.toBe(a);
  clearMediaCache();
  await loadMediaBlob("token-a", "hash");
  expect(fetcher).toHaveBeenCalledTimes(4);
});

it("does not cache errors or oversized blobs and evicts old entries by size", async () => {
  const small = new Blob(["synthetic"]);
  // Mock only the size to avoid allocating a large test fixture.
  const large = new Blob();
  Object.defineProperty(large, "size", { value: 40 * 1024 * 1024 });
  const oversized = new Blob();
  Object.defineProperty(oversized, "size", { value: 65 * 1024 * 1024 });
  const fetcher = vi.fn(async (path: string) => ({ ok: true, blob: async () => path.endsWith("huge") ? oversized : path.endsWith("small") ? small : large }));
  fetcher.mockRejectedValueOnce(new Error("synthetic failure"));
  vi.stubGlobal("fetch", fetcher);
  await expect(loadMediaBlob("token", "small")).rejects.toThrow();
  await expect(loadMediaBlob("token", "small")).resolves.toBe(small);
  await loadMediaBlob("token", "large-a");
  await loadMediaBlob("token", "large-b");
  await loadMediaBlob("token", "large-a");
  await loadMediaBlob("token", "huge");
  await loadMediaBlob("token", "huge");
  expect(fetcher).toHaveBeenCalledTimes(7);
});

it("abandons requests with no remaining consumers or after permission cache clear", async () => {
  const fetcher = vi.fn(async (_path: string, _init: RequestInit) => ({ ok: true, blob: () => new Promise<Blob>(() => undefined) }));
  vi.stubGlobal("fetch", fetcher);
  const controller = new AbortController();
  const a = loadMediaBlob("token", "hash", controller.signal);
  controller.abort();
  await expect(a).rejects.toMatchObject({ name: "AbortError" });
  expect(fetcher.mock.calls[0][1].signal?.aborted).toBe(true);
  const b = loadMediaBlob("token", "hash");
  clearMediaCache();
  await expect(b).rejects.toMatchObject({ name: "AbortError" });
  expect(fetcher.mock.calls[1][1].signal?.aborted).toBe(true);
});

it("invalidates only the rejected credential's cached content", async () => {
  const fetcher = vi.fn(async (path: string) => path.endsWith("denied")
    ? { ok: false, status: 403 }
    : { ok: true, blob: async () => new Blob(["synthetic"]) });
  vi.stubGlobal("fetch", fetcher);
  const a = await loadMediaBlob("token-a", "hash");
  const b = await loadMediaBlob("token-b", "hash");
  await expect(loadMediaBlob("token-a", "denied")).rejects.toThrow();
  expect(await loadMediaBlob("token-b", "hash")).toBe(b);
  expect(await loadMediaBlob("token-a", "hash")).not.toBe(a);
});
