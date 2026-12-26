use crate::{
    ACCESS_TOKEN_FILE, ALLOW_REMOTE_ENV, AppState, DATA_ROOT_ENV, DEFAULT_SERVER_PORT, LISTEN_ENV,
    LocalCollectionMediaSink, LocalCollectionProgress, LocalCollectionProgressReporter,
    LocalCollector, archive_summary, archive_updates, cancel_export, collect_local,
    collected_users, collector_heartbeat, configured_private_listen_address, count_messages,
    create_export_job, create_local_collection_plan, create_local_export, default_data_root,
    delete_local_collection_plan, diagnostics, embedded_web, export_status,
    find_collector_template, generate_collector, get_collection_schedules, get_collection_targets,
    get_collector, get_enterprise_config, get_media, health, import_enterprise, import_json,
    list_collectors, list_conversation_participants, list_conversations, list_messages,
    load_enterprise_config, load_or_generate_access_token, local_collection_progress,
    message_position, open_collector_directory, open_export_directory, open_media,
    regenerate_access_token, request_collector_collection, revoke_collector, rotate_enterprise_key,
    run_local_collection_scheduler, search_messages, start_export_job, supplement_media,
    update_access_token, update_collector, update_enterprise_config, update_local_collection_plan,
    update_super_admin,
};
use archive_domain::ClientExportV1;
use archive_store::ArchiveStore;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::get;
use axum::routing::post;
use sha2::Digest;
use sha2::Sha256;
use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::net::SocketAddr;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::watch;
use zeroize::Zeroizing;

// Selected-conversation exports can contain thousands of IDs. Keep the
// request bounded without imposing the smaller local-export options limit.
const EXPORT_REQUEST_LIMIT: usize = 1024 * 1024;

struct PreparedServer {
    address: SocketAddr,
    token: Zeroizing<String>,
    router: Router,
    state: AppState,
}

pub struct DesktopServer {
    page_url: String,
    shutdown_sender: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    worker: Mutex<Option<JoinHandle<Result<(), String>>>>,
}

impl DesktopServer {
    pub fn page_url(&self) -> &str {
        &self.page_url
    }

    pub fn is_running(&self) -> bool {
        self.worker
            .lock()
            .ok()
            .and_then(|worker| worker.as_ref().map(|worker| !worker.is_finished()))
            .unwrap_or(false)
    }

    pub fn shutdown(&self) {
        if let Ok(mut sender) = self.shutdown_sender.lock()
            && let Some(sender) = sender.take()
        {
            let _ = sender.send(());
        }
        if let Ok(mut worker) = self.worker.lock()
            && let Some(worker) = worker.take()
        {
            let _ = worker.join();
        }
    }
}

impl Drop for DesktopServer {
    fn drop(&mut self) {
        if let Ok(sender) = self.shutdown_sender.get_mut()
            && let Some(sender) = sender.take()
        {
            let _ = sender.send(());
        }
        if let Ok(worker) = self.worker.get_mut()
            && let Some(worker) = worker.take()
        {
            let _ = worker.join();
        }
    }
}

pub fn start_desktop_server_with_local_collector<F>(collector: F) -> Result<DesktopServer, String>
where
    F: Fn(
            bool,
            bool,
            Option<i64>,
            Option<String>,
            LocalCollectionProgressReporter,
            LocalCollectionMediaSink,
        ) -> Result<ClientExportV1, String>
        + Send
        + Sync
        + 'static,
{
    start_desktop_server_inner(Some(Arc::new(collector)))
}

