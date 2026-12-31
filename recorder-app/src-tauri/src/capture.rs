use crate::config::{CameraInfo, SystemAudio, TimestampOverlay};
use std::io::Read;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

type PipeState = Arc<Mutex<(Vec<u8>, bool)>>;

/// 子进程启动后立即在独立线程持续读取管道，避免「先等退出再读」造成
/// 管道缓冲写满死锁或输出被 2 秒上限截断（设备枚举中文名多时尤其容易触发）。
fn spawn_pipe_reader<R: Read + Send + 'static>(mut reader: R) -> PipeState {
    let state: PipeState = Arc::new(Mutex::new((Vec::new(), false)));
    let shared = state.clone();
    std::thread::spawn(move || {
        let mut tmp = [0u8; 8192];
        loop {
            match reader.read(&mut tmp) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut g) = shared.lock() { g.0.extend_from_slice(&tmp[..n]); }
                }
            }
        }
        if let Ok(mut g) = shared.lock() { g.1 = true; }
    });
    state
}

fn drain_pipe(state: Option<PipeState>, wait_secs: u64) -> Vec<u8> {
    let Some(state) = state else { return Vec::new(); };
    let deadline = Instant::now() + Duration::from_secs(wait_secs);
    while Instant::now() < deadline {
        if state.lock().map(|g| g.1).unwrap_or(true) { break; }
        std::thread::sleep(Duration::from_millis(10));
    }
    state.lock().map(|g| g.0.clone()).unwrap_or_default()
}

/// 记录最近一次选中的麦克风，写入 manifest 供后台核对
static LAST_MIC: OnceLock<Mutex<String>> = OnceLock::new();
pub fn last_mic_device() -> String {
    LAST_MIC.get_or_init(|| Mutex::new(String::new()))
        .lock().map(|g| g.clone()).unwrap_or_default()
}
fn set_last_mic(name: &str) {
    if let Ok(mut g) = LAST_MIC.get_or_init(|| Mutex::new(String::new())).lock() {
        *g = name.to_string();
    }
}

/// 结束子进程及其整个进程树：ffmpeg 卡死时只 kill 父进程会留下占设备的残留子进程
fn kill_process_tree(child: &mut std::process::Child) {
    let pid = child.id();
    #[cfg(windows)]
    {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        hide_window(&mut c);
        if let Ok(mut t) = c.spawn() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = t.try_wait() { break; }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = t.kill();
            let _ = t.wait();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 子进程带超时执行：spawn 后轮询 try_wait，超时则强杀整个进程树，绝不让 ffmpeg 挂起卡死后台循环
pub(crate) fn run_with_timeout(c: &mut Command, timeout: Duration) -> Result<std::process::Output, String> {
    let mut child = c.spawn().map_err(|e| format!("启动子进程失败: {}", e))?;
    // 进程一启动就开始读管道，避免输出超过管道缓冲时死锁/截断
    let out_pipe = child.stdout.take().map(spawn_pipe_reader);
    let err_pipe = child.stderr.take().map(spawn_pipe_reader);
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = drain_pipe(out_pipe, 2);
                let stderr = drain_pipe(err_pipe, 2);
                let out = std::process::Output { status, stdout, stderr };
                if !out.status.success() {
                    crate::error::silent_log(&format!(
                        "子进程失败 program={} exit={:?} stderr={}",
                        c.get_program().to_string_lossy(),
                        out.status.code(),
                        String::from_utf8_lossy(&out.stderr).chars().take(500).collect::<String>()
                    ));
                }
                return Ok(out);
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    kill_process_tree(&mut child);
                    return Err(format!("子进程超时（{} 秒）已强制结束", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                kill_process_tree(&mut child);
                return Err(format!("等待子进程失败: {}", e));
            }
        }
    }
}

/// 找一个可用的 ffmpeg：优先随程序目录，其次 PATH
pub fn find_ffmpeg() -> Option<PathBuf> {
    let mut candidates = vec![];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ffmpeg.exe"));
            candidates.push(dir.join("bin").join("ffmpeg.exe"));
        }
    }
    candidates.push(PathBuf::from("ffmpeg.exe"));
    for c in candidates { if c.exists() { return Some(c); } }
    // PATH 中查找（CREATE_NO_WINDOW 防止闪控制台）
    let mut where_cmd = Command::new("where");
    where_cmd.arg("ffmpeg");
    hide_window(&mut where_cmd);
    if let Ok(out) = run_with_timeout(&mut where_cmd, Duration::from_secs(30)) {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = s.lines().next() {
                let p = PathBuf::from(line.trim());
                if p.exists() { return Some(p); }
            }
        }
    }
    None
}

