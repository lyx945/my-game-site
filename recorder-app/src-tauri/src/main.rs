#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auto_capture;
mod capture;
mod config;
mod diag;
mod error;
mod file_mgr;
mod history;
mod kws;
mod perf;
mod record;
mod schedule;
mod settings;
mod update;
mod upload;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;
use tauri::{
    menu::{MenuBuilder, MenuItemBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, State,
};

pub struct AppState {
    pub device_id: String,
    pub settings: Mutex<config::Settings>,
    pub running: AtomicBool,
    pub next_at: Mutex<Option<Instant>>,
    pub today_count: Mutex<u32>,
    pub last_record: Mutex<Option<String>>,
    pub error_count: Mutex<u32>,
    pub last_sync: Mutex<Option<String>>,
    pub busy: AtomicBool,
    pub unlocked: AtomicBool,   // 窗口显示后 5 秒内未解锁则自动隐藏
    pub show_gen: AtomicU64,    // 每次显示窗口递增，避免旧的 5 秒定时器误隐藏新打开的窗口
    pub hist_ver: AtomicU64,    // 本地文件变更版本（删除后递增），前端据此刷新历史列表
    pub stats_day: Mutex<String>, // 当前统计的日期 YYYYMMDD，用于跨天重置今日记录数
    pub perf_paused: AtomicBool,  // 性能保护：true 时暂停全部录制任务
    pub perf_status: Mutex<perf::PerfSnapshot>,
}

/// RAII 忙碌锁：拿到后自动置 busy=true，离开作用域（含 panic 展开）自动复位。
/// 避免录制过程 panic 后 busy 永久卡在 true、导致全部录制冻结。
pub struct BusyGuard<'a>(&'a AtomicBool);
impl<'a> BusyGuard<'a> {
    pub fn try_new(flag: &'a AtomicBool) -> Option<Self> {
        if flag.swap(true, Ordering::SeqCst) { None } else { Some(BusyGuard(flag)) }
    }
}
impl<'a> Drop for BusyGuard<'a> {
    fn drop(&mut self) { self.0.store(false, Ordering::SeqCst); }
}

/// 异步录制任务的忙碌令牌：可在 tokio::spawn 的 'static 任务间转移，
/// 任务结束（含 panic 展开）时自动复位 busy，避免后台循环等待录制而心跳停摆。
pub struct BusyToken(tauri::AppHandle);
impl BusyToken {
    pub fn try_new(app: &tauri::AppHandle) -> Option<Self> {
        let st = app.try_state::<AppState>()?;
        if st.busy.swap(true, Ordering::SeqCst) { None } else { Some(BusyToken(app.clone())) }
    }
}
impl Drop for BusyToken {
    fn drop(&mut self) {
        if let Some(st) = self.0.try_state::<AppState>() {
            st.busy.store(false, Ordering::SeqCst);
        }
    }
}

#[tauri::command]
fn get_status(s: State<'_, AppState>) -> serde_json::Value {
    // 跨天时重置今日记录数（保留上次记录时间）
    roll_day_if_needed(&s);
    let next_sec = s.next_at.lock().ok().and_then(|g| *g).map(|t| {
        let d = t.saturating_duration_since(Instant::now());
        d.as_secs() as i64
    });
    serde_json::json!({
        "state": if s.running.load(Ordering::SeqCst) { "running" } else { "idle" },
        "nextInSec": next_sec,
        "todayCount": *s.today_count.lock().unwrap_or_else(|e| e.into_inner()),
        "lastRecord": s.last_record.lock().ok().and_then(|g| g.clone()),
        "errorCount": *s.error_count.lock().unwrap_or_else(|e| e.into_inner()),
        "deviceId": s.device_id,
        "lastSync": s.last_sync.lock().ok().and_then(|g| g.clone()),
        "locked": !s.unlocked.load(Ordering::SeqCst),
        "recordEnabled": s.settings.lock().map(|g| g.record_enabled).unwrap_or(true),
        "histVer": s.hist_ver.load(Ordering::SeqCst),
        "perfPaused": s.perf_paused.load(Ordering::SeqCst),
        "perfStatus": s.perf_status.lock().ok().map(|g| g.clone()),
    })
}

