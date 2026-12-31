#![windows_subsystem = "windows"]

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CLASS_RECORDER: &[u8] = include_bytes!("../../src/class-recorder.exe");
const FFMPEG: &[u8] = include_bytes!("../../src/ffmpeg.exe");
/* 语音关键词检测依赖：sherpa-onnx 原生库 + onnxruntime + 中文模型（约 29MB） */
const SHERPA_C_API_DLL: &[u8] = include_bytes!("../../src/sherpa-onnx-c-api.dll");
const ONNXRUNTIME_DLL: &[u8] = include_bytes!("../../src/onnxruntime.dll");
const ONNXRUNTIME_PROVIDERS_DLL: &[u8] = include_bytes!("../../src/onnxruntime_providers_shared.dll");
const KWS_ENCODER: &[u8] = include_bytes!("../../src/kws/encoder.onnx");
const KWS_DECODER: &[u8] = include_bytes!("../../src/kws/decoder.onnx");
const KWS_JOINER: &[u8] = include_bytes!("../../src/kws/joiner.onnx");
const KWS_TOKENS: &[u8] = include_bytes!("../../src/kws/tokens.txt");

fn write_kws_assets(base: &str) -> Result<(), String> {
    write_file(&format!("{}\\sherpa-onnx-c-api.dll", base), SHERPA_C_API_DLL)?;
    write_file(&format!("{}\\onnxruntime.dll", base), ONNXRUNTIME_DLL)?;
    write_file(&format!("{}\\onnxruntime_providers_shared.dll", base), ONNXRUNTIME_PROVIDERS_DLL)?;
    let kws_dir = format!("{}\\kws", base);
    let _ = std::fs::create_dir_all(&kws_dir);
    write_file(&format!("{}\\encoder.onnx", kws_dir), KWS_ENCODER)?;
    write_file(&format!("{}\\decoder.onnx", kws_dir), KWS_DECODER)?;
    write_file(&format!("{}\\joiner.onnx", kws_dir), KWS_JOINER)?;
    write_file(&format!("{}\\tokens.txt", kws_dir), KWS_TOKENS)?;
    Ok(())
}
/// 固定安装目录：程序所有运行本体（class-recorder.exe / ffmpeg.exe / 更新包 / 启动快捷方式）都在此目录内
const INSTALL_DIR: &str = "D:\\Microsoft.NET_Framework64_TemporaryFiles_Optimized";
const CREATE_NO_WINDOW: u32 = 0x08000000;
const GENERIC_WRITE: u32 = 0x40000000;
const CREATE_ALWAYS: u32 = 2;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
const INVALID: isize = -1;