/// 用 PowerShell + System.Drawing 截取整个虚拟桌面（所有显示器），保存 PNG。
/// 先声明 DPI 感知，否则在 125%/150% 缩放屏上只能截到逻辑坐标大小（左上角部分）。
pub fn screen_capture_powershell(out: &PathBuf) -> Result<(), String> {
    let out_escaped = out.to_string_lossy().replace('\'', "''");
    let ps_template = r#"Add-Type @"
using System;
using System.Runtime.InteropServices;
public class DpiHelper {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
}
"@
$dpiOk = $false
try { $dpiOk = [DpiHelper]::SetProcessDpiAwarenessContext([IntPtr](-4)) } catch {}
if (-not $dpiOk) { [DpiHelper]::SetProcessDPIAware() | Out-Null }
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$b = [System.Windows.Forms.SystemInformation]::VirtualScreen
$bmp = New-Object System.Drawing.Bitmap($b.Width, $b.Height)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size)
$bmp.Save('__OUT__', [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
"#;
    let ps = ps_template.replace("__OUT__", &out_escaped);

    let mut c = Command::new("powershell.exe");
    c.arg("-NoProfile").arg("-NonInteractive").arg("-Command").arg(&ps);
    hide_window(&mut c);
    let o = run_with_timeout(&mut c, Duration::from_secs(30)).map_err(|e| format!("截屏失败: {}", e))?;
    if !o.status.success() {
        return Err(format!("截屏失败: {}", String::from_utf8_lossy(&o.stderr)));
    }
    if !out.exists() { return Err("截屏文件未生成".into()); }
    Ok(())
}

/// 枚举摄像头：优先用 ffmpeg dshow 列出视频设备及其分辨率；
/// 若 ffmpeg 枚举不到（某些精简版/驱动环境），再用 Windows 系统级枚举兜底。
/// ffmpeg 不同版本输出不同：有的带 "DirectShow video devices" 标题行，有的直接列设备行。
/// 这里统一按设备行解析： [dshow @ ...] "HD Camera" (video)
pub fn list_cameras() -> Vec<CameraInfo> {
    // ffmpeg dshow 与 Windows WMI 合并去重：某些设备 dshow 名称缺失或 WMI 友好名不同，
    // 只做「ffmpeg 为空才兜底」会漏掉部分摄像头；合并后后台与客户端都能看到全部设备。
    let mut cams = list_cameras_ffmpeg();
    let seen: std::collections::HashSet<String> = cams.iter().map(|c| c.name.to_lowercase()).collect();
    for c in list_cameras_system() {
        if !seen.contains(&c.name.to_lowercase()) {
            cams.push(c);
        }
    }
    cams
}

/// 用 ffmpeg DirectShow 枚举摄像头
fn list_cameras_ffmpeg() -> Vec<CameraInfo> {
    let ff = match find_ffmpeg() { Some(f) => f, None => return vec![] };
    let mut c = Command::new(&ff);
    c.args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"]);
    hide_window(&mut c);
    // 设备列表走 stderr，必须用带超时的统一捕获，避免 try_wait 后管道丢失或驱动卡死
    let o = match run_with_timeout(&mut c, Duration::from_secs(30)) { Ok(x) => x, Err(_) => return vec![] };
    let text = String::from_utf8_lossy(&o.stderr);
    let mut cams = vec![];
    let mut idx = 0i32;
    for line in text.lines() {
        if line.contains("Alternative name") { continue; }
        if let Some((name, kind)) = parse_device_line(line) {
            if !kind.contains("video") { continue; }
            // 不再硬排除 OBS / Snap 等虚拟摄像头：班级电脑可能用虚拟摄像头做采集，
            // 录制时每路摄像头独立进程 + 独立超时，卡死的设备自动跳过且不刷报错。
            let (w, h) = best_resolution(&ff, &name);
            cams.push(CameraInfo { name, width: w, height: h, index: idx, enabled: true });
            idx += 1;
        }
    }
    cams
}

/// Windows 系统级枚举摄像头（PowerShell + WMI），供 ffmpeg 枚举失败时兜底。
/// 注意：这里得到的 FriendlyName 可能和 ffmpeg dshow 名称不完全一致，
/// 但至少能判断“系统有没有摄像头”，以及给用户明确的设备名。
fn list_cameras_system() -> Vec<CameraInfo> {
    let ps = r#"
$ErrorActionPreference='SilentlyContinue'
Get-CimInstance Win32_PnPEntity |
  Where-Object { $_.PNPClass -eq 'Camera' -or $_.PNPClass -eq 'Image' } |
  ForEach-Object { $_.Name } |
  Where-Object { $_ } |
  Select-Object -Unique
"#;
    let mut c = Command::new("powershell.exe");
    c.arg("-NoProfile").arg("-NonInteractive").arg("-Command").arg(ps);
    hide_window(&mut c);
    let o = match run_with_timeout(&mut c, Duration::from_secs(25)) { Ok(x) => x, Err(_) => return vec![] };
    if !o.status.success() { return vec![]; }
    let text = String::from_utf8_lossy(&o.stdout);
    text.lines().map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .enumerate()
        .map(|(i, name)| CameraInfo { name, width: 0, height: 0, index: i as i32, enabled: true })
        .collect()
}

/// 解析一行设备描述，返回 (设备名, 类型串)，类型串如 video / audio / none / video, audio
fn parse_device_line(line: &str) -> Option<(String, String)> {
    let q1 = line.find('"')?;
    let rest = &line[q1 + 1..];
    let q2 = rest.find('"')?;
    let name = rest[..q2].to_string();
    let after = rest[q2 + 1..].trim();
    if !after.starts_with('(') { return None; }
    let close = after.rfind(')')?;
    let kind = after[1..close].to_string();
    if name.is_empty() || kind.is_empty() { return None; }
    Some((name, kind))
}

/// 查询某摄像头最高分辨率（解析 ffmpeg -list_options true 的 "max s=WxH"）
fn best_resolution(ff: &std::path::Path, name: &str) -> (u32, u32) {
    let mut c = Command::new(ff);
    c.args(["-hide_banner", "-list_options", "true", "-f", "dshow", "-i", &format!("video={}", name)]);
    hide_window(&mut c);
    let o = match run_with_timeout(&mut c, Duration::from_secs(8)) { Ok(x) => x, Err(_) => return (0, 0) };
    let text = String::from_utf8_lossy(&o.stderr);
    let mut best = (0u32, 0u32);
    for line in text.lines() {
        for marker in ["max s=", "min s="] {
            if let Some(pos) = line.find(marker) {
                let rest = &line[pos + marker.len()..];
                let dim: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == 'x').collect();
                if let Some((a, b)) = dim.split_once('x') {
                    if let (Ok(w), Ok(h)) = (a.parse::<u32>(), b.parse::<u32>()) {
                        if w * h > best.0 * best.1 { best = (w, h); }
                    }
                }
            }
        }
    }
    // 限制单路抓拍分辨率上限 1280×720（等比缩放），避免 OBS 虚拟摄像头等 2780×2580 超大帧导致抓拍/录像失败
    if best.0 > 0 && best.1 > 0 {
        let scale = (1280.0 / best.0 as f32).min(720.0 / best.1 as f32).min(1.0);
        if scale < 1.0 {
            best = ((best.0 as f32 * scale) as u32, (best.1 as f32 * scale) as u32);
        }
    }
    best
}

