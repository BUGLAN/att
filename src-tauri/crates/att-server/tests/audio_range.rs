//! 长录音回放：按区间读文件，不把整份音频读进内存。
//!
//! 单独成一个测试文件：全局分配器按进程记账，和别的用例放在一起会互相干扰。

use att_core::records::Record;
use att_core::state::CoreState;
use att_server::{router, serve, ServerState};
use axum::body::Body;
use axum::http::{header, HeaderMap, StatusCode};
use http_body_util::BodyExt;
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tower::ServiceExt;

/// 记下单次分配的最大字节数。
struct PeakAllocator;

static LARGEST_ALLOCATION: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for PeakAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LARGEST_ALLOCATION.fetch_max(layout.size(), Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        LARGEST_ALLOCATION.fetch_max(layout.size(), Ordering::Relaxed);
        System.alloc_zeroed(layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LARGEST_ALLOCATION.fetch_max(new_size, Ordering::Relaxed);
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static ALLOCATOR: PeakAllocator = PeakAllocator;

/// 不是读取块大小的整数倍，末尾留一个不满的块。
const FILE_LEN: usize = 16 * 1024 * 1024 + 123;
/// 一次请求里允许的最大单次分配：远小于文件，又容得下读取块和框架自己的缓冲。
const MAX_ALLOCATION: usize = 1024 * 1024;

/// 退出（包括断言失败）时删掉临时目录，不留下大文件。
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 逐帧收响应体，不合并成一次大分配；逐字节与 `expected` 核对，返回期间的最大单次分配。
async fn fetch(
    state: &Arc<ServerState>,
    path: &str,
    range: Option<&str>,
    expected: &[u8],
) -> (StatusCode, HeaderMap, usize) {
    let mut request =
        axum::http::Request::builder().uri(path).header("host", "127.0.0.1").header("X-ATT-Token", "test-token");
    if let Some(range) = range {
        request = request.header(header::RANGE, range);
    }
    let app = router(state.clone());
    LARGEST_ALLOCATION.store(0, Ordering::Relaxed);
    let response = app.oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let (parts, mut body) = response.into_parts();
    let mut received = 0;
    while let Some(frame) = body.frame().await {
        let data = frame.unwrap().into_data().unwrap();
        let end = received + data.len();
        assert!(
            expected.get(received..end) == Some(&data[..]),
            "{range:?} 从第 {received} 字节起不一致：{}",
            parts.status
        );
        received += data.len();
    }
    let largest = LARGEST_ALLOCATION.load(Ordering::Relaxed);
    assert_eq!(received, expected.len(), "{range:?}");
    (parts.status, parts.headers, largest)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 长录音按区间读取_不分配整份文件() {
    let dir = TempDir(std::env::temp_dir().join(format!("att-audio-range-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    let core = CoreState::init(&dir.0, att_core::Platform::Windows).unwrap();
    // 周期 251 与读取块大小互质，块错位或重复都会对不上
    let content: Vec<u8> = (0..FILE_LEN).map(|index| (index % 251) as u8).collect();
    for (id, file) in [("rec-flac", "rec-flac.flac"), ("rec-wav", "rec-wav.wav")] {
        core.records.insert(Record { id: id.into(), ..Default::default() }).unwrap();
        std::fs::write(core.records.audio_dir().join(file), &content).unwrap();
        core.records.set_audio_path(id, file).unwrap();
    }
    let wav_type = att_core::audio::audio_content_type(std::path::Path::new("rec-wav.wav"));
    let state = Arc::new(ServerState { core: Arc::new(core), token: "test-token".into() });

    for (id, content_type) in [("rec-flac", "audio/flac"), ("rec-wav", wav_type)] {
        let path = format!("/api/records/{id}/audio");

        // 首段、中间跨读取块、尾段（开放结尾 / 后缀 / 结尾越过文件末尾）、长区间
        for (range, start, end) in [
            ("bytes=0-1".to_string(), 0, 1),
            ("bytes=65530-65545".to_string(), 65_530, 65_545),
            (format!("bytes={}-", FILE_LEN - 7), FILE_LEN - 7, FILE_LEN - 1),
            ("bytes=-5".to_string(), FILE_LEN - 5, FILE_LEN - 1),
            (format!("bytes={}-{}", FILE_LEN - 3, FILE_LEN + 100), FILE_LEN - 3, FILE_LEN - 1),
            ("bytes=1000-".to_string(), 1000, FILE_LEN - 1),
        ] {
            let (status, headers, largest) = fetch(&state, &path, Some(&range), &content[start..=end]).await;
            assert_eq!(status, StatusCode::PARTIAL_CONTENT, "{range}");
            assert_eq!(headers[header::CONTENT_TYPE], content_type, "{range}");
            assert_eq!(headers[header::ACCEPT_RANGES], "bytes", "{range}");
            assert_eq!(headers[header::CONTENT_RANGE], format!("bytes {start}-{end}/{FILE_LEN}"), "{range}");
            assert_eq!(headers[header::CONTENT_LENGTH], (end - start + 1).to_string(), "{range}");
            assert!(largest < MAX_ALLOCATION, "{range} 单次分配了 {largest} 字节");
        }

        // 起点越过文件末尾
        let (status, headers, largest) = fetch(&state, &path, Some(&format!("bytes={FILE_LEN}-")), &[]).await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(headers[header::CONTENT_TYPE], content_type);
        assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
        assert_eq!(headers[header::CONTENT_RANGE], format!("bytes */{FILE_LEN}"));
        assert!(largest < MAX_ALLOCATION, "416 单次分配了 {largest} 字节");

        // 没有 Range、语法不认识：完整回传，同样分块
        for range in [None, Some("bytes=abc")] {
            let (status, headers, largest) = fetch(&state, &path, range, &content).await;
            assert_eq!(status, StatusCode::OK, "{range:?}");
            assert_eq!(headers[header::CONTENT_TYPE], content_type, "{range:?}");
            assert_eq!(headers[header::ACCEPT_RANGES], "bytes", "{range:?}");
            assert_eq!(headers[header::CONTENT_LENGTH], FILE_LEN.to_string(), "{range:?}");
            assert!(!headers.contains_key(header::CONTENT_RANGE), "{range:?}");
            assert!(largest < MAX_ALLOCATION, "{range:?} 单次分配了 {largest} 字节");
        }
    }

    // 真实连接上仍按 Content-Length 定长发送，不变成 chunked（播放器靠它算总时长）
    let (_shutdown, receiver) = tokio::sync::watch::channel(false);
    let port = serve(state, receiver, &[0]).await.unwrap();
    let raw = tokio::task::spawn_blocking(move || {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        write!(
            stream,
            "GET /api/records/rec-flac/audio?token=test-token HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        raw
    })
    .await
    .unwrap();
    let split = raw.windows(4).position(|window| window == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(raw[..split].to_vec()).unwrap().to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains(&format!("content-length: {FILE_LEN}")), "{head}");
    assert!(!head.contains("transfer-encoding"), "{head}");
    assert!(raw[split + 4..] == content[..], "真实连接收到的字节与文件不一致");
}
