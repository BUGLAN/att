//! 桌面命令由 `lib.rs` 注册，前端通过 `useElectron.js` 调用。

use crate::AppState;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

pub(crate) fn err(message: impl Into<String>) -> String {
    message.into()
}

// ---------------- 基础 ----------------

#[tauri::command]
pub(crate) fn get_backend_port(state: State<'_, AppState>) -> u16 {
    state.backend_port
}

/// 数据面令牌：与端口一样优先走 initialization_script 注入，这里是注入失败时的兜底。
#[tauri::command]
pub(crate) fn get_backend_token(state: State<'_, AppState>) -> String {
    state.backend_token.clone()
}

// ---------------- 窗口 ----------------

#[tauri::command]
pub(crate) fn window_minimize(app: AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.minimize();
    }
}

#[tauri::command]
pub(crate) fn window_toggle_maximize(app: AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let is_max = window.is_maximized().unwrap_or(false);
        let _ = if is_max { window.unmaximize() } else { window.maximize() };
    }
}

#[tauri::command]
pub(crate) fn window_close(app: AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.close();
    }
}

// ---------------- 桌面设置（单一真相源 = data/settings.json）----------------

/// 旧版 userData/desktop-settings.json 的兼容形状，并补充启动与窗口桌面设置。
pub(crate) fn desktop_settings_view(state: &AppState) -> Value {
    let settings = state.core.settings();
    json!({
        "hotkey": settings.legacy_hotkey_view(state.core.platform),
        "pause_audio_on_recording": settings.pause_audio_on_recording,
        "launch_at_login": settings.launch_at_login,
        "main_window_close_action": settings.main_window_close_action,
    })
}

#[tauri::command]
pub(crate) fn get_desktop_settings(app: AppHandle, state: State<'_, AppState>) -> Result<Value, String> {
    crate::launch::reconcile_launch_at_login(&app, &state.core)?;
    Ok(desktop_settings_view(&state))
}

/// 保存桌面设置（hotkey 旧形状 + 静音策略 + 开机自启），写回唯一真相源。
#[tauri::command]
pub(crate) fn save_desktop_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    payload: Value,
) -> Result<Value, String> {
    if let Some(value) = payload.get("launch_at_login").filter(|value| !value.is_null()) {
        let enabled = value.as_bool().ok_or("字段 launch_at_login 类型非法，期望布尔值")?;
        crate::launch::set_launch_at_login(&app, &state.core, enabled)?;
    }
    let result = state.core.update_settings(|settings| {
        if let Some(hotkey) = payload.get("hotkey").filter(|h| h.is_object()) {
            settings.update_record_binding_from_legacy(state.core.platform, hotkey);
        }
        if let Some(pause) = payload.get("pause_audio_on_recording").and_then(|v| v.as_bool()) {
            settings.pause_audio_on_recording = pause;
        }
    });
    match result {
        Ok(()) => Ok(desktop_settings_view(&state)),
        Err(e) => Err(err(e.to_string())),
    }
}

/// 旧 desktop:sync-input-settings 通道：更新按住录音的组合键。
/// 热键监听每次按键都读取最新设置，不需要重新注册。
#[tauri::command]
pub(crate) fn sync_input_settings(state: State<'_, AppState>, payload: Value) -> Result<Value, String> {
    let mut restart_hint = false;
    let result = state.core.update_settings(|settings| {
        if let Some(hotkey) = payload.get("hotkey").filter(|h| h.is_object()) {
            settings.update_record_binding_from_legacy(state.core.platform, hotkey);
            restart_hint = true;
        }
    });
    match result {
        Ok(()) => {
            if restart_hint {
                tracing::debug!("录音快捷键已更新");
            }
            Ok(json!({
                "success": true,
                "managedBy": "rust-core",
                "settings": { "hotkey": state.core.settings().legacy_hotkey_view(state.core.platform) },
                "desktopSettings": desktop_settings_view(&state),
            }))
        }
        Err(e) => Err(err(e.to_string())),
    }
}

