//! 语音关键词检测（sherpa-onnx C API）与命中动作分发。
//!
//! 设计要点：
//! - 常驻线程 `crs-kws`，仅在后台 `keywordDetect.enabled` 为真时运行；
//! - 关闭后释放模型、关键词流与麦克风采集进程（不占内存/麦克风）；
//! - 关键词或动作变化时只重建关键词流，模型不重新加载；
//! - 每个关键词可绑定多个动作，命中后按数组顺序依次分发（同一词有冷却时间）。

use crate::{config, AppState};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::io::Read;
use std::os::raw::{c_char, c_float, c_int, c_void};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

const SAMPLE_RATE: i32 = 16000;
const CHUNK_SAMPLES: usize = 1600; // 100ms @ 16kHz

/* ---------------- sherpa-onnx C API（c-api.h v2.0.4） ---------------- */

#[repr(C)]
struct SherpaOnnxOnlineTransducerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    joiner: *const c_char,
}
#[repr(C)]
struct SherpaOnnxOnlineParaformerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
}
#[repr(C)]
struct SherpaOnnxOnlineZipformer2CtcModelConfig {
    model: *const c_char,
}
#[repr(C)]
struct SherpaOnnxOnlineNemoCtcModelConfig {
    model: *const c_char,
}
#[repr(C)]
struct SherpaOnnxOnlineToneCtcModelConfig {
    model: *const c_char,
}
#[repr(C)]
struct SherpaOnnxKaldiModelConfig {
    model_dir: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOnlineModelConfig {
    transducer: SherpaOnnxOnlineTransducerModelConfig,
    paraformer: SherpaOnnxOnlineParaformerModelConfig,
    zipformer2_ctc: SherpaOnnxOnlineZipformer2CtcModelConfig,
    tokens: *const c_char,
    num_threads: c_int,
    provider: *const c_char,
    debug: c_int,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    tokens_buf: *const c_char,
    tokens_buf_size: c_int,
    nemo_ctc: SherpaOnnxOnlineNemoCtcModelConfig,
    t_one_ctc: SherpaOnnxOnlineToneCtcModelConfig,
    kaldi: SherpaOnnxKaldiModelConfig,
}

#[repr(C)]
struct SherpaOnnxFeatureConfig {
    sample_rate: c_int,
    feature_dim: c_int,
}

#[repr(C)]
struct SherpaOnnxKeywordSpotterConfig {
    feat_config: SherpaOnnxFeatureConfig,
    model_config: SherpaOnnxOnlineModelConfig,
    max_active_paths: c_int,
    num_trailing_blanks: c_int,
    keywords_score: c_float,
    keywords_threshold: c_float,
    keywords_file: *const c_char,
    keywords_buf: *const c_char,
    keywords_buf_size: c_int,
}

#[repr(C)]
struct SherpaOnnxKeywordResult {
    keyword: *const c_char,
    tokens: *const c_char,
    tokens_arr: *const *const c_char,
    count: c_int,
    timestamps: *mut c_float,
    start_time: c_float,
    json: *const c_char,
}

#[link(name = "sherpa-onnx-c-api")]
extern "system" {
    fn SherpaOnnxCreateKeywordSpotter(
        config: *const SherpaOnnxKeywordSpotterConfig,
    ) -> *const c_void;
    fn SherpaOnnxDestroyKeywordSpotter(spotter: *const c_void);
    fn SherpaOnnxCreateKeywordStreamWithKeywords(
        spotter: *const c_void,
        keywords: *const c_char,
    ) -> *const c_void;
    fn SherpaOnnxIsKeywordStreamReady(spotter: *const c_void, stream: *const c_void) -> c_int;
    fn SherpaOnnxDecodeKeywordStream(spotter: *const c_void, stream: *const c_void);
    fn SherpaOnnxGetKeywordResult(
        spotter: *const c_void,
        stream: *const c_void,
    ) -> *const SherpaOnnxKeywordResult;
    fn SherpaOnnxDestroyKeywordResult(r: *const SherpaOnnxKeywordResult);
    fn SherpaOnnxResetKeywordStream(spotter: *const c_void, stream: *const c_void);
    fn SherpaOnnxDestroyOnlineStream(stream: *const c_void);
    fn SherpaOnnxOnlineStreamAcceptWaveform(
        stream: *const c_void,
        sample_rate: c_int,
        samples: *const c_float,
        n: c_int,
    );
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn MessageBeep(utype: u32) -> i32;
}

/* ---------------- 采集与引擎状态 ---------------- */

struct Capture {
    child: Child,
    rx: Receiver<Vec<i16>>,
}

struct Engine {
    spotter: *const c_void,
    stream: *const c_void,
    sig: String,
    capture: Option<Capture>,
    cooldowns: HashMap<String, Instant>,
    last_err: Option<(Instant, String)>,
    /// 最近几秒的麦克风 PCM（16k mono i16），命中时导出为音频片段上报
    ring: Vec<i16>,
}

impl Engine {
    fn new() -> Self {
        Engine {
            spotter: std::ptr::null(),
            stream: std::ptr::null(),
            sig: String::new(),
            capture: None,
            cooldowns: HashMap::new(),
            last_err: None,
            ring: Vec::new(),
        }
    }
    fn reset_stream(&mut self) {
        if !self.stream.is_null() {
            unsafe { SherpaOnnxDestroyOnlineStream(self.stream); }
            self.stream = std::ptr::null();
        }
        self.sig.clear();
    }
    fn stop_capture(&mut self) {
        if let Some(mut c) = self.capture.take() {
            let _ = c.child.kill();
            let _ = c.child.wait();
        }
    }
    fn shutdown(&mut self) {
        self.reset_stream();
        self.stop_capture();
        if !self.spotter.is_null() {
            unsafe { SherpaOnnxDestroyKeywordSpotter(self.spotter); }
            self.spotter = std::ptr::null();
        }
        self.cooldowns.clear();
        self.ring.clear();
    }
    fn note_err(&mut self, msg: &str) {
        let now = Instant::now();
        let recent = matches!(&self.last_err, Some((t, m)) if m == msg && now.duration_since(*t) < Duration::from_secs(60));
        if !recent {
            crate::error::silent_log(&format!("[kws] {}", msg));
            self.last_err = Some((now, msg.to_string()));
        }
    }
}

/* ---------------- 参数读取 ---------------- */

fn current_kd(app: &AppHandle) -> config::KeywordDetect {
    app.try_state::<AppState>()
        .map(|st| st.settings.lock().unwrap_or_else(|e| e.into_inner()).keyword_detect.clone())
        .unwrap_or_default()
}

fn locate_model_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法定位程序目录: {}", e))?;
    let base = exe.parent().unwrap_or_else(|| Path::new("."));
    let installed = base.join("kws");
    if installed.join("encoder.onnx").exists()
        && installed.join("decoder.onnx").exists()
        && installed.join("joiner.onnx").exists()
        && installed.join("tokens.txt").exists()
    {
        return Ok(installed);
    }
    // 开发调试兜底：仓库根目录 kws-models/zh
    let dev = PathBuf::from("kws-models/zh");
    if dev.join("encoder.onnx").exists() {
        return Ok(dev);
    }
    Err(format!(
        "未找到关键词模型文件（应位于 {}）",
        installed.join("encoder.onnx").display()
    ))
}

