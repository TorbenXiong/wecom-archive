import { Building2, Database, Download, LoaderCircle, Server, ShieldCheck } from "lucide-react";
import { useEffect, useState } from "react";
import voiceNotices from "../third-party/silk-notices.txt?raw";
import { getServerHealth, serverUpdate, updateSuperAdmin, type ServerHealth, type ServerUpdate } from "../lib/server-api";
import { checkForUpdate, installUpdate, type UpdateInfo } from "../lib/update";
import { isTauri } from "@tauri-apps/api/core";
import { openDataMaintenance } from "../lib/maintenance";
import { useRemoteWorkspace } from "../lib/remote-workspace";

interface SettingsPageProps {
  token: string;
  superAdminEnabled: boolean;
  onSuperAdminChange: (enabled: boolean) => void;
}

export function SettingsPage({ token, superAdminEnabled, onSuperAdminChange }: SettingsPageProps) {
  const remote = useRemoteWorkspace();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [health, setHealth] = useState<ServerHealth>();
  const [healthError, setHealthError] = useState(false);
  const [update, setUpdate] = useState<UpdateInfo | null>();
  const [updateBusy, setUpdateBusy] = useState(false);
  const [updateMessage, setUpdateMessage] = useState("");
  const [maintenanceBusy, setMaintenanceBusy] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    void getServerHealth(controller.signal).then((next) => {
      if (!controller.signal.aborted) setHealth(next);
    }).catch(() => { if (!controller.signal.aborted) setHealthError(true); });
    return () => controller.abort();
  }, []);

  const toggleSuperAdmin = async (enabled: boolean) => {
    if (saving) return;
    setSaving(true);
    setError("");
    try {
      const next = await updateSuperAdmin(token, enabled);
      onSuperAdminChange(next.superAdminEnabled);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "超管模式保存失败。");
    } finally {
      setSaving(false);
    }
  };

  const runUpdateCheck = async () => {
    if (updateBusy) return;
    setUpdateBusy(true);
    setUpdate(null);
    setUpdateMessage("");
    try {
      const next = await checkForUpdate();
      setUpdate(next);
      setUpdateMessage(next ? `发现新版本 ${next.latestVersion}。` : "当前已是最新版本。");
    } catch (reason) {
      setUpdateMessage(typeof reason === "string" ? reason : reason instanceof Error ? reason.message : "检查更新失败。");
    } finally {
      setUpdateBusy(false);
    }
  };

  const runUpdateInstall = async () => {
    if (!update || updateBusy) return;
    setUpdateBusy(true);
    setUpdateMessage("正在下载更新，程序将自动重启…");
    try {
      await installUpdate(update);
      setUpdateMessage("更新已校验，正在等待程序退出并重启…");
    } catch (reason) {
      setUpdateMessage(typeof reason === "string" ? reason : reason instanceof Error ? reason.message : "升级失败。");
      setUpdateBusy(false);
    }
  };

  return (
    <main className="settings-page">
      <div className="general-settings-grid">
        <section className="settings-section compact-setting">
          <div className="compact-heading"><ShieldCheck size={18} /><h2>访问权限</h2></div>
          <label className="settings-toggle-row">
            <span><strong>启用超管模式</strong><small>关闭后仅显示目录和数量。</small></span>
            <input aria-label="启用超管模式" type="checkbox" checked={superAdminEnabled} disabled={saving} onChange={(event) => void toggleSuperAdmin(event.target.checked)} />
          </label>
          {saving && <p className="settings-inline-status"><LoaderCircle className="spin" size={14} />正在保存设置…</p>}
          {error && <p className="settings-error">{error}</p>}
        </section>

        <section className="settings-section compact-setting">
          <div className="compact-heading"><Database size={18} /><h2>归档存储</h2></div>
          <div className="setting-fact"><span>存储方式</span><strong>{remote ? "Linux 单节点归档库" : "本机单节点归档库"}</strong></div>
          {!remote && <div className="setting-fact"><span>数据目录</span><strong>serverData</strong></div>}
          {isTauri() && <><p>将退出工作台，请先等待当前任务结束。</p>
            <button className="secondary-button" disabled={maintenanceBusy || updateBusy} onClick={() => {
              setMaintenanceBusy(true); setError("");
              void openDataMaintenance().catch(() => { setMaintenanceBusy(false); setError("无法打开备份与恢复窗口，请重试。"); });
            }}>{maintenanceBusy ? "正在打开维护窗口…" : "退出工作台并打开备份与恢复"}</button></>}
        </section>

        <section className="settings-section compact-setting">
          <div className="compact-heading"><Server size={18} /><h2>网络与运行</h2></div>
          <div className="setting-fact"><span>服务监听地址</span><strong>{health?.listenAddress || (healthError ? "读取失败" : "读取中…")}</strong></div>
          <div className="setting-fact"><span>监听范围</span><strong className={health?.networkMode === "loopback_only" ? "safe-text" : "warning-text"}>{!health ? (healthError ? "读取失败" : "读取中…") : health.networkMode === "loopback_only" ? "仅限本机" : "已配置远程访问"}</strong></div>
          {!remote && <div className="setting-fact"><span>关闭工作台窗口</span><strong>停止本机服务</strong></div>}
        </section>

        <section className="settings-section compact-setting about-setting">
          <div className="compact-heading"><Building2 size={18} /><h2>关于</h2></div>
          <div className="setting-fact"><span>产品</span><strong>企业微信记录归档</strong></div>
          <div className="setting-fact"><span>版本</span><strong>{health?.version || (healthError ? "读取失败" : "读取中…")}</strong></div>
          {remote ? <ServerUpgrade token={token} enabled={superAdminEnabled} current={health?.version} /> : isTauri() ? <><div className="settings-update-actions"><button className="secondary-button" type="button" title="连接项目发布源检查版本；升级会保留数据并重启工作台" onClick={() => void runUpdateCheck()} disabled={updateBusy}>
            {updateBusy ? <LoaderCircle className="spin" size={14} /> : <Download size={14} />}
            检查更新
          </button>
          {update && <button className="primary-button" type="button" onClick={() => void runUpdateInstall()} disabled={updateBusy}>升级到 {update.latestVersion} 并重启</button>}</div></> : <p>请在桌面工作台中检查和安装更新。</p>}
          {updateMessage && <p role="status" className="settings-inline-status">{updateMessage}</p>}
          <details className="third-party-notices"><summary>语音解码组件许可</summary><pre>{voiceNotices}</pre></details>
        </section>
      </div>
    </main>
  );
}