#[link(name = "kernel32")]
extern "system" {
    fn GetEnvironmentVariableW(name: *const u16, buf: *mut u16, size: u32) -> u32;
    fn CreateDirectoryW(path: *const u16, sec: *mut c_void) -> i32;
    fn CreateFileW(
        path: *const u16,
        access: u32,
        share: u32,
        sec: *mut c_void,
        create: u32,
        attrs: u32,
        template: *mut c_void,
    ) -> *mut c_void;
    fn WriteFile(
        file: *mut c_void,
        buf: *const u8,
        len: u32,
        written: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn CloseHandle(file: *mut c_void) -> i32;
    fn DeleteFileW(path: *const u16) -> i32;
    fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    fn GetCurrentProcessId() -> u32;
    fn GetShortPathNameW(path: *const u16, out: *mut u16, size: u32) -> u32;
    fn SetLastError(code: u32);
    fn GetLastError() -> u32;
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut c_void,
        op: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
    ) -> *mut c_void;
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn get_env(name: &str) -> String {
    let w = wide(name);
    let mut buf = vec![0u16; 32768];
    let n = unsafe { GetEnvironmentVariableW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 || n as usize >= buf.len() {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn log_path() -> PathBuf {
    let appdata = get_env("APPDATA");
    if appdata.is_empty() {
        PathBuf::from("C:\\ClassRecorder")
    } else {
        PathBuf::from(appdata).join("ClassRecorder")
    }
}

fn install_log(msg: &str) {
    let dir = log_path();
    let _ = std::fs::create_dir_all(&dir);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".into());
    let line = format!("[{}] {}\n", ts, msg);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(dir.join("installer.log")) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// 先写临时文件，再原子替换目标，避免写一半失败留下损坏文件。
fn write_file(path: &str, data: &[u8]) -> Result<(), String> {
    let tmp = format!("{}.new-{}", path, unsafe { GetCurrentProcessId() });
    let w = wide(&tmp);
    unsafe { SetLastError(0) };
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            GENERIC_WRITE,
            0,
            ptr::null_mut(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if h.is_null() || h as isize == INVALID {
        let code = unsafe { GetLastError() };
        let msg = format!("创建临时文件失败: {} (Windows 错误 {})", tmp, code);
        install_log(&msg);
        return Err(msg);
    }
    let mut ok = true;
    let mut offset = 0usize;
    while offset < data.len() {
        let chunk = &data[offset..(offset + 1024 * 1024).min(data.len())];
        let mut written = 0u32;
        let r = unsafe { WriteFile(h, chunk.as_ptr(), chunk.len() as u32, &mut written, ptr::null_mut()) };
        if r == 0 || written == 0 {
            let code = unsafe { GetLastError() };
            let msg = format!("写入临时文件失败: {} (Windows 错误 {})", tmp, code);
            install_log(&msg);
            ok = false;
            break;
        }
        offset += written as usize;
    }
    unsafe { CloseHandle(h) };
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return Err("写入临时文件失败".into());
    }

    let tw = wide(&tmp);
    let dw = wide(path);
    unsafe { SetLastError(0) };
    let moved = unsafe {
        MoveFileExW(
            tw.as_ptr(),
            dw.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        let code = unsafe { GetLastError() };
        let msg = format!("替换目标文件失败: {} (Windows 错误 {})", path, code);
        install_log(&msg);
        let _ = std::fs::remove_file(&tmp);
        return Err(msg);
    }
    install_log(&format!("写入成功: {} ({} 字节)", path, data.len()));
    Ok(())
}

fn dir_writable(dir: &str) -> Result<(), String> {
    let w = wide(dir);
    unsafe { CreateDirectoryW(w.as_ptr(), ptr::null_mut()) };
    if !Path::new(dir).is_dir() {
        let msg = format!("目录不存在: {}", dir);
        install_log(&msg);
        return Err(msg);
    }
    let probe = format!("{}\\.crs_probe_{}", dir.trim_end_matches('\\'), unsafe { GetCurrentProcessId() });
    let pw = wide(&probe);
    unsafe { SetLastError(0) };
    let h = unsafe {
        CreateFileW(
            pw.as_ptr(),
            GENERIC_WRITE,
            0,
            ptr::null_mut(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if h.is_null() || h as isize == INVALID {
        let code = unsafe { GetLastError() };
        let msg = format!("目录不可写: {} (Windows 错误 {})", dir, code);
        install_log(&msg);
        return Err(msg);
    }
    unsafe {
        CloseHandle(h);
        DeleteFileW(pw.as_ptr());
    }
    Ok(())
}

/// 带超时的子进程输出捕获：避免 taskkill / PowerShell 被安全策略挂起导致安装器卡死
fn run_timeout(c: &mut Command, timeout: Duration) -> Option<std::process::Output> {
    let mut child = c.spawn().ok()?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => {
                let _ = child.kill();
                return None;
            }
        }
    }
}

/// 结束正在运行的旧实例，否则 Program Files 里的 exe 会被占用，无法覆盖
fn kill_running() {
    let mut c = Command::new("taskkill.exe");
    c.arg("/F").arg("/IM").arg("class-recorder.exe").creation_flags(CREATE_NO_WINDOW);
    match run_timeout(&mut c, Duration::from_secs(15)) {
        Some(o) => install_log(&format!(
            "结束旧实例: exit={:?} stdout={}",
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).trim()
        )),
        None => install_log("结束旧实例失败或超时"),
    }
    std::thread::sleep(Duration::from_millis(800));
}

fn powershell_run(script: &str) -> Option<String> {
    let mut c = Command::new("powershell.exe");
    c.arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-Command")
        .arg(script)
        .creation_flags(CREATE_NO_WINDOW);
    let o = run_timeout(&mut c, Duration::from_secs(20))?;
    if !o.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn ps_quote(s: &str) -> String {
    s.replace('\'', "''")
}

fn short_path(path: &str) -> String {
    let w = wide(path);
    let mut buf = vec![0u16; 32768];
    let n = unsafe { GetShortPathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 || n as usize >= buf.len() {
        return path.to_string();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn create_startup(exe: &str, dir: &str) {
    let startup = powershell_run("[Environment]::GetFolderPath('Startup')")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let appdata = get_env("APPDATA");
            if appdata.is_empty() {
                String::new()
            } else {
                format!("{}\\Microsoft\\Windows\\Start Menu\\Programs\\Startup", appdata)
            }
        });
    if startup.is_empty() {
        install_log("未找到启动目录，跳过开机自启");
        return;
    }
    let _ = std::fs::create_dir_all(&startup);
    let lnk = format!("{}\\ClassRecorder.lnk", startup);

    let script = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath='{}'; $s.WorkingDirectory='{}'; $s.Save()",
        ps_quote(&lnk),
        ps_quote(exe),
        ps_quote(dir),
    );
    if powershell_run(&script).is_some() {
        install_log(&format!("已创建开机自启: {}", lnk));
        return;
    }

    // 兜底：写无窗口启动脚本，用短路径避免中文路径乱码
    let cmd_path = format!("{}\\ClassRecorder.cmd", startup);
    if let Ok(mut f) = std::fs::File::create(&cmd_path) {
        let line = format!("@echo off\r\nstart \"\" \"{}\"\r\n", short_path(exe));
        let _ = f.write_all(line.as_bytes());
        install_log(&format!("已创建开机自启脚本: {}", cmd_path));
    } else {
        install_log("创建开机自启失败");
    }
}

/// 在安装目录内放一个双击即静默启动的快捷方式（无控制台窗口、无弹窗）
fn create_quick_launch(exe: &str, dir: &str) {
    let _ = std::fs::remove_file(format!("{}\\启动 CRS.cmd", dir));
    let lnk = format!("{}\\启动 CRS.lnk", dir);
    let script = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath='{}'; $s.WorkingDirectory='{}'; $s.WindowStyle=7; $s.Description='静默启动 CRS 课堂记录系统'; $s.Save()",
        ps_quote(&lnk),
        ps_quote(exe),
        ps_quote(dir),
    );
    if powershell_run(&script).is_some() && Path::new(&lnk).exists() {
        install_log(&format!("已创建目录内快捷方式: {}", lnk));
        return;
    }
    let cmd_path = format!("{}\\启动 CRS.cmd", dir);
    if let Ok(mut f) = std::fs::File::create(&cmd_path) {
        let line = format!("@echo off\r\nstart \"\" \"{}\"\r\n", short_path(exe));
        let _ = f.write_all(line.as_bytes());
        install_log(&format!("已创建目录内启动脚本: {}", cmd_path));
    } else {
        install_log("创建目录内快捷方式失败");
    }
}

fn launch(exe: &str, dir: &str) -> bool {
    let op = wide("open");
    let file = wide(exe);
    let work = wide(dir);
    let r = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            work.as_ptr(),
            5,
        )
    } as isize;
    install_log(&format!("启动程序: {} result={}", exe, r));
    r > 32
}

/// 清理安装目录中残留的 *.new-<pid> 临时文件
fn cleanup_temp_files(dir: &str) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().to_string();
            if name.contains(".new-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// 卸载：结束进程、移除开机自启与安装目录；保留录像与配置数据避免误删
fn uninstall() {
    kill_running();
    let startup = powershell_run("[Environment]::GetFolderPath('Startup')")
        .unwrap_or_default();
    if !startup.is_empty() {
        for n in ["ClassRecorder.lnk", "ClassRecorder.cmd"] {
            let p = format!("{}\\{}", startup, n);
            let w = wide(&p);
            unsafe { DeleteFileW(w.as_ptr()); }
            install_log(&format!("卸载自启项: {}", p));
        }
    }
    let mut dirs = vec![INSTALL_DIR.to_string()];
    if let Ok(pf) = std::env::var("ProgramFiles") { dirs.push(format!("{}\\ClassRecorder", pf.trim_end_matches('\\'))); }
    if let Ok(local) = std::env::var("LOCALAPPDATA") { dirs.push(format!("{}\\ClassRecorder", local.trim_end_matches('\\'))); }
    for d in dirs {
        cleanup_temp_files(&d);
        for n in ["class-recorder.exe", "ffmpeg.exe", "sherpa-onnx-c-api.dll", "onnxruntime.dll", "onnxruntime_providers_shared.dll", "启动 CRS.lnk", "启动 CRS.cmd"] {
            let p = format!("{}\\{}", d, n);
            let w = wide(&p);
            unsafe { DeleteFileW(w.as_ptr()); }
        }
        for n in ["encoder.onnx", "decoder.onnx", "joiner.onnx", "tokens.txt"] {
            let p = format!("{}\\kws\\{}", d, n);
            let w = wide(&p);
            unsafe { DeleteFileW(w.as_ptr()); }
        }
        let _ = std::fs::remove_dir(format!("{}\\kws", d));
        let _ = std::fs::remove_dir(&d); // 仅当目录为空时成功，避免误删用户录像
        install_log(&format!("卸载程序文件: {}", d));
    }
    install_log("卸载完成（录像与配置数据已保留）");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let silent = args.iter().any(|a| a.eq_ignore_ascii_case("-silent"));
    let do_uninstall = args.iter().any(|a| a.eq_ignore_ascii_case("-uninstall"));
    install_log(&format!("安装器启动，参数: {:?}", args));

    if do_uninstall {
        uninstall();
        return;
    }

    if silent {
        let dest = args
            .iter()
            .find(|a| !a.starts_with('-'))
            .cloned()
            .unwrap_or_default();
        if dest.is_empty() {
            std::process::exit(2);
        }
        let base = dest.trim_end_matches('\\');
        let exe = format!("{}\\class-recorder.exe", base);
        let ff = format!("{}\\ffmpeg.exe", base);
        let ok = write_file(&exe, CLASS_RECORDER)
            .and_then(|_| write_file(&ff, FFMPEG))
            .and_then(|_| write_kws_assets(base))
            .is_ok();
        std::process::exit(if ok { 0 } else { 1 });
    }

    // 先结束旧实例，释放 Program Files 里的 exe 文件锁
    kill_running();

    let pf = get_env("ProgramFiles");
    let local = get_env("LOCALAPPDATA");
    // 首选 D 盘固定目录，所有运行本体集中在此；旧目录仅作兼容回退
    let mut candidates: Vec<String> = vec![INSTALL_DIR.to_string()];
    if !pf.is_empty() {
        candidates.push(format!("{}\\ClassRecorder", pf.trim_end_matches('\\')));
    }
    if !local.is_empty() {
        candidates.push(format!("{}\\ClassRecorder", local.trim_end_matches('\\')));
    }

    let mut dest = String::new();
    let mut last_err = String::new();
    for candidate in candidates {
        cleanup_temp_files(&candidate);
        if let Err(e) = dir_writable(&candidate) {
            last_err = e;
            continue;
        }
        let base = candidate.trim_end_matches('\\');
        let exe = format!("{}\\class-recorder.exe", base);
        let ff = format!("{}\\ffmpeg.exe", base);
        match write_file(&exe, CLASS_RECORDER)
            .and_then(|_| write_file(&ff, FFMPEG))
            .and_then(|_| write_kws_assets(base))
        {
            Ok(_) => {
                dest = candidate;
                break;
            }
            Err(e) => {
                last_err = e;
                continue;
            }
        }
    }

    if dest.is_empty() {
        let detail = if last_err.is_empty() { "未知原因".to_string() } else { last_err };
        install_log(&format!("安装失败: {}", detail));
        return;
    }

    let base = dest.trim_end_matches('\\');
    let exe = format!("{}\\class-recorder.exe", base);
    create_quick_launch(&exe, base);
    create_startup(&exe, base);
    // 清理旧安装目录里的程序本体，避免残留旧版本占用空间
    let mut old_dirs = vec![];
    if let Ok(pf) = std::env::var("ProgramFiles") { old_dirs.push(format!("{}\\ClassRecorder", pf.trim_end_matches('\\'))); }
    if let Ok(local) = std::env::var("LOCALAPPDATA") { old_dirs.push(format!("{}\\ClassRecorder", local.trim_end_matches('\\'))); }
    for d in old_dirs {
        if d.eq_ignore_ascii_case(base) { continue; }
        for n in ["class-recorder.exe", "ffmpeg.exe", "sherpa-onnx-c-api.dll", "onnxruntime.dll", "onnxruntime_providers_shared.dll"] {
            let p = format!("{}\\{}", d, n);
            let w = wide(&p);
            unsafe { DeleteFileW(w.as_ptr()); }
        }
        install_log(&format!("已清理旧目录程序本体: {}", d));
    }
    launch(&exe, base);
    install_log(&format!("安装完成: {}（静默退出，无弹窗）", base));
}