fn start_desktop_server_inner(
    local_collector: Option<LocalCollector>,
) -> Result<DesktopServer, String> {
    let (shutdown_sender, shutdown_receiver) = std::sync::mpsc::channel();
    let collector_template = find_collector_template();
    let prepared = prepare_server(collector_template, local_collector)?;
    let page_url = format!(
        "http://{}/#token={}",
        prepared.address,
        prepared.token.as_str()
    );
    let (ready_sender, ready_receiver) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("wecom-archive-server".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|_| "无法初始化本机服务运行时。".to_owned())?;
            runtime.block_on(serve(
                prepared,
                async move {
                    let _ = tokio::task::spawn_blocking(move || shutdown_receiver.recv()).await;
                },
                Some(ready_sender),
            ))
        })
        .map_err(|_| "无法创建本机服务线程。".to_owned())?;

    match ready_receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => Ok(DesktopServer {
            page_url,
            shutdown_sender: Mutex::new(Some(shutdown_sender)),
            worker: Mutex::new(Some(worker)),
        }),
        Ok(Err(error)) => {
            let _ = worker.join();
            Err(error)
        }
        Err(_) => {
            let _ = shutdown_sender.send(());
            let _ = worker.join();
            Err("本机归档服务启动超时。".into())
        }
    }
}

#[cfg(target_os = "linux")]
pub fn serve_linux() -> Result<(), String> {
    use tokio::signal::unix::{SignalKind, signal};
    if std::env::var_os(DATA_ROOT_ENV).is_none_or(|path| !Path::new(&path).is_absolute()) {
        return Err("请设置 WECOM_ARCHIVE_SERVER_DATA 为独立数据目录的绝对路径。".into());
    }
    if std::env::var_os(LISTEN_ENV).is_some()
        && std::env::var(LISTEN_ENV)
            .ok()
            .and_then(|value| value.parse::<SocketAddr>().ok())
            .is_none()
    {
        return Err("服务监听地址无效。".into());
    }
    let template = find_collector_template();
    if std::env::var_os("WECOM_ARCHIVE_COLLECTOR_TEMPLATE").is_some() && template.is_none() {
        return Err("采集端模板无效，请核对 Windows x64 程序、版本及 SHA-256。".into());
    }
    let prepared = prepare_server(template, None)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|_| "无法初始化服务运行时。")?;
    let result = runtime.block_on(async move {
        let mut stop = signal(SignalKind::terminate()).map_err(|_| "无法监听终止信号。")?;
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "无法监听中断信号。")?;
        let mut upgrade = signal(SignalKind::user_defined1()).map_err(|_| "无法监听升级信号。")?;
        let managed = std::env::var_os(crate::server_update::SOCKET).is_some();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let state = prepared.state.clone();
        let server = serve(
            prepared,
            async move {
                let _ = receiver.await;
            },
            None,
        );
        tokio::pin!(server);
        let draining = tokio::select! {
            result = &mut server => return result,
            _ = stop.recv() => false,
            _ = interrupt.recv() => false,
            _ = upgrade.recv(), if managed => true,
        };
        let _ = sender.send(());
        // Release outstanding archive revision watches before draining requests.
        state.archive_update.send_modify(|_| {});
        if draining {
            // Never put a time limit on a user-requested upgrade while a transfer is active.
            tokio::select! {
                result = &mut server => return result,
                _ = stop.recv() => (),
                _ = interrupt.recv() => (),
            }
        }
        match tokio::time::timeout(Duration::from_secs(45), &mut server).await {
            Ok(result) => result,
            Err(_) => {
                let _ = flush_heartbeats(&state);
                Err("服务停止超时，请在下次启动后核对未完成任务。".into())
            }
        }
    });
    runtime.shutdown_timeout(Duration::from_secs(5));
    result
}