/* ---------------- sherpa-onnx 封装 ---------------- */

fn cstr_path(p: &Path) -> Result<CString, String> {
    CString::new(p.to_string_lossy().as_bytes().to_vec()).map_err(|_| "路径包含非法字符".to_string())
}

fn create_spotter(model_dir: &Path) -> Result<*const c_void, String> {
    let encoder = cstr_path(&model_dir.join("encoder.onnx"))?;
    let decoder = cstr_path(&model_dir.join("decoder.onnx"))?;
    let joiner = cstr_path(&model_dir.join("joiner.onnx"))?;
    let tokens = cstr_path(&model_dir.join("tokens.txt"))?;
    let provider = CString::new("cpu").map_err(|_| "provider 非法".to_string())?;

    // 哨兵词条：让 spotter 校验通过，但永远不可能触发；真实词表由每个 stream 单独提供
    let tokens_txt = std::fs::read_to_string(model_dir.join("tokens.txt"))
        .map_err(|e| format!("读取 tokens.txt 失败: {}", e))?;
    let has_unk = tokens_txt
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .any(|s| s == "<unk>");
    let unk_tok = if has_unk {
        "<unk>".to_string()
    } else {
        tokens_txt
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .last()
            .unwrap_or("<unk>")
            .to_string()
    };
    let sentinel = CString::new(format!("{} @__kws_sentinel :0 #1.0", unk_tok))
        .map_err(|_| "哨兵非法".to_string())?;

    let cfg = SherpaOnnxKeywordSpotterConfig {
        feat_config: SherpaOnnxFeatureConfig {
            sample_rate: SAMPLE_RATE,
            feature_dim: 80,
        },
        model_config: SherpaOnnxOnlineModelConfig {
            transducer: SherpaOnnxOnlineTransducerModelConfig {
                encoder: encoder.as_ptr(),
                decoder: decoder.as_ptr(),
                joiner: joiner.as_ptr(),
            },
            paraformer: SherpaOnnxOnlineParaformerModelConfig {
                encoder: std::ptr::null(),
                decoder: std::ptr::null(),
            },
            zipformer2_ctc: SherpaOnnxOnlineZipformer2CtcModelConfig {
                model: std::ptr::null(),
            },
            tokens: tokens.as_ptr(),
            num_threads: 1,
            provider: provider.as_ptr(),
            debug: 0,
            model_type: std::ptr::null(),
            modeling_unit: std::ptr::null(),
            bpe_vocab: std::ptr::null(),
            tokens_buf: std::ptr::null(),
            tokens_buf_size: 0,
            nemo_ctc: SherpaOnnxOnlineNemoCtcModelConfig {
                model: std::ptr::null(),
            },
            t_one_ctc: SherpaOnnxOnlineToneCtcModelConfig {
                model: std::ptr::null(),
            },
            kaldi: SherpaOnnxKaldiModelConfig {
                model_dir: std::ptr::null(),
            },
        },
        max_active_paths: 4,
        num_trailing_blanks: 1,
        keywords_score: 1.0,
        keywords_threshold: 0.25,
        // 官方 C API 里 keywords_file 是磁盘路径；内存内容必须走 keywords_buf
        keywords_file: std::ptr::null(),
        keywords_buf: sentinel.as_ptr(),
        keywords_buf_size: sentinel.as_bytes().len() as c_int,
    };
    let s = unsafe { SherpaOnnxCreateKeywordSpotter(&cfg) };
    if s.is_null() {
        Err("sherpa-onnx 创建关键词检测器失败（检查模型文件与原生库）".into())
    } else {
        Ok(s)
    }
}

