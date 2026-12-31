use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

pub const SB: &str = "https://znqiksqldqthcnlbrwzi.supabase.co";
pub const KEY: &str = "sb_publishable_6xDYfTT4kSIpa5uzxO3WVg_UdTHsCyg";
/// 旧版全局共享令牌（仅保留用于兼容，不再用于新上传）
pub const UPLOAD_TOKEN: &str = "lyx-recorder-2026";

/// 设备级凭证：由设备 ID 与固定盐派生，每台设备不同，避免一个安装包泄露波及全部设备。
/// 与 Edge Function recorder-upload / recorder-settings 中 device_token() 算法完全一致。
pub fn device_token(device_id: &str) -> String {
    fn fnv1a(input: &str) -> u64 {
        let mut h = 0xcbf29ce484222325u64;
        for b in input.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }
    let a = fnv1a(&format!("crs-v2::{}::{}", device_id, UPLOAD_TOKEN));
    let b = fnv1a(&format!("{:016x}::salt::{}", a, device_id));
    format!("crs2-{:016x}{:016x}", a, b)
}
pub const APP_VER: &str = "1.1.3";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub index: i32,
    /// 摄像头开关：默认开启；关闭后抓拍与录像都会跳过该路
    #[serde(default = "def_true")]
    pub enabled: bool,
}

/// 管理员后台下发的定时录制规则
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRule {
    #[serde(default)]
    pub id: String,
    #[serde(default = "def_true")]
    pub enabled: bool,
    /// day=每天；week=每周指定星期
    #[serde(default = "def_unit")]
    pub unit: String,
    /// 1=周一 … 7=周日（unit=week 时有效）
    #[serde(default)]
    pub weekdays: Vec<u32>,
    #[serde(default = "def_start")]
    pub start: String,
    #[serde(default = "def_end")]
    pub end: String,
    #[serde(default = "def_interval")]
    pub interval_min: u32,
    #[serde(default = "def_video_sec")]
    pub video_seconds: u32,
    #[serde(default = "def_true")]
    pub screenshot: bool,
    #[serde(default = "def_false")]
    pub screen_video: bool,
    #[serde(default = "def_true")]
    pub camera_photo: bool,
    #[serde(default = "def_false")]
    pub camera_video: bool,
    #[serde(default)]
    pub note: String,
}

/// 性能保护阈值（后台可配置）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerfGuard {
    #[serde(default = "def_true")]
    pub enabled: bool,
    #[serde(default = "def_cpu_threshold")]
    pub cpu_threshold: u32,
    #[serde(default = "def_mem_threshold")]
    pub mem_threshold: u32,
    #[serde(default = "def_check_sec")]
    pub check_sec: u32,
    #[serde(default = "def_resume_sec")]
    pub resume_sec: u32,
}

/// 智能截图（高级）：事件驱动采样 + 变化完成帧 + 关键帧分类
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AutoCapture {
    #[serde(default = "def_false")]
    pub enabled: bool,
    /// 画面变化像素占比阈值（%），触发后进入高频追踪
    #[serde(default = "def_auto_threshold")]
    pub threshold: u32,
    /// 两次截图之间的冷却期（秒）
    #[serde(default = "def_auto_cooldown")]
    pub cooldown_sec: u32,
    /// 静止时的采样间隔（秒）
    #[serde(default = "def_auto_sample")]
    pub sample_sec: u32,
    /// 每小时最多截图数，防止异常时占满磁盘
    #[serde(default = "def_auto_max")]
    pub max_per_hour: u32,
    /// 单像素 RGB 差值超过该值才算“变化”
    #[serde(default = "def_auto_tolerance")]
    pub pixel_tolerance: u32,
    /// 检测到变化后的高频采样间隔（毫秒）
    #[serde(default = "def_auto_active_ms")]
    pub active_sample_ms: u32,
    /// 高频模式最长持续时间（秒），期间没有新变化则回落静止
    #[serde(default = "def_auto_active_hold")]
    pub active_hold_sec: u32,
    /// 稳定确认帧数：连续 N 帧无变化才保存“变化完成”的帧
    #[serde(default = "def_auto_stable")]
    pub stable_frames: u32,
    /// 关键帧分类模式：off / basic / full
    #[serde(default = "def_auto_keyframe")]
    pub keyframe_mode: String,
    /// 整屏替换判定比例（%），超过则记为翻页/换页
    #[serde(default = "def_auto_replace")]
    pub replace_ratio: u32,
    /// 是否检测长距离平移
    #[serde(default = "def_auto_pan")]
    pub pan_detect: bool,
    /// 最小变化区域（%），低于此值视为鼠标指针等微小抖动
    #[serde(default = "def_auto_min_area")]
    pub min_change_area: u32,
}