fn prepare_server(
    collector_template: Option<PathBuf>,
    local_collector: Option<LocalCollector>,
) -> Result<PreparedServer, String> {
    let data_root = std::env::var_os(DATA_ROOT_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(default_data_root);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&data_root)
            .map_err(|_| "无法创建服务端数据目录。")?;
        let meta = std::fs::symlink_metadata(&data_root).map_err(|_| "无法读取数据目录。")?;
        if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err("服务端数据目录应为仅当前用户可访问的独立目录（0700）。".into());
        }
        if data_root.join("access-token.dpapi").exists() {
            return Err("Windows 数据目录须先完成迁移，请勿直接用作 Linux 服务目录。".into());
        }
        crate::secrets::master_key()?;
    }
    #[cfg(not(target_os = "linux"))]
    std::fs::create_dir_all(&data_root)
        .map_err(|error| format!("服务端数据目录不可用（{}），请检查目录权限。", error.kind()))?;
    let data_lock = crate::maintenance::lock_data_root(&data_root)?;
    if data_root
        .join(crate::maintenance::RESTORE_PENDING_FILE)
        .try_exists()
        .map_err(|_| "无法检查恢复状态。")?
    {
        if cfg!(target_os = "linux") {
            return Err("恢复尚未确认，请核对后使用 activate 确认恢复。".into());
        }
        return Err("恢复尚未确认，请打开备份与恢复窗口完成检查。".into());
    }
    diagnostics::init(&data_root);
    diagnostics::write("server_prepare_started", "");
    let enterprise_config = load_enterprise_config(&data_root)?;
    #[cfg(target_os = "linux")]
    crate::maintenance::validate_private_keys(&enterprise_config)?;
    let access_token_path = data_root.join(ACCESS_TOKEN_FILE);
    let token = load_or_generate_access_token(&access_token_path)
        .map_err(|_| "服务端访问令牌不可用，请检查凭据文件、目录权限或从备份恢复。".to_owned())?;
    diagnostics::set_level(&enterprise_config.server_log_level);
    let (address, automatic_remote) = std::env::var(LISTEN_ENV)
        .ok()
        .and_then(|value| value.parse().ok())
        .map(|address| (address, false))
        .or_else(|| {
            if cfg!(target_os = "linux") {
                return None;
            }
            configured_private_listen_address(&enterprise_config.upload_url)
                .map(|address| (address, true))
        })
        .unwrap_or((
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_SERVER_PORT),
            false,
        ));
    diagnostics::write(
        "server_config_ready",
        &format!(
            "network_mode={};port={}",
            if address.ip().is_loopback() {
                "loopback_only"
            } else {
                "configured_remote"
            },
            address.port()
        ),
    );
    if !address.ip().is_loopback()
        && !automatic_remote
        && !std::env::var(ALLOW_REMOTE_ENV)
            .ok()
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))
    {
        return Err(format!(
            "远程采集端需要显式启用 {ALLOW_REMOTE_ENV}=true 后才能监听非回环地址。"
        ));
    }

    let archive_path = Arc::new(data_root.join("archive.db"));
    let initial_revision = open_archive_for_startup(&archive_path)?;
    let (archive_update, _) = watch::channel(initial_revision);
    let task_history = crate::task_history::TaskHistory::open(&data_root)
        .map_err(|_| "任务历史不可读或损坏，已停止启动，请检查备份。".to_owned())?;
    let collector_uploads = task_history
        .restore_uploads()
        .map_err(|_| "上传记录冲突，已停止启动，请检查备份。".to_owned())?;
    let state = AppState {
        _data_lock: Some(Arc::new(data_lock)),
        data_root: Arc::new(data_root.clone()),
        archive_path,
        token_sha256: Arc::new(Mutex::new(Sha256::digest(token.as_bytes()).into())),
        access_token_path: Arc::new(access_token_path),
        enterprise_config: Arc::new(Mutex::new(enterprise_config)),
        collector_template: collector_template.map(Arc::new),
        local_collector,
        local_collection_progress: Arc::new(Mutex::new(LocalCollectionProgress::default())),
        local_collection_running: Arc::new(AtomicBool::new(false)),
        archive_update,
        network_mode: if address.ip().is_loopback() {
            "loopback_only"
        } else {
            "configured_remote"
        },
        listen_address: address.to_string(),
        export_tasks: Arc::new(Mutex::new(std::collections::HashMap::new())),
        export_slots: Arc::new(tokio::sync::Semaphore::new(1)),
        import_slots: Arc::new(tokio::sync::Semaphore::new(1)),
        tasks: Arc::new(Mutex::new(Default::default())),
        task_history,
        health_check_running: Arc::new(AtomicBool::new(false)),
        collector_uploads: Arc::new(Mutex::new(collector_uploads)),
    };

    let app = Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/task-history", get(crate::task_history::list))
        .route(
            "/api/v1/archive/health",
            get(crate::archive_health::summary),
        )
        .route(
            "/api/v1/archive/health-check",
            post(crate::archive_health::start),
        )
        .route("/api/v1/tasks/{task_id}", get(crate::tasks::status))
        .route(
            "/api/v1/collector-uploads/{upload_id}",
            get(crate::collector_uploads::status).post(crate::collector_uploads::start),
        )
        .route(
            "/api/v1/collector-media/availability",
            post(crate::collector_media::availability).layer(DefaultBodyLimit::max(
                archive_transfer::media_reuse::MAX_BODY,
            )),
        )
        .route(
            "/api/v1/collectors/{collector_id}/software-update",
            post(crate::request_collector_update),
        )
        .route(
            "/api/v1/collectors/{collector_id}/software-update/{request_id}",
            get(crate::download_collector_update),
        )
        .route("/api/v1/imports/json", post(import_json))
        .route("/api/v1/imports/enterprise", post(import_enterprise))
        .route(
            "/api/v1/collection-schedules",
            get(get_collection_schedules),
        )
        .route("/api/v1/server/access-token", post(update_access_token))
        .route(
            "/api/v1/server/access-token/regenerate",
            post(regenerate_access_token),
        )
        .route(
            "/api/v1/enterprise/config",
            get(get_enterprise_config).put(update_enterprise_config),
        )
        .route(
            "/api/v1/settings/super-admin",
            axum::routing::put(update_super_admin),
        )
        .route("/api/v1/enterprise/key/rotate", post(rotate_enterprise_key))
        .route(
            "/api/v1/enterprise/collectors",
            get(list_collectors).post(generate_collector),
        )
        .route("/api/v1/collection-targets", get(get_collection_targets))
        .route(
            "/api/v1/collectors/{collector_id}",
            get(get_collector).put(update_collector),
        )
        .route(
            "/api/v1/collectors/{collector_id}/heartbeat",
            post(collector_heartbeat).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/v1/collectors/{collector_id}/revoke",
            post(revoke_collector),
        )
        .route(
            "/api/v1/collectors/{collector_id}/collect",
            post(request_collector_collection),
        )
        .route("/api/v1/archive/summary", get(archive_summary))
        .route("/api/v1/archive/updates", get(archive_updates))
        .route("/api/v1/archive/collected-users", get(collected_users))
        .route("/api/v1/conversations", get(list_conversations))
        .route(
            "/api/v1/conversations/{conversation_id}/participants",
            get(list_conversation_participants),
        )
        .route("/api/v1/media/{content_hash}", get(get_media))
        .route(
            "/api/v1/messages/{stable_message_id}/media/{ordinal}/supplement",
            post(supplement_media),
        )
        .route("/api/v1/messages/count", get(count_messages))
        .route("/api/v1/messages", get(list_messages))
        .route("/api/v1/search/messages", get(search_messages))
        .route(
            "/api/v1/messages/{stable_message_id}/position",
            get(message_position),
        )
        .route(
            "/api/v1/exports",
            post(create_export_job).layer(DefaultBodyLimit::max(EXPORT_REQUEST_LIMIT)),
        )
        .route(
            "/api/v1/exports/start",
            post(start_export_job).layer(DefaultBodyLimit::max(EXPORT_REQUEST_LIMIT)),
        )
        .route("/api/v1/exports/{export_id}", get(export_status))
        .route("/api/v1/exports/{export_id}/cancel", post(cancel_export));
    let app = if cfg!(target_os = "linux") {
        app
    } else {
        app.route("/api/v1/collections/local", post(collect_local))
            .route(
                "/api/v1/collections/local/progress",
                get(local_collection_progress),
            )
            .route(
                "/api/v1/collection-schedules",
                post(create_local_collection_plan),
            )
            .route(
                "/api/v1/collection-schedules/{plan_id}",
                axum::routing::put(update_local_collection_plan)
                    .delete(delete_local_collection_plan),
            )
            .route(
                "/api/v1/enterprise/collectors/open-directory",
                post(open_collector_directory),
            )
            .route("/api/v1/media/{content_hash}/open", post(open_media))
            .route(
                "/api/v1/exports/local",
                post(create_local_export).layer(DefaultBodyLimit::max(64 * 1024)),
            )
            .route(
                "/api/v1/exports/open-directory",
                post(open_export_directory),
            )
    };
    let app = app.layer(DefaultBodyLimit::disable());
    #[cfg(target_os = "linux")]
    let app = app
        .route(
            "/api/v1/exports/{task_id}/download",
            get(crate::download::export),
        )
        .route(
            "/api/v1/collectors/{collector_id}/download",
            get(crate::download::collector),
        )
        .route(
            "/api/v1/server-update",
            get(crate::server_update::status)
                .post(crate::server_update::request)
                .layer(DefaultBodyLimit::max(1024)),
        );
    let app = app.with_state(state.clone()).fallback(embedded_web);
    #[cfg(target_os = "linux")]
    let app = crate::server_update::guard_trial(app);

    Ok(PreparedServer {
        address,
        token,
        router: app,
        state,
    })
}

