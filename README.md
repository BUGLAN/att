# 落墨 Luomo（ATT）

[![最新版本](https://img.shields.io/github/v/release/BUGLAN/att?label=%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC)](https://github.com/BUGLAN/att/releases/latest)
[![CI](https://github.com/BUGLAN/att/actions/workflows/ci.yml/badge.svg)](https://github.com/BUGLAN/att/actions/workflows/ci.yml)

按住快捷键说话，松开后可将文字输入录音开始时的窗口。录音和文字保存在本机，支持回放、搜索、重新识别和导出。
可开启 LLM 整理口述、改写或翻译选中文字，也可转写音视频文件、导出字幕或管理剪贴板历史。落墨助手可以把选区、转写稿和剪贴板文本放在一起处理。

## 安装与使用

从 [Releases](https://github.com/BUGLAN/att/releases/latest) 下载。应用内更新在「设置 → 关于」，备份和恢复在「设置 → 诊断」。

- Windows x64 选 `-setup.exe` 或 `.msi`。安装包未签名，可能触发 SmartScreen。
- macOS Apple Silicon 选 `.dmg`。安装包使用自签名证书，未经 Apple 公证。首次打开如受阻，到「系统设置 → 隐私与安全性」允许打开。录音需要麦克风权限，全局快捷键需要输入监控，自动输入和读取选区需要辅助功能。

### 快捷键

- 按住录音用 Windows `Win+Alt` 或 macOS `⌘⇧R`。长时间口述可在「设置 → 快捷键」另设点按录音键，两种方式不能绑定同一个键。
- 剪贴板悬浮框用 `Ctrl+Alt+V` 或 `⌃⌥V`。优化选中文本用 `Alt+A` 或 `⌥A`。语音改写选区需自行设键。
- 翻译选中文本用 `Alt+T` 或 `⌥T`，再按一次收起。
- 在「设置 → 录音」可启用摇动鼠标唤出录音图标，点击开始或结束。

### 落墨助手与技能

在「设置 → AI → LLM 服务」配置模型。点击侧栏或托盘中的「落墨助手」，输入要求，或在助手窗口点「錄」说出要求。「设置 → 快捷键」可分别绑定唤起助手、按住说指令和各技能的快捷键。普通听写中的关键词不会触发助手。

- 在「设置 → AI → 技能管理」查看原来的优化预设。可复制、新建、试运行，设置关键词、输入来源、模型、输出方式和是否允许助手自动调用。直接点击技能或用快捷键，无需让模型选择技能。
- 选中一段文字，可以直接按技能快捷键，或从划词工具栏打开助手。只有完整生成并再次确认原窗口、可编辑控件、位置和选区后才能自动替换。无法确认时保留预览。原有选区优化和语音改写仍保存到记录集。
- 在助手里点「＋ 材料」添加录音原稿或优化稿、剪贴板文本和手动粘贴的内容。也可以先在记录集或剪贴板选择多条文字，再发送给助手。每次最多 16 份材料，每份最多 16000 字，材料和会话合计最多 48000 字。
- 点击「智能调度」可让支持工具调用的模型选择技能。自动查询录音、剪贴板历史默认关闭，在「设置 → AI → 落墨助手」单独开启。查询时要说清楚来源和范围，例如「整理今天上午关于落墨的录音」。每次任务默认最多调用 8 次工具。
- 选区、指令、附加材料及本次对话可能发送给助手模型和被调用技能的模型。涉及在线语音识别时，语音也会发送给对应服务。助手语音指令不计入听写记录，助手会话仅保留在内存中，关窗清空。

### 划词助手与翻译

「设置 → AI → 划词助手」提供关闭、单图标和技能工具栏三种模式，默认关闭自动检测。可以指定单图标的技能，或排列最多 4 个工具栏技能。在选区旁点击「譯」或按翻译快捷键，就在原处显示译文。默认再附一段解读，可以接着追问，也可以切到只给译文的快速翻译。

- 翻译后可用「学习笔记」整理原文、译文、解读和已完成的追问。
- 使用 LLM 服务里的模型，可单独指定。选中的文字和追问会发给该模型，只选中文字不会发送。译文与对话不保存，关窗即清空。
- 默认使用「智能取词」。能读到选区就直接展示入口。原生接口读不到时，窗口内的双击、横向拖选等动作也可能出现候选图标。只有点击图标或主动使用快捷键后，才会按当前控件提供的证据尝试安全复制。密码框、非文字对象不参与取词。
- 在自绘界面或终端里，看到「请在原窗口复制选中文字」后，保持原窗口和选区，在 8 秒内用应用已有的复制快捷键复制一次，助手会接着执行。按 Esc 取消。不能确认目标时落墨不会试发中断命令。复制取得的结果只供阅读和处理，不授权原地替换。
- Windows 下可识别应用在选中时自动复制的文字，只有复制通知、前台窗口与来源一致才关联。划词时仅检查元数据，点击后才读取这次复制的文字。macOS 无法可靠确认剪贴板写入者，手动续接需要实际按下复制组合。切换「标准取词」只使用原生选区接口。
- 「设置 → 诊断 → 划词检测」可查看最近一次外部划词的手势、取词接口、复制状态和耗时。诊断不显示或记录正文。
- 详细划词日志自动追加到数据目录的 `logs/selection.log`，无需打开检测页。按本地时间和进程内编号关联手势、取词、图标显示、页面布局回执及收起原因。单文件上限 4 MiB，保留一份上次轮换的 `selection.prev.log`。仅在本机记录应用短名、手势特征、字符数、耗时和运行状态，不含正文、窗口标题、具体按键或鼠标坐标。
- macOS 需要辅助功能权限，授权后重启应用。

### 选择识别方式

在「设置 → 识别引擎」选择服务。单段在录完后识别，多段按停顿切分，流式边说边显示字幕。
录音标记为「识别不完整」时，应用保留已有文字，不自动输入或改写选区。可在记录中回放并重新识别。

- 本地识别支持 faster-whisper、Qwen3-ASR、SenseVoice、TinyASR。模型需在应用内下载。Whisper 会一并下载 Silero VAD，Qwen3-ASR 与 SenseVoice 的运行库已随包分发。TinyASR 是纯 Rust 推理，每个模型约 37 MB，只识别一种语言。
- 流式支持豆包语音、豆包输入法语音、阿里云百炼 Qwen 4（`qwen-audio-4-asr-streaming`）和 Windows 微信输入法语音。百炼需填写同一地域的 API Key 与业务空间 ID。还可用豆包网页语音、ChatGPT 听写或 DeepSeek 做批量识别。
- 在线识别会向服务商发送音频。豆包网页与豆包输入法使用非官方接口。微信输入法语音通过 Frida 接入本机运行的客户端，音频由输入法发往腾讯。上游更新可能影响这些功能。开启 LLM 优化或校对会把相关文本发给所选模型。
- 文件转写需要系统安装 `ffmpeg` 和 `ffprobe`，单文件最长两小时。

## 外部转写 API

仅监听本机回环地址。默认端口为 `17890`，被占用时会换端口，实际值见数据目录的 `.backend-port`。
在「设置 → 诊断 → 外部 API」开启并复制持久令牌，请求头使用 `X-ATT-Token`。令牌加密保存，重新生成即吊销旧令牌。

1. `POST /api/transcribe` 发送 JSON，例如 `{"path":"C:/audio/meeting.wav","async_job":true,"want_segments":true}`。令牌允许转写应用可读的任意本地音视频文件。
2. HTTP 200 直接返回结果，缓存命中也走此路径。HTTP 202 返回 `job_id`，用 `GET /api/transcribe/jobs/{id}` 轮询到 `done`、`failed` 或 `cancelled`。成功时读取 `result`，检查 `warnings`。分段的 `start` 和 `end` 以秒计。
3. 取消用 `POST /api/transcribe/jobs/{id}/cancel`。持久令牌仅授权以上三个接口，其他受保护接口需要应用本次启动的会话令牌。`GET /api/health` 无会话令牌时仅返回探活信息。

## 开发

桌面端使用 Tauri 2、Rust 和 Vue 3。准备 Node.js 22、npm、Rust、平台构建工具和 CMake（macOS 用 `brew install cmake`）。首次编译 CTranslate2 耗时较长。命令与约束见 [AGENTS.md](AGENTS.md)。

```sh
npm ci
npm run tauri:dev
npm test
npm run tauri:build
```

应用不读取 `.env`，在启动或构建前设置环境变量。

- `ATT_DATA_DIR` 覆盖数据目录，默认开发态用仓库 `data/`，安装版用系统应用数据目录下的 `data/`。`ATT_MODELS_DIR` 优先于设置页的模型目录，重启生效。
- `ATT_SHERPA_ONNX_DIR` 指定推理库目录（开发态默认 `models/sherpa-onnx/`），`ATT_SILERO_VAD` 指定 VAD 文件，`ATT_QWEN_THREADS` 设置 Qwen 线程数（默认 2）。`npm run prepare:sherpa` 单独准备打包用的库，`ATT_SHERPA_CACHE_DIR` 指定下载缓存。
- `ATT_FFMPEG_DIR`、`ATT_PROMPTS_DIR`、`ATT_BACKEND_PORT`、`ATT_UPDATE_URL` 分别覆盖媒体工具目录、内置预设目录、首选端口和更新检查地址。豆包密钥优先取设置，其次读 `DOUBAO_ASR_API_KEY`。
- `ATT_MULTI_DRAIN_FALLBACK_SECONDS` 设置多段收尾的保底等待时间，`ATT_FORCE_MIGRATION=1` 重跑迁移。Windows 构建可用 `FRIDA_CORE_DEVKIT_DIR` 指定本地 Frida Core devkit。

### Whisper 加速

发布包使用 CPU。自建时，Windows 检测到 `CUDA_PATH` 或 `CUDA_HOME` 就启用 CUDA，macOS 使用 Accelerate。
`ATT_CUDA=1` 强制启用，`ATT_CUDA=0` 或 `ATT_CPU=1` 关闭。CUDA 构建可在设置页切换设备，自动模式优先 GPU，缺少可用 GPU 或 cuBLAS 时回到 CPU。`ATT_WHISPER_COMPUTE_TYPE` 可覆盖默认精度。
`ATT_CUDA=cudnn` 或 CUDA 构建加 `ATT_CUDNN=1` 需要运行机也安装 cuDNN 9，否则应用无法启动。

### 打包与发布

macOS 首次打包用 `scripts/macos-signing-cert.sh create` 创建签名证书，备份 p12 和密码。换机用 `scripts/macos-signing-cert.sh import <p12>` 导入同一证书，避免升级后重新授权。打包脚本自动查找证书，也可指定 `APPLE_SIGNING_IDENTITY`。

用 `npm run version:bump -- <版本号>` 同步版本，`node scripts/bump-version.mjs --check` 校验。推送 `v*` 注释标签会触发[发布工作流](.github/workflows/release.yml)，标签正文用作版本说明。macOS CI 需要 `ATT_MACOS_CERT_P12_BASE64` 和 `ATT_MACOS_CERT_PASSWORD`。

更新包使用 `TAURI_SIGNING_PRIVATE_KEY` 和 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 签名。更换 `tauri.conf.json` 中的更新公钥会使旧版无法验证新包。本地仅构建安装包可用 `npm run tauri:build -- --config '{"bundle":{"createUpdaterArtifacts":false}}'`。
