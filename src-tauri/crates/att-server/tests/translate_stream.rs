//! 划词翻译流式接口：增量与收尾事件、错误码、界面断开后放弃上游请求。

use att_core::llm::store::{ModelItemCreate, ProfileCreate};
use att_core::llm::testing::{stub_routes, StubRoute};
use att_core::state::CoreState;
use att_server::{router, ServerState};
use axum::body::Body;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const ROUTE: &str = "POST /v1/chat/completions";

fn state(tag: &str, base: Option<&str>) -> Arc<ServerState> {
    let dir = std::env::temp_dir().join(format!("att-translate-api-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let core = CoreState::init(&dir, att_core::Platform::Macos).unwrap();
    if let Some(base) = base {
        let profile = core
            .llm
            .create_profile(ProfileCreate {
                provider: "custom".into(),
                name: "桩".into(),
                api_key: "sk-stub-key-0001".into(),
                api_base: Some(format!("{base}/v1")),
                extra_headers: Default::default(),
                extra_query: Default::default(),
            })
            .unwrap();
        core.llm
            .create_models(vec![ModelItemCreate {
                profile_id: profile.id,
                model: "m".into(),
                display_name: String::new(),
                params: None,
                set_default: true,
            }])
            .unwrap();
    }
    Arc::new(ServerState { core: Arc::new(core), token: "test-token".into() })
}

async fn post(state: Arc<ServerState>, body: Value) -> axum::response::Response {
    router(state)
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/translate/stream")
                .header("host", "127.0.0.1")
                .header("x-att-token", "test-token")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn events(response: axum::response::Response) -> Vec<Value> {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

#[tokio::test]
async fn 流式返回增量_以完成事件收尾() {
    let (base, _requests) = stub_routes(vec![StubRoute::sse(
        ROUTE,
        &[
            r#"{"choices":[{"delta":{"content":"反向"}}]}"#,
            r#"{"choices":[{"delta":{"content":"传播"},"finish_reason":"stop"}]}"#,
        ],
    )])
    .await;
    let response = post(state("ok", Some(&base)), json!({ "stage": "translate", "text": "Backpropagation" })).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        events(response).await,
        vec![
            json!({ "type": "delta", "text": "反向" }),
            json!({ "type": "delta", "text": "传播" }),
            json!({ "type": "done" })
        ]
    );
}

#[tokio::test]
async fn 没配置模型给出错误码_参数不合法返回422且不带原文() {
    let state = state("none", None);
    let response = post(state.clone(), json!({ "text": "hello" })).await;
    assert_eq!(
        events(response).await,
        vec![json!({ "type": "error", "code": "no_model", "error": "请先配置 LLM 服务" })]
    );
    let response = post(state, json!({ "text": "机密原文", "history": "不是数组" })).await;
    assert_eq!(response.status(), 422);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert!(!String::from_utf8_lossy(&bytes).contains("机密原文"));
}

/// 上游还在慢慢吐字时界面断开：不再等它说完。
#[tokio::test]
async fn 界面断开后放弃上游请求() {
    let chunk = |text: &str| format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n");
    let mut chunks = vec![(Duration::ZERO, chunk("一"))];
    chunks.extend((0..50).map(|_| (Duration::from_millis(100), chunk("字"))));
    let (base, _requests) = stub_routes(vec![StubRoute::sse_chunks(ROUTE, chunks)]).await;
    let state = state("abort", Some(&base));
    let response = post(state.clone(), json!({ "text": "hello world." })).await;
    let mut body = response.into_body();
    assert!(body.frame().await.is_some(), "先收到一段");
    let holders = Arc::strong_count(&state.core);
    drop(body);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(Arc::strong_count(&state.core) < holders, "后台任务应已结束，不再占着核心状态");
}
