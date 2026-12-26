use crate::{ApiError, AppState, ErrorResponse, authorize, require_super_admin};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) const SOCKET: &str = "WECOM_ARCHIVE_UPDATE_SOCKET";

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Command {
    Check {},
    Install {
        version: String,
        confirmation: String,
    },
}

pub(crate) async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&headers, &state.token_sha256)?;
    if std::env::var_os(SOCKET).is_none() {
        return Ok(Json(json!({"phase":"unmanaged"})));
    }
    exchange(json!({"action":"status"})).await
}

pub(crate) async fn request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(command): Json<Command>,
) -> Result<Json<Value>, ApiError> {
    authorize(&headers, &state.token_sha256)?;
    if let Command::Install {
        version,
        confirmation,
    } = &command
    {
        require_super_admin(&state)?;
        if !archive_transfer::software_update::newer(env!("CARGO_PKG_VERSION"), version)
            || uuid::Uuid::parse_str(confirmation).is_err()
        {
            return Err(ApiError::invalid_query());
        }
    }
    exchange(json!(command)).await
}

async fn exchange(command: Value) -> Result<Json<Value>, ApiError> {
    let unavailable = || ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        body: ErrorResponse {
            code: "UPDATER_UNAVAILABLE",
            message: "升级程序暂不可用，请稍后重新检查。".into(),
            recoverable: true,
        },
    };
    let path = std::env::var_os(SOCKET).ok_or_else(unavailable)?;
    let operation = async {
        let mut socket = tokio::net::UnixStream::connect(PathBuf::from(path)).await?;
        socket.write_all(command.to_string().as_bytes()).await?;
        socket.shutdown().await?;
        let mut bytes = Vec::new();
        socket.take(4096).read_to_end(&mut bytes).await?;
        serde_json::from_slice::<Value>(&bytes).map_err(std::io::Error::other)
    };
    let reply = tokio::time::timeout(std::time::Duration::from_secs(3), operation)
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    if reply.get("conflict").is_some() {
        return Err(ApiError {
            status: StatusCode::CONFLICT,
            body: ErrorResponse {
                code: "UPDATE_CONFLICT",
                message: "更新状态已变化，请重新检查版本。".into(),
                recoverable: true,
            },
        });
    }
    Ok(Json(reply))
}

// A trial must not accept archive traffic until its health check commits the new version.
pub(crate) fn guard_trial(router: Router) -> Router {
    let Some(path) = std::env::var_os("WECOM_ARCHIVE_TRIAL") else {
        return router;
    };
    let pending = std::sync::Arc::new(PathBuf::from(path));
    router.layer(middleware::from_fn(move |req: Request, next: Next| {
        let pending = pending.clone();
        async move {
            if req.uri().path() != "/api/v1/health" && pending.try_exists().unwrap_or(true) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            Ok::<Response, StatusCode>(next.run(req).await)
        }
    }))
}