/// 跨天检测：若今天与 stats_day 不同，把今日记录数清零并落盘（上次记录时间保留）
fn roll_day_if_needed(s: &AppState) {
    let today = chrono::Local::now().format("%Y%m%d").to_string();
    let mut day = s.stats_day.lock().unwrap_or_else(|e| e.into_inner());
    if *day != today {
        *day = today.clone();
        *s.today_count.lock().unwrap_or_else(|e| e.into_inner()) = 0;
        let last = s.last_record.lock().ok().and_then(|g| g.clone()).unwrap_or_default();
        let _ = config::save_stats(&config::DailyStats { day: today, today_count: 0, last_record: last });
    }
}

#[tauri::command]
fn get_settings(s: State<'_, AppState>) -> config::Settings {
    s.settings.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[tauri::command]
fn save_settings(s: State<'_, AppState>, settings: config::LocalSettingsPatch) -> Result<(), String> {
    // 只合并用户可编辑的 5 个基础字段，保留后台下发的高级配置与指令/ACK，并做范围校验
    let settings = {
        let mut g = s.settings.lock().map_err(|e| e.to_string())?;
        settings.apply_to(&mut g);
        g.clone()
    };
    let _ = config::save_local(&settings);
    // 重置倒计时
    let next = Instant::now() + std::time::Duration::from_secs(settings.interval_min as u64 * 60);
    *s.next_at.lock().map_err(|e| e.to_string())? = Some(next);
    // 异步上报设置到云端
    let did = s.device_id.clone();
    tauri::async_runtime::spawn(async move {
        let _ = settings::push_settings(&did, &settings).await;
    });
    Ok(())
}

#[tauri::command]
fn mark_unlocked(s: State<'_, AppState>) -> Result<(), String> {
    s.unlocked.store(true, Ordering::SeqCst);
    Ok(())
}

/// 取消窗口右上角关闭/最大化按钮，只保留最小化按钮（隐藏到托盘）。
/// 使用 Win32 系统菜单删除 SC_CLOSE / SC_MAXIMIZE，不改动原生标题栏外观、不弹窗。
#[cfg(windows)]
fn restrict_window_buttons(window: &tauri::WebviewWindow) {
    use std::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn GetSystemMenu(hwnd: *mut c_void, revert: i32) -> *mut c_void;
        fn DeleteMenu(hmenu: *mut c_void, position: u32, flags: u32) -> i32;
        fn DrawMenuBar(hwnd: *mut c_void) -> i32;
        fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: *mut c_void, index: i32, new: isize) -> isize;
        fn SetWindowPos(hwnd: *mut c_void, after: *mut c_void, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    }
    let hwnd = match window.hwnd() { Ok(h) => h.0 as *mut c_void, Err(_) => return };
    unsafe {
        let menu = GetSystemMenu(hwnd, 0);
        if !menu.is_null() {
            DeleteMenu(menu, 0xF060, 0); // SC_CLOSE
            DeleteMenu(menu, 0xF030, 0); // SC_MAXIMIZE
            DrawMenuBar(hwnd);
        }
        const GWL_STYLE: i32 = -16;
        const WS_MAXIMIZEBOX: isize = 0x00010000;
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !WS_MAXIMIZEBOX);
        const SWP_NOMOVE: u32 = 0x0002;
        const SWP_NOSIZE: u32 = 0x0001;
        const SWP_FRAMECHANGED: u32 = 0x0020;
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED);
    }
}

