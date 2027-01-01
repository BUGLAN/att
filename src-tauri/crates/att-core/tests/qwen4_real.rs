//! 百炼 Qwen 4 实时识别的真实服务测试：按实时速度推一段录音，打印字幕变化与最终文本。
//! 会产生少量计费，默认忽略。需要环境变量 `ATT_TEST_WAV`（WAV / FLAC 绝对路径）、`DASHSCOPE_API_KEY`、
//! `DASHSCOPE_WORKSPACE_ID`，可选 `DASHSCOPE_REGION`（默认 `cn-beijing`）：
//!
//! `cargo test -p att-core --test qwen4_real -- --ignored --nocapture`

use att_core::stt::doubao::Partial;
use att_core::stt::qwen4::{Qwen4Config, Qwen4Session, DEFAULT_REGION};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("缺少环境变量 {name}"))
}

#[tokio::test]
#[ignore = "需要百炼 API Key 与录音，会产生计费"]
async fn 真实录音_边说边出字_停录后得到完整文本() {
    let samples = att_core::audio::read_audio_16k_mono(std::path::Path::new(&required("ATT_TEST_WAV"))).unwrap();
    let config = Qwen4Config {
        api_key: required("DASHSCOPE_API_KEY"),
        workspace_id: required("DASHSCOPE_WORKSPACE_ID"),
        region: std::env::var("DASHSCOPE_REGION").unwrap_or_else(|_| DEFAULT_REGION.into()),
        endpoint_override: None,
    };
    let started = Instant::now();
    let partials = Arc::new(Mutex::new(Vec::new()));
    let sink = partials.clone();
    let mut session = Qwen4Session::connect(
        &config,
        "auto",
        Some(Arc::new(move |partial: Partial| {
            println!("{:>6}ms {}（未定稿 {} 字）", started.elapsed().as_millis(), partial.text, partial.pending_chars);
            sink.lock().unwrap().push(partial.text);
        })),
    )
    .await
    .unwrap();
    for chunk in samples.chunks(1600) {
        session.push(chunk).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let outcome = session.finish(Duration::from_secs(10)).await.unwrap();
    println!("最终：{}", outcome.text);
    assert!(outcome.complete, "{:?}", outcome.warning);
    assert!(!outcome.text.is_empty());
    assert!(partials.lock().unwrap().len() > 1, "应边说边出字");
}