fn open_archive_for_startup(path: &Path) -> Result<u64, String> {
    let mut last_error = None;
    for attempt in 0..45 {
        match ArchiveStore::open_with_busy_timeout(path, Duration::from_secs(1))
            .and_then(|store| store.summary())
        {
            Ok(summary) => {
                return Ok(summary.revision);
            }
            Err(error) => {
                let detail = error.to_string();
                let locked = detail.contains("database is locked")
                    || detail.contains("database table is locked");
                last_error = Some(detail);
                if !locked || attempt == 44 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
    Err(format!(
        "归档数据库初始化失败：{}。如果刚刚中断了采集，请等待上一次采集完全退出后重试。",
        last_error.unwrap_or_else(|| "未知数据库错误".into())
    ))
}

async fn serve(
    prepared: PreparedServer,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
    ready_sender: Option<std::sync::mpsc::SyncSender<Result<(), String>>>,
) -> Result<(), String> {
    let listener = match tokio::net::TcpListener::bind(prepared.address).await {
        Ok(listener) => listener,
        Err(error) => {
            diagnostics::write("server_bind_failed", &format!("kind={}", error.kind()));
            let message = format!(
                "服务端启动失败（{}）。请确认 {} 端口未被占用。",
                error.kind(),
                prepared.address.port()
            );
            if let Some(sender) = ready_sender {
                let _ = sender.send(Err(message.clone()));
            }
            return Err(message);
        }
    };
    if let Some(sender) = ready_sender {
        let _ = sender.send(Ok(()));
    }
    diagnostics::write("server_ready", &format!("port={}", prepared.address.port()));
    let state = prepared.state;
    let scheduler = state
        .local_collector
        .as_ref()
        .map(|_| tokio::spawn(run_local_collection_scheduler(state.clone())));
    let writer_state = state.clone();
    let writer = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let next = writer_state.clone();
            if !matches!(
                tokio::task::spawn_blocking(move || flush_heartbeats(&next)).await,
                Ok(Ok(()))
            ) {
                diagnostics::write("heartbeat_save_failed", "code=ARCHIVE_STORE_FAILED");
            }
        }
    });
    let result = axum::serve(
        listener,
        prepared
            .router
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
    .map_err(|_| "归档服务异常退出。".to_owned());
    if let Some(scheduler) = scheduler {
        scheduler.abort();
    }
    #[cfg(target_os = "linux")]
    while state.task_history.has_active_tasks()? {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    writer.abort();
    flush_heartbeats(&state).map_err(|_| "未能保存最近的心跳状态。".to_owned())?;
    diagnostics::write("server_shutdown", "");
    result
}

pub(crate) fn flush_heartbeats(state: &AppState) -> Result<(), crate::ApiError> {
    let mut config = state
        .enterprise_config
        .lock()
        .map_err(|_| crate::ApiError::store())?;
    if config.heartbeat_pending {
        crate::persist_enterprise_config(&state.data_root, &config)?;
        config.heartbeat_pending = false;
    }
    Ok(())
}
