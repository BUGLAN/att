//! 划词翻译接口：一次请求流式返回译文、解读或一轮追问（NDJSON）。
//!
//! 界面断开（关闭悬浮窗、换选文字、点停止）即放弃这次请求：不保存结果，也不继续消耗上游额度。

use crate::ServerState;
use att_core::translate::{self, Request};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn routes() -> Router<Arc<ServerState>> {
    Router::new().route("/api/translate/stream", post(translate_stream))
}

/// 逐行返回 `{"type":"delta","text"}`，以 `{"type":"done"}` 或 `{"type":"error","code","error"}` 收尾。
async fn translate_stream(State(state): State<Arc<ServerState>>, Json(body): Json<Value>) -> Response {
    let request: Request = match serde_json::from_value(body) {
        Ok(request) => request,
        // 解析错误的详情里可能带着请求内容，只说字段不合法
        Err(_) => {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "detail": "翻译请求参数不合法" }))).into_response()
        }
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let core = state.core.clone();
    tokio::spawn(async move {
        let delta_tx = tx.clone();
        let result = tokio::select! {
            biased;
            _ = tx.closed() => return tracing::debug!("划词翻译：界面已断开，放弃本次请求"),
            result = translate::run(&core, &request, move |text| {
                let _ = delta_tx.send(json!({ "type": "delta", "text": text }));
            }) => result,
        };
        let _ = tx.send(match result {
            Ok(()) => json!({ "type": "done" }),
            Err(error) => json!({ "type": "error", "code": error.code, "error": error.user_message }),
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