/// 时间戳叠加：录制时把走动的时钟画到录屏/摄像头视频左上角（像监控计时）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimestampOverlay {
    #[serde(default = "def_true")]
    pub enabled: bool,
    /// 预设方案：classic(白字黑底) / monitor(绿字黑底) / minimal(纯白字) / date(日期+时间)
    #[serde(default = "def_ts_style")]
    pub style: String,
    /// 位置：tl 左上 / tr 右上 / bl 左下 / br 右下
    #[serde(default = "def_ts_pos")]
    pub position: String,
    /// 字号 12-72
    #[serde(default = "def_ts_size")]
    pub font_size: u32,
    /// 字体颜色：white/black/green/red/yellow/cyan
    #[serde(default = "def_ts_color")]
    pub color: String,
}
fn def_ts_style() -> String { "classic".into() }
fn def_ts_pos() -> String { "tl".into() }
fn def_ts_size() -> u32 { 24 }
fn def_ts_color() -> String { "white".into() }
impl Default for TimestampOverlay {
    fn default() -> Self {
        TimestampOverlay {
            enabled: true,
            style: def_ts_style(),
            position: def_ts_pos(),
            font_size: def_ts_size(),
            color: def_ts_color(),
        }
    }
}

/// 系统音量（录屏混入系统声；摄像头视频只保留麦克风）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SystemAudio {
    /// 默认开启：录屏文件 = 麦克风 + 系统声；摄像头视频只有麦克风
    #[serde(default = "def_true")]
    pub enabled: bool,
    /// 系统混音设备名（dshow audio）。留空=自动检测 Stereo Mix / 虚拟音频等
    #[serde(default)]
    pub device: String,
}
impl Default for SystemAudio {
    fn default() -> Self { SystemAudio { enabled: true, device: String::new() } }
}

/// 高级文件设置：勾选格式的新/变动文件自动上传，默认全选常用课件与媒体格式
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileAuto {
    #[serde(default = "def_true")]
    pub enabled: bool,
    #[serde(default = "def_auto_formats")]
    pub formats: Vec<String>,
    #[serde(default = "def_keep_days")]
    pub keep_days: u32,
}
/// 默认不勾选任何格式，由管理员在后台按需选择后才自动上传
fn def_auto_formats() -> Vec<String> { Vec::new() }
fn def_keep_days() -> u32 { 7 }
impl Default for FileAuto {
    fn default() -> Self { FileAuto { enabled: true, formats: def_auto_formats(), keep_days: 7 } }
}

/// 语音关键词检测：单个词条（可绑定多个动作）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KeywordEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub word: String,
    #[serde(default = "def_true")]
    pub enabled: bool,
    #[serde(default)]
    pub actions: Vec<String>,
    /// 后台页面（pinyin-pro）预生成的 sherpa ppinyin 音素串，如 "k āi sh ǐ l ù zh ì"
    #[serde(default)]
    pub phonetic: String,
}
impl Default for KeywordEntry {
    fn default() -> Self {
        KeywordEntry { id: String::new(), word: String::new(), enabled: true, actions: Vec::new(), phonetic: String::new() }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum KeywordRaw {
    Word(String),
    Entry(KeywordEntry),
}

fn de_kw_words<'de, D>(d: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<KeywordRaw>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .map(|x| match x {
            KeywordRaw::Word(w) => w,
            KeywordRaw::Entry(e) => e.word,
        })
        .filter(|w| !w.trim().is_empty())
        .collect())
}