/// 旧 desktop:sync-settings：静音策略等。
#[tauri::command]
pub(crate) fn sync_desktop_settings(state: State<'_, AppState>, payload: Value) -> Result<Value, String> {
    let result = state.core.update_settings(|settings| {
        if let Some(pause) = payload.get("pause_audio_on_recording").and_then(|v| v.as_bool()) {
            settings.pause_audio_on_recording = pause;
        }
    });
    match result {
        Ok(()) => Ok(json!({ "success": true, "settings": desktop_settings_view(&state) })),
        Err(e) => Err(err(e.to_string())),
    }
}

// ---------------- 剪贴板 ----------------

#[tauri::command]
pub(crate) async fn write_clipboard_text(text: String) -> Result<bool, String> {
    // 不能在主线程上写：剪贴板被占用时要等几轮重试，期间所有窗口都卡住
    tauri::async_runtime::spawn_blocking(move || crate::desktop::write_clipboard(&text))
        .await
        .map_err(|e| err(e.to_string()))??;
    Ok(true)
}

/// 写图片剪贴板：imagePath 解析（相对路径锚定 data/clipboard/），PNG 解码为 RGBA。
///
/// 落剪贴板的格式由 `clipboard_image` 决定：Windows 上必须同时给 CF_DIB / CF_DIBV5（BI_RGB）+ PNG，
/// 否则 Chromium/Skia 系应用（含网页输入框）粘不出图。
///
/// 放到阻塞线程：读文件 + 整图解码 + 转位图，大截图要几百毫秒，不能卡住主线程（所有窗口都会冻住）。
#[tauri::command]
pub(crate) async fn write_clipboard_image(
    app: AppHandle,
    state: State<'_, AppState>,
    payload: Value,
) -> Result<bool, String> {
    let raw_path = payload.get("imagePath").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let data_dir = state.core.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || write_clipboard_image_blocking(&app, &data_dir, &raw_path))
        .await
        .map_err(|e| err(e.to_string()))??;
    Ok(true)
}

fn write_clipboard_image_blocking(app: &AppHandle, data_dir: &std::path::Path, raw_path: &str) -> Result<(), String> {
    let resolved = resolve_clipboard_image_path(data_dir, raw_path)?;
    let bytes = std::fs::read(&resolved).map_err(|e| err(format!("读取图片失败: {e}")))?;
    let img = image::load_from_memory(&bytes).map_err(|e| err(format!("图片解码失败: {e}")))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    // 拿不到换代计数的平台才需要按内容标记（要对整图算哈希）；其余写完记换代计数即可
    if crate::desktop::clipboard_change_count().is_none() {
        crate::clipboard::mark_internal_image(rgba.as_raw());
    }
    // 原文件本来就是 PNG：直接作为剪贴板的 PNG 格式，免得重新编码
    let png = bytes.starts_with(b"\x89PNG\r\n\x1a\n").then_some(bytes.as_slice());
    crate::clipboard_image::write_rgba(app, rgba.as_raw(), width, height, png)?;
    crate::clipboard::mark_internal_change();
    Ok(())
}

/// 解析剪贴板图片路径（相对路径锚定 `data/clipboard/`），并确认真实路径落在数据目录内。
///
/// 必须先 canonicalize 再比较：`Path::starts_with` 只按路径分段比较、不解析 `..`，
/// `data/clipboard/../../x` 这类路径会原样通过；符号链接同理。
pub(crate) fn resolve_clipboard_image_path(
    data_dir: &std::path::Path,
    raw_path: &str,
) -> Result<std::path::PathBuf, String> {
    let raw_path = raw_path.trim();
    if raw_path.is_empty() {
        return Err(err("imagePath 不能为空"));
    }
    let path = std::path::Path::new(raw_path);
    let joined = if path.is_absolute() { path.to_path_buf() } else { data_dir.join("clipboard").join(path) };
    let resolved = std::fs::canonicalize(&joined).map_err(|e| err(format!("读取图片失败: {e}")))?;
    let root = std::fs::canonicalize(data_dir).map_err(|e| err(format!("数据目录不可用: {e}")))?;
    if !resolved.starts_with(&root) {
        return Err(err("图片路径越界"));
    }
    Ok(resolved)
}

