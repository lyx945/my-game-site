use crate::{capture, config, error, upload, AppState};
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::collections::HashSet;
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, State};
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

/// 单次录制的可选配置。普通记录保持原行为；定时录制由后台规则逐项指定。
#[derive(Debug, Clone)]
pub struct RecordOptions {
    pub screenshot: bool,
    pub screen_video: bool,
    pub camera_photo: bool,
    pub camera_video: bool,
    pub video_seconds: u32,
    /// 定时录制：整段时长（秒），普通记录为 0
    pub duration_sec: u32,
    /// 定时录制：截图/拍照间隔（秒），普通记录为 0
    pub capture_every_sec: u32,
    pub source: String,
    pub rule_id: String,
    /// 定时分片：同一场次的唯一标识，后台据此合并展示与下载
    pub session_key: String,
    pub segment_index: u32,
    pub segment_total: u32,
    /// 本段在整个场次中的起始秒，用于 TS 时间戳连续偏移
    pub segment_offset_sec: u32,
}

impl RecordOptions {
    pub fn from_settings(settings: &config::Settings) -> Self {
        RecordOptions {
            screenshot: true,
            screen_video: settings.video_enabled,
            camera_photo: true,
            camera_video: settings.video_enabled,
            video_seconds: settings.video_seconds,
            duration_sec: 0,
            capture_every_sec: 0,
            source: "normal".into(),
            rule_id: String::new(),
            session_key: String::new(),
            segment_index: 0,
            segment_total: 0,
            segment_offset_sec: 0,
        }
    }

    /// 关键词动作「仅截图」：只截屏上传一条轻量记录（不录像、不拍摄像头）
    pub fn screenshot_only() -> Self {
        RecordOptions {
            screenshot: true,
            screen_video: false,
            camera_photo: false,
            camera_video: false,
            video_seconds: 0,
            duration_sec: 0,
            capture_every_sec: 0,
            source: "keyword-screenshot".into(),
            rule_id: String::new(),
            session_key: String::new(),
            segment_index: 0,
            segment_total: 0,
            segment_offset_sec: 0,
        }
    }
}

pub async fn do_record(app: &AppHandle, s: &State<'_, AppState>) -> Result<serde_json::Value, String> {
    let options = {
        let g = s.settings.lock().unwrap_or_else(|e| e.into_inner());
        RecordOptions::from_settings(&g)
    };
    do_record_with_options(app, s, options).await
}

