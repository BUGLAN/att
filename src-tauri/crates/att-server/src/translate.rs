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
    let core = state.core.clone();
    crate::assistant::stream(move |tx| async move {
        translate::run(&core, &request, |text| {
            let _ = tx.send(json!({ "type":"delta", "text":text }));
        })
        .await
    })
}
