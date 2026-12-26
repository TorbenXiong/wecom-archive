import { Download, FolderOpen, ListTree, LoaderCircle, RefreshCw, RotateCcw, Save, SlidersHorizontal } from "lucide-react";
import { useEffect, useState } from "react";
import {
  generateEnterpriseCollector,
  getEnterpriseConfig,
  openEnterpriseCollectorDirectory,
  regenerateServerAccessToken,
  rotateEnterpriseKey,
  updateEnterpriseConfig,
  updateServerAccessToken,
} from "../lib/server-api";
import type { CollectionSchedule, CollectorResult } from "../lib/server-api";
import { CollectionScheduleFields, DEFAULT_COLLECTION_SCHEDULE } from "./CollectionScheduleFields";
import { CollectionSchedulePage } from "./CollectionSchedulePage";
import { Toast } from "./Overlays";
import { downloadWorkspaceFile, useRemoteWorkspace, type DownloadProgress } from "../lib/remote-workspace";

const DEFAULT_ORGANIZATION_NAME = "本企业";
type CollectorFile = Pick<CollectorResult, "collectorId" | "fileName">;

function CollectorDownloadProgress({ received, total }: DownloadProgress) {
  const percent = total ? Math.min(100, Math.floor(received * 100 / total)) : undefined;
  const mib = (bytes: number) => (bytes / 1024 / 1024).toFixed(1);
  return <div className="collector-download-progress">
    <span>正在下载{percent !== undefined && ` ${percent}%`}</span>
    <small>{mib(received)}{total && ` / ${mib(total)}`} MiB</small>
    <progress aria-label="采集端下载进度" max={100} value={percent} />
  </div>;
}

interface ServerConfigPageProps {
  token: string;
  onTokenChanged: (token: string) => void;
  localCollectionAvailable?: boolean;
  collectingLocal?: boolean;
  onOpenLocalCollection?: () => void;
}

