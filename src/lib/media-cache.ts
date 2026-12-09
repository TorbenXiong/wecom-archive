// Keep bytes only in this WebView's memory, isolated by access token. Each
// consumer owns its own object URL; cancellation never revokes another's URL.
const MAX_BYTES = 64 * 1024 * 1024;
const MAX_ITEMS = 128;
const TTL_MS = 5 * 60 * 1000;

type Cached = { blob: Blob; expires: number };
type Pending = { controller: AbortController; promise: Promise<Blob>; users: number };
const cached = new Map<string, Cached>();
const pending = new Map<string, Pending>();
let bytes = 0;

function remove(key: string) {
  const entry = cached.get(key);
  if (entry) bytes -= entry.blob.size;
  cached.delete(key);
}

function remember(key: string, blob: Blob) {
  if (blob.size > MAX_BYTES) return;
  remove(key);
  cached.set(key, { blob, expires: Date.now() + TTL_MS });
  bytes += blob.size;
  while (bytes > MAX_BYTES || cached.size > MAX_ITEMS) remove(cached.keys().next().value!);
}

export function clearMediaCache(token?: string) {
  const prefix = token === undefined ? "" : `${JSON.stringify([token]).slice(0, -1)},`;
  for (const key of cached.keys()) if (key.startsWith(prefix)) remove(key);
  for (const [key, request] of pending) {
    if (key.startsWith(prefix)) {
      pending.delete(key);
      request.controller.abort();
    }
  }
}

export async function loadMediaBlob(token: string, hash: string, signal?: AbortSignal): Promise<Blob> {
  signal?.throwIfAborted();
  const key = JSON.stringify([token, hash]);
  const now = Date.now();
  for (const [id, value] of cached) if (value.expires <= now) remove(id);
  const hit = cached.get(key);
  if (hit) {
    // LRU order; expiry is not extended by a cache hit.
    cached.delete(key);
    cached.set(key, hit);
    return hit.blob;
  }

  let request = pending.get(key);
  if (!request) {
    const controller = new AbortController();
    const created: Pending = { controller, users: 0, promise: (async () => {
      const response = await fetch(`/api/v1/media/${encodeURIComponent(hash)}`, {
        headers: { Authorization: `Bearer ${token}` },
        signal: controller.signal,
        cache: "no-store",
      });
      controller.signal.throwIfAborted();
      if (!response.ok) {
        if (response.status === 401 || response.status === 403) {
          // Invalidate other entries for a rejected credential without
          // turning this request's actionable failure into cancellation.
          pending.delete(key);
          clearMediaCache(token);
        }
        throw new Error("媒体内容尚未上传或不可用。");
      }
      const blob = await response.blob();
      controller.signal.throwIfAborted();
      return blob;
    })() };
    pending.set(key, created);
    // Handle both outcomes even if every consumer disappears while fetching.
    void created.promise.then((blob) => {
      if (pending.get(key) === created) {
        pending.delete(key);
        remember(key, blob);
      }
    }, () => {
      if (pending.get(key) === created) pending.delete(key);
    });
    request = created;
  }

  const shared = request;
  shared.users++;
  return new Promise<Blob>((resolve, reject) => {
    let finished = false;
    const finish = () => {
      if (finished) return false;
      finished = true;
      signal?.removeEventListener("abort", cancelled);
      shared.controller.signal.removeEventListener("abort", cancelled);
      shared.users--;
      if (!shared.users && pending.get(key) === shared) {
        pending.delete(key);
        shared.controller.abort();
      }
      return true;
    };
    const cancelled = () => {
      if (finish()) reject(signal?.reason ?? shared.controller.signal.reason ?? new DOMException("Aborted", "AbortError"));
    };
    signal?.addEventListener("abort", cancelled, { once: true });
    shared.controller.signal.addEventListener("abort", cancelled, { once: true });
    if (signal?.aborted || shared.controller.signal.aborted) cancelled();
    shared.promise.then((blob) => { if (finish()) resolve(blob); }, (error) => { if (finish()) reject(error); });
  });
}
