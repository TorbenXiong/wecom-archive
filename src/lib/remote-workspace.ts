import { createContext, useContext } from "react";

export const RemoteWorkspace = createContext(false);

export function useRemoteWorkspace() {
  return useContext(RemoteWorkspace);
}

export interface DownloadProgress {
  received: number;
  total?: number;
}

export async function readDownload(response: Response, onProgress: (progress: DownloadProgress) => void) {
  const size = Number(response.headers.get("Content-Length"));
  const total = !response.headers.has("Content-Encoding") && Number.isSafeInteger(size) && size > 0 ? size : undefined;
  let received = 0;
  onProgress({ received, total });
  if (!response.body) throw new Error("下载文件为空。");
  const reader = response.body.getReader();
  const chunks: BlobPart[] = [];
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      chunks.push(value);
      received += value.byteLength;
      onProgress({ received, total });
    }
  } finally {
    reader.releaseLock();
  }
  const file = new Blob(chunks, { type: response.headers.get("Content-Type") ?? "application/octet-stream" });
  if (!file.size || (total !== undefined && file.size !== total)) throw new Error("下载文件不完整。");
  return file;
}

export async function downloadWorkspaceFile(
  token: string, kind: "collectors" | "exports", id: string, fileName: string,
  onProgress?: (progress: DownloadProgress) => void,
) {
  const response = await fetch(`/api/v1/${kind}/${encodeURIComponent(id)}/download`, {
    headers: { Authorization: `Bearer ${token}` },
    cache: "no-store",
  });
  if (!response.ok) throw new Error("无法下载文件，请检查权限和文件状态。");
  const file = await (onProgress ? readDownload(response, onProgress) : response.blob());
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  link.href = url;
  link.download = fileName;
  document.body.appendChild(link);
  link.click();
  link.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 30000);
}