// ---------------- 剪贴板悬浮框 ----------------

/// 悬浮框页面的上下文（回车行为、唤起快捷键），每次唤起时读取。
#[tauri::command]
pub(crate) fn get_clipboard_panel_context(state: State<'_, AppState>) -> Value {
    crate::clipboard_panel::context(&state.core)
}

/// Esc 收起：焦点还给唤起前的应用。
#[tauri::command]
pub(crate) fn hide_clipboard_panel(app: AppHandle) {
    crate::clipboard_panel::hide(&app, true);
}

/// 拖动调整悬浮框尺寸（面板宽高，逻辑像素）；`save` 时记进设置。返回夹取后的实际尺寸。
#[tauri::command]
pub(crate) fn clipboard_panel_resize(app: AppHandle, width: f64, height: f64, save: bool) -> Value {
    crate::clipboard_panel::resize(&app, width, height, save)
}

/// 上下拖动悬浮框（离屏幕底边的距离，逻辑像素）；`save` 时记进设置。返回夹取后的实际距离。
#[tauri::command]
pub(crate) fn clipboard_panel_move(app: AppHandle, bottom_offset: f64, save: bool) -> Value {
    crate::clipboard_panel::move_to(&app, bottom_offset, save)
}

/// 设置页「恢复默认尺寸」。
#[tauri::command]
pub(crate) fn clipboard_panel_reset_size(app: AppHandle) {
    crate::clipboard_panel::reset_size(&app);
}

/// 设置页「恢复默认位置」/ 悬浮框头部双击：回到贴底。
#[tauri::command]
pub(crate) fn clipboard_panel_reset_position(app: AppHandle) {
    crate::clipboard_panel::reset_position(&app);
}

/// 选中条目后收尾（条目已由页面写进系统剪贴板）：收起并还焦点，`paste` 时再模拟一次粘贴。
#[tauri::command]
pub(crate) async fn clipboard_panel_finish(app: AppHandle, paste: bool) -> Result<Value, String> {
    crate::clipboard_panel::hide(&app, true);
    if paste {
        tauri::async_runtime::spawn_blocking(crate::desktop::paste_active).await.map_err(|e| err(e.to_string()))??;
    }
    Ok(json!({ "success": true }))
}

// ---------------- 录音（Rust 侧采集 + 识别，前端只做展示）----------------

#[tauri::command]
pub(crate) fn recording_start(state: State<'_, AppState>) {
    state.recorder.start();
}

/// 点了摇动唤出的印章：开始录音，胶囊留在原地。
#[tauri::command]
pub(crate) fn recording_start_summoned(state: State<'_, AppState>) {
    crate::floating::stay();
    state.recorder.start();
}

#[tauri::command]
pub(crate) fn recording_stop(state: State<'_, AppState>) {
    state.recorder.stop();
}

#[tauri::command]
pub(crate) fn recording_cancel(state: State<'_, AppState>) {
    state.recorder.cancel();
}

#[tauri::command]
pub(crate) async fn start_assistant_voice(state: State<'_, AppState>) -> Result<(), String> {
    state.recorder.start_assistant_voice().await
}

#[tauri::command]
pub(crate) async fn stop_assistant_voice(state: State<'_, AppState>) -> Result<(), String> {
    state.recorder.stop_assistant_voice().await
}

#[tauri::command]
pub(crate) async fn cancel_assistant_voice(state: State<'_, AppState>) -> Result<(), String> {
    state.recorder.cancel_assistant_voice().await
}