fn def_cooldown_sec() -> u32 { 3 }
fn def_sensitivity() -> u32 { 50 }

/// 语音关键词检测（仅后台配置，程序界面不显示；默认关闭）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KeywordDetect {
    #[serde(default)]
    pub enabled: bool,
    /// 同一关键词再次命中时的最小间隔（秒）
    #[serde(default = "def_cooldown_sec")]
    pub cooldown_sec: u32,
    /// 灵敏度 0~100：越高越灵敏（阈值越低，更容易触发，可能误触发）；越低越严格
    #[serde(default = "def_sensitivity")]
    pub sensitivity: u32,
    /// 旧版字段：仅启用词的纯字符串列表（v1.0.10 兼容；新版以 entries 为准）
    #[serde(default, deserialize_with = "de_kw_words")]
    pub keywords: Vec<String>,
    /// 新版结构化词条：含启用开关、多个动作与 pinyin 音素
    #[serde(default)]
    pub entries: Vec<KeywordEntry>,
}

impl KeywordDetect {
    /// 统一取词条：entries 优先；entries 为空时回退旧版 keywords（无 phonetic，无法检测，仅保证解析兼容）
    pub fn effective_entries(&self) -> Vec<KeywordEntry> {
        if !self.entries.is_empty() {
            self.entries.clone()
        } else {
            self.keywords
                .iter()
                .map(|w| KeywordEntry {
                    id: String::new(),
                    word: w.clone(),
                    enabled: true,
                    actions: Vec::new(),
                    phonetic: String::new(),
                })
                .collect()
        }
    }
}