/// 构建 dshow 抓拍参数并执行一次；size 为 Some 时指定分辨率，None 用设备默认
fn try_snapshot(ff: &std::path::Path, dev: &str, size: Option<(u32, u32)>, out: &PathBuf) -> Result<(), String> {
    let mut c = Command::new(ff);
    c.args(["-y", "-hide_banner", "-loglevel", "error"]);
    if let Some((w, h)) = size {
        c.args(["-video_size", &format!("{}x{}", w, h)]);
    }
    c.args(["-f", "dshow", "-i", dev, "-frames:v", "1", "-q:v", "2"]);
    c.arg(out.to_string_lossy().as_ref());
    hide_window(&mut c);
    let o = run_with_timeout(&mut c, Duration::from_secs(20)).map_err(|e| format!("抓拍失败: {}", e))?;
    let out_len = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    let ok = o.status.success() && out_len > 0;
    if ok { Ok(()) }
    else {
        let err = String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>();
        let detail = if err.is_empty() {
            "ffmpeg 无错误输出（设备可能被占用、隐私权限关闭或无画面）".to_string()
        } else { err };
        Err(format!("摄像头抓拍失败（退出码 {:?}，输出 {} 字节）{}", o.status.code(), out_len, detail))
    }
}

/// 摄像头最高分辨率抓拍 JPG；高分辨率失败时降级为设备默认分辨率重试一次
pub fn camera_snapshot(cam: &CameraInfo, out: &PathBuf) -> Result<(), String> {
    let ff = find_ffmpeg().ok_or("未找到 ffmpeg")?;
    let dev = format!("video={}", cam.name);
    if cam.width > 0 && cam.height > 0 {
        if try_snapshot(&ff, &dev, Some((cam.width, cam.height)), out).is_ok() { return Ok(()); }
        let _ = std::fs::remove_file(out);
    }
    try_snapshot(&ff, &dev, None, out)
}

/// 对单个 dshow 麦克风做 0.35 秒试录，返回平均音量 dB（能打开但完全静音返回 -120.0）
fn probe_mic_volume(ff: &std::path::Path, name: &str) -> Option<f32> {
    let mut c = Command::new(ff);
    c.args([
        "-hide_banner", "-loglevel", "info",
        "-f", "dshow", "-i", &format!("audio={}", name),
        "-t", "0.35", "-af", "volumedetect", "-f", "null", "-",
    ]);
    hide_window(&mut c);
    let o = run_with_timeout(&mut c, Duration::from_secs(8)).ok()?;
    if !o.status.success() { return None; }
    let text = String::from_utf8_lossy(&o.stderr);
    for line in text.lines() {
        if let Some(pos) = line.find("mean_volume:") {
            let tail = &line[pos + "mean_volume:".len()..];
            let num: String = tail.chars().skip_while(|c| c.is_whitespace())
                .take_while(|c| *c == '-' || *c == '.' || c.is_ascii_digit()).collect();
            if let Ok(v) = num.parse::<f32>() { return Some(v); }
        }
    }
    Some(-120.0)
}

/// 找一个真实可用的麦克风：枚举 → 按外接/USB 优先排序 → 逐个 0.35 秒试录选信号最强者。
/// 结果缓存 5 分钟（失败缓存 30 秒），避免多摄像头/定时录制时反复枚举占用设备。
pub fn find_microphone() -> Option<String> {
    static CACHE: OnceLock<Mutex<Option<(Instant, Option<String>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((at, ref v)) = *g {
            let ttl = if v.is_some() { 300 } else { 30 };
            if at.elapsed() < Duration::from_secs(ttl) {
                set_last_mic(v.as_deref().unwrap_or(""));
                return v.clone();
            }
        }
    }

    let found = find_microphone_uncached();
    if let Ok(mut g) = cache.lock() { *g = Some((Instant::now(), found.clone())); }
    set_last_mic(found.as_deref().unwrap_or(""));
    found
}

