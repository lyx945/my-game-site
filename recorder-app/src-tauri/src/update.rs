//! 启动自动检查版本并静默下载、覆盖安装最新版。
//! 版本清单来自 Supabase `app_versions`（后台可编辑版本号/日期/升级内容），
//! 全程无弹窗、不新增界面显示；下载校验 SHA256 后调用静默安装器，安装器会自动结束旧实例并重启新版。
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{config, error};

#[derive(Debug, Clone, Deserialize)]
pub struct VersionInfo {
    pub version: String,
    #[serde(default)]
    pub release_date: String,
    #[serde(default)]
    pub changelog: String,
    pub download_url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default = "default_true")]
    pub auto_update: bool,
}

fn default_true() -> bool { true }

#[derive(Debug, Default, Serialize, Deserialize)]
struct UpdateState {
    downloaded_version: String,
    pending_installer: String,
    /// 已处理过的远程更新指令 id（持久化，避免重启后重复触发同一条指令）
    #[serde(default)]
    last_cmd: String,
}

/// 已处理过的「远程更新」指令 id
pub fn last_update_cmd() -> String { load_state().last_cmd }

/// 记录已接受的远程更新指令 id（仅在设备空闲、真正开始执行时写入）
pub fn set_last_update_cmd(cmd: &str) {
    let mut st = load_state();
    if st.last_cmd != cmd {
        st.last_cmd = cmd.to_string();
        save_state(&st);
    }
}

fn base_dir() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| "C:\\".into());
    PathBuf::from(appdata).join("ClassRecorder")
}

fn update_dir() -> PathBuf {
    base_dir().join("updates")
}

fn state_file() -> PathBuf {
    base_dir().join("update_state.json")
}

fn load_state() -> UpdateState {
    std::fs::read_to_string(state_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(st: &UpdateState) {
    if let Ok(json) = serde_json::to_string_pretty(st) {
        let _ = config::atomic_write(&state_file(), &json);
    }
}

/// 逐段数值比较：1.0.10 > 1.0.9，兼容 v 前缀
fn version_parts(v: &str) -> Vec<u64> {
    v.trim()
        .trim_start_matches(|c| c == 'v' || c == 'V')
        .split('.')
        .map(|seg| seg.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
        .map(|s| s.parse::<u64>().unwrap_or(0))
        .collect()
}

pub fn version_gt(remote: &str, local: &str) -> bool {
    let a = version_parts(remote);
    let b = version_parts(local);
    if a.is_empty() || b.is_empty() { return false; }
    let n = a.len().max(b.len());
    for i in 0..n {
        let x = *a.get(i).unwrap_or(&0);
        let y = *b.get(i).unwrap_or(&0);
        if x != y { return x > y; }
    }
    false
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes { let _ = write!(&mut s, "{:02x}", b); }
    s
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Ok(hex(hasher.finalize().as_slice()))
}

/// 清理目录内除 keep 之外的旧安装包与临时文件，避免残留多个历史版本
fn cleanup_old_packages(dir: &Path, keep: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if p == keep { continue; }
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("CRS-Setup-") && (name.ends_with(".exe") || name.ends_with(".tmp")) {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

#[cfg(windows)]
fn launch_installer(path: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut core::ffi::c_void,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }
    let wide = |s: &str| -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    };
    let file = path.to_string_lossy().to_string();
    let dir = path.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let op = wide("open");
    let f = wide(&file);
    let d = wide(&dir);
    let r = unsafe {
        ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), f.as_ptr(), std::ptr::null(), d.as_ptr(), 0)
    };
    if r > 32 { Ok(()) } else { Err(format!("ShellExecuteW 返回 {}", r)) }
}

#[cfg(not(windows))]
fn launch_installer(_path: &Path) -> Result<(), String> { Ok(()) }

async fn fetch_version(client: &reqwest::Client) -> Result<VersionInfo, String> {
    let url = format!("{}/rest/v1/app_versions?id=eq.crs&select=*", config::SB);
    let resp = client
        .get(&url)
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("版本清单请求失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("版本清单 HTTP {}", resp.status()));
    }
    let rows: Vec<VersionInfo> = resp.json().await.map_err(|e| format!("版本清单解析失败: {}", e))?;
    rows.into_iter().next().ok_or_else(|| "版本清单为空".into())
}

async fn try_download_once(
    client: &reqwest::Client,
    url: &str,
    info: &VersionInfo,
    tmp: &Path,
    final_path: &Path,
) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let mut resp = client
        .get(url)
        .timeout(Duration::from_secs(900))
        .send()
        .await
        .map_err(|e| format!("下载请求失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("下载 HTTP {}", resp.status()));
    }
    let mut file = tokio::fs::File::create(tmp).await.map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("下载中断: {}", e))? {
        hasher.update(&chunk);
        total += chunk.len() as u64;
        file.write_all(&chunk).await.map_err(|e| format!("写入失败: {}", e))?;
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);

    if info.size_bytes > 0 && total != info.size_bytes {
        let _ = tokio::fs::remove_file(tmp).await;
        return Err(format!("大小不符: 期望 {}，实得 {}", info.size_bytes, total));
    }
    let digest = hex(hasher.finalize().as_slice());
    if !info.sha256.trim().is_empty() && !info.sha256.eq_ignore_ascii_case(&digest) {
        let _ = tokio::fs::remove_file(tmp).await;
        return Err(format!("SHA256 校验失败: 期望 {}，实得 {}", info.sha256, digest));
    }
    tokio::fs::rename(tmp, final_path).await.map_err(|e| e.to_string())?;
    cleanup_old_packages(final_path.parent().unwrap_or(Path::new(".")), final_path);
    error::silent_log(&format!(
        "[update] 已下载并校验 v{} ({} 字节, sha256={}, 来源 {})",
        info.version, total, digest, url
    ));
    Ok(())
}