#[tauri::command]
pub(crate) fn get_assistant_voice_state(state: State<'_, AppState>) -> Value {
    state.recorder.assistant_voice_state()
}

#[tauri::command]
pub(crate) async fn assistant_open(app: AppHandle, payload: Value) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::translate::assistant::open(&app, payload)
            .inspect_err(|message| crate::translate::icon::notice(&app, message))
    })
    .await
    .map_err(|_| "文字助手启动失败")?
}

#[tauri::command]
pub(crate) async fn assistant_read_clipboard() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(crate::desktop::current_clipboard_text)
        .await
        .map_err(|_| "无法读取剪贴板".into())
}

#[tauri::command]
pub(crate) async fn assistant_output(
    app: AppHandle,
    window: tauri::WebviewWindow,
    id: u64,
    action: String,
    text: String,
) -> Result<(), String> {
    if window.label() != crate::translate::panel::LABEL {
        return Err("只能从文字助手窗口输出结果".into());
    }
    tauri::async_runtime::spawn_blocking(move || crate::translate::assistant::output(&app, id, &action, &text))
        .await
        .map_err(|_| "文字助手输出失败")?
}

#[tauri::command]
pub(crate) fn recording_get_state(state: State<'_, AppState>) -> Value {
    state.recorder.state()
}

/// 麦克风列表（设置页下拉框；Tauri 下不再走 getUserMedia 枚举）。
#[tauri::command]
pub(crate) async fn list_audio_devices() -> Vec<String> {
    tauri::async_runtime::spawn_blocking(att_audio::list_input_devices).await.unwrap_or_default()
}

/// 全局快捷键状态：{ enabled, error }（error 为权限缺失等引导文案）。
#[tauri::command]
pub(crate) fn get_hotkey_status(state: State<'_, AppState>) -> Value {
    let error = state.hotkey_error.lock().ok().and_then(|e| e.clone());
    json!({ "enabled": error.is_none(), "error": error })
}

// ---------------- 托盘 / 悬浮窗 ----------------

#[tauri::command]
pub(crate) fn set_tray_icon(app: AppHandle, icon_type: String) {
    crate::tray::set_icon(&app, &icon_type);
}

/// 前端记录列表变化时触发；菜单内容以 Rust 记录库为准。
#[tauri::command]
pub(crate) fn update_tray_menu(app: AppHandle) {
    crate::tray::refresh(&app);
}

/// 悬浮窗结果态停留到点后自行收起：只收已结束的会话（与新一次录音并发时不误藏）。
#[tauri::command]
pub(crate) fn hide_floating_window(app: AppHandle) {
    crate::floating::dismiss(&app);
}

/// 悬浮窗页面上报胶囊区域 [x, y, 宽, 高]（CSS px）；null = 胶囊不可见。用于透明部分点击穿透。
#[tauri::command]
pub(crate) fn floating_hit_rect(rect: Option<[f64; 4]>) {
    crate::floating::set_hit_rect(rect);
}

/// 悬浮窗失败态点胶囊：唤起主窗口（看完整原因与失败记录）。
#[tauri::command]
pub(crate) fn open_main_window(app: AppHandle) {
    crate::show_main_window(&app);
}

/// 悬浮窗「设置」按钮：唤起主窗口并跳到设置页（旧 main:open-settings 通道）。
/// `section` 是设置页的分页标识（如 `llm`），不给就停在上次的分页。
#[tauri::command]
pub(crate) fn open_main_settings(app: AppHandle, section: Option<String>) {
    use tauri::Emitter;
    crate::show_main_window(&app);
    let _ = app.emit_to("main", "navigate:settings", section);
}

// ---------------- 划词翻译 ----------------

#[tauri::command]
pub(crate) fn get_selection_diagnostics() -> Value {
    crate::translate::diagnostics()
}