/// 显示主界面（从托盘触发）。每次都复位到验证码锁屏 + 小窗口尺寸。
/// 自动隐藏由前端空闲计时器统一处理：任何界面 5 秒无操作就 hide_window。
pub(crate) fn show_main_window(app: &AppHandle) {
    // 窗口已经显示着：只聚焦，不重新锁屏（避免打断正在操作的用户）
    if let Some(w) = app.get_webview_window("main") {
        if w.is_visible().unwrap_or(false) {
            let _ = w.set_focus();
            return;
        }
    }
    if let Some(st) = app.try_state::<AppState>() {
        st.unlocked.store(false, Ordering::SeqCst);
        st.show_gen.fetch_add(1, Ordering::SeqCst);
    }
    if let Some(w) = app.get_webview_window("main") {
        // 从托盘显示时一律回到小尺寸验证码窗口
        let _ = w.set_size(tauri::Size::Physical(tauri::PhysicalSize { width: 280, height: 340 }));
        let _ = w.center();
        let _ = w.show();
        let _ = w.set_focus();
        // 通知前端回到验证码界面并重置空闲计时器
        let _ = w.eval("if(window.__crsResetLock)try{window.__crsResetLock()}catch(e){}");
    }
}

/// 前端切换窗口尺寸：lock=验证码小窗(280x340)，main=主界面(600x760)
#[tauri::command]
fn set_window_mode(app: AppHandle, mode: String) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("main") {
        let (width, height) = if mode == "main" { (600u32, 760u32) } else { (280u32, 340u32) };
        let _ = w.set_size(tauri::Size::Physical(tauri::PhysicalSize { width, height }));
        let _ = w.center();
    }
    Ok(())
}

#[tauri::command]
fn list_local_records() -> Result<Vec<history::LocalFile>, String> {
    history::list_local()
}

#[tauri::command]
fn open_local_record(path: String) -> Result<(), String> {
    history::reveal(&path)
}

#[tauri::command]
fn open_records_folder() -> Result<(), String> {
    history::open_root()
}

#[tauri::command]
fn delete_local_record(path: String) -> Result<(), String> {
    history::delete_local(&path)
}

#[tauri::command]
fn delete_local_records_range(scope: String, from: String, to: String) -> Result<u32, String> {
    history::delete_local_range(&scope, &from, &to)
}

#[tauri::command]
async fn list_camera_devices() -> Vec<config::CameraInfo> {
    // ffmpeg 枚举要 1~4 秒，放到阻塞线程池执行，避免同步命令卡住主线程导致界面冻结
    tauri::async_runtime::spawn_blocking(capture::list_cameras)
        .await
        .unwrap_or_default()
}

#[tauri::command]
fn get_ui_settings(s: State<'_, AppState>) -> serde_json::Value {
    let g = s.settings.lock().unwrap_or_else(|e| e.into_inner());
    serde_json::json!({
        "autoHideEnabled": g.auto_hide_enabled,
        "autoHideSec": g.auto_hide_sec,
        "trayVisible": g.tray_visible
    })
}

#[tauri::command]
fn hide_window(app: AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("main") { let _ = w.hide(); }
    Ok(())
}

/// 被后台禁用：移除托盘、隐藏窗口、退出整个进程（任意状态下都调用）
fn kill_self(app: &AppHandle) {
    crate::error::silent_log("设备被后台禁用，正在退出进程");
    let _ = app.remove_tray_by_id("main");
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
        let _ = w.destroy();
    }
    let a = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        a.exit(0);
    });
}

#[tauri::command]
async fn run_diagnostic(s: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let did = s.device_id.clone();
    let diag::DiagResult { items, log } = diag::run_all().await;
    let uploaded = match diag::upload(&did, "local", &items, &log).await {
        Ok(_) => true,
        Err(e) => { crate::error::silent_log(&format!("检测结果上传失败: {}", e)); false }
    };
    Ok(serde_json::json!({ "items": items, "uploaded": uploaded }))
}

/// 打开 Windows 隐私设置页（摄像头/麦克风），由用户自己确认授权；不弹任何提示
#[tauri::command]
fn open_privacy_settings(kind: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: *mut c_void,
                op: *const u16,
                file: *const u16,
                params: *const u16,
                dir: *const u16,
                show: i32,
            ) -> isize;
        }
        let uri = match kind.as_str() {
            "camera" => "ms-settings:privacy-webcam",
            "microphone" => "ms-settings:privacy-microphone",
            _ => return Ok(()),
        };
        let wide = |s: &str| -> Vec<u16> {
            OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
        };
        let op = wide("open");
        let u = wide(uri);
        let r = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                u.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                5,
            )
        };
        if r > 32 { Ok(()) } else { Err("无法打开系统设置".into()) }
    }
    #[cfg(not(windows))]
    {
        let _ = kind;
        Ok(())
    }
}