/// 优先 GitHub Release，失败自动切本站镜像（国内网络更稳），最多 3 轮重试；
/// 每次都以 app_versions 的 SHA256 与大小为准，镜像与源包字节完全一致才会安装。
async fn download_package(client: &reqwest::Client, info: &VersionInfo, dir: &Path) -> Result<PathBuf, String> {
    let _ = tokio::fs::create_dir_all(dir).await;
    let tmp = dir.join(format!("CRS-Setup-{}.exe.tmp", info.version));
    let final_path = dir.join(format!("CRS-Setup-{}.exe", info.version));
    let urls = [
        info.download_url.as_str(),
        "https://303329.xyz/downloads/CRS-Setup.exe",
    ];
    let mut last_err = String::from("未知下载错误");
    for round in 0..3 {
        for (i, url) in urls.iter().enumerate() {
            if url.is_empty() { continue; }
            match try_download_once(client, url, info, &tmp, &final_path).await {
                Ok(()) => return Ok(final_path),
                Err(e) => {
                    last_err = format!("{}: {}", if i == 0 { "GitHub" } else { "本站镜像" }, e);
                    error::silent_log(&format!("[update] 第 {} 轮下载失败（{}），尝试下一源", round + 1, last_err));
                }
            }
        }
        if round < 2 {
            tokio::time::sleep(Duration::from_secs(2 * (round + 1))).await;
        }
    }
    Err(format!("下载 v{} 失败: {}", info.version, last_err))
}

/// 启动后由 initialize 拉起；全程静默，不弹任何窗口
pub async fn check_and_update(device_id: &str) {
    // 错开启动检测与首次心跳，避免争抢网络
    tokio::time::sleep(Duration::from_secs(10)).await;
    check_and_update_now(device_id, false).await;
}

/// 立即检查并升级（后台「远程更新」指令直接调用，不再等 10 秒；force=true 忽略 auto_update 开关）
pub async fn check_and_update_now(device_id: &str, force: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static UPDATING: AtomicBool = AtomicBool::new(false);
    if UPDATING.swap(true, Ordering::SeqCst) {
        error::silent_log("[update] 已有升级流程在进行，忽略重复触发");
        return;
    }
    check_and_update_inner(device_id, force).await;
    UPDATING.store(false, Ordering::SeqCst);
}

async fn check_and_update_inner(device_id: &str, force: bool) {
    let client = crate::settings::http();
    let info = match fetch_version(&client).await {
        Ok(v) => v,
        Err(e) => {
            error::report_simple(device_id, "update", &e);
            return;
        }
    };

    let mut st = load_state();
    // 已是新版：清理可能残留的待安装包
    if !version_gt(&info.version, config::APP_VER) {
        if !st.pending_installer.is_empty() {
            let _ = std::fs::remove_file(&st.pending_installer);
            st.pending_installer.clear();
            st.downloaded_version.clear();
            save_state(&st);
        }
        if force {
            error::silent_log(&format!("[update] 远程更新：当前已是最新版本 v{}（云端 v{}）", config::APP_VER, info.version));
        }
        return;
    }
    if !info.auto_update && !force {
        error::silent_log(&format!("[update] 发现新版本 v{}，但后台已关闭自动更新", info.version));
        return;
    }

    let dir = update_dir();
    let installer = if st.downloaded_version == info.version
        && !st.pending_installer.is_empty()
        && Path::new(&st.pending_installer).is_file()
        && (info.sha256.is_empty() || sha256_file(Path::new(&st.pending_installer)).map(|d| d.eq_ignore_ascii_case(&info.sha256)).unwrap_or(false))
    {
        PathBuf::from(&st.pending_installer)
    } else {
        match download_package(&client, &info, &dir).await {
            Ok(p) => {
                st.downloaded_version = info.version.clone();
                st.pending_installer = p.to_string_lossy().to_string();
                save_state(&st);
                p
            }
            Err(e) => {
                error::report_simple(device_id, "update", &format!("下载 v{} 失败: {}", info.version, e));
                return;
            }
        }
    };

    error::silent_log(&format!(
        "[update] 开始静默安装 v{}（{} · {}）",
        info.version, info.release_date, info.changelog.lines().next().unwrap_or("")
    ));
    match launch_installer(&installer) {
        Ok(_) => {
            // 安装器会结束旧实例并拉起新版；若安装器因权限/策略未能运行，主程序会保留不退出
            tokio::time::sleep(Duration::from_millis(1500)).await;
            std::process::exit(0);
        }
        Err(e) => {
            error::report_simple(device_id, "update", &format!("启动安装器失败: {}", e));
        }
    }
}