fn find_microphone_uncached() -> Option<String> {
    let ff = find_ffmpeg()?;
    let mut c = Command::new(&ff);
    c.args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"]);
    hide_window(&mut c);
    let o = match run_with_timeout(&mut c, Duration::from_secs(30)) {
        Ok(x) => x,
        Err(e) => {
            crate::error::warn_log("audio", &format!("麦克风枚举超时: {}", e));
            return None;
        }
    };
    let text = String::from_utf8_lossy(&o.stderr);
    let mut candidates: Vec<(i32, String)> = vec![];
    for line in text.lines() {
        if !line.contains("(audio)") { continue; }
        if let Some((name, _)) = parse_device_line(line) {
            let low = name.to_lowercase();
            // 排除虚拟/Steam/系统混音设备，只留真实麦克风
            if low.contains("steam") || low.contains("virtual")
                || low.contains("stereo mix") || low.contains("立体声混音")
                || low.contains("loopback") || low.contains("回环") || low.contains("混音") { continue; }
            // 外接 USB 麦克风优先，其次名称含麦克风，内置阵列放最后（希沃一体机阵列常无信号）
            let score = if low.contains("usb") { 0 }
                else if low.contains("microphone") || low.contains("麦克风") { 1 }
                else if low.contains("array") || low.contains("阵列") { 2 }
                else { 3 };
            candidates.push((score, name));
        }
    }
    candidates.sort_by_key(|x| x.0);
    crate::error::trace("audio", &format!("麦克风候选 {} 个: {}", candidates.len(),
        candidates.iter().map(|x| x.1.as_str()).collect::<Vec<_>>().join(" | ")));

    // 逐个试录，选择真正能打开且有信号的设备
    let mut best: Option<(f32, String)> = None;
    let mut first_openable: Option<String> = None;
    for (_, name) in &candidates {
        match probe_mic_volume(&ff, name) {
            Some(db) => {
                if first_openable.is_none() { first_openable = Some(name.clone()); }
                crate::error::trace("audio", &format!("试录 {} mean_volume={}dB", name, db));
                if db > -80.0 && best.as_ref().map(|(b, _)| db > *b).unwrap_or(true) {
                    best = Some((db, name.clone()));
                }
            }
            None => crate::error::warn_log("audio", &format!("麦克风不可用或设备被占用: {}", name)),
        }
    }
    if let Some((db, name)) = best {
        crate::error::trace("audio", &format!("选中麦克风 {} ({}dB)", name, db));
        return Some(name);
    }
    if let Some(name) = first_openable {
        crate::error::warn_log("audio", &format!("所有麦克风均无有效信号，仍使用 {}", name));
        return Some(name);
    }
    crate::error::warn_log("audio", "dshow 未找到可用麦克风，录像将为无声");
    // ffmpeg 枚举不到时，用系统级设备名兜底
    find_microphone_system()
}

/// Windows 系统级枚举麦克风（PowerShell + WMI），仅作设备存在性判断与名称兜底
fn find_microphone_system() -> Option<String> {
    let ps = r#"
$ErrorActionPreference='SilentlyContinue'
Get-CimInstance Win32_SoundDevice | ForEach-Object { $_.Name } |
  Where-Object { $_ -and $_ -notmatch 'Virtual|Steam|OBS' } |
  Select-Object -First 1
"#;
    let mut c = Command::new("powershell.exe");
    c.arg("-NoProfile").arg("-NonInteractive").arg("-Command").arg(ps);
    hide_window(&mut c);
    let o = run_with_timeout(&mut c, Duration::from_secs(25)).ok()?;
    if !o.status.success() { return None; }
    String::from_utf8_lossy(&o.stdout).lines().map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
}

/// 诊断用：返回 ffmpeg 原始设备枚举输出，便于定位“系统正常但程序检测不到”的根因
pub fn list_devices_raw() -> String {
    let ff = match find_ffmpeg() { Some(f) => f, None => return "未找到 ffmpeg.exe".into() };
    let mut c = Command::new(&ff);
    c.args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"]);
    hide_window(&mut c);
    match run_with_timeout(&mut c, Duration::from_secs(30)) {
        Ok(o) => {
            let mut s = format!("ffmpeg: {}\n", ff.display());
            s.push_str(&String::from_utf8_lossy(&o.stdout));
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            if s.trim().is_empty() { s.push_str("(ffmpeg 输出为空)"); }
            s
        }
        Err(e) => format!("ffmpeg 枚举失败: {}", e),
    }
}