/// 录制实现（由调用方在独立任务中触发，绝不阻塞心跳与后台循环）
pub async fn do_record_with_options(
    app: &AppHandle,
    s: &State<'_, AppState>,
    options: RecordOptions,
) -> Result<serde_json::Value, String> {
    let now = chrono::Local::now();
    let stamp = now.format("%Y%m%d-%H%M%S").to_string();
    let date = now.format("%Y%m%d").to_string();
    let iso = now.to_rfc3339();
    let settings = s.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let device_id = s.device_id.clone();

    // 记录总开关：关闭后不采集、不落盘、不上传
    if !settings.record_enabled {
        return Ok(serde_json::json!({ "ok": true, "skipped": true, "msg": "记录总开关已关闭" }));
    }
    // 性能保护：CPU/内存过高时暂停所有录制任务（含定时、远程、普通）
    if s.perf_paused.load(std::sync::atomic::Ordering::SeqCst) {
        return Ok(serde_json::json!({ "ok": true, "skipped": true, "msg": "性能保护暂停中" }));
    }

    let tmp = std::env::temp_dir().join(format!("classrec-{}", stamp));
    let _ = std::fs::create_dir_all(&tmp);
    let mut notes: Vec<String> = vec![];
    let mut camera_count = 0i32;
    let mut has_video = false;

    // 摄像头列表：本地设置优先；为空则实时枚举并上报云端（后台可见）
    let all_cams = if settings.cameras.is_empty() {
        let detected = capture::list_cameras();
        let cc = detected.clone();
        let did = device_id.clone();
        tauri::async_runtime::spawn(async move {
            let _ = upload::report_cameras(&did, &cc).await;
        });
        detected
    } else { settings.cameras.clone() };
    let cams: Vec<config::CameraInfo> = all_cams.into_iter().filter(|c| c.enabled).collect();
    error::trace("record", &format!(
        "开始录制 stamp={} source={} rule_id={} screenshot={} screen_video={} camera_photo={} camera_video={} duration={}s video_seconds={}s cams={} timestamp={:?} system_audio={:?}",
        stamp, options.source, options.rule_id, options.screenshot, options.screen_video,
        options.camera_photo, options.camera_video, options.duration_sec, options.video_seconds,
        cams.len(), settings.timestamp_overlay, settings.system_audio
    ));

    let scheduled = options.source == "schedule" && options.duration_sec > 0;
    if scheduled {
        // 定时全程录制：视频从开始到结束连续录制；截图/拍照按间隔在录制期间多次采集
        let duration = options.duration_sec.max(1);
        let every = options.capture_every_sec.max(30);
        // 同步录制：屏幕 + 全部摄像头 + 麦克风由一次 ffmpeg 同时采集、同时输出，
        // 保证同时开始、时长一致、音频同源；时间戳按当前配置叠加。
        // 定时分片输出 MPEG-TS（不重编码、不额外压缩），后台按段序无损合并播放/下载。
        let is_segment = options.segment_total > 0;
        let ext = if is_segment { "ts" } else { "mp4" };
        let screen_out: Option<PathBuf> = if options.screen_video { Some(tmp.join(format!("screen-video.{}", ext))) } else { None };
        let cam_paths: Vec<PathBuf> = if options.camera_video {
            (0..cams.len()).map(|i| tmp.join(format!("camera-video-{}.{}", i + 1, ext))).collect()
        } else { vec![] };
        let sync_cams = cams.clone();
        let sync_out_screen = screen_out.clone();
        let sync_out_cams = cam_paths.clone();
        let sync_ts = settings.timestamp_overlay.clone();
        let sync_sys = settings.system_audio.clone();
        let seg_offset = options.segment_offset_sec;
        let sync_handle = thread::spawn(move || {
            capture::record_videos_sync(&sync_cams, sync_out_screen.as_ref().map(|v| v.as_path()), &sync_out_cams, duration, &sync_ts, &sync_sys, is_segment, seg_offset)
        });

        let start = Instant::now();
        let mut seq = 0u32;
        let mut failed_cams: HashSet<String> = HashSet::new();
        loop {
            if options.screenshot {
                let shot = tmp.join(format!("screenshot-{:03}.png", seq));
                match capture::screen_capture_powershell(&shot) {
                    Ok(_) => {}
                    Err(e) => { error::report(s, "capture", &e); notes.push("截图失败".into()); }
                }
            }
            if options.camera_photo {
                for (i, cam) in cams.iter().enumerate() {
                    let out = tmp.join(format!("camera-{}-{:03}.jpg", i + 1, seq));
                    match capture::camera_snapshot(cam, &out) {
                        Ok(_) => { camera_count += 1; failed_cams.remove(&cam.name); }
                        Err(e) => {
                            // 同一摄像头在本次录制中只上报一次错误，避免每 10 分钟刷屏
                            if failed_cams.insert(cam.name.clone()) {
                                error::report(s, "camera", &format!("{}: {}", cam.name, e));
                            } else {
                                error::silent_log(&format!("[camera] {} 持续不可用（已静默）: {}", cam.name, e));
                            }
                        }
                    }
                }
            }
            seq += 1;
            let elapsed = start.elapsed();
            if elapsed >= Duration::from_secs(duration as u64) { break; }
            let remain = Duration::from_secs(duration as u64) - elapsed;
            thread::sleep(remain.min(Duration::from_secs(every as u64)));
        }
        match sync_handle.join() {
            Ok(Ok(_)) => has_video = true,
            Ok(Err(e)) => {
                error::report(s, "video-sync", &e);
                // 超时说明 ffmpeg/采集设备已卡死：跳过逐路降级，避免再阻塞数小时并刷出更多报错
                if e.contains("超时") {
                    error::silent_log("[video-sync] 同步录像超时，跳过逐路降级录制");
                    notes.push("同步录像超时，已跳过降级".into());
                } else {
                    // 仅在明确参数/设备不支持时短时降级，最多 5 分钟
                    let fallback_sec = duration.min(300);
                    let fb_ts = if is_segment { Some(seg_offset) } else { None };
                    if let Some(ref sv) = screen_out {
                        match capture::screen_video(sv, fallback_sec, fb_ts) { Ok(_) => has_video = true, Err(e2) => error::report(s, "screen-video", &e2) }
                    }
                    if options.camera_video {
                        for (i, cam) in cams.iter().enumerate() {
                            let cv = tmp.join(format!("camera-video-{}.{}", i + 1, ext));
                            match capture::camera_video(cam, &cv, fallback_sec, fb_ts) { Ok(_) => has_video = true, Err(e2) => error::report(s, "camera-video", &e2) }
                        }
                    }
                }
            }
            Err(_) => error::report(s, "video-sync", "同步录像线程异常退出"),
        }
    } else {
        // 普通记录：保持原有行为不变
        if options.screenshot {
            let shot = tmp.join("screenshot.png");
            match capture::screen_capture_powershell(&shot) {
                Ok(_) => {}
                Err(e) => { error::report(s, "capture", &e); notes.push("截图失败".into()); }
            }
        }
        if options.camera_photo {
            for (i, cam) in cams.iter().enumerate() {
                let out = tmp.join(format!("camera-{}-{}.jpg", i + 1, sanitize(&cam.name)));
                match capture::camera_snapshot(cam, &out) {
                    Ok(_) => camera_count += 1,
                    Err(e) => error::report(s, "camera", &format!("{}: {}", cam.name, e)),
                }
            }
        }
        let sec = options.video_seconds.max(1);
        let screen_out: Option<PathBuf> = if options.screen_video { Some(tmp.join("screen-video.mp4")) } else { None };
        let cam_paths: Vec<PathBuf> = if options.camera_video {
            (0..cams.len()).map(|i| tmp.join(format!("camera-video-{}.mp4", i + 1))).collect()
        } else { vec![] };
        match capture::record_videos_sync(&cams, screen_out.as_ref().map(|v| v.as_path()), &cam_paths, sec, &settings.timestamp_overlay, &settings.system_audio, false, 0) {
            Ok(_) => has_video = true,
            Err(e) => {
                error::report(s, "video-sync", &e);
                // 超时不降级：设备/ffmpeg 已卡死，重复拉起只会再卡一轮
                if !e.contains("超时") {
                    if let Some(ref sv) = screen_out {
                        match capture::screen_video(sv, sec, None) { Ok(_) => has_video = true, Err(e2) => error::report(s, "video", &e2) }
                    }
                    if options.camera_video {
                        for (i, cam) in cams.iter().enumerate() {
                            let cv = tmp.join(format!("camera-video-{}.mp4", i + 1));
                            match capture::camera_video(cam, &cv, sec, None) { Ok(_) => has_video = true, Err(e2) => error::report(s, "video", &e2) }
                        }
                    }
                }
            }
        }
    }

    // 4) manifest.json
    let manifest = serde_json::json!({
        "recorded_at": iso,
        "device_id": device_id,
        "cameras": cams.iter().map(|c| serde_json::json!({
            "name": c.name, "width": c.width, "height": c.height
        })).collect::<Vec<_>>(),
        "camera_count": camera_count,
        "has_video": has_video,
        "source": options.source.clone(),
        "rule_id": options.rule_id.clone(),
        "session_key": options.session_key.clone(),
        "segment_index": options.segment_index,
        "segment_total": options.segment_total,
        "segment_offset_sec": options.segment_offset_sec,
        "options": serde_json::json!({
            "screenshot": options.screenshot,
            "screenVideo": options.screen_video,
            "cameraPhoto": options.camera_photo,
            "cameraVideo": options.camera_video,
            "videoSeconds": options.video_seconds,
            "durationSec": options.duration_sec,
            "captureEverySec": options.capture_every_sec,
        }),
        "notes": notes.clone(),
        "timestampOverlay": settings.timestamp_overlay,
        "systemAudio": settings.system_audio,
        "micDevice": capture::last_mic_device(),
    });
    if let Ok(mut f) = File::create(tmp.join("manifest.json")) {
        let _ = f.write_all(serde_json::to_string_pretty(&manifest).unwrap_or_default().as_bytes());
    }

    // 5) 上传前压缩：定时录制内容若超限，逐级压缩视频（普通记录不动）
    let mut compressed = false;
    if options.source == "schedule" && options.segment_total == 0 {
        // 分片录制单段仅 10 分钟且采用不重编码的 TS，无需压缩；仅旧版整段录制才走压缩兜底
        match upload::compress_files_if_needed(&tmp, &stamp) {
            Ok(did_compress) => {
                compressed = did_compress;
                if did_compress { notes.push("定时录制文件已压缩至上传上限内".into()); }
            }
            Err(e) => error::report(s, "compress", &e),
        }
    }

    // 5b) 原文件直存：云端保存 PNG/JPG/MP4/manifest，不再上传压缩包
    let mut files: Vec<(String, PathBuf)> = vec![];
    if let Ok(rd) = std::fs::read_dir(&tmp) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if !p.is_file() { continue; }
            let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
            if name.ends_with(".zip") { continue; }
            files.push((name, p));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let size: u64 = files.iter().filter_map(|(_, p)| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
    let storage_path = format!("{}/{}/{}", device_id, date, stamp);

    // 5c) 本地仍保留 zip，便于本地历史列表与下载（云端不存这个 zip）
    let zip_path = tmp.join(format!("{}.zip", stamp));
    if let Err(e) = zip_dir(&tmp, &zip_path, &stamp) {
        error::report(s, "zip", &e);
    }
    if settings.local_save {
        match config::local_save_dir(&date) {
            Ok(dir) => {
                if let Err(e) = std::fs::copy(&zip_path, dir.join(format!("{}.zip", stamp))) {
                    error::report(s, "local", &format!("C盘保存失败: {}", e));
                }
            }
            Err(e) => error::report(s, "local", &format!("C盘保存跳过: {}", e)),
        }
    }

    // 6) 上传原文件（失败先把原文件存进队列，后台循环自动重试）
    let mut storage_paths: Vec<String> = vec![];
    let upload_ok = match upload::upload_files(&device_id, &storage_path, &files).await {
        Ok(paths) => { storage_paths = paths; true }
        Err(e) => {
            let list = files.iter().map(|(n, p)| format!("{}({}B)", n, std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))).collect::<Vec<_>>().join(", ");
            error::report_ctx(s, "upload", &e, &format!(
                "source={} storage_path={} total_size={} bytes files=[{}]",
                options.source, storage_path, size, list
            ));
            notes.push("上传失败，已进入重试队列".into());
            false
        }
    };

    // 7) 写记录元数据（拿 id 用于重试成功后标记）
    let record_id = upload::insert_record_segment(
        &device_id, &iso, &storage_path, size, camera_count, has_video,
        upload_ok, &notes.join("; "),
        &options.session_key, options.segment_index, options.segment_total,
    ).await.unwrap_or(0);

    // 7b) 上传失败：把原文件复制到 %APPDATA%\ClassRecorder\pending\<id>\ 等待重试
    if !upload_ok {
        let item = upload::PendingItem {
            id: stamp.clone(),
            device_id: device_id.clone(),
            storage_path: storage_path.clone(),
            recorded_at: iso.clone(),
            size_bytes: size,
            camera_count,
            has_video,
            note: notes.join("; "),
            record_id: if record_id > 0 { Some(record_id) } else { None },
            attempts: 0,
            created_at: chrono::Local::now().to_rfc3339(),
            files: files.iter().map(|(n, _)| n.clone()).collect(),
            storage_paths,
        };
        if let Err(e) = upload::enqueue_failed_files(&item, &tmp) {
            error::report(s, "queue", &e);
        }
    }

    // 9) 更新内存状态并持久化（跨天自动清零今日计数，上次记录时间保留）
    let today = now.format("%Y%m%d").to_string();
    let last_time = now.format("%H:%M:%S").to_string();
    {
        let mut day = s.stats_day.lock().unwrap_or_else(|e| e.into_inner());
        if *day != today { *day = today.clone(); *s.today_count.lock().unwrap_or_else(|e| e.into_inner()) = 0; }
        *s.today_count.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    }
    let cur_count = *s.today_count.lock().unwrap_or_else(|e| e.into_inner());
    *s.last_record.lock().unwrap_or_else(|e| e.into_inner()) = Some(last_time.clone());
    let _ = config::save_stats(&config::DailyStats { day: today, today_count: cur_count, last_record: last_time });
    let _ = app;

    error::trace("record", &format!(
        "录制结束 stamp={} source={} ok={} size={} bytes cameras={} video={} compressed={} record_id={} notes={}",
        stamp, options.source, upload_ok, size, camera_count, has_video, compressed, record_id, notes.join("; ")
    ));

    // 清理临时目录
    let _ = std::fs::remove_dir_all(&tmp);

    Ok(serde_json::json!({
        "ok": upload_ok,
        "size": size,
        "cameras": camera_count,
        "video": has_video,
        "path": storage_path,
        "source": options.source,
        "ruleId": options.rule_id,
        "compressed": compressed,
    }))
}

fn zip_dir(dir: &PathBuf, out: &PathBuf, stamp: &str) -> Result<(), String> {
    let file = File::create(out).map_err(|e| e.to_string())?;
    let mut wz = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let out_name = out.file_name().unwrap_or_default().to_string_lossy().to_string();
    let entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .collect();
    for e in entries {
        let p = e.path();
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        if name == out_name { continue; }
        if p.is_file() {
            wz.start_file(&name, opts).map_err(|e| e.to_string())?;
            let mut src = File::open(&p).map_err(|e| e.to_string())?;
            std::io::copy(&mut src, &mut wz).map_err(|e| e.to_string())?;
        }
    }
    wz.finish().map_err(|e| e.to_string())?;
    let _ = stamp;
    Ok(())
}

fn sanitize(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').take(24).collect()
}
