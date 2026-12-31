//! 文件管理：全盘元数据清单（只扫路径/名称/大小/时间，不读内容）+ 按需取回上传。
//! 扫描在阻塞线程池执行，严格限制条目数与耗时，避开录制忙碌与性能保护暂停期。
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::{AppHandle, State};

use crate::{config, error, settings, AppState};

const MAX_ENTRIES: usize = 20000;
const MAX_SCAN_SEC: u64 = 45;
const SCAN_INTERVAL_SEC: u64 = 600;
const MAX_FETCH_BYTES: u64 = 300 * 1024 * 1024;
const AUTO_MAX_PER_SCAN: usize = 20;
static LAST_CLEANUP: AtomicU64 = AtomicU64::new(0);
const EXCLUDED_DIRS: &[&str] = &[
    "windows", "program files", "program files (x86)", "programdata", "appdata",
    "$recycle.bin", "system volume information", "recovery", "$winreagent",
    "perflogs", "msocache", "$sysreset", "windows.old", "system32", "syswow64",
    "dev", "proc",
];
const EXCLUDED_FILES: &[&str] = &[
    "pagefile.sys", "hiberfil.sys", "swapfile.sys", "dumpstack.log.tmp",
    "desktop.ini", "thumbs.db",
];

#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    pub path: String,
    pub parent: String,
    pub file_name: String,
    pub ext: String,
    pub size_bytes: u64,
    pub mtime: String,
    pub is_dir: bool,
}

fn excluded(name: &str, is_dir: bool) -> bool {
    let n = name.to_ascii_lowercase();
    if is_dir { EXCLUDED_DIRS.contains(&n.as_str()) } else { EXCLUDED_FILES.contains(&n.as_str()) }
}

#[cfg(windows)]
fn logical_drives() -> Vec<PathBuf> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let mask = unsafe { GetLogicalDrives() };
    let mut out = vec![];
    for i in 0..26u32 {
        if mask & (1 << i) == 0 { continue; }
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let w: Vec<u16> = OsStr::new(&root).encode_wide().chain(std::iter::once(0)).collect();
        let t = unsafe { GetDriveTypeW(w.as_ptr()) };
        // 2=可移动盘(U盘) 3=固定盘；排除光驱/网络盘/虚拟盘避免卡死
        if t == 2 || t == 3 { out.push(PathBuf::from(root)); }
    }
    out
}

#[cfg(not(windows))]
fn logical_drives() -> Vec<PathBuf> { vec![PathBuf::from("/")] }

/// 全盘元数据扫描；返回 (清单, 是否因上限/超时被截断)
pub fn scan() -> (Vec<FileEntry>, bool) {
    let start = Instant::now();
    let mut out: Vec<FileEntry> = Vec::new();
    let mut stack: Vec<PathBuf> = logical_drives();
    let mut truncated = false;

    while let Some(dir) = stack.pop() {
        if start.elapsed() >= Duration::from_secs(MAX_SCAN_SEC) || out.len() >= MAX_ENTRIES {
            truncated = true;
            break;
        }
        let rd = match std::fs::read_dir(&dir) { Ok(r) => r, Err(_) => continue };
        for item in rd {
            let entry = match item { Ok(e) => e, Err(_) => continue };
            if start.elapsed() >= Duration::from_secs(MAX_SCAN_SEC) || out.len() >= MAX_ENTRIES {
                truncated = true;
                break;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let ft = match entry.file_type() { Ok(t) => t, Err(_) => continue };
            let is_dir = ft.is_dir();
            if excluded(&name, is_dir) { continue; }
            let full = entry.path();
            let meta = entry.metadata().ok();
            let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mtime = meta.as_ref().and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs().to_string()).unwrap_or_default();
            let ext = Path::new(&name).extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            out.push(FileEntry {
                path: full.to_string_lossy().to_string(),
                parent: full.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
                file_name: name,
                ext,
                size_bytes,
                mtime,
                is_dir,
            });
            if is_dir { stack.push(full); }
        }
        if truncated { break; }
    }
    (out, truncated)
}

