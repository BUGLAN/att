//! 助手的内存会话和技能目录。与翻译共用可随客户端断开取消的流。
use crate::ServerState;
use att_core::{
    assistant,
    llm::errors::{redact_secrets, LlmError},
    skills,
};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::{future::Future, sync::Arc};
use tokio::sync::mpsc;

pub fn routes() -> Router<Arc<ServerState>> {
    Router::new().route("/api/assistant/config", get(config).put(update)).route("/api/assistant/stream", post(execute))
}

async fn config(State(state): State<Arc<ServerState>>) -> Response {
    let core = &state.core;
    let settings = core.read_settings(|s| s.assistant.clone());
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({"settings":settings,"skills":skills::catalog(core)})),
    )
        .into_response()
}

async fn update(State(state): State<Arc<ServerState>>, Json(patch): Json<Value>) -> Response {
    if !patch.is_object() {
        return crate::err(StatusCode::BAD_REQUEST, "助手设置必须是对象".into()).into_response();
    }
    if let Err(error) = state.core.apply_settings_update(&json!({"assistant":patch})) {
        return crate::err(StatusCode::BAD_REQUEST, error).into_response();
    }
    config(State(state)).await
}

async fn execute(State(state): State<Arc<ServerState>>, Json(body): Json<Value>) -> Response {
    let Ok(request) = serde_json::from_value::<assistant::Request>(body) else {
        return crate::err(StatusCode::UNPROCESSABLE_ENTITY, "助手请求参数不合法".into()).into_response();
    };
    let core = state.core.clone();
    stream(move |tx| async move {
        assistant::run(&core, &request, |event| {
            let _ = tx.send(event);
        })
        .await
    })
}

pub(super) fn stream<F>(start: impl FnOnce(mpsc::UnboundedSender<Value>) -> F + Send + 'static) -> Response
where
    F: Future<Output = Result<(), LlmError>> + Send + 'static,
{
    let (tx, rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        let result = tokio::select! {
            biased;
            _ = tx.closed()=>return,
            result = start(tx.clone()) => result,
        };
        let _ = tx.send(match result {
            Ok(()) => json!({"type":"done"}),
            Err(error) => json!({"type":"error","code":error.code,"error":redact_secrets(&error.user_message, &[])}),
        });
    });
    let lines = futures_util::stream::unfold(rx, |mut rx| async move {
        let event = rx.recv().await?;
        Some((Ok::<_, std::convert::Infallible>(format!("{event}\n")), rx))
    });
    (
        [(axum::http::header::CONTENT_TYPE, "application/x-ndjson"), (axum::http::header::CACHE_CONTROL, "no-cache")],
        axum::body::Body::from_stream(lines),
    )
        .into_response()
}