impl Default for KeywordDetect {
    fn default() -> Self {
        KeywordDetect { enabled: false, cooldown_sec: 3, sensitivity: 50, keywords: Vec::new(), entries: Vec::new() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default = "def_interval")]
    pub interval_min: u32,
    #[serde(default = "def_true")]
    pub video_enabled: bool,
    #[serde(default = "def_video_sec")]
    pub video_seconds: u32,
    #[serde(default)]
    pub cameras: Vec<CameraInfo>,
    #[serde(default = "def_true")]
    pub local_save: bool,
    /// 后台下发的「立即记录」指令计数：递增即触发一次记录（设备端只读取，不主动修改）
    #[serde(rename = "record_cmd", default)]
    pub record_cmd: i64,
    /// 记录总开关：关闭后不记录也不上传（后台可远程切换，实时同步）
    #[serde(default = "def_true")]
    pub record_enabled: bool,
    /// 后台下发的「删除本地文件」指令（JSON 字符串，含 id 防重复）
    #[serde(rename = "delete_cmd", default)]
    pub delete_cmd: String,
    /// 后台「禁用此设备」：一旦为 true，设备端立即退出进程并移除托盘
    #[serde(default)]
    pub device_disabled: bool,
    /// 后台下发的「立即执行设备检测」指令计数：递增即触发一次检测
    #[serde(rename = "diag_cmd", default)]
    pub diag_cmd: i64,
    /// 云端已确认执行到的指令基线（由设备执行后回写，防止离线指令漏执行/重复执行）
    #[serde(rename = "record_cmd_ack", default)]
    pub record_cmd_ack: i64,
    #[serde(rename = "diag_cmd_ack", default)]
    pub diag_cmd_ack: i64,
    #[serde(rename = "delete_cmd_ack", default)]
    pub delete_cmd_ack: String,
    /// 后台下发的「取回指定文件」指令（JSON：{id,path,transferId,keepPolicy}）
    #[serde(rename = "file_cmd", default)]
    pub file_cmd: String,
    #[serde(rename = "file_cmd_ack", default)]
    pub file_cmd_ack: String,
    /// 后台下发的「立即刷新文件清单」指令计数
    #[serde(rename = "scan_cmd", default)]
    pub scan_cmd: i64,
    #[serde(rename = "scan_cmd_ack", default)]
    pub scan_cmd_ack: i64,
    /// 后台下发的「远程更新」唯一指令 id（非空且与设备已处理的 id 不同即触发升级检查）
    #[serde(rename = "update_cmd", default)]
    pub update_cmd: String,
    /// 高级文件设置：勾选格式的新/变动文件自动上传（仅后台配置，程序界面不显示）
    #[serde(default)]
    pub file_auto: FileAuto,
    /// 高级功能：定时录制（仅后台配置，程序界面不显示）
    #[serde(default)]
    pub schedule_enabled: bool,
    #[serde(default)]
    pub schedule_rules: Vec<ScheduleRule>,
    /// 性能保护：CPU/内存过高时暂停所有录制
    #[serde(default)]
    pub perf_guard: PerfGuard,
    /// 智能截图（仅后台配置，程序界面不显示）
    #[serde(default)]
    pub auto_capture: AutoCapture,
    /// 时间戳叠加（仅后台配置，程序界面不显示）
    #[serde(default)]
    pub timestamp_overlay: TimestampOverlay,
    /// 系统音量（仅后台配置，程序界面不显示）
    #[serde(default)]
    pub system_audio: SystemAudio,
    /// 程序无操作若干秒后自动隐藏回托盘；关闭开关则永久不自动隐藏
    #[serde(default = "def_true")]
    pub auto_hide_enabled: bool,
    #[serde(default = "def_auto_hide_sec")]
    pub auto_hide_sec: u32,
    /// 托盘显示开关：关闭则立刻隐藏托盘图标，开启则立刻显示
    #[serde(default = "def_true")]
    pub tray_visible: bool,
    /// 语音关键词检测（仅后台配置）：默认关闭；开启后可配置多个中文关键词
    #[serde(default)]
    pub keyword_detect: KeywordDetect,
}
/// 本地界面可编辑的基础设置（不含后台下发的高级配置与指令/ACK）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LocalSettingsPatch {
    #[serde(default)]
    pub interval_min: Option<u32>,
    #[serde(default)]
    pub video_enabled: Option<bool>,
    #[serde(default)]
    pub video_seconds: Option<u32>,
    #[serde(default)]
    pub local_save: Option<bool>,
    #[serde(default)]
    pub record_enabled: Option<bool>,
}

impl LocalSettingsPatch {
    pub fn apply_to(&self, s: &mut Settings) {
        if let Some(v) = self.interval_min { s.interval_min = v.clamp(1, 120); }
        if let Some(v) = self.video_enabled { s.video_enabled = v; }
        if let Some(v) = self.video_seconds { s.video_seconds = v.clamp(1, 600); }
        if let Some(v) = self.local_save { s.local_save = v; }
        if let Some(v) = self.record_enabled { s.record_enabled = v; }
    }
}