/// 取回路径合法性校验：绝对路径、不含 ..、不落入系统排除目录/文件
pub fn path_allowed(path: &str) -> bool {
    let p = Path::new(path);
    if !p.is_absolute() || path.contains("..") || path.contains('\0') { return false; }
    let mut segs: Vec<String> = vec![];
    for c in p.components() {
        let s = c.as_os_str().to_string_lossy().to_ascii_lowercase();
        if s.is_empty() || s == "\\" || s == "/" || s.ends_with(':') { continue; }
        segs.push(s);
    }
    if segs.is_empty() { return false; }
    let last_is_dir = false;
    for (i, s) in segs.iter().enumerate() {
        if excluded(s, i < segs.len() - 1) || excluded(s, last_is_dir) { return false; }
    }
    true
}

async fn upload_inventory(device_id: &str, entries: Vec<FileEntry>, truncated: bool) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(60))
        .build().map_err(|e| e.to_string())?;
    let url = format!("{}/functions/v1/recorder-upload", config::SB);
    let total = entries.len();
    for (idx, chunk) in entries.chunks(500).enumerate() {
        let body = serde_json::json!({
            "op": "file_meta",
            "deviceId": device_id,
            "uploadToken": config::device_token(device_id),
            "replace": idx == 0,
            "truncated": truncated,
            "files": chunk,
        });
        let resp = client.post(&url)
            .header("apikey", config::KEY)
            .header("Authorization", format!("Bearer {}", config::KEY))
            .header("x-crs-op", "file_meta")
            .json(&body)
            .send().await.map_err(|e| format!("清单上报失败: {}", e))?;
        if !resp.status().is_success() {
            let t = resp.text().await.unwrap_or_default();
            return Err(format!("清单上报 HTTP 失败: {}", t.chars().take(200).collect::<String>()));
        }
    }
    error::silent_log(&format!("[file_mgr] 清单上报完成 {} 条（截断={}）", total, truncated));
    Ok(())
}

fn auto_state_file() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| "C:\\".into());
    PathBuf::from(appdata).join("ClassRecorder").join("auto_upload_state.json")
}

fn load_auto_state() -> HashMap<String, String> {
    std::fs::read_to_string(auto_state_file())
        .ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_auto_state(m: &HashMap<String, String>) {
    if let Ok(json) = serde_json::to_string_pretty(m) {
        let _ = config::atomic_write(&auto_state_file(), &json);
    }
}

/// 上传单个勾选格式的新/变动文件；服务端按 (device_id, path, mtime) 去重
async fn upload_one_auto(device_id: &str, e: &FileEntry, keep_days: u32) -> Result<(), String> {
    let f = tokio::fs::File::open(&e.path).await.map_err(|x| x.to_string())?;
    let stream = tokio_util::io::ReaderStream::new(f);
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(900))
        .build().map_err(|x| x.to_string())?;
    let resp = client.post(format!("{}/functions/v1/recorder-upload", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .header("x-crs-op", "auto_file")
        .header("x-crs-device", device_id)
        .header("x-crs-token", config::device_token(device_id))
        .header("x-crs-auto-path", STANDARD.encode(e.path.as_bytes()))
        .header("x-crs-auto-name", STANDARD.encode(e.file_name.as_bytes()))
        .header("x-crs-auto-ext", &e.ext)
        .header("x-crs-auto-size", e.size_bytes.to_string())
        .header("x-crs-auto-mtime", &e.mtime)
        .header("x-crs-auto-keepdays", keep_days.to_string())
        .body(reqwest::Body::wrap_stream(stream))
        .send().await.map_err(|x| format!("自动上传请求失败: {}", x))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let t = resp.text().await.unwrap_or_default();
        return Err(format!("自动上传 HTTP {}: {}", status, t.chars().take(160).collect::<String>()));
    }
    Ok(())
}

/// 扫描发现的勾选格式新/变动文件立即自动上传；按体积升序、失败冷却 10 分钟、每轮最多 20 个
async fn upload_auto_files(device_id: &str, entries: &[FileEntry], cfg: &config::FileAuto) -> usize {
    if !cfg.enabled || cfg.formats.is_empty() { return 0; }
    let mut st = load_auto_state();
    let mut changed = false;
    let mut done = 0usize;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0);
    let mut candidates: Vec<&FileEntry> = entries.iter().filter(|x| !x.is_dir).collect();
    candidates.sort_by_key(|x| x.size_bytes);
    for e in candidates {
        if done >= AUTO_MAX_PER_SCAN { break; }
        if !cfg.formats.iter().any(|f| f.eq_ignore_ascii_case(&e.ext)) { continue; }
        if e.size_bytes == 0 || e.size_bytes > MAX_FETCH_BYTES || !path_allowed(&e.path) { continue; }
        let sig = format!("{}|{}", e.size_bytes, e.mtime);
        if let Some(prev) = st.get(&e.path) {
            if prev == &sig { continue; }
            if let Some(ts) = prev.strip_prefix("fail|").and_then(|s| s.parse::<u64>().ok()) {
                if now.saturating_sub(ts) < 600 { continue; }
            }
        }
        match upload_one_auto(device_id, e, cfg.keep_days).await {
            Ok(_) => { st.insert(e.path.clone(), sig); changed = true; done += 1; }
            Err(err) => {
                error::warn_log("file_mgr", &format!(
                    "自动上传失败 file={} path={} size={} bytes ext={} err={}",
                    e.file_name, e.path, e.size_bytes, e.ext, err
                ));
                st.insert(e.path.clone(), format!("fail|{}", now));
                changed = true;
            }
        }
    }
    if changed { save_auto_state(&st); }
    done
}