const upgradeMessages: Record<ServerUpdate["phase"], string> = {
  unmanaged: "当前服务未启用在线升级，请按部署说明启用升级管理程序。",
  idle: "",
  checking: "正在检查更新…",
  latest: "当前已是最新版本。",
  available: "确认后将等待正在执行的任务结束，备份归档，再重启服务。期间暂时无法访问。",
  downloading: "正在下载并校验升级文件…",
  draining: "正在等待任务结束并备份归档…",
  completed: "服务端已升级。",
  rolledBack: "新版启动失败或升级中断，已恢复原版本和归档。",
  stopFailed: "服务未正常停止，已取消升级。",
  checkFailed: "无法检查更新，请检查发布源连接和附件信息。",
  downloadFailed: "下载或校验失败，原版本仍在运行。",
  backupFailed: "备份失败，已取消升级，请检查磁盘空间和目录权限。",
};

function ServerUpgrade({ token, enabled, current }: { token: string; enabled: boolean; current?: string }) {
  const [status, setStatus] = useState<ServerUpdate>();
  const [sending, setSending] = useState(false);
  const [notice, setNotice] = useState("");
  const active = status && ["checking", "downloading", "draining"].includes(status.phase);
  useEffect(() => {
    if (sending || (status && !active)) return;
    let cancelled = false;
    let timer: number;
    const poll = async () => {
      try {
        const next = await serverUpdate(token);
        if (cancelled) return;
        setStatus(next);
        setNotice("");
      } catch {
        if (cancelled) return;
        setNotice("暂时无法连接服务，正在重新查询升级状态…");
        timer = window.setTimeout(poll, 3000);
      }
    };
    timer = window.setTimeout(poll, status ? 1500 : 0);
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [status, active, sending, token]);

  const send = async (install: boolean) => {
    if (sending || active) return;
    setSending(true);
    setNotice("");
    try {
      const next = await serverUpdate(token, install && status?.version && status.confirmation
        ? { action: "install", version: status.version, confirmation: status.confirmation }
        : { action: "check" });
      setStatus(next);
    } catch (reason) {
      setNotice(reason instanceof Error ? reason.message : "未能确认升级状态。");
      setStatus(undefined);
    } finally {
      setSending(false);
    }
  };
  const refresh = status?.phase === "completed" && status.version !== current;
  return <>
    {status && status.phase !== "unmanaged" && <div className="settings-update-actions">
      {refresh ? <button type="button" className="primary-button" onClick={() => window.location.reload()}>刷新到 {status.version}</button>
        : <button type="button" className="secondary-button" disabled={sending || active} onClick={() => void send(false)}>
          {sending || active ? <LoaderCircle className="spin" size={14} /> : <Download size={14} />}检查更新
        </button>}
      {status.phase === "available" && <button type="button" className="primary-button" disabled={!enabled || sending}
        onClick={() => void send(true)}>确认升级到 {status.version} 并重启</button>}
    </div>}
    <p role="status" className="settings-inline-status">{notice || (status?.phase === "available" && !enabled
      ? "需要启用超管模式才能升级服务端。" : status && upgradeMessages[status.phase])}</p>
  </>;
}