fn def_interval() -> u32 { 10 }
fn def_true() -> bool { true }
fn def_false() -> bool { false }
fn def_video_sec() -> u32 { 10 }
fn def_unit() -> String { "day".into() }
fn def_start() -> String { "08:00".into() }
fn def_end() -> String { "09:00".into() }
fn def_cpu_threshold() -> u32 { 90 }
fn def_mem_threshold() -> u32 { 90 }
fn def_check_sec() -> u32 { 10 }
fn def_resume_sec() -> u32 { 30 }
fn def_auto_threshold() -> u32 { 12 }
fn def_auto_cooldown() -> u32 { 30 }
fn def_auto_sample() -> u32 { 5 }
fn def_auto_max() -> u32 { 120 }
fn def_auto_tolerance() -> u32 { 24 }
fn def_auto_active_ms() -> u32 { 500 }
fn def_auto_active_hold() -> u32 { 8 }
fn def_auto_stable() -> u32 { 2 }
fn def_auto_keyframe() -> String { "basic".to_string() }
fn def_auto_replace() -> u32 { 70 }
fn def_auto_pan() -> bool { true }
fn def_auto_min_area() -> u32 { 2 }
fn def_auto_hide_sec() -> u32 { 5 }
impl Default for Settings {
    fn default() -> Self {
        Settings {
            interval_min: 10,
            video_enabled: true,
            video_seconds: 10,
            cameras: vec![],
            local_save: true,
            record_cmd: 0,
            record_enabled: true,
            delete_cmd: String::new(),
            device_disabled: false,
            diag_cmd: 0,
            record_cmd_ack: 0,
            diag_cmd_ack: 0,
            delete_cmd_ack: String::new(),
            file_cmd: String::new(),
            file_cmd_ack: String::new(),
            scan_cmd: 0,
            scan_cmd_ack: 0,
            update_cmd: String::new(),
            file_auto: FileAuto::default(),
            schedule_enabled: false,
            schedule_rules: vec![],
            perf_guard: PerfGuard::default(),
            auto_capture: AutoCapture::default(),
            timestamp_overlay: TimestampOverlay::default(),
            system_audio: SystemAudio::default(),
            auto_hide_enabled: true,
            auto_hide_sec: 5,
            tray_visible: true,
            keyword_detect: KeywordDetect::default(),
        }
    }
}
impl Default for AutoCapture {
    fn default() -> Self {
        AutoCapture {
            enabled: false,
            threshold: def_auto_threshold(),
            cooldown_sec: def_auto_cooldown(),
            sample_sec: def_auto_sample(),
            max_per_hour: def_auto_max(),
            pixel_tolerance: def_auto_tolerance(),
            active_sample_ms: def_auto_active_ms(),
            active_hold_sec: def_auto_active_hold(),
            stable_frames: def_auto_stable(),
            keyframe_mode: def_auto_keyframe(),
            replace_ratio: def_auto_replace(),
            pan_detect: def_auto_pan(),
            min_change_area: def_auto_min_area(),
        }
    }
}
impl Default for PerfGuard {
    fn default() -> Self {
        PerfGuard {
            enabled: true,
            cpu_threshold: def_cpu_threshold(),
            mem_threshold: def_mem_threshold(),
            check_sec: def_check_sec(),
            resume_sec: def_resume_sec(),
        }
    }
}

