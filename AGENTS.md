# AGENTS.md

落墨（ATT）使用 Tauri 2、Rust 和 Vue 3。现状以代码和 [README](README.md) 为准。旧 Electron / Python 实现仅供只读参考，不从 Git 历史恢复后修改。

注释和文档用中文。待办、缺陷与改进记在 Board 的 `att/main`，仓库内不另建待办、重写阶段或交接文档。

## 运行与检查

前端只用 npm，在仓库根目录运行。依赖变更同步提交 `package-lock.json`。

```sh
npm ci
npm run tauri:dev  # Vite 8090，内嵌 API 首选 127.0.0.1:17890
npm run build
node scripts/run-node-tests.mjs
npm run test:rust
```

- 前端测试必须用上述脚本或 `npm run test:node`。部分用例自行退出，直接用 `node --test` 会漏报。改录音文案前查 `tests/test_recorder_*.mjs`。
- 所有 Cargo 命令在 `src-tauri/` 下执行。Windows 依赖 `.cargo/config.toml` 的 `+crt-static` 匹配 CTranslate2 的 `/MT`，从根目录传 `--manifest-path` 会导致 LNK2038。
- 真实模型测试需要模型和音频。设置 `ATT_TEST_WAV` 为 WAV 绝对路径，分别运行以下命令。

```sh
cargo test -p att-whisper --test real_model -- --ignored --nocapture
cargo test -p att-qwen --test real_model -- --ignored --nocapture
cargo test -p att-core --test local_engine_wiring -- --ignored --nocapture
```

## 代码边界

- 前端 HTTP 只走 `src/api/client.js`，桌面调用只走 `src/composables/useElectron.js`。启动例外限于 `src/floating.js` 的 `window.floatingAPI` 垫片和 `client.js` 获取端口、令牌的 `invoke`。
- 录音状态只由 `src-tauri/src/recording.rs` 的 Actor 推进。前端录音纯逻辑放 `src/composables/recorder/*.mjs`，在 `tests/test_recorder_*.mjs` 补测试。
- `src-tauri/crates/att-core` 不依赖桌面框架。`att-server` 仅监听回环地址，只提供前端在用的接口和 README 约定的外部转写接口。
- 读取选区只走 `crates/att-selection` 的系统接口，自动检测禁止模拟复制或读取剪贴板正文。智能取词仅按系统通知和来源元数据关联选中自动复制，用户点击后再核验。未知控件、敏感区域、终端不得模拟按键。主动触发且有可安全复制的证据时用 `desktop::copy_selection_preserving`，它会完整保管并放回原内容、暂停剪贴板监控。翻译日志不记原文、译文和追问，也不记上游报错原文。
- LLM 思考强度只经 `ModelParams.reasoning_effort` 交网关映射。上游不支持时由网关移除参数重试，`output_truncated` 等确定性失败不得回退重跑。

## 数据与凭据

- JSON 一律用 `att_storage::json_store` 原子写（同目录临时文件、fsync、rename），禁止原地截断。`att_core::storage::json_store` 是兼容导出。
- 保持 `settings.json`、`records/`、`llm_v2.json`、`clipboard/`、`transcribe_file_cache.json` 的旧格式可读，缺字段要有默认值。记录与剪贴板通过 `RecordRepo`、`ClipboardRepo` 更新，目录索引无法发现外部原地改写。
- 识别凭据和 LLM 密钥只存 Fernet 密文，沿用 `data/.encryption_key` 和旧密文格式。响应、日志和错误不得泄露密钥，LLM 错误统一过 `llm::errors::redact_secrets`。
- 录音采集、补发和保存共用 `captured_audio` 的采样块，用 `audio::write_recording_16k_chunks` 写 FLAC。读取统一用 `audio::read_audio_16k_mono` 兼容 WAV，回放按扩展名设置 Content-Type。
- 内置 `prompts/*.txt` 只读，自定义预设存 `data/custom_prompts.json`。
- 开发态默认读写仓库 `data/`，引擎与录音模式以设置为准。运行中的 `tauri dev` 会随 Rust 修改重启，做迁移前先备份。开发前退出安装版，保留 single-instance 插件和 `.instance.lock`，避免重复响应热键。

## 桌面与构建

- 模拟按键必须打 `att_hotkey::SYNTHETIC_EVENT_TAG`（macOS 用 `EVENT_SOURCE_USER_DATA`，Windows 用 `dwExtraInfo`），避免误触发热键。悬浮窗必须 `focusable(false)`，创建后调用 `overlay::prepare`，否则 macOS 上会抢走输入焦点，也不能显示在全屏应用上方。需要键盘时用 `overlay::take_keyboard`，不用会激活本应用的 `set_focus`，归还用 `overlay::give_back_keyboard`（窗口还显示时用 `release_keyboard`）。这类窗口里 CSS `:hover` 不可靠（WebKit 不给非活动页面更新悬停），由 Rust 按系统光标推送。
- Windows 图片剪贴板同时写 `CF_DIB`、`CF_DIBV5`（均用 BI_RGB）和 PNG，Chromium 不兼容原先的 BI_BITFIELDS。占用时重试，清空前准备好数据，避免失败后丢失原内容。
- macOS 开发权限归启动终端。打包沿用 [README 的签名证书](README.md#打包与发布)，保持 `bundle.macOS.hardenedRuntime=false`，避免麦克风权限和动态库校验失败。
- 模型与下载暂存不入库。缺模型返回 409 和操作提示，不 panic。Windows 保留 `att-qwen/src/shim.c` 按绝对路径预加载 ORT，避免误用系统旧库。升级 sherpa-onnx 按 [vendor 说明](src-tauri/crates/att-qwen/vendor/README.md) 同步头文件、资产哈希与包名。
- 保留开发构建对 ct2rs 等依赖的优化。ct2rs 用 0.11 及以上，macOS 用 Accelerate + ruy，避免链接 gomp。CPU 与 CUDA 构建宜分开 `CARGO_TARGET_DIR`。
- 不同 worktree 共用 Rust 产物可能误用旧代码。共用时每次构建前刷新 `src-tauri/crates/` 和 `src-tauri/src/` 下所有 Rust 源文件的修改时间。复制的 `target/` 若含旧路径，重新生成对应 crate 的 CMake 构建目录。