/// 悬浮窗页面挂载时拉取当前会话（页面加载晚于第一次推送的情形）；没有会话返回 null。
#[tauri::command]
pub(crate) fn get_translate_session() -> Value {
    crate::translate::panel::session()
}

/// ✕ / 窗口内按 Esc：收起，焦点在窗口里时还给原来的应用。
#[tauri::command]
pub(crate) fn translate_panel_close(app: AppHandle) {
    crate::translate::panel::close(&app, true);
}

/// 用户点了追问输入框或在内容里选了字：窗口这时才接收键盘焦点。
#[tauri::command]
pub(crate) fn translate_panel_focus(app: AppHandle) {
    crate::translate::panel::focus(&app);
}

#[tauri::command]
pub(crate) fn translate_panel_pin(app: AppHandle, pinned: bool) {
    crate::translate::panel::set_pinned(&app, pinned);
}

/// 开始拖动：`edges` 为 null 是移动窗口，否则是拖那几条边调整尺寸。
#[tauri::command]
pub(crate) fn translate_panel_drag_start(edges: Option<crate::translate::panel::Edges>) {
    crate::translate::panel::drag_start(edges);
}

/// 拖动中 / 松手（`done`）：位置按系统光标算，松手时把尺寸记进设置。
#[tauri::command]
pub(crate) fn translate_panel_drag(app: AppHandle, done: bool) {
    if done {
        crate::translate::panel::drag_end(&app);
    } else {
        crate::translate::panel::drag_update(&app);
    }
}

#[tauri::command]
pub(crate) fn get_translate_panel_layout(app: AppHandle) -> Value {
    crate::translate::panel::layout(&app)
}

#[tauri::command]
pub(crate) fn translate_panel_reset_size(app: AppHandle) {
    crate::translate::panel::reset_size(&app);
}

#[tauri::command]
pub(crate) fn translate_panel_reset_position(app: AppHandle) {
    crate::translate::panel::reset_position(&app);
}

/// 图标页面挂载时拉取当前显示的内容；没有返回 null。
#[tauri::command]
pub(crate) fn get_translate_icon_view() -> Value {
    crate::translate::icon::view()
}

/// 仅接受渲染状态，不接受页面正文或任意日志消息。
#[tauri::command]
pub(crate) fn translate_icon_rendered(window: tauri::WebviewWindow, sequence: u64, visible: bool, has_box: bool) {
    if window.label() == crate::translate::icon::LABEL {
        crate::translate::icon::rendered(sequence, visible, has_box);
    }
}

/// 点了「譯」图标：翻译当时的选区。放到别的线程：首次会创建悬浮窗。
#[tauri::command]
pub(crate) async fn translate_icon_click(app: AppHandle, skill: Option<String>, sequence: u64) {
    let _ = tauri::async_runtime::spawn_blocking(move || {
        crate::translate::icon::click(&app, skill.as_deref().unwrap_or("translate"), sequence)
    })
    .await;
}

/// 正在运行、有界面的应用（设置页「排除的应用」）：`[{ id, name }]`。
#[tauri::command]
pub(crate) async fn list_running_apps() -> Vec<Value> {
    let apps = tauri::async_runtime::spawn_blocking(att_selection::running_apps).await.unwrap_or_default();
    apps.into_iter().map(|app| json!({ "id": app.id, "name": app.name })).collect()
}

/// 悬浮窗页面挂载时拉取最近状态（页面加载晚于首次推送的情形）。
#[tauri::command]
pub(crate) fn get_floating_state() -> Value {
    crate::floating::last_state()
}

// ---------------- 转文字页 ----------------