/// 持久化的当日统计（今日记录数 + 上次记录时间），存 %APPDATA%\ClassRecorder\stats.json
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DailyStats {
    #[serde(default)]
    pub day: String,          // YYYYMMDD，用来判断跨天重置
    #[serde(default)]
    pub today_count: u32,
    #[serde(default)]
    pub last_record: String,  // HH:MM:SS
}
pub fn load_stats() -> DailyStats {
    let f = app_dir().join("stats.json");
    if let Ok(s) = fs::read_to_string(&f) {
        if let Ok(st) = serde_json::from_str::<DailyStats>(&s) { return st; }
    }
    DailyStats::default()
}
/// 原子写：先写同目录临时文件再 rename，避免进程崩溃把配置截断成半截 JSON
pub fn atomic_write(path: &std::path::Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() { fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    fs::write(&tmp, content).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

pub fn save_stats(st: &DailyStats) -> Result<(), String> {
    atomic_write(&app_dir().join("stats.json"), &serde_json::to_string_pretty(st).map_err(|e| e.to_string())?)
}

pub fn app_dir() -> PathBuf {
    // 本地配置存 %APPDATA%\ClassRecorder\
    let base = std::env::var("APPDATA").unwrap_or_else(|_| "C:\\".into());
    PathBuf::from(base).join("ClassRecorder")
}

/// 启动时清理超过 24 小时的录制/检测临时目录，避免崩溃或强关后永久残留
pub fn cleanup_stale_temp() {
    let dir = std::env::temp_dir();
    let Ok(rd) = fs::read_dir(&dir) else { return; };
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 3600);
    for e in rd.filter_map(|e| e.ok()) {
        let name = e.file_name().to_string_lossy().to_string();
        if !(name.starts_with("classrec-") || name.starts_with("classrec-auto-") || name.starts_with("crs_auto_") || name.starts_with("crs_diag_")) {
            continue;
        }
        let p = e.path();
        let stale = e.metadata().ok()
            .and_then(|m| m.modified().ok())
            .map(|t| t < cutoff)
            .unwrap_or(false);
        if stale {
            if p.is_dir() { let _ = fs::remove_dir_all(&p); }
            else { let _ = fs::remove_file(&p); }
        }
    }
}

/// 触发文件：存在即表示请求立即记录一次（自动化测试/外部调用用）
pub fn trigger_flag() -> PathBuf {
    app_dir().join("record_now.flag")
}

/// 上传失败队列目录：每条失败记录一个 .zip + 一个同名 .json 元数据
pub fn pending_dir() -> Result<PathBuf, String> {
    let p = app_dir().join("pending");
    fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    Ok(p)
}

/// 定时录制状态：rule id -> 上次执行的分钟槽 YYYYMMDD-HHMM，防止重启后重复录制
pub fn load_schedule_state() -> HashMap<String, String> {
    let f = app_dir().join("schedule_state.json");
    if let Ok(s) = fs::read_to_string(&f) {
        if let Ok(m) = serde_json::from_str::<HashMap<String, String>>(&s) { return m; }
    }
    HashMap::new()
}

pub fn save_schedule_state(m: &HashMap<String, String>) -> Result<(), String> {
    atomic_write(&app_dir().join("schedule_state.json"), &serde_json::to_string_pretty(m).map_err(|e| e.to_string())?)
}

/// 定时录制压缩工作目录
pub fn compress_dir() -> Result<PathBuf, String> {
    let p = app_dir().join("compress");
    fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    Ok(p)
}

/// 生成硬件级稳定设备 ID：冰点还原会回滚本地文件，但 SMBIOS UUID / 主板 / CPU 不会变。
/// 优先使用 SMBIOS UUID；不可用时用主板序列号 + CPU ID + MAC 的稳定哈希。
pub fn get_or_create_device_id() -> String {
    let dir = app_dir();
    let _ = fs::create_dir_all(&dir);
    let f = dir.join("device_id.txt");

    if let Some(hw) = hardware_device_id() {
        let id = format!("rec-hw-{}", sanitize_id(&hw));
        let _ = fs::write(&f, &id);
        return id;
    }

    // 硬件信息不可用才退回随机 UUID（极少数虚拟机/权限受限环境）
    if let Ok(s) = fs::read_to_string(&f) {
        let id = s.trim().to_string();
        if !id.is_empty() { return id; }
    }
    let id = format!("rec-{}", uuid::Uuid::new_v4());
    let _ = fs::write(&f, &id);
    id
}

fn hardware_device_id() -> Option<String> {
    let ps = r#"
[Console]::OutputEncoding=[System.Text.Encoding]::ASCII
$ErrorActionPreference='SilentlyContinue'
$u=(Get-CimInstance Win32_ComputerSystemProduct).UUID
if($u -and $u -notmatch '^0+$' -and $u -ne 'FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF'){ $u; exit }
$b=(Get-CimInstance Win32_BaseBoard).SerialNumber
$c=(Get-CimInstance Win32_Processor).ProcessorId
$m=(Get-CimInstance Win32_NetworkAdapterConfiguration | Where-Object {$_.MACAddress} | Select-Object -First 1).MACAddress
"$b|$c|$m"
"#;
    powershell_hidden(ps).filter(|s| !s.trim().is_empty())
}

fn powershell_hidden(script: &str) -> Option<String> {
    let mut c = Command::new("powershell.exe");
    c.arg("-NoProfile").arg("-NonInteractive").arg("-Command").arg(script);
    crate::capture::hide_window(&mut c);
    // 硬件 ID 获取必须有超时，否则 PowerShell 被安全策略挂起会卡死启动流程
    let o = crate::capture::run_with_timeout(&mut c, std::time::Duration::from_secs(10)).ok()?;
    if !o.status.success() { return None; }
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn sanitize_id(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if s.len() > 40 { s.truncate(40); }
    if s.is_empty() {
        // FNV-1a 64 位兜底，保证原始串为空时也有稳定短 ID
        let mut h = 0xcbf29ce484222325u64;
        for b in raw.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        s = format!("{:016x}", h);
    }
    s
}

pub fn load_local() -> Settings {
    let f = app_dir().join("settings.json");
    if let Ok(s) = fs::read_to_string(&f) {
        if let Ok(cfg) = serde_json::from_str::<Settings>(&s) { return cfg; }
    }
    Settings::default()
}

pub fn save_local(s: &Settings) -> Result<(), String> {
    atomic_write(&app_dir().join("settings.json"), &serde_json::to_string_pretty(s).map_err(|e| e.to_string())?)
}

/// 本地保存根目录列表（优先 C:\ClassRecorder，降级 %LOCALAPPDATA%\ClassRecorder）。
/// 统一供落盘、历史列表、删除与打开文件夹使用，避免路径不一致。
pub fn save_roots() -> Vec<PathBuf> {
    let mut v = vec![PathBuf::from("C:\\ClassRecorder")];
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("ClassRecorder");
        if !v.contains(&p) { v.push(p); }
    }
    v
}

/// 本地落盘目录：优先 C:\ClassRecorder；无权限则降级到 %LOCALAPPDATA%\ClassRecorder。
/// 两个都失败才返回 Err（调用方静默记一条报错）。
pub fn local_save_dir(date: &str) -> Result<PathBuf, String> {
    let candidates: Vec<PathBuf> = save_roots().into_iter().map(|r| r.join(date)).collect();
    let mut last_err = String::new();
    for p in candidates {
        match fs::create_dir_all(&p) {
            Ok(_) => {
                // 真正验证可写（目录存在但只读时 create_dir_all 仍成功）
                let probe = p.join(".crs_write_probe");
                if fs::write(&probe, b"ok").is_ok() {
                    let _ = fs::remove_file(&probe);
                    return Ok(p);
                }
                last_err = "目录不可写".into();
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("C盘与用户目录均不可写: {}", last_err))
}

/// 智能截图本地目录：优先 C:\ClassRecorder\AutoCapture，失败降级到用户目录
pub fn local_auto_dir(date: &str) -> Result<PathBuf, String> {
    let candidates: Vec<PathBuf> = save_roots().into_iter()
        .map(|r| r.join("AutoCapture").join(date)).collect();
    let mut last_err = String::new();
    for p in candidates {
        match fs::create_dir_all(&p) {
            Ok(_) => {
                let probe = p.join(".crs_write_probe");
                if fs::write(&probe, b"ok").is_ok() {
                    let _ = fs::remove_file(&probe);
                    return Ok(p);
                }
                last_err = "目录不可写".into();
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("智能截图目录均不可写: {}", last_err))
}

pub fn machine_info() -> (String, String, String) {
    let hostname = std::env::var("COMPUTERNAME").unwrap_or_default();
    let os = std::env::var("OS").unwrap_or_else(|_| "Windows".into());
    let ip = crate::settings::local_ip();
    (hostname, ip, os)
}