/// 屏幕录像（gdigrab，15fps，虚拟桌面全屏；有麦克风时混入声音）
pub fn screen_video(out: &PathBuf, seconds: u32, ts_offset: Option<u32>) -> Result<(), String> {
    let ff = find_ffmpeg().ok_or("未找到 ffmpeg")?;
    let mic = find_microphone();
    let run = |with_audio: bool| -> Result<(), String> {
        let mut c = Command::new(&ff);
        c.args(["-y", "-hide_banner", "-loglevel", "error"]);
        if with_audio {
            if let Some(ref m) = mic {
                c.args(["-f", "gdigrab", "-framerate", "15", "-i", "desktop",
                    "-thread_queue_size", "512", "-f", "dshow", "-i", &format!("audio={}", m)]);
            }
        } else {
            c.args(["-f", "gdigrab", "-framerate", "15", "-i", "desktop"]);
        }
        c.args(["-t", &seconds.to_string(),
            "-c:v", "libx264", "-preset", "ultrafast", "-crf", "28", "-maxrate", "2M", "-bufsize", "4M", "-pix_fmt", "yuv420p"]);
        if with_audio && mic.is_some() {
            c.args(["-c:a", "aac", "-b:a", "96k"]);
        }
        if let Some(off) = ts_offset {
            c.args(["-f", "mpegts", "-output_ts_offset", &off.to_string()]);
        }
        c.arg(out.to_string_lossy().as_ref());
        hide_window(&mut c);
        let o = run_with_timeout(&mut c, Duration::from_secs(seconds as u64 + 60)).map_err(|e| format!("屏幕录像失败: {}", e))?;
        if o.status.success() && out.exists() && std::fs::metadata(out).map(|m| m.len() > 0).unwrap_or(false) {
            Ok(())
        } else {
            Err(format!("屏幕录像失败: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>()))
        }
    };
    // 优先带声音；失败降级为无声（不阻断记录），但必须留下诊断日志
    if mic.is_none() { crate::error::trace("audio", "屏幕录像未找到麦克风，将输出无声视频"); }
    else if let Err(e) = run(true) {
        crate::error::trace("audio", &format!("屏幕录像带麦克风失败，降级无声: {}", e));
    } else { return Ok(()); }
    let _ = std::fs::remove_file(out);
    run(false)
}

/// 摄像头录像（混入麦克风声音）；指定分辨率失败时降级为设备默认分辨率，音频失败再降级为无声
pub fn camera_video(cam: &CameraInfo, out: &PathBuf, seconds: u32, ts_offset: Option<u32>) -> Result<(), String> {
    let ff = find_ffmpeg().ok_or("未找到 ffmpeg")?;
    let dev = format!("video={}", cam.name);
    let mic = find_microphone();
    let try_rec = |size: Option<(u32, u32)>, with_audio: bool| -> Result<(), String> {
        let mut c = Command::new(&ff);
        c.args(["-y", "-hide_banner", "-loglevel", "error", "-thread_queue_size", "512", "-f", "dshow"]);
        if let Some((w, h)) = size {
            c.args(["-video_size", &format!("{}x{}", w, h)]);
        }
        c.args(["-i", &dev]);
        if with_audio {
            if let Some(ref m) = mic {
                c.args(["-thread_queue_size", "512", "-f", "dshow", "-i", &format!("audio={}", m)]);
            }
        }
        c.args(["-t", &seconds.to_string(),
            "-c:v", "libx264", "-preset", "ultrafast", "-crf", "28", "-maxrate", "2M", "-bufsize", "4M", "-pix_fmt", "yuv420p"]);
        if with_audio && mic.is_some() {
            c.args(["-c:a", "aac", "-b:a", "96k"]);
        }
        if let Some(off) = ts_offset {
            c.args(["-f", "mpegts", "-output_ts_offset", &off.to_string()]);
        }
        c.arg(out.to_string_lossy().as_ref());
        hide_window(&mut c);
        let o = run_with_timeout(&mut c, Duration::from_secs(seconds as u64 + 90)).map_err(|e| format!("摄像头录像失败: {}", e))?;
        if o.status.success() && out.exists() && std::fs::metadata(out).map(|m| m.len() > 0).unwrap_or(false) { Ok(()) }
        else { Err(format!("摄像头录像失败: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>())) }
    };
    let sizes: Vec<Option<(u32, u32)>> = if cam.width > 0 && cam.height > 0 {
        vec![Some((cam.width, cam.height)), None]
    } else { vec![None] };
    if mic.is_none() { crate::error::trace("audio", &format!("摄像头 {} 录像未找到麦克风，将输出无声视频", cam.name)); }
    for size in sizes {
        if mic.is_some() {
            match try_rec(size, true) {
                Ok(_) => return Ok(()),
                Err(e) => crate::error::trace("audio", &format!("摄像头 {} 带麦克风录像失败，降级无声: {}", cam.name, e)),
            }
        }
        let _ = std::fs::remove_file(out);
        if try_rec(size, false).is_ok() { return Ok(()); }
        let _ = std::fs::remove_file(out);
    }
    Err("摄像头录像失败：所有分辨率均不可用".into())
}

/// 自动检测系统混音设备（立体声混音 / 虚拟音频回环），用于录屏混入系统声音。
/// 麦克风设备会被排除；找不到返回 None，此时录屏只有麦克风声音。
pub fn find_system_audio_device() -> Option<String> {
    let ff = find_ffmpeg()?;
    let mut c = Command::new(&ff);
    c.args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"]);
    hide_window(&mut c);
    let o = run_with_timeout(&mut c, Duration::from_secs(30)).ok()?;
    let text = String::from_utf8_lossy(&o.stderr);
    let mic = find_microphone();
    let mut candidates: Vec<(i32, String)> = vec![];
    for line in text.lines() {
        if !line.contains("(audio)") { continue; }
        if let Some((name, _)) = parse_device_line(line) {
            if mic.as_ref() == Some(&name) { continue; }
            let low = name.to_lowercase();
            if low.contains("steam") { continue; }
            // 优先系统回环/混音类设备
            let score = if low.contains("stereo mix") || low.contains("立体声混音") || low.contains("what u hear") { 0 }
                else if low.contains("virtual") || low.contains("loopback") || low.contains("回环") || low.contains("混音") { 1 }
                else { 2 };
            if score <= 1 { candidates.push((score, name)); }
        }
    }
    candidates.sort_by_key(|x| x.0);
    candidates.into_iter().next().map(|x| x.1)
}

/// 构建 drawtext 时间戳滤镜串。返回可直接放进 -vf / filter_complex 的表达式。
/// 用 pts 计时（00:00:00 自动走），像监控计时；style 内置四套方案。
fn timestamp_filter(ts: &TimestampOverlay) -> String {
    if !ts.enabled { return String::new(); }
    // 字体路径按 %WINDIR% 动态构造，兼容系统不在 C 盘；字体缺失时回退 font=Sans
    let fontfile = std::env::var("WINDIR")
        .map(|w| format!("fontfile='{}':", w.replace('\\', "/").replace(':', "\\:") + "/Fonts/consola.ttf"))
        .unwrap_or_default();
    let fps = fontfile;
    let size = ts.font_size.clamp(12, 72);
    // 文字表达式：date 方案显示日期+时间；其余显示从 0 开始的计时
    let (text, fontcolor, boxed) = match ts.style.as_str() {
        "monitor" => ("%{pts\\:hms}".to_string(), "green", true),
        "minimal" => ("%{pts\\:hms}".to_string(), "white", false),
        "date" => ("%{localtime}".to_string(), "white", true),
        _ => ("%{pts\\:hms}".to_string(), "white", true), // classic
    };
    let color = match ts.color.as_str() {
        "black" => "black", "green" => "green", "red" => "red",
        "yellow" => "yellow", "cyan" => "cyan", _ => fontcolor,
    };
    let (x, y) = match ts.position.as_str() {
        "tr" => ("w-tw-16".to_string(), "16".to_string()),
        "bl" => ("16".to_string(), "h-th-16".to_string()),
        "br" => ("w-tw-16".to_string(), "h-th-16".to_string()),
        _ => ("16".to_string(), "16".to_string()), // tl
    };
    let box_part = if boxed { ":box=1:boxcolor=black@0.55:boxborderw=8" } else { "" };
    format!(
        "drawtext=fontfile={}:text='{}':fontcolor={}:fontsize={}:x={}:y={}{}",
        fps, text, color, size, x, y, box_part
    )
}

/// 摄像头失败冷却：某摄像头本次卡死/打不开后，10 分钟内不再尝试，
/// 避免每段定时录制都重复等待它超时。成功一次即解除。
static CAM_COOLDOWN: OnceLock<Mutex<std::collections::HashMap<String, Instant>>> = OnceLock::new();
fn cam_in_cooldown(name: &str) -> bool {
    if let Some(m) = CAM_COOLDOWN.get() {
        if let Ok(g) = m.lock() {
            if let Some(t) = g.get(name) { return t.elapsed() < Duration::from_secs(600); }
        }
    }
    false
}
fn mark_cam_failed(name: &str) {
    if let Ok(mut g) = CAM_COOLDOWN.get_or_init(|| Mutex::new(std::collections::HashMap::new())).lock() {
        g.insert(name.to_string(), Instant::now());
    }
}
fn clear_cam_failed(name: &str) {
    if let Some(m) = CAM_COOLDOWN.get() {
        if let Ok(mut g) = m.lock() { g.remove(name); }
    }
}

/// 单路摄像头独立进程：dshow 打开摄像头（优先带麦克风，非超时失败时降级无声）。
/// 任何一路卡死/失败只影响自己，绝不拖垮屏幕或其它摄像头。
fn camera_sync_proc(
    ff: &std::path::Path,
    cam: &CameraInfo,
    out: &std::path::Path,
    seconds: u32,
    vf: &str,
    mic: Option<&str>,
    container_ts: bool,
    ts_offset_sec: u32,
) -> Result<(), String> {
    let try_run = |with_audio: bool| -> Result<(), String> {
        let mut c = Command::new(ff);
        c.args(["-y", "-hide_banner", "-loglevel", "error"]);
        c.args(["-thread_queue_size", "512", "-f", "dshow", "-i", &format!("video={}", cam.name)]);
        let use_audio = with_audio && mic.is_some();
        if use_audio {
            c.args(["-thread_queue_size", "512", "-f", "dshow", "-i", &format!("audio={}", mic.unwrap_or(""))]);
        }
        c.args(["-vf", vf]);
        if use_audio { c.args(["-map", "0:v:0", "-map", "1:a:0"]); }
        c.args(["-t", &seconds.to_string()]);
        c.args(["-c:v", "libx264", "-preset", "ultrafast", "-crf", "28", "-maxrate", "2M", "-bufsize", "4M", "-pix_fmt", "yuv420p"]);
        if use_audio { c.args(["-c:a", "aac", "-b:a", "96k"]); }
        if container_ts { c.args(["-f", "mpegts", "-output_ts_offset", &ts_offset_sec.to_string()]); }
        c.arg(out.to_string_lossy().as_ref());
        hide_window(&mut c);
        let limit = if use_audio { seconds + 25 } else { seconds + 20 };
        let o = run_with_timeout(&mut c, Duration::from_secs(limit as u64)).map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(format!("exit={:?} {}", o.status.code(), String::from_utf8_lossy(&o.stderr).chars().take(200).collect::<String>()));
        }
        if !out.exists() || std::fs::metadata(out).map(|m| m.len() == 0).unwrap_or(true) {
            return Err("输出为空".into());
        }
        Ok(())
    };

    let mut first_err: Option<String> = None;
    if mic.is_some() {
        match try_run(true) {
            Ok(_) => return Ok(()),
            Err(e) => {
                let _ = std::fs::remove_file(out);
                // 超时说明设备卡死，无声重试只会再卡一轮，直接放弃本路
                if e.contains("超时") { return Err(format!("摄像头 {} 录像超时: {}", cam.name, e)); }
                first_err = Some(e);
            }
        }
    }
    match try_run(false) {
        Ok(_) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(out);
            Err(match first_err {
                Some(fe) => format!("摄像头 {} 录像失败: {}；无声重试: {}", cam.name, fe, e),
                None => format!("摄像头 {} 录像失败: {}", cam.name, e),
            })
        }
    }
}

/// 屏幕单路独立进程：gdigrab 采桌面；麦克风(+系统声)混音，带系统声失败时降级重试。
fn screen_sync_proc(
    ff: &std::path::Path,
    out: &std::path::Path,
    seconds: u32,
    vf: &str,
    mic: Option<&str>,
    sys: Option<&str>,
    container_ts: bool,
    ts_offset_sec: u32,
) -> Result<(), String> {
    let run = |use_sys: bool| -> Result<(), String> {
        let mut c = Command::new(ff);
        c.args(["-y", "-hide_banner", "-loglevel", "error"]);
        c.args(["-f", "gdigrab", "-framerate", "15", "-i", "desktop"]);
        let sys_dev = if use_sys { sys } else { None };
        let mut fc: Option<String> = None;
        match (mic, sys_dev) {
            (Some(m), Some(s)) => {
                c.args(["-thread_queue_size", "512", "-f", "dshow", "-i", &format!("audio={}", m)]);
                c.args(["-thread_queue_size", "512", "-f", "dshow", "-i", &format!("audio={}", s)]);
                fc = Some(format!(
                    "[0:v]{}[vout];[1:a][2:a]amix=inputs=2:duration=first:dropout_transition=0:normalize=0[aout]",
                    vf
                ));
            }
            (Some(m), None) => {
                c.args(["-thread_queue_size", "512", "-f", "dshow", "-i", &format!("audio={}", m)]);
                c.args(["-vf", vf, "-map", "0:v:0", "-map", "1:a:0"]);
            }
            (None, Some(s)) => {
                c.args(["-thread_queue_size", "512", "-f", "dshow", "-i", &format!("audio={}", s)]);
                c.args(["-vf", vf, "-map", "0:v:0", "-map", "1:a:0"]);
            }
            (None, None) => { c.args(["-vf", vf]); }
        }
        if let Some(ref f) = fc {
            c.args(["-filter_complex", f, "-map", "[vout]", "-map", "[aout]"]);
        }
        let has_audio = mic.is_some() || sys_dev.is_some();
        c.args(["-t", &seconds.to_string()]);
        c.args(["-c:v", "libx264", "-preset", "ultrafast", "-crf", "28", "-maxrate", "2M", "-bufsize", "4M", "-pix_fmt", "yuv420p"]);
        if has_audio { c.args(["-c:a", "aac", "-b:a", "96k"]); }
        if container_ts { c.args(["-f", "mpegts", "-output_ts_offset", &ts_offset_sec.to_string()]); }
        c.arg(out.to_string_lossy().as_ref());
        hide_window(&mut c);
        let limit = if sys_dev.is_some() { seconds + 30 } else { seconds + 25 };
        let o = run_with_timeout(&mut c, Duration::from_secs(limit as u64)).map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(format!("exit={:?} {}", o.status.code(), String::from_utf8_lossy(&o.stderr).chars().take(200).collect::<String>()));
        }
        if !out.exists() || std::fs::metadata(out).map(|m| m.len() == 0).unwrap_or(true) {
            return Err("输出为空".into());
        }
        Ok(())
    };

    let mut first_err: Option<String> = None;
    if sys.is_some() {
        match run(true) {
            Ok(_) => return Ok(()),
            Err(e) => {
                let _ = std::fs::remove_file(out);
                first_err = Some(e);
            }
        }
    }
    match run(false) {
        Ok(_) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(out);
            Err(match first_err {
                Some(fe) => format!("屏幕录像失败: {}；降级重试: {}", fe, e),
                None => format!("屏幕录像失败: {}", e),
            })
        }
    }
}

/// 同步录制（并行独立进程版）：屏幕 1 路 + 每个摄像头各 1 路，全部并行采集、
/// 各自独立超时。某路 dshow 设备卡死/被占用只杀该路进程并丢弃其输出，
/// 其余路照常保存，彻底解决「一个摄像头卡死 → 整条 160 秒超时 → 全部视频丢失」。
/// 只要至少一路成功即返回 Ok；全失败才返回 Err（附每路原因）。
pub fn record_videos_sync(
    cams: &[CameraInfo],
    screen_out: Option<&std::path::Path>,
    cam_out: &[std::path::PathBuf],
    seconds: u32,
    ts: &TimestampOverlay,
    sys_audio: &SystemAudio,
    container_ts: bool,
    ts_offset_sec: u32,
) -> Result<(), String> {
    let ff = find_ffmpeg().ok_or("未找到 ffmpeg")?;
    if screen_out.is_none() && cam_out.is_empty() { return Ok(()); }
    let seconds = seconds.max(1);

    // 在主线程统一探测一次音频，各子进程复用同一结果（避免并发探测占用设备）
    let mic = find_microphone();
    let sys_dev = if sys_audio.enabled && screen_out.is_some() {
        let configured = sys_audio.device.trim();
        let candidate = if !configured.is_empty() { Some(configured.to_string()) } else { find_system_audio_device() };
        candidate.filter(|sd| mic.as_ref() != Some(sd))
    } else { None };
    crate::error::trace("audio", &format!(
        "同步录像音频配置 mic={} sys={} cams={} screen={} sys_audio_enabled={}",
        mic.as_deref().unwrap_or("(无)"), sys_dev.as_deref().unwrap_or("(无)"),
        cams.len(), screen_out.is_some(), sys_audio.enabled
    ));

    let tf = timestamp_filter(ts);
    let screen_vf = if tf.is_empty() { "scale='min(1920,iw)':'min(1080,ih)'".to_string() }
        else { format!("scale='min(1920,iw)':'min(1080,ih)',{}", tf) };
    let cam_vf = if tf.is_empty() { "scale='min(1280,iw)':'min(720,ih)'".to_string() }
        else { format!("scale='min(1280,iw)':'min(720,ih)',{}", tf) };

    let mut handles: Vec<std::thread::JoinHandle<Result<(), String>>> = vec![];

    if let Some(so) = screen_out {
        let ff2 = ff.clone();
        let out = so.to_path_buf();
        let vf = screen_vf.clone();
        let mic2 = mic.clone();
        let sys2 = sys_dev.clone();
        handles.push(std::thread::spawn(move || {
            screen_sync_proc(&ff2, &out, seconds, &vf, mic2.as_deref(), sys2.as_deref(), container_ts, ts_offset_sec)
        }));
    }

    // 摄像头：错峰 350ms 逐个启动，降低 Windows dshow 并发初始化冲突
    for (i, cam) in cams.iter().enumerate() {
        let Some(out) = cam_out.get(i).cloned() else { continue; };
        if cam_in_cooldown(&cam.name) {
            crate::error::trace("video-sync", &format!("跳过暂不可用摄像头（冷却中）: {}", cam.name));
            continue;
        }
        let ff2 = ff.clone();
        let cam2 = cam.clone();
        let vf = cam_vf.clone();
        let mic2 = mic.clone();
        let delay = if screen_out.is_some() { 350 + (i as u64) * 350 } else { (i as u64) * 350 };
        handles.push(std::thread::spawn(move || {
            if delay > 0 { std::thread::sleep(Duration::from_millis(delay)); }
            let r = camera_sync_proc(&ff2, &cam2, &out, seconds, &vf, mic2.as_deref(), container_ts, ts_offset_sec);
            match &r {
                Ok(_) => clear_cam_failed(&cam2.name),
                Err(_) => mark_cam_failed(&cam2.name),
            }
            r
        }));
    }

    let mut ok_count = 0usize;
    let mut errs: Vec<String> = vec![];
    for h in handles {
        match h.join() {
            Ok(Ok(())) => ok_count += 1,
            Ok(Err(e)) => errs.push(e),
            Err(_) => errs.push("采集线程异常退出".into()),
        }
    }
    if ok_count > 0 {
        if !errs.is_empty() {
            crate::error::trace("video-sync", &format!("部分画面采集失败（其余已保留）: {}", errs.join(" | ")));
        }
        Ok(())
    } else {
        Err(format!("同步录像全部画面失败: {}", if errs.is_empty() { "没有可尝试的画面源".to_string() } else { errs.join(" | ") }))
    }
}

/// 定时录制上传前压缩视频：profile 0/1/2 逐级降低分辨率与码率
pub fn compress_video(src: &std::path::Path, dst: &std::path::Path, profile: u32) -> Result<(), String> {
    let ff = find_ffmpeg().ok_or("未找到 ffmpeg")?;
    let (scale, crf, maxrate, bufsize, audio) = match profile {
        0 => ("1280", "32", "900k", "1800k", "64k"),
        1 => ("960", "36", "500k", "1000k", "48k"),
        _ => ("640", "40", "250k", "500k", "32k"),
    };
    let vf = format!("scale='min({},iw)':-2", scale);
    let mut c = Command::new(&ff);
    c.args([
        "-y", "-hide_banner", "-loglevel", "error", "-i",
        &src.to_string_lossy(), "-vf", &vf,
        "-c:v", "libx264", "-preset", "veryfast", "-crf", crf,
        "-maxrate", maxrate, "-bufsize", bufsize, "-pix_fmt", "yuv420p",
        "-c:a", "aac", "-b:a", audio, "-movflags", "+faststart",
        &dst.to_string_lossy(),
    ]);
    hide_window(&mut c);
    let o = run_with_timeout(&mut c, Duration::from_secs(1800)).map_err(|e| format!("视频压缩失败: {}", e))?;
    if o.status.success() && dst.exists() && std::fs::metadata(dst).map(|m| m.len() > 0).unwrap_or(false) {
        Ok(())
    } else {
        Err(format!("视频压缩失败: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>()))
    }
}

/// Windows 下隐藏子进程控制台窗口，绝不弹窗
pub(crate) fn hide_window(c: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
}