/// 系统「选择文件」对话框（可多选，按顺序排队转写）：只列音视频容器；用户取消返回空列表。
#[tauri::command]
pub(crate) async fn open_media_files(app: AppHandle) -> Vec<String> {
    use tauri_plugin_dialog::DialogExt;
    let extensions: Vec<&str> = att_core::transcribe::media::VIDEO_EXTENSIONS
        .iter()
        .chain(att_core::transcribe::media::AUDIO_EXTENSIONS)
        .copied()
        .collect();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择要转写的音视频文件")
            .add_filter("音视频文件", &extensions)
            .blocking_pick_files()
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_default();
    picked
        .into_iter()
        .filter_map(|file| file.into_path().ok())
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

/// 设置 → 诊断「导出备份」：系统保存对话框，默认文件名带日期；取消返回 None。
#[tauri::command]
pub(crate) async fn choose_backup_export_path(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let suggested = format!("att-backup-{}.zip", chrono::Local::now().format("%Y-%m-%d"));
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("保存数据备份")
            .set_file_name(suggested)
            .add_filter("ATT 备份", &["zip"])
            .blocking_save_file()
    })
    .await
    .ok()
    .flatten();
    let Some(path) = picked.and_then(|picked| picked.into_path().ok()) else {
        return Ok(None);
    };
    let selected = path;
    let path = ensure_zip_extension(selected.clone());
    if path != selected && path.exists() {
        return Err(format!("已存在同名备份 {}，请重新选择并在文件名中保留 .zip 后缀", path.display()));
    }
    if !state.core.backup_paths.authorize_export(&path) {
        return Err("备份保存路径无效，请重新选择".into());
    }
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// 设置 → 诊断「从备份恢复」：系统文件选择对话框，只列 zip；取消返回 None。
#[tauri::command]
pub(crate) async fn choose_backup_import_path(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog().file().set_title("选择要恢复的 ATT 备份").add_filter("ATT 备份", &["zip"]).blocking_pick_file()
    })
    .await
    .ok()
    .flatten();
    let Some(path) = picked.and_then(|picked| picked.into_path().ok()) else {
        return Ok(None);
    };
    if !state.core.backup_paths.authorize_import(&path) {
        return Err("备份文件路径无效，请重新选择".into());
    }
    Ok(Some(path.to_string_lossy().into_owned()))
}

fn ensure_zip_extension(mut path: std::path::PathBuf) -> std::path::PathBuf {
    let has_zip = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    if !has_zip {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".zip");
        path.set_file_name(name);
    }
    path
}

/// 恢复备份后旧进程仍持有旧密钥与目录索引：由用户确认后重启整个应用。
#[tauri::command]
pub(crate) fn restart_app(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        // 重启不经过录音收尾：录音中被「暂停外放」静音的系统输出先恢复
        let _ = tauri::async_runtime::spawn_blocking(crate::recording::restore_output_before_exit).await;
        app.restart();
    });
}

/// 设置页「更改…」：选择本地模型根目录；用户取消返回 None。
#[tauri::command]
pub(crate) async fn open_models_directory(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog().file().set_title("选择本地模型目录").blocking_pick_folder()
    })
    .await
    .ok()
    .flatten()?;
    picked.into_path().ok().map(|path| path.to_string_lossy().into_owned())
}

/// 校验并规范化一个本机文件路径：用户在界面里选择 / 拖入 / 手动确认后由前端调用。
///
/// 数据面只认 `X-ATT-Token`；这里只确认路径存在，并把规范化结果返回给界面。
#[tauri::command]
pub(crate) fn allow_transcribe_path(state: State<'_, AppState>, path: String) -> Result<String, String> {
    let resolved = state.core.allow_transcribe_file(std::path::Path::new(&path))?;
    Ok(resolved.to_string_lossy().into_owned())
}

// ---------------- 设置页：权限 / 诊断 ----------------

/// 系统权限状态（只查询，不触发授权弹窗）。
#[tauri::command]
pub(crate) fn get_permission_status() -> Value {
    crate::permissions::status()
}

/// 打开对应权限的系统设置面板。
#[tauri::command]
pub(crate) fn open_permission_settings(id: String) -> Result<(), String> {
    crate::permissions::open_settings(&id)
}