#[tauri::command]
async fn record_now(app: AppHandle, s: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let _guard = match BusyGuard::try_new(&s.busy) {
        Some(g) => g,
        None => return Ok(serde_json::json!({ "ok": false, "msg": "正在记录中，请稍候" })),
    };
    let result = record::do_record(&app, &s).await;
    // 重置倒计时
    let interval = s.settings.lock().map(|g| g.interval_min).unwrap_or(10);
    *s.next_at.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(Instant::now() + std::time::Duration::from_secs(interval as u64 * 60));
    match result {
        Ok(r) => Ok(r),
        Err(e) => {
            error::report(&s, "record", &e);
            Ok(serde_json::json!({ "ok": false, "msg": e }))
        }
    }
}

/// 单实例锁：再次双击 exe 时不再启动第二个托盘进程（避免两张托盘图标同时记录）
#[cfg(windows)]
fn already_running() -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attrs: *mut core::ffi::c_void, initial: i32, name: *const u16) -> *mut core::ffi::c_void;
        fn SetLastError(code: u32);
        fn GetLastError() -> u32;
    }
    let name: Vec<u16> = OsStr::new("Local\\ClassRecorderCRS_SingleInstance")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        // 必须先清零 LastError：CreateMutexW 成功时不会重置它，
        // 直接读会拿到之前 API 留下的 183，导致首次启动就被误判为“已有实例”。
        SetLastError(0);
        let h = CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr());
        if h.is_null() { return false; }
        GetLastError() == 183 // ERROR_ALREADY_EXISTS
    }
}