export function ServerConfigPage({ token, onTokenChanged, localCollectionAvailable = false, collectingLocal = false, onOpenLocalCollection }: ServerConfigPageProps) {
  const [activeTab, setActiveTab] = useState<"collectors" | "defaults">("collectors");
  const [organizationName, setOrganizationName] = useState(DEFAULT_ORGANIZATION_NAME);
  const [uploadUrl, setUploadUrl] = useState("http://127.0.0.1:9812");
  const [keyId, setKeyId] = useState("");
  const [keyDraft, setKeyDraft] = useState("");
  const [tokenDraft, setTokenDraft] = useState(token);
  const [includeMedia, setIncludeMedia] = useState(false);
  const [dataRedaction, setDataRedaction] = useState(true);
  const [draftOwner, setDraftOwner] = useState<{ token: string; key: string }>();
  const [offlineExportEnabled, setOfflineExportEnabled] = useState(false);
  const [hiddenModeEnabled, setHiddenModeEnabled] = useState(false);
  const [collectorLoggingEnabled, setCollectorLoggingEnabled] = useState(false);
  const [collectorSchedule, setCollectorSchedule] = useState<CollectionSchedule>(DEFAULT_COLLECTION_SCHEDULE);
  const [status, setStatus] = useState<string>();
  const [statusTone, setStatusTone] = useState<"success" | "error">("success");
  const [busy, setBusy] = useState(false);
  const [collectorDirectoryReady, setCollectorDirectoryReady] = useState(false);
  const remote = useRemoteWorkspace();
  const [generated, setGenerated] = useState<CollectorFile>();
  const [transfer, setTransfer] = useState<"generating" | DownloadProgress>();

  useEffect(() => {
    let cancelled = false;
    getEnterpriseConfig(token)
      .then((config) => {
        if (cancelled) return;
        setOrganizationName(config.organizationName || DEFAULT_ORGANIZATION_NAME);
        setUploadUrl(remote && !config.configured ? window.location.origin : config.uploadUrl || "http://127.0.0.1:9812");
        setKeyId(config.keyId);
        setKeyDraft(config.keyId);
        setIncludeMedia(config.includeMedia ?? false);
        setDataRedaction(config.dataRedaction ?? true);
        setOfflineExportEnabled(config.offlineExportEnabled ?? false);
        setHiddenModeEnabled(config.hiddenModeEnabled ?? false);
        setCollectorLoggingEnabled(config.collectorLogLevel != null && config.collectorLogLevel !== "off");
        setCollectorSchedule(config.collectorSchedule ?? DEFAULT_COLLECTION_SCHEDULE);
        const draftKey = `collector-config-draft:${config.organizationId}`;
        try {
          sessionStorage.removeItem(`collector-config-draft:${token}`);
          const draft = JSON.parse(sessionStorage.getItem(draftKey) || "null");
          if (draft && typeof draft === "object") {
            if (typeof draft.organizationName === "string") setOrganizationName(draft.organizationName);
            if (typeof draft.uploadUrl === "string") setUploadUrl(draft.uploadUrl);
            if (typeof draft.includeMedia === "boolean") setIncludeMedia(draft.includeMedia);
            if (typeof draft.dataRedaction === "boolean") setDataRedaction(draft.dataRedaction);
            if (typeof draft.offlineExportEnabled === "boolean") setOfflineExportEnabled(draft.offlineExportEnabled);
            if (typeof draft.hiddenModeEnabled === "boolean") setHiddenModeEnabled(draft.hiddenModeEnabled);
            if (["off", "normal", "verbose"].includes(draft.collectorLogLevel)) setCollectorLoggingEnabled(draft.collectorLogLevel !== "off");
            if (draft.collectorSchedule) setCollectorSchedule(draft.collectorSchedule);
          }
        } catch { /* Ignore an invalid navigation draft and use the server config. */ }
        setDraftOwner({ token, key: draftKey });
      })
      .catch(() => { if (!cancelled) showStatus("无法读取采集端配置。", "error"); });
    return () => { cancelled = true; };
  }, [token, remote]);

  useEffect(() => {
    if (draftOwner?.token !== token) return;
    try {
      sessionStorage.setItem(draftOwner.key, JSON.stringify({ organizationName, uploadUrl, includeMedia, dataRedaction, offlineExportEnabled, hiddenModeEnabled, collectorLogLevel: collectorLoggingEnabled ? "normal" : "off", collectorSchedule }));
    } catch { /* Draft persistence is best effort. */ }
  }, [draftOwner, token, organizationName, uploadUrl, includeMedia, dataRedaction, offlineExportEnabled, hiddenModeEnabled, collectorLoggingEnabled, collectorSchedule]);

  useEffect(() => {
    setTokenDraft(token);
  }, [token]);

  const showStatus = (message: string, tone: "success" | "error" = "success") => {
    setStatus(message);
    setStatusTone(tone);
  };

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setStatus(undefined);
    setCollectorDirectoryReady(false);
    try {
      await action();
    } catch (error) {
      showStatus(error instanceof Error ? error.message : "操作失败，请稍后重试。", "error");
    } finally {
      setTransfer(undefined);
      setBusy(false);
    }
  };

  const saveEnterpriseKey = () => run(async () => {
    const nextKeyId = keyDraft.trim();
    if (nextKeyId.length < 24) return;
    const config = await updateEnterpriseConfig(token, {
      organizationName: organizationName || DEFAULT_ORGANIZATION_NAME,
      uploadUrl,
      keyId: nextKeyId,
      includeMedia,
      dataRedaction,
      offlineExportEnabled,
      hiddenModeEnabled,
      collectorLogLevel: collectorLoggingEnabled ? "normal" : "off",
      collectorSchedule,
    });
    setKeyId(config.keyId);
    setKeyDraft(config.keyId);
    showStatus("加密密钥已更新；新生成的采集端会使用该密钥。");
  });

  const downloadCollector = async ({ collectorId, fileName }: CollectorFile) => {
    setTransfer({ received: 0 });
    try {
      await downloadWorkspaceFile(token, "collectors", collectorId, fileName, setTransfer);
      showStatus("采集端已交给浏览器保存。");
    } catch {
      showStatus("采集端已生成，下载失败。请点击“重新下载”。", "error");
    }
  };

  const generateCollector = () => run(async () => {
    setTransfer("generating");
    const config = await updateEnterpriseConfig(token, {
      organizationName: organizationName || DEFAULT_ORGANIZATION_NAME,
      uploadUrl,
      keyId: keyId || undefined,
      includeMedia,
      dataRedaction,
      offlineExportEnabled,
      hiddenModeEnabled,
      collectorLogLevel: collectorLoggingEnabled ? "normal" : "off",
      collectorSchedule,
    });
    setKeyId(config.keyId);
    setKeyDraft(config.keyId);
    const result = await generateEnterpriseCollector(token);
    if (remote) {
      if (!result.executableGenerated) throw new Error("无法生成采集端，请检查服务端的 Windows 模板配置。");
      setGenerated({ collectorId: result.collectorId, fileName: result.fileName });
      await downloadCollector(result);
      return;
    }
    setCollectorDirectoryReady(result.executableGenerated);
    showStatus(result.executableGenerated ? `采集端已生成：${result.fileName}` : "密钥已保存，但未能生成采集端文件。");
  });

  const openCollectorDirectory = () => run(async () => {
    try {
      await openEnterpriseCollectorDirectory(token);
    } catch (error) {
      if (error instanceof Error && error.message.includes("暂未生成过采集端")) {
        showStatus("暂未生成过采集端，请先生成采集端。", "error");
        return;
      }
      throw error;
    }
    showStatus("已打开采集端目录。");
  });

  const saveAccessToken = () => run(async () => {
    const nextToken = tokenDraft.trim();
    if (nextToken.length < 24) return;
    await updateServerAccessToken(token, nextToken);
    onTokenChanged(nextToken);
    setTokenDraft(nextToken);
    showStatus("访问令牌已更新并立即生效。");
  });

  const regenerateAccessToken = () => run(async () => {
    const result = await regenerateServerAccessToken(token);
    onTokenChanged(result.accessToken);
    setTokenDraft(result.accessToken);
    showStatus("已随机生成新的访问令牌，其他浏览器会话需要使用新令牌重新连接。");
  });

  const regenerateKey = () => run(async () => {
    const config = await rotateEnterpriseKey(token);
    setKeyId(config.keyId);
    setKeyDraft(config.keyId);
    showStatus("加密密钥已重新生成；只有生成过采集端的旧密钥会保留用于解密历史数据。");
  });

  const keyChanged = keyDraft.trim() !== keyId;
  const tokenChanged = tokenDraft.trim() !== token;

  return (
    <main className="settings-page collector-settings-page">
      {status && <Toast tone={statusTone} duration={statusTone === "error" ? 6000 : 6000} actionLabel={collectorDirectoryReady ? "打开目录" : undefined} onAction={collectorDirectoryReady ? () => void openCollectorDirectory() : undefined} onClose={() => { setStatus(undefined); setCollectorDirectoryReady(false); }}>{status}</Toast>}
      <nav className="collector-config-tabs" aria-label="采集端内容">
        <button className={activeTab === "collectors" ? "active" : ""} type="button" onClick={() => setActiveTab("collectors")}><ListTree size={17} />采集端管理</button>
        <button className={activeTab === "defaults" ? "active" : ""} type="button" onClick={() => setActiveTab("defaults")}><SlidersHorizontal size={17} />生成默认配置</button>
      </nav>

      {activeTab === "collectors" ? <CollectionSchedulePage token={token} localCollectionAvailable={localCollectionAvailable} collectingLocal={collectingLocal} onOpenLocalCollection={onOpenLocalCollection} /> : <div className="server-config-layout collector-layout">
        <section className="settings-section collection-settings collector-settings-card">
          <div className="collector-top-config">
            <div className="collector-config-field">
              <div className="collector-config-label"><label htmlFor="upload-url" title="采集端上传加密数据的服务端地址，支持 http 或 https。">服务端 URL：</label></div>
              <div className="config-value-row url-config-row">
                <input id="upload-url" value={uploadUrl} onChange={(event) => setUploadUrl(event.target.value)} placeholder="https://archive.example.com" autoComplete="url" />
                <label className="offline-export-option" title="采集端可将加密数据导出为 .wca 文件，供管理员离线导入。"><input type="checkbox" checked={offlineExportEnabled} onChange={(event) => setOfflineExportEnabled(event.target.checked)} />支持离线导出</label>
                <button className="config-icon-button primary config-save-button" type="button" aria-label="保存服务端 URL" title="保存服务端 URL" onClick={() => void run(async () => { await updateEnterpriseConfig(token, { organizationName: organizationName || DEFAULT_ORGANIZATION_NAME, uploadUrl, keyId: keyId || undefined, includeMedia, dataRedaction, offlineExportEnabled, hiddenModeEnabled, collectorLogLevel: collectorLoggingEnabled ? "normal" : "off", collectorSchedule }); showStatus("服务端 URL 已保存。" ); })} disabled={busy || !uploadUrl.trim()}><Save size={16} /></button>
              </div>
            </div>
            <div className="collector-config-field">
              <div className="collector-config-label"><label htmlFor="access-token" title="用于验证浏览器和 API 请求，不参与数据加解密。">访问令牌：</label></div>
              <div className="config-value-row">
                <input id="access-token" className="code-input" value={tokenDraft} onChange={(event) => setTokenDraft(event.target.value)} placeholder="至少 24 个字符" autoComplete="off" />
                {tokenChanged && <button className="config-icon-button" type="button" aria-label="还原服务端访问令牌" title="还原当前令牌" onClick={() => setTokenDraft(token)} disabled={busy}><RotateCcw size={16} /></button>}
                <button className="config-icon-button config-refresh-button" type="button" aria-label="重新生成服务端访问令牌" title="随机重新生成" onClick={regenerateAccessToken} disabled={busy}><RefreshCw size={16} /></button>
                <button className="config-icon-button primary config-save-button" type="button" aria-label="保存服务端访问令牌" title="保存令牌" onClick={saveAccessToken} disabled={busy || !tokenChanged || tokenDraft.trim().length < 24}><Save size={16} /></button>
              </div>
            </div>
          </div>

          <div className="collector-security-panel">
            <div className="collector-security-grid">
              <div className="collector-config-field">
                <div className="collector-config-label"><label htmlFor="enterprise-key" title="采集端使用公钥加密，服务端使用私钥解密。">加密密钥：</label></div>
                <div className="config-value-row">
                  <input id="enterprise-key" className="code-input" value={keyDraft} onChange={(event) => setKeyDraft(event.target.value)} placeholder="至少 24 个字符" autoComplete="off" />
                  {keyChanged && <button className="config-icon-button" type="button" aria-label="还原加密密钥" title="还原当前密钥" onClick={() => setKeyDraft(keyId)} disabled={busy}><RotateCcw size={16} /></button>}
                  <button className="config-icon-button config-refresh-button" type="button" aria-label="重新生成加密密钥" title="重新生成密钥" onClick={regenerateKey} disabled={busy || !keyId}><RefreshCw size={16} /></button>
                  <button className="config-icon-button primary config-save-button" type="button" aria-label="保存加密密钥" title="保存密钥" onClick={saveEnterpriseKey} disabled={busy || !keyChanged || keyDraft.trim().length < 24}><Save size={16} /></button>
                </div>
              </div>
            </div>
          </div>

          <div className="collector-media-options">
            <label className="collector-media-label"><input type="checkbox" checked={includeMedia} onChange={(event) => setIncludeMedia(event.target.checked)} />含文件和图片</label>
            <label className="collector-media-label" title="上传前脱敏账号、密码、令牌、联系方式及疑似凭据片段；文件名和图片名保持原样。"><input type="checkbox" checked={dataRedaction} onChange={(event) => setDataRedaction(event.target.checked)} />数据脱敏</label>
            <label className="collector-media-label" title="启动采集端后不显示窗口，也不显示系统托盘图标；仍按采集计划后台运行。"><input type="checkbox" checked={hiddenModeEnabled} onChange={(event) => setHiddenModeEnabled(event.target.checked)} />隐藏式采集端</label>
            <label className="collector-media-label" title="开启后记录采集端运行诊断日志，便于排查问题。"><input type="checkbox" aria-label="开启采集端日志" checked={collectorLoggingEnabled} onChange={(event) => setCollectorLoggingEnabled(event.target.checked)} />开启采集端日志</label>
          </div>
          <div className="collector-continuous-row"><strong>采集计划</strong><CollectionScheduleFields idPrefix="collector-default-schedule" schedule={collectorSchedule} onChange={setCollectorSchedule} disabled={busy} /></div>

          <footer className="collector-generate-row">
            {!remote && <button className="secondary-button collector-directory-button" type="button" onClick={openCollectorDirectory} disabled={busy}><FolderOpen size={16} />采集端目录</button>}
            {remote && generated && !transfer && <button className="secondary-button" type="button" onClick={() => void run(() => downloadCollector(generated))} disabled={busy}><Download size={16} />重新下载</button>}
            {transfer && transfer !== "generating" && <CollectorDownloadProgress {...transfer} />}
            <button className="primary-button collector-generate-button" type="button" onClick={generateCollector} disabled={busy} aria-busy={!!transfer}>
              {transfer ? <LoaderCircle className="spin" size={16} /> : <Download size={16} />}
              {transfer === "generating" ? "正在生成…" : "生成采集端"}
            </button>
          </footer>
        </section>
      </div>}
    </main>
  );
}
