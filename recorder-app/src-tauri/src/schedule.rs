use chrono::{Datelike, Timelike};
use crate::config;
use crate::record;
use crate::AppState;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager, State};

fn hhmm_to_min(s: &str) -> Option<u32> {
    let mut it = s.split(':');
    let h: u32 = it.next()?.trim().parse().ok()?;
    let m: u32 = it.next()?.trim().parse().ok()?;
    if h > 23 || m > 59 { return None; }
    Some(h * 60 + m)
}

/// 找到当前时刻命中的已启用定时规则的规则键
fn matched_rule(settings: &config::Settings, now_min: u32, dow: u32) -> Option<String> {
    if !settings.schedule_enabled { return None; }
    for (idx, rule) in settings.schedule_rules.iter().enumerate().filter(|(_, r)| r.enabled) {
        if rule.unit == "week" && !rule.weekdays.contains(&dow) { continue; }
        let start = match hhmm_to_min(&rule.start) { Some(v) => v, None => continue };
        let end = match hhmm_to_min(&rule.end) { Some(v) => v, None => continue };
        if end <= start || now_min < start || now_min >= end { continue; }
        return Some(if rule.id.is_empty() { format!("auto-{}", idx) } else { rule.id.clone() });
    }
    None
}

/// 普通录制是否允许执行：启用定时规则后，仅在命中时间段且当天尚未触发时放行。
/// 时间段外不自动录制；后台「立即记录」触发文件不受此限制。
pub fn normal_allowed(settings: &config::Settings) -> bool {
    if !settings.schedule_enabled || !settings.schedule_rules.iter().any(|r| r.enabled) {
        return true;
    }
    let now = chrono::Local::now();
    let today = now.format("%Y%m%d").to_string();
    let now_min = now.hour() * 60 + now.minute();
    let dow = now.weekday().num_days_from_monday() + 1;
    let rule_key = match matched_rule(settings, now_min, dow) {
        Some(k) => k,
        None => return false,
    };
    let state_map = config::load_schedule_state();
    !state_map.get(&rule_key).map(|s| s == &today).unwrap_or(false)
}

/// 每秒检查一次后台下发的定时录制规则。程序界面不显示任何变化，全部静默执行。
pub async fn tick(app: &AppHandle, state: &State<'_, AppState>) {
    if state.perf_paused.load(Ordering::SeqCst) { return; }
    let settings = state.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !settings.record_enabled || !settings.schedule_enabled || settings.schedule_rules.is_empty() { return; }
    if state.busy.load(Ordering::SeqCst) { return; }

    let now = chrono::Local::now();
    let today = now.format("%Y%m%d").to_string();
    let now_min = now.hour() * 60 + now.minute();
    let dow = now.weekday().num_days_from_monday() + 1; // 1=周一 … 7=周日
    let mut state_map = config::load_schedule_state();

    for (idx, rule) in settings.schedule_rules.iter().enumerate().filter(|(_, r)| r.enabled) {
        let rule_key = if rule.id.is_empty() { format!("auto-{}", idx) } else { rule.id.clone() };
        if rule.unit == "week" && !rule.weekdays.contains(&dow) { continue; }
        let start = match hhmm_to_min(&rule.start) { Some(v) => v, None => continue };
        let end = match hhmm_to_min(&rule.end) { Some(v) => v, None => continue };
        if end <= start || now_min < start || now_min >= end { continue; }
        // 时间段内任意时刻都可触发（含上课后才开机的补录），一天每条规则只录一次

        let key = today.clone();
        if state_map.get(&rule_key).map(|s| s == &key).unwrap_or(false) { continue; }

        // 先拿到 busy 令牌，再落盘日期：
        // 若此时设备正在录制，跳过且不写日期，下一次 tick 还能补触发；
        // 令牌随独立录制任务转移，任务结束（含 panic）自动复位，后台循环绝不等待录制。
        let token = match crate::BusyToken::try_new(app) {
            Some(t) => t,
            None => continue,
        };

        // 落盘日期，避免程序崩溃或重启后同一天重复录制
        state_map.insert(rule_key.clone(), key);
        if let Err(e) = config::save_schedule_state(&state_map) {
            crate::error::silent_log(&format!("定时录制状态保存失败: {}", e));
        }

        // 单次最长 4 小时，防止误配置整天录制把设备拖垮
        let duration_sec = end.saturating_sub(now_min).min(240) * 60;
        // 每 10 分钟为一段：录完立即上传并写记录，再从下一段重新开始录。
        // 避免长时间单个 ffmpeg 进程与超大文件带来的设备/网络压力；后台按 session_key 合并展示与下载。
        const SEGMENT_SEC: u32 = 600;
        let total = ((duration_sec.max(1) + SEGMENT_SEC - 1) / SEGMENT_SEC).max(1);
        let session_key = format!("{}-{}-{}", state.device_id, today, rule_key);
        let screenshot = rule.screenshot;
        let screen_video = rule.screen_video;
        let camera_photo = rule.camera_photo;
        let camera_video = rule.camera_video;
        let every = rule.interval_min.max(1) * 60;
        let rule_id = rule.id.clone();
        crate::error::trace("schedule", &format!(
            "触发规则 {}（{}–{}），共 {} 段 × 最长 {} 秒（session={}），截图={} 屏幕录像={} 摄像头拍照={} 摄像头录像={} 采集间隔={}s",
            rule_key, rule.start, rule.end, total, SEGMENT_SEC, session_key, screenshot, screen_video,
            camera_photo, camera_video, every
        ));
        let rec_app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _token = token;
            let st = rec_app.state::<AppState>();
            for i in 0..total {
                // 后台总开关关闭或性能保护暂停时，停止后续分片
                let enabled = st.settings.lock().map(|g| g.record_enabled).unwrap_or(true);
                if !enabled || st.perf_paused.load(Ordering::SeqCst) {
                    crate::error::silent_log(&format!("[schedule] 分片 {}/{} 前停止（总开关关闭或性能保护）", i + 1, total));
                    break;
                }
                let seg_dur = (duration_sec.max(1) - i * SEGMENT_SEC).min(SEGMENT_SEC).max(1);
                let options = record::RecordOptions {
                    screenshot,
                    screen_video,
                    camera_photo,
                    camera_video,
                    video_seconds: seg_dur,
                    duration_sec: seg_dur,
                    capture_every_sec: every,
                    source: "schedule".into(),
                    rule_id: rule_id.clone(),
                    keyword: String::new(),
                    session_key: session_key.clone(),
                    segment_index: i + 1,
                    segment_total: total,
                    segment_offset_sec: i * SEGMENT_SEC,
                };
                crate::error::trace("schedule", &format!(
                    "分片 {}/{} 开始，录制 {} 秒，ts_offset={}s", i + 1, total, seg_dur, options.segment_offset_sec
                ));
                if let Err(e) = record::do_record_with_options(&rec_app, &st, options).await {
                    crate::error::report(&st, "schedule", &e);
                    break; // 单段失败即停止，避免连续失败刷屏
                }
            }
        });
        break; // 一秒最多执行一条规则，避免多规则叠加拖慢电脑
    }
}