/// 取启用且可用的词条（entries 优先，兼容旧版 keywords）
fn usable_entries(kd: &config::KeywordDetect) -> Vec<config::KeywordEntry> {
    kd.effective_entries()
        .into_iter()
        .filter(|e| e.enabled && !e.word.trim().is_empty() && !e.phonetic.trim().is_empty())
        .collect()
}

/// 灵敏度 0~100 映射为 sherpa-onnx 关键词阈值：越高阈值越低（越容易命中，可能误触发）
/// 50 → 0.25（官方默认）；0 → 0.45（严格）；100 → 0.05（最灵敏）
fn threshold_for(sensitivity: u32) -> f32 {
    0.45 - (sensitivity.min(100) as f32 / 100.0) * 0.40
}

fn keywords_payload(entries: &[config::KeywordEntry], sensitivity: u32) -> String {
    let thr = format!("{:.2}", threshold_for(sensitivity));
    entries
        .iter()
        .map(|e| {
            let word = e.word.trim().replace([' ', '/'], "_");
            format!("{} @{} :1.0 #{}", e.phonetic.trim(), word, thr)
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn create_stream(
    spotter: *const c_void,
    entries: &[config::KeywordEntry],
    sensitivity: u32,
) -> (*const c_void, String) {
    let payload = keywords_payload(entries, sensitivity);
    if payload.is_empty() {
        return (std::ptr::null(), String::new());
    }
    match CString::new(payload.clone()) {
        Ok(cs) => {
            let s = unsafe { SherpaOnnxCreateKeywordStreamWithKeywords(spotter, cs.as_ptr()) };
            if s.is_null() {
                (std::ptr::null(), String::new())
            } else {
                (s, payload)
            }
        }
        Err(_) => (std::ptr::null(), String::new()),
    }
}

/* ---------------- 麦克风采集（复用内置 ffmpeg） ---------------- */

fn start_capture(mic: &str, ffmpeg: &Path) -> Result<Capture, String> {
    let mut cmd = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mic_arg = format!("audio={}", mic);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-thread_queue_size",
        "512",
        "-f",
        "dshow",
        "-i",
        &mic_arg,
        "-ac",
        "1",
        "-ar",
        "16000",
        "-f",
        "s16le",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动麦克风采集失败: {}", e))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "麦克风采集无标准输出".to_string())?;
    let (tx, rx) = mpsc::channel::<Vec<i16>>();
    std::thread::Builder::new()
        .name("crs-kws-audio".into())
        .spawn(move || {
            let mut buf = vec![0u8; CHUNK_SAMPLES * 2];
            loop {
                match stdout.read_exact(&mut buf) {
                    Ok(()) => {
                        let samples: Vec<i16> = buf
                            .chunks_exact(2)
                            .map(|c| i16::from_le_bytes([c[0], c[1]]))
                            .collect();
                        if tx.send(samples).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| format!("创建音频读取线程失败: {}", e))?;
    Ok(Capture { child, rx })
}

/* ---------------- 命中处理与动作分发 ---------------- */

fn feed_chunk(app: &AppHandle, eng: &mut Engine, samples: &[i16], kd: &config::KeywordDetect) {
    if eng.stream.is_null() || eng.spotter.is_null() {
        return;
    }
    // 保留最近 4 秒麦克风 PCM，命中时导出为音频片段随触发记录上报
    const RING_MAX: usize = SAMPLE_RATE as usize * 4;
    eng.ring.extend_from_slice(samples);
    if eng.ring.len() > RING_MAX {
        let drop = eng.ring.len() - RING_MAX;
        eng.ring.drain(0..drop);
    }
    let f: Vec<f32> = samples.iter().map(|&v| v as f32 / 32768.0).collect();
    unsafe {
        SherpaOnnxOnlineStreamAcceptWaveform(eng.stream, SAMPLE_RATE, f.as_ptr(), f.len() as c_int);
        while SherpaOnnxIsKeywordStreamReady(eng.spotter, eng.stream) == 1 {
            SherpaOnnxDecodeKeywordStream(eng.spotter, eng.stream);
            let r = SherpaOnnxGetKeywordResult(eng.spotter, eng.stream);
            if !r.is_null() {
                let word = {
                    let p = (*r).keyword;
                    if p.is_null() {
                        String::new()
                    } else {
                        CStr::from_ptr(p).to_string_lossy().to_string()
                    }
                };
                SherpaOnnxDestroyKeywordResult(r);
                if !word.is_empty() && !word.contains("__kws_sentinel") {
                    handle_hit(app, eng, &word, kd);
                    // 只在真正命中后重置解码状态；未命中就重置会清空累积的声学上下文，导致永远不触发
                    SherpaOnnxResetKeywordStream(eng.spotter, eng.stream);
                }
            }
        }
    }
}

fn handle_hit(app: &AppHandle, eng: &mut Engine, word: &str, kd: &config::KeywordDetect) {
    let now = Instant::now();
    let cooldown = Duration::from_secs(kd.cooldown_sec.min(60) as u64);
    if let Some(&t) = eng.cooldowns.get(word) {
        if now.duration_since(t) < cooldown {
            return;
        }
    }
    eng.cooldowns.insert(word.to_string(), now);
    if eng.cooldowns.len() > 64 {
        eng.cooldowns.retain(|_, v| now.duration_since(*v) < Duration::from_secs(300));
    }
    let all_entries = kd.effective_entries();
    let actions: Vec<String> = match all_entries.iter().find(|e| e.enabled && e.word.trim() == word) {
        Some(e) => e
            .actions
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        None => Vec::new(),
    };
    crate::error::trace("kws", &format!("命中关键词「{}」 动作={:?}", word, actions));
    // 每次命中都上报触发记录（音频片段 + 当时截图），后台「语音关键词检测」板块可回看
    report_hit(app, word, &actions, &eng.ring);
    if actions.is_empty() {
        crate::error::silent_log(&format!("[kws] 命中关键词「{}」（未配置动作，仅记录）", word));
        return;
    }
    crate::error::silent_log(&format!("[kws] 命中关键词「{}」→ 执行 {:?}", word, actions));
    for a in actions {
        dispatch_action(app, &a, word);
    }
}

fn dispatch_action(app: &AppHandle, action: &str, word: &str) {
    match action {
        "record" => action_record(app, false, word),
        "screenshot" => action_record(app, true, word),
        "show_window" => crate::show_main_window(app),
        "hide_window" => {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.hide();
            }
        }
        "toggle_record" => action_toggle_record(app),
        "diag" => action_diag(app),
        "retry_upload" => {
            tauri::async_runtime::spawn(async move {
                let _ = crate::upload::retry_pending().await;
            });
        }
        "notify" => action_notify(),
        "log" => {}
        "open_folder" => {
            if let Err(e) = crate::history::open_root() {
                crate::error::silent_log(&format!("[kws] 打开本地记录文件夹失败: {}", e));
            }
        }
        "file_scan" => action_file_scan(app),
        other => crate::error::silent_log(&format!("[kws] 未知动作: {}", other)),
    }
}

fn action_record(app: &AppHandle, screenshot_only: bool, word: &str) {
    let token = match crate::BusyToken::try_new(app) {
        Some(t) => t,
        None => {
            crate::error::silent_log("[kws] 正在记录中，跳过关键词录制动作");
            return;
        }
    };
    let Some(st0) = app.try_state::<AppState>() else { return; };
    let mut opts = if screenshot_only {
        crate::record::RecordOptions::screenshot_only()
    } else {
        let g = st0.settings.lock().unwrap_or_else(|e| e.into_inner());
        crate::record::RecordOptions::from_settings(&g)
    };
    opts.keyword = word.to_string();
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        let _token = token;
        let st = app2.state::<AppState>();
        let res = crate::record::do_record_with_options(&app2, &st, opts).await;
        match res {
            Ok(_) => {
                if !screenshot_only {
                    let interval = st.settings.lock().map(|g| g.interval_min).unwrap_or(10);
                    *st.next_at.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(Instant::now() + Duration::from_secs(interval as u64 * 60));
                }
            }
            Err(e) => {
                let stage = if screenshot_only { "keyword-screenshot" } else { "keyword-record" };
                crate::error::report(&st, stage, &e);
            }
        }
    });
}

fn action_toggle_record(app: &AppHandle) {
    let Some(st) = app.try_state::<AppState>() else { return; };
    let (saved, enabled, interval) = {
        let mut g = st.settings.lock().unwrap_or_else(|e| e.into_inner());
        g.record_enabled = !g.record_enabled;
        (g.clone(), g.record_enabled, g.interval_min)
    };
    let _ = config::save_local(&saved);
    if enabled {
        *st.next_at.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Instant::now() + Duration::from_secs(interval as u64 * 60));
    }
    let did = st.device_id.clone();
    tauri::async_runtime::spawn(async move {
        let _ = crate::settings::push_settings(&did, &saved).await;
    });
    crate::error::silent_log(&format!(
        "[kws] 关键词动作：记录总开关 -> {}",
        if enabled { "开" } else { "关" }
    ));
}

fn action_diag(app: &AppHandle) {
    let did = app
        .try_state::<AppState>()
        .map(|s| s.device_id.clone())
        .unwrap_or_default();
    tauri::async_runtime::spawn(async move {
        let result = crate::diag::run_all().await;
        let _ = crate::diag::upload(&did, "keyword", &result.items, &result.log).await;
    });
}

fn action_notify() {
    #[cfg(windows)]
    unsafe {
        MessageBeep(0x40); // MB_ICONASTERISK
    }
    crate::error::silent_log("[kws] 命中提示音");
}

fn action_file_scan(app: &AppHandle) {
    let Some(st) = app.try_state::<AppState>() else { return; };
    let did = st.device_id.clone();
    let cfg = st
        .settings
        .lock()
        .map(|g| g.file_auto.clone())
        .unwrap_or_default();
    tauri::async_runtime::spawn(async move {
        crate::file_mgr::scan_now(&did, &cfg).await;
    });
}

/* ---------------- 命中上报（音频片段 + 截图 → 云端） ---------------- */

fn write_wav_i16(path: &Path, samples: &[i16]) -> Result<(), String> {
    use std::io::Write;
    let data_len = (samples.len() * 2) as u32;
    let mut f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let put = |f: &mut std::fs::File, b: &[u8]| -> Result<(), String> { f.write_all(b).map_err(|e| e.to_string()) };
    put(&mut f, b"RIFF")?;
    put(&mut f, &(36u32.wrapping_add(data_len)).to_le_bytes())?;
    put(&mut f, b"WAVEfmt ")?;
    put(&mut f, &16u32.to_le_bytes())?;
    put(&mut f, &1u16.to_le_bytes())?; // PCM
    put(&mut f, &1u16.to_le_bytes())?; // mono
    put(&mut f, &(SAMPLE_RATE as u32).to_le_bytes())?;
    put(&mut f, &((SAMPLE_RATE as u32) * 2).to_le_bytes())?;
    put(&mut f, &2u16.to_le_bytes())?;
    put(&mut f, &16u16.to_le_bytes())?;
    put(&mut f, b"data")?;
    put(&mut f, &data_len.to_le_bytes())?;
    for s in samples {
        put(&mut f, &s.to_le_bytes())?;
    }
    f.flush().map_err(|e| e.to_string())?;
    Ok(())
}

/// 关键词命中：把最近几秒的音频片段（WAV）与触发瞬间的屏幕截图上传云端，
/// 并写入 recorder_kws_hits 一行；后台「语音关键词检测」板块据此列出每次触发。
fn report_hit(app: &AppHandle, word: &str, actions: &[String], clip: &[i16]) {
    let Some(st) = app.try_state::<AppState>() else { return; };
    let device_id = st.device_id.clone();
    if device_id.is_empty() { return; }
    let word = word.to_string();
    let actions: Vec<String> = actions.to_vec();
    let clip: Vec<i16> = clip.to_vec();
    let now = chrono::Local::now();
    tauri::async_runtime::spawn(async move {
        let date = now.format("%Y%m%d").to_string();
        let stamp = now.format("%Y%m%d-%H%M%S-%3f").to_string();
        let dir = format!("{}/{}/{}", device_id, date, stamp);
        let tmp = std::env::temp_dir();
        let wav = tmp.join(format!("crs-kws-{}.wav", stamp));
        let png = tmp.join(format!("crs-kws-{}.png", stamp));
        let mut audio_path = String::new();
        let mut image_path = String::new();
        if !clip.is_empty() && write_wav_i16(&wav, &clip).is_ok() {
            let p = format!("{}/kws-audio.wav", dir);
            match crate::upload::upload_small_file(&device_id, &p, &wav, "audio/wav").await {
                Ok(_) => audio_path = p,
                Err(e) => crate::error::silent_log(&format!("[kws] 触发音频上传失败: {}", e)),
            }
            let _ = std::fs::remove_file(&wav);
        }
        let png_pb = std::path::PathBuf::from(&png);
        if crate::capture::screen_capture_powershell(&png_pb).is_ok() {
            let p = format!("{}/kws-screen.png", dir);
            match crate::upload::upload_small_file(&device_id, &p, &png, "image/png").await {
                Ok(_) => image_path = p,
                Err(e) => crate::error::silent_log(&format!("[kws] 触发截图上传失败: {}", e)),
            }
            let _ = std::fs::remove_file(&png);
        }
        let client = crate::settings::http();
        let res = client
            .post(format!("{}/rest/v1/recorder_kws_hits", config::SB))
            .header("apikey", config::KEY)
            .header("Authorization", format!("Bearer {}", config::KEY))
            .header("Content-Type", "application/json")
            .header("Prefer", "return=minimal")
            .json(&serde_json::json!({
                "device_id": device_id,
                "keyword": word,
                "actions": actions,
                "hit_at": now.to_rfc3339(),
                "audio_path": audio_path,
                "image_path": image_path,
                "app_ver": config::APP_VER,
            }))
            .send()
            .await;
        match res {
            Ok(r) if r.status().is_success() => {
                crate::error::silent_log(&format!(
                    "[kws] 触发已上报：{}（音频 {} / 截图 {}）",
                    word, !audio_path.is_empty(), !image_path.is_empty()
                ));
            }
            Ok(r) => crate::error::silent_log(&format!("[kws] 触发上报失败 HTTP {}：{}", r.status().as_u16(), word)),
            Err(e) => crate::error::silent_log(&format!("[kws] 触发上报失败：{}（{}）", word, e)),
        }
    });
}

/* ---------------- 常驻线程 ---------------- */

/// 启动常驻关键词检测线程（进程内只调用一次）。默认关闭，不会占用麦克风。
pub fn spawn(app: AppHandle) {
    let _ = std::thread::Builder::new()
        .name("crs-kws".into())
        .spawn(move || run_loop(app));
}

fn run_loop(app: AppHandle) {
    let mut eng = Engine::new();
    loop {
        let kd = current_kd(&app);
        if !kd.enabled {
            if !eng.spotter.is_null() || eng.capture.is_some() || !eng.stream.is_null() {
                eng.shutdown();
                crate::error::silent_log("[kws] 关键词检测已关闭，释放模型与麦克风");
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let entries = usable_entries(&kd);
        if entries.is_empty() {
            if !eng.stream.is_null() || eng.capture.is_some() {
                eng.reset_stream();
                eng.stop_capture();
            }
            std::thread::sleep(Duration::from_millis(800));
            continue;
        }
        // 1) 模型（首次或关闭后重新开启才会加载）
        if eng.spotter.is_null() {
            match locate_model_dir().and_then(|d| create_spotter(&d)) {
                Ok(s) => {
                    eng.spotter = s;
                    crate::error::silent_log("[kws] sherpa-onnx 关键词模型已加载");
                }
                Err(e) => {
                    eng.note_err(&format!("模型不可用: {}", e));
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
            }
        }
        // 2) 关键词流（词表或灵敏度变化时重建，不重载模型）
        let payload = keywords_payload(&entries, kd.sensitivity);
        if eng.sig != payload || eng.stream.is_null() {
            eng.reset_stream();
            let (s, sig) = create_stream(eng.spotter, &entries, kd.sensitivity);
            if s.is_null() {
                eng.note_err("创建关键词流失败（检查词条音素是否为模型支持）");
                eng.stop_capture();
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            eng.stream = s;
            eng.sig = sig;
            crate::error::silent_log(&format!("[kws] 关键词流已生效（{} 个词条）", entries.len()));
        }
        // 3) 麦克风采集
        if eng.capture.is_none() {
            match (crate::capture::find_microphone(), crate::capture::find_ffmpeg()) {
                (Some(mic), Some(ff)) => match start_capture(&mic, &ff) {
                    Ok(c) => {
                        eng.capture = Some(c);
                        crate::error::silent_log(&format!("[kws] 麦克风采集已启动（{}）", mic));
                    }
                    Err(e) => {
                        eng.note_err(&e);
                        std::thread::sleep(Duration::from_secs(3));
                        continue;
                    }
                },
                (m, f) => {
                    eng.note_err(&format!(
                        "无法启动采集：麦克风={} ffmpeg={}",
                        m.is_some(),
                        f.is_some()
                    ));
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
            }
        }
        // 4) 取一块 100ms 音频并喂给检测器；超时用于尽快感知设置变化
        let msg = eng
            .capture
            .as_ref()
            .map(|c| c.rx.recv_timeout(Duration::from_millis(300)));
        match msg {
            Some(Ok(samples)) => feed_chunk(&app, &mut eng, &samples, &kd),
            Some(Err(RecvTimeoutError::Timeout)) => {}
            Some(Err(RecvTimeoutError::Disconnected)) | None => {
                crate::error::silent_log("[kws] 麦克风采集进程已退出，稍后自动重启");
                eng.stop_capture();
                std::thread::sleep(Duration::from_millis(600));
            }
        }
    }
}