/// 显式初始化：不依赖 Tauri setup 回调，确保托盘与后台循环一定启动
fn initialize(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    config::cleanup_stale_temp();
    let device_id = config::get_or_create_device_id();
    let settings = config::load_local();
    let stats = config::load_stats();
    let today = chrono::Local::now().format("%Y%m%d").to_string();
    let restored_count = if stats.day == today { stats.today_count } else { 0 };
    let restored_last = if stats.last_record.is_empty() { None } else { Some(stats.last_record.clone()) };
    let state = AppState {
        device_id: device_id.clone(),
        settings: Mutex::new(settings.clone()),
        running: AtomicBool::new(true),
        next_at: Mutex::new(Some(
            Instant::now() + std::time::Duration::from_secs(settings.interval_min as u64 * 60),
        )),
        today_count: Mutex::new(restored_count),
        last_record: Mutex::new(restored_last),
        error_count: Mutex::new(0),
        last_sync: Mutex::new(None),
        busy: AtomicBool::new(false),
        unlocked: AtomicBool::new(false),
        show_gen: AtomicU64::new(0),
        hist_ver: AtomicU64::new(0),
        stats_day: Mutex::new(today),
        perf_paused: AtomicBool::new(false),
        perf_status: Mutex::new(perf::PerfSnapshot::default()),
    };
    app.manage(state);
    error::trace("startup", &format!(
        "程序启动 device={} ver={} ffmpeg={} interval={}min local_save={} schedule_enabled={} perf_guard={}",
        device_id, config::APP_VER, capture::find_ffmpeg().is_some(), settings.interval_min,
        settings.local_save, settings.schedule_enabled, settings.perf_guard.enabled
    ));

    // 托盘（保存到 app 状态，避免离开作用域后被释放）
    let show = MenuItemBuilder::with_id("show", "显示主界面").build(app)?;
    let quit = MenuItemBuilder::with_id("quit", "退出").build(app)?;
    let menu = MenuBuilder::new(app).items(&[&show, &quit]).build()?;
    let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png"))?;
    let tray = TrayIconBuilder::with_id("main")
        .icon(icon)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "show" => { show_main_window(app); }
            "quit" => { app.exit(0); }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                let app = tray.app_handle();
                show_main_window(app);
            }
        })
        .build(app)?;
    if let Some(st) = app.try_state::<AppState>() {
        let visible = st.settings.lock().map(|g| g.tray_visible).unwrap_or(true);
        let _ = tray.set_visible(visible);
    }
    app.manage(tray);

    // 去掉右上角关闭/最大化按钮，只保留最小化；任何关闭请求一律转为隐藏到托盘
    if let Some(window) = app.get_webview_window("main") {
        #[cfg(windows)]
        restrict_window_buttons(&window);
        let close_app = app.handle().clone();
        window.on_window_event(move |event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if let Some(w) = close_app.get_webview_window("main") { let _ = w.hide(); }
            }
        });
    }

    // 启动时检测关键依赖 ffmpeg：缺失时静默记日志并上报云端，避免只在首次录制才无提示失败
    if capture::find_ffmpeg().is_none() {
        let msg = "启动检测：未找到 ffmpeg.exe（需与 class-recorder.exe 同目录），录制与摄像头功能不可用";
        error::silent_log(msg);
        error::report_simple(&device_id, "startup", msg);
    }

    // 启动自动更新：检查云端版本清单，发现新版则静默下载校验并安装（不弹窗、不新增界面）
    let upd_device = device_id.clone();
    tauri::async_runtime::spawn(async move {
        let h = tokio::spawn(async move { update::check_and_update(&upd_device).await; });
        if let Err(e) = h.await {
            error::silent_log(&format!("自动更新任务异常：{}", e));
        }
    });

    // 独立心跳任务：每 20 秒一次，与后台循环完全解耦。
    // 即使录制/扫描/网络重试耗时很长，云端 last_seen 也始终保持在线，不会误判程序异常结束。
    let hb_app = app.handle().clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
            settings::heartbeat(&hb_app).await;
        }
    });

    // 后台任务守护：设置轮询、定时调度、性能保护、文件管理。
    // 若后台循环因未捕获 panic 退出，3 秒后自动重启并复位 busy 锁，避免整个后台静默死亡。
    let app_handle = app.handle().clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let h = tokio::spawn({
                let a = app_handle.clone();
                async move { settings::background_loop(&a).await; }
            });
            match h.await {
                Ok(_) => break, // 正常退出（不会发生在运行中）
                Err(e) => {
                    let detail = if e.is_panic() {
                        let p = e.into_panic();
                        p.downcast_ref::<String>().cloned()
                            .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_string()))
                            .unwrap_or_else(|| "panic (non-string payload)".into())
                    } else { e.to_string() };
                    error::error_log("background_loop", &format!("后台循环异常退出，正在自动重启: {}", detail));
                    if let Some(st) = app_handle.try_state::<AppState>() {
                        st.busy.store(false, Ordering::SeqCst);
                        error::report_ctx(&st, "background_loop", "后台循环异常退出并已自动重启", &detail);
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                }
            }
        }
    });

    // 语音关键词检测常驻线程（默认关闭；后台开启后自动采集麦克风并分发动作）
    kws::spawn(app.handle().clone());

    Ok(())
}

fn main() {
    #[cfg(windows)]
    if already_running() { return; }

    // 静默 panic：绝不弹窗
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("panic: {}", info);
        error::silent_log(&msg);
    }));

    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            get_status, get_settings, save_settings, mark_unlocked, hide_window, record_now,
            list_local_records, open_local_record, open_records_folder, list_camera_devices,
            set_window_mode, delete_local_record, delete_local_records_range, run_diagnostic,
            open_privacy_settings, get_ui_settings
        ])
        .build(tauri::generate_context!())
        .expect("app build failed");

    if let Err(e) = initialize(&app) {
        error::silent_log(&format!("初始化失败，退出进程: {}", e));
        error::report_simple("unknown", "startup", &format!("初始化失败: {}", e));
        std::process::exit(1);
    }
    app.run(|_, _| {});
}