/// 更新后首次启动的权限引导：`{ show, previous_version, current_version, items }`。
/// 不是更新后首次启动、引导已关掉、或权限都正常时 `show` 为 false。
#[tauri::command]
pub(crate) fn get_update_permission_notice(app: AppHandle, state: State<'_, AppState>) -> Value {
    let previous = state.update_notice.lock().unwrap_or_else(|e| e.into_inner()).clone();
    crate::permissions::update_notice(previous.as_deref(), &app.package_info().version.to_string())
}

/// 关掉更新后的权限引导（本次启动内不再提示；下次启动版本号已一致，也不会再出现）。
#[tauri::command]
pub(crate) fn dismiss_update_permission_notice(state: State<'_, AppState>) {
    *state.update_notice.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// 诊断信息：版本、数据目录、日志文件、提示词目录、数据面端口。
#[tauri::command]
pub(crate) fn get_app_info(app: AppHandle, state: State<'_, AppState>) -> Value {
    json!({
        "version": app.package_info().version.to_string(),
        "data_dir": state.core.data_dir.display().to_string(),
        "selection_log": state.core.data_dir.join("logs").join(crate::translate::log::FILE).display().to_string(),
        "log_file": state.core.data_dir.join("logs").join("att-app.log").display().to_string(),
        "prompts_dir": state.core.prompts_dir.display().to_string(),
        "backend_port": state.backend_port,
    })
}

/// 在文件管理器中显示数据目录（kind = "data"）、日志文件（kind = "log"）、模型目录
/// （kind = "models"）或已下载的更新安装包（kind = "update"）。
#[tauri::command]
pub(crate) fn reveal_app_path(state: State<'_, AppState>, kind: String) -> Result<(), String> {
    let path = match kind.as_str() {
        "data" => state.core.data_dir.clone(),
        "selection_log" => state.core.data_dir.join("logs").join(crate::translate::log::FILE),
        "log" => state.core.data_dir.join("logs").join("att-app.log"),
        "models" => {
            std::fs::create_dir_all(&state.core.models_dir).map_err(|error| format!("无法创建模型目录：{error}"))?;
            state.core.models_dir.clone()
        }
        "update" => state.core.updater.downloaded_path().ok_or("还没有下载好的更新安装包")?,
        other => return Err(format!("未知路径类型：{other}")),
    };
    crate::permissions::reveal(&path)
}

// ---------------- 调试 ----------------

#[tauri::command]
pub(crate) fn debug_log(scope: String, message: String, details: Option<Value>) {
    tracing::info!("[{scope}] {message} {details:?}");
}

#[cfg(test)]
mod tests {
    use super::resolve_clipboard_image_path;

    #[test]
    fn 剪贴板图片路径_相对路径锚定且拒绝越界() {
        let root = std::env::temp_dir().join(format!("att-clip-{}", uuid::Uuid::new_v4()));
        let data_dir = root.join("data");
        std::fs::create_dir_all(data_dir.join("clipboard")).unwrap();
        std::fs::write(data_dir.join("clipboard").join("a.png"), b"x").unwrap();
        std::fs::write(root.join("secret.png"), b"x").unwrap();

        let ok = resolve_clipboard_image_path(&data_dir, "a.png").unwrap();
        assert!(ok.ends_with("clipboard/a.png") || ok.ends_with("clipboard\\a.png"));
        // `..` 逃逸：旧实现的 starts_with 分段比较会放行
        assert_eq!(resolve_clipboard_image_path(&data_dir, "../../secret.png").unwrap_err(), "图片路径越界");
        // 绝对路径指向数据目录外
        let outside = root.join("secret.png");
        assert_eq!(resolve_clipboard_image_path(&data_dir, outside.to_str().unwrap()).unwrap_err(), "图片路径越界");
        assert!(resolve_clipboard_image_path(&data_dir, "  ").is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}