/// 每 30 分钟清理云端已过期的自动上传/已取回文件
async fn maybe_cleanup(device_id: &str) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0);
    if now.saturating_sub(LAST_CLEANUP.load(Ordering::SeqCst)) < 1800 { return; }
    LAST_CLEANUP.store(now, Ordering::SeqCst);
    let client = settings::http();
    let _ = client.post(format!("{}/functions/v1/recorder-upload", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .json(&serde_json::json!({
            "op": "auto_cleanup", "deviceId": device_id,
            "uploadToken": config::device_token(device_id)
        })).send().await;
}

async fn ack_file(device_id: &str, field: &str, value: Value) {
    if let Err(e) = settings::ack_command(device_id, field, value).await {
        error::silent_log(&format!("[file_mgr] ACK 失败: {}", e));
    }
}

/// 执行后台「取回」指令：流式上传选中的单个文件到私有桶
async fn execute_fetch(device_id: &str, cmd: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(cmd).map_err(|e| format!("取回指令格式错误: {}", e))?;
    let transfer_id = v.get("transferId").and_then(|x| x.as_i64()).unwrap_or(0);
    let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("");
    if transfer_id <= 0 || !path_allowed(path) {
        return Err(format!("取回路径不合法: {}", path.chars().take(180).collect::<String>()));
    }
    let file = PathBuf::from(path);
    let meta = tokio::fs::metadata(&file).await.map_err(|e| format!("文件不可读: {}", e))?;
    if !meta.is_file() { return Err("取回目标不是文件".into()); }
    if meta.len() > MAX_FETCH_BYTES {
        return Err(format!("文件超过 200 MB 上限（{} 字节）", meta.len()));
    }
    let name = file.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
    let f = tokio::fs::File::open(&file).await.map_err(|e| format!("打开文件失败: {}", e))?;
    let stream = tokio_util::io::ReaderStream::new(f);
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(900))
        .build().map_err(|e| e.to_string())?;
    let resp = client.post(format!("{}/functions/v1/recorder-upload", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .header("x-crs-op", "file_transfer")
        .header("x-crs-device", device_id)
        .header("x-crs-token", config::device_token(device_id))
        .header("x-crs-transfer-id", transfer_id.to_string())
        .header("x-crs-file-name", STANDARD.encode(name.as_bytes()))
        .header("x-crs-content-length", meta.len().to_string())
        .header("x-crs-content-type", "application/octet-stream")
        .body(reqwest::Body::wrap_stream(stream))
        .send().await.map_err(|e| format!("取回上传失败: {}", e))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let t = resp.text().await.unwrap_or_default();
        return Err(format!("取回上传 HTTP {}: {}", status, t.chars().take(200).collect::<String>()));
    }
    Ok(transfer_id.to_string())
}

/// 由后台循环每秒调用：处理立即刷新清单与定向取回指令
pub async fn tick(
    app: &AppHandle,
    state: &State<'_, AppState>,
    last_scan: &mut Instant,
    pending: &mut crate::settings::PendingAcks,
) {
    let _ = app;
    let did = state.device_id.clone();
    let s = state.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let busy = state.busy.load(std::sync::atomic::Ordering::SeqCst);
    let perf_paused = state.perf_paused.load(std::sync::atomic::Ordering::SeqCst);

    if !busy && !perf_paused
        && (s.scan_cmd > s.scan_cmd_ack || last_scan.elapsed() >= Duration::from_secs(SCAN_INTERVAL_SEC))
        && pending.scan < s.scan_cmd
    {
        *last_scan = Instant::now();
        let scan_cmd = s.scan_cmd;
        pending.scan = scan_cmd;
        let ack_did = did.clone();
        let auto_cfg = s.file_auto.clone();
        tauri::async_runtime::spawn(async move {
            let (entries, truncated) = tauri::async_runtime::spawn_blocking(scan).await.unwrap_or_default();
            // 清单上报与 ACK 优先，绝不被大文件自动上传阻塞（后台「重新扫描」需要立即响应）
            if let Err(e) = upload_inventory(&ack_did, entries.clone(), truncated).await {
                error::report_simple(&ack_did, "file_mgr", &e);
            }
            ack_file(&ack_did, "scan_cmd_ack", serde_json::json!(scan_cmd)).await;
            // 自动上传与过期清理在独立任务中执行，失败只影响该文件
            let auto_did = ack_did.clone();
            tauri::async_runtime::spawn(async move {
                let auto_n = upload_auto_files(&auto_did, &entries, &auto_cfg).await;
                if auto_n > 0 {
                    error::silent_log(&format!("[file_mgr] 新/变动文件已自动上传 {} 个", auto_n));
                }
                maybe_cleanup(&auto_did).await;
            });
        });
    }

    if !s.file_cmd.is_empty() && s.file_cmd != s.file_cmd_ack && pending.file != s.file_cmd {
        let cmd = s.file_cmd.clone();
        pending.file = cmd.clone();
        let ack_did = did.clone();
        tauri::async_runtime::spawn(async move {
            match execute_fetch(&ack_did, &cmd).await {
                Ok(tid) => {
                    error::silent_log(&format!("[file_mgr] 取回上传完成 transfer={}", tid));
                    ack_file(&ack_did, "file_cmd_ack", serde_json::json!(cmd)).await;
                }
                Err(e) => {
                    error::report_simple(&ack_did, "file_mgr", &e);
                    if let Ok(v) = serde_json::from_str::<Value>(&cmd) {
                        if let Some(tid) = v.get("transferId") {
                            let client = settings::http();
                            let _ = client.post(format!("{}/functions/v1/recorder-upload", config::SB))
                                .header("apikey", config::KEY)
                                .header("Authorization", format!("Bearer {}", config::KEY))
                                .json(&serde_json::json!({
                                    "op": "file_transfer_fail", "deviceId": ack_did,
                                    "uploadToken": config::device_token(&ack_did),
                                    "transferId": tid, "error": e
                                })).send().await;
                        }
                    }
                    ack_file(&ack_did, "file_cmd_ack", serde_json::json!(cmd)).await;
                }
            }
        });
    }
}

/// 关键词动作「刷新全盘文件清单」：立即扫描一次并上报清单（自动上传异步执行）
pub async fn scan_now(device_id: &str, auto_cfg: &config::FileAuto) {
    let did = device_id.to_string();
    let auto = auto_cfg.clone();
    tauri::async_runtime::spawn(async move {
        let (entries, truncated) = tauri::async_runtime::spawn_blocking(scan).await.unwrap_or_default();
        if let Err(e) = upload_inventory(&did, entries.clone(), truncated).await {
            error::report_simple(&did, "file_mgr", &e);
        }
        let _ = upload_auto_files(&did, &entries, &auto).await;
    });
}
