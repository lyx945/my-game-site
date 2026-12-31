use crate::config;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;
use tokio_util::io::ReaderStream;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

/// 上传上限：云端 Storage/Edge Function 允许 500MB，留 20MB 余量
pub const MAX_UPLOAD_BYTES: u64 = 480 * 1024 * 1024;

/// 上传失败队列中的一条任务（元数据存 .json，zip 存同 basename 的 .zip）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingItem {
    pub id: String,
    pub device_id: String,
    pub storage_path: String,
    pub recorded_at: String,
    pub size_bytes: u64,
    pub camera_count: i32,
    pub has_video: bool,
    pub note: String,
    pub record_id: Option<i64>,   // 云端 recorder_records 的 id，重试成功后置 ok=true
    pub attempts: u32,
    pub created_at: String,
    /// 新格式：原文件直存时的相对文件名列表（旧格式为空，仍用单 zip 重试）
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub storage_paths: Vec<String>,
}

/// 流式上传单个二进制文件到 recorder-upload Edge Function（不经 base64、不整文件入内存）
async fn upload_file_stream(
    device_id: &str,
    object_path: &str,
    file: &Path,
    content_type: &str,
    token: &str,
) -> Result<(), String> {
    let started = Instant::now();
    let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
    crate::error::trace("upload", &format!(
        "开始上传 object={} local={} size={} bytes content_type={}",
        object_path, name, size, content_type
    ));
    let f = tokio::fs::File::open(file)
        .await
        .map_err(|e| format!("打开文件失败 {}: {} | object={} local={} size={}", object_path, e, object_path, name, size))?;
    let stream = ReaderStream::with_capacity(f, 256 * 1024);
    let body = reqwest::Body::wrap_stream(stream);
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let res = client
        .post(format!("{}/functions/v1/recorder-upload", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .header("Content-Type", "application/octet-stream")
        .header("x-crs-op", "upload_file")
        .header("x-crs-device", device_id)
        .header("x-crs-path", object_path)
        .header("x-crs-content-type", content_type)
        .header("x-crs-token", token)
        .body(body)
        .send()
        .await
        .map_err(|e| format!(
            "上传请求失败: {} | object={} local={} size={} bytes cost={}ms",
            e, object_path, name, size, started.elapsed().as_millis()
        ))?;
    let status = res.status();
    let raw = res.text().await.unwrap_or_default();
    let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if !status.is_success() || parsed.get("ok") != Some(&Value::Bool(true)) {
        let msg = parsed.get("error").and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| if raw.trim().is_empty() { "empty_response".into() } else { raw.chars().take(500).collect() });
        return Err(format!(
            "上传失败: {} | object={} local={} size={} bytes http={} cost={}ms",
            msg, object_path, name, size, status.as_u16(), started.elapsed().as_millis()
        ));
    }
    crate::error::trace("upload", &format!(
        "上传成功 object={} local={} size={} bytes cost={}ms",
        object_path, name, size, started.elapsed().as_millis()
    ));
    Ok(())
}

/// 供关键词命中等轻量文件（音频片段/截图）复用同一流式上传通道
pub async fn upload_small_file(device_id: &str, object_path: &str, file: &Path, content_type: &str) -> Result<(), String> {
    let token = config::device_token(device_id);
    upload_file_stream(device_id, object_path, file, content_type, &token).await
}

/// 上传 zip 到 recorder-upload Edge Function（service_role 转存私有 Storage），返回 storage 路径
pub async fn upload_zip(device_id: &str, storage_path: &str, file: &Path) -> Result<String, String> {
    let token = config::device_token(device_id);
    upload_file_stream(device_id, storage_path, file, "application/zip", &token).await?;
    Ok(storage_path.to_string())
}

fn content_type(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    if lower.ends_with(".png") { "image/png" }
    else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") { "image/jpeg" }
    else if lower.ends_with(".webp") { "image/webp" }
    else if lower.ends_with(".mp4") { "video/mp4" }
    else if lower.ends_with(".json") { "application/json" }
    else { "application/octet-stream" }
}

/// 原文件直存：逐个流式上传 PNG/JPG/MP4 到同一个记录前缀。
/// 每次只占用一个文件的流缓冲，不再把整批文件读入内存做 base64。
pub async fn upload_files(device_id: &str, prefix: &str, files: &[(String, PathBuf)]) -> Result<Vec<String>, String> {
    if files.is_empty() { return Ok(vec![]); }
    let token = config::device_token(device_id);
    let mut paths = Vec::with_capacity(files.len());
    for (name, path) in files {
        let object_path = format!("{}/{}", prefix, name);
        upload_file_stream(device_id, &object_path, path, content_type(name), &token).await?;
        paths.push(object_path);
    }
    Ok(paths)
}

/// 定时录制内容上传前压缩：超限则逐级降低视频码率/分辨率并重新打包，直到不超过上限。
/// 返回是否发生了压缩。普通记录不调用此函数，行为完全不变。
pub fn compress_zip_if_needed(zip_path: &Path, stamp: &str) -> Result<bool, String> {
    let size = std::fs::metadata(zip_path).map(|m| m.len()).unwrap_or(0);
    if size <= MAX_UPLOAD_BYTES { return Ok(false); }

    let work = config::compress_dir()?.join(stamp);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| format!("创建压缩工作目录失败: {}", e))?;

    {
        let file = std::fs::File::open(zip_path).map_err(|e| format!("打开压缩包失败: {}", e))?;
        let mut archive = ZipArchive::new(file).map_err(|e| format!("读取压缩包失败: {}", e))?;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| format!("读取压缩包条目失败: {}", e))?;
            let name = entry.name().to_string();
            if name.contains("..") || name.starts_with('/') || name.starts_with('\\') { continue; }
            let out = work.join(&name);
            if let Some(parent) = out.parent() { let _ = std::fs::create_dir_all(parent); }
            let mut f = std::fs::File::create(&out).map_err(|e| format!("解压失败: {}", e))?;
            let _ = std::io::copy(&mut entry, &mut f);
        }
    }

    for profile in 0..3u32 {
        // 逐级压缩所有 mp4；失败的文件保持原样，不丢数据
        if let Ok(rd) = std::fs::read_dir(&work) {
            for e in rd.filter_map(|e| e.ok()) {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("mp4") { continue; }
                let name = p.file_stem().and_then(|x| x.to_str()).unwrap_or("video");
                let tmp_out = work.join(format!("{}.p{}.mp4", name, profile));
                if crate::capture::compress_video(&p, &tmp_out, profile).is_ok() {
                    let _ = std::fs::remove_file(&p);
                    let _ = std::fs::rename(&tmp_out, &p);
                } else {
                    let _ = std::fs::remove_file(&tmp_out);
                }
            }
        }

        let candidate = work.join(format!("{}-c{}.zip", stamp, profile));
        zip_dir_simple(&work, &candidate, &candidate.file_name().unwrap_or_default().to_string_lossy())?;
        let new_size = std::fs::metadata(&candidate).map(|m| m.len()).unwrap_or(u64::MAX);
        if new_size <= MAX_UPLOAD_BYTES {
            std::fs::copy(&candidate, zip_path).map_err(|e| format!("写回压缩结果失败: {}", e))?;
            let _ = std::fs::remove_dir_all(&work);
            return Ok(true);
        }
    }

    let _ = std::fs::remove_dir_all(&work);
    Err(format!("定时录制包压缩后仍超过 {} MB 上限", MAX_UPLOAD_BYTES / 1024 / 1024))
}

fn dir_total_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).filter(|e| e.path().is_file()).filter_map(|e| std::fs::metadata(e.path()).ok()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

/// 原文件直存模式下的上传前压缩：超限就逐级压缩目录里的 mp4，不重打包。
pub fn compress_files_if_needed(dir: &Path, stamp: &str) -> Result<bool, String> {
    if dir_total_size(dir) <= MAX_UPLOAD_BYTES { return Ok(false); }
    for profile in 0..3u32 {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.filter_map(|e| e.ok()) {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("mp4") { continue; }
                let name = p.file_stem().and_then(|x| x.to_str()).unwrap_or("video");
                let tmp_out = dir.join(format!("{}.p{}.mp4", name, profile));
                if crate::capture::compress_video(&p, &tmp_out, profile).is_ok() {
                    let _ = std::fs::remove_file(&p);
                    let _ = std::fs::rename(&tmp_out, &p);
                } else {
                    let _ = std::fs::remove_file(&tmp_out);
                }
            }
        }
        if dir_total_size(dir) <= MAX_UPLOAD_BYTES {
            let _ = stamp;
            return Ok(true);
        }
    }
    Err(format!("定时录制文件压缩后仍超过 {} MB 上限", MAX_UPLOAD_BYTES / 1024 / 1024))
}

fn zip_dir_simple(dir: &Path, out: &Path, out_name: &str) -> Result<(), String> {
    let file = std::fs::File::create(out).map_err(|e| e.to_string())?;
    let mut wz = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let entries: Vec<_> = std::fs::read_dir(dir).map_err(|e| e.to_string())?.filter_map(|e| e.ok()).collect();
    for e in entries {
        let p = e.path();
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        if name == out_name || !p.is_file() { continue; }
        wz.start_file(&name, opts).map_err(|e| e.to_string())?;
        let mut data = Vec::new();
        std::fs::File::open(&p).map_err(|e| e.to_string())?.read_to_end(&mut data).map_err(|e| e.to_string())?;
        wz.write_all(&data).map_err(|e| e.to_string())?;
    }
    wz.finish().map_err(|e| e.to_string())?;
    Ok(())
}

/// 把上传失败的 zip 放进本地队列（保留原始 zip，绝不丢数据）
pub fn enqueue_failed(item: &PendingItem, zip: &Path) -> Result<(), String> {
    let dir = config::pending_dir()?;
    let zip_dst = dir.join(format!("{}.zip", item.id));
    let json_dst = dir.join(format!("{}.json", item.id));
    if !zip_dst.exists() {
        std::fs::copy(zip, &zip_dst).map_err(|e| format!("队列保存 zip 失败: {}", e))?;
    }
    let text = serde_json::to_string_pretty(item).map_err(|e| e.to_string())?;
    std::fs::write(&json_dst, text).map_err(|e| format!("队列保存元数据失败: {}", e))?;
    Ok(())
}

/// 原文件直存失败时：把整批原文件放进本地队列
pub fn enqueue_failed_files(item: &PendingItem, source_dir: &Path) -> Result<(), String> {
    let dir = config::pending_dir()?;
    let file_dir = dir.join(&item.id);
    if !item.files.is_empty() {
        std::fs::create_dir_all(&file_dir).map_err(|e| format!("创建队列目录失败: {}", e))?;
        for name in &item.files {
            let src = source_dir.join(name);
            let dst = file_dir.join(name);
            if !dst.exists() && src.exists() {
                std::fs::copy(&src, &dst).map_err(|e| format!("队列保存文件失败 {}: {}", name, e))?;
            }
        }
    }
    let json_dst = dir.join(format!("{}.json", item.id));
    std::fs::write(&json_dst, serde_json::to_string_pretty(item).map_err(|e| e.to_string())?)
        .map_err(|e| format!("队列保存元数据失败: {}", e))?;
    Ok(())
}

/// 读取队列里所有待重试任务
pub fn list_pending() -> Vec<PendingItem> {
    let dir = match config::pending_dir() { Ok(d) => d, Err(_) => return vec![] };
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if !p.to_string_lossy().ends_with(".json") { continue; }
            if let Ok(t) = std::fs::read_to_string(&p) {
                if let Ok(mut item) = serde_json::from_str::<PendingItem>(&t) {
                    let ready = if !item.files.is_empty() {
                        let file_dir = dir.join(&item.id);
                        item.files.iter().all(|n| file_dir.join(n).exists())
                    } else {
                        dir.join(format!("{}.zip", item.id)).exists()
                    };
                    if !ready { continue; }   // 文件丢了就跳过，避免幽灵任务
                    item.attempts += 1;
                    out.push(item);
                }
            }
        }
    }
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    out
}

/// 保存任务状态（重试次数增加等）
fn save_pending(item: &PendingItem) -> Result<(), String> {
    let dir = config::pending_dir()?;
    let p = dir.join(format!("{}.json", item.id));
    let text = serde_json::to_string_pretty(item).map_err(|e| e.to_string())?;
    std::fs::write(p, text).map_err(|e| e.to_string())
}

/// 删除队列中的一条（成功或放弃时）
fn remove_pending(item: &PendingItem) {
    if let Ok(dir) = config::pending_dir() {
        let _ = std::fs::remove_file(dir.join(format!("{}.zip", item.id)));
        let _ = std::fs::remove_dir_all(dir.join(&item.id));
        let _ = std::fs::remove_file(dir.join(format!("{}.json", item.id)));
    }
}

/// 重试整个失败队列。返回 (成功数, 仍失败数)
pub async fn retry_pending() -> (usize, usize) {
    let mut items = list_pending();
    if items.is_empty() { return (0, 0); }
    // 队列上限：最多保留 100 条，超出的删最旧（已按 created_at 升序），防磁盘被占满
    const MAX_PENDING: usize = 100;
    if items.len() > MAX_PENDING {
        let drop_n = items.len() - MAX_PENDING;
        for old in items.iter().take(drop_n) {
            crate::error::silent_log(&format!("队列超限，丢弃最旧任务 {}", old.id));
            remove_pending(old);
        }
        items = items.split_off(drop_n);
    }
    let mut ok_count = 0usize;
    let mut fail_count = 0usize;
    for item in items {
        let dir = match config::pending_dir() { Ok(d) => d, Err(_) => break };
        crate::error::trace("queue", &format!(
            "重试任务 id={} attempts={} size={} bytes files={} storage_path={}",
            item.id, item.attempts, item.size_bytes, item.files.len(), item.storage_path
        ));
        // 已重试达到上限：真正停止（删除队列条目），不再每轮上传浪费流量
        if item.attempts >= 50 {
            crate::error::warn_log("queue", &format!("任务 {} 重试达 50 次，停止重试并清理", item.id));
            remove_pending(&item);
            fail_count += 1;
            continue;
        }
        let upload_result = if !item.files.is_empty() {
            let file_dir = dir.join(&item.id);
            let files: Vec<(String, PathBuf)> = item.files.iter()
                .map(|n| (n.clone(), file_dir.join(n)))
                .collect();
            upload_files(&item.device_id, &item.storage_path, &files).await.map(|_| ())
        } else {
            let zip = dir.join(format!("{}.zip", item.id));
            upload_zip(&item.device_id, &item.storage_path, &zip).await.map(|_| ())
        };
        match upload_result {
            Ok(_) => {
                // 上传成功：把云端那条记录标记为成功
                if let Some(rid) = item.record_id {
                    let client = crate::settings::http();
                    let _ = client
                        .post(format!("{}/functions/v1/recorder-upload", config::SB))
                        .header("apikey", config::KEY)
                        .header("Authorization", format!("Bearer {}", config::KEY))
                        .header("Content-Type", "application/json")
                        .json(&serde_json::json!({
                            "op": "record_ok", "uploadToken": config::device_token(&item.device_id),
                            "id": rid, "note": "失败队列重试成功",
                        }))
                        .send().await;
                }
                remove_pending(&item);
                ok_count += 1;
            }
            Err(e) => {
                crate::error::warn_log("queue", &format!("重试失败 id={} attempts={} {}", item.id, item.attempts, e));
                let _ = save_pending(&item);
                fail_count += 1;
            }
        }
    }
    (ok_count, fail_count)
}

/// 上报枚举到的摄像头列表到云端 settings.cameras
pub async fn report_cameras(device_id: &str, cameras: &[config::CameraInfo]) -> Result<(), String> {
    if cameras.is_empty() { return Ok(()); }
    let client = crate::settings::http();
    let res = client
        .post(format!("{}/functions/v1/recorder-upload", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({
            "op": "device_patch", "uploadToken": config::device_token(device_id),
            "deviceId": device_id, "cameras": cameras, "app_ver": config::APP_VER,
        }))
        .send().await
        .map_err(|e| format!("摄像头上报失败: {}", e))?;
    if res.status().is_success() { Ok(()) }
    else { Err(format!("摄像头上报失败: HTTP {}", res.status())) }
}

/// 写一条记录元数据
pub async fn insert_record(
    device_id: &str,
    recorded_at: &str,
    file_path: &str,
    size_bytes: u64,
    camera_count: i32,
    has_video: bool,
    ok: bool,
    note: &str,
) -> Result<i64, String> {
    insert_record_segment(device_id, recorded_at, file_path, size_bytes, camera_count, has_video, ok, note, "", 0, 0).await
}

/// 写一条记录元数据（带定时分片场次信息，供后台按场次合并展示/下载）
#[allow(clippy::too_many_arguments)]
pub async fn insert_record_segment(
    device_id: &str,
    recorded_at: &str,
    file_path: &str,
    size_bytes: u64,
    camera_count: i32,
    has_video: bool,
    ok: bool,
    note: &str,
    session_key: &str,
    segment_index: u32,
    segment_total: u32,
) -> Result<i64, String> {
    let client = crate::settings::http();
    let res = client
        .post(format!("{}/rest/v1/recorder_records", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .header("Content-Type", "application/json")
        .header("Prefer", "return=representation")
        .json(&serde_json::json!({
            "device_id": device_id,
            "recorded_at": recorded_at,
            "file_path": file_path,
            "size_bytes": size_bytes,
            "camera_count": camera_count,
            "has_video": has_video,
            "ok": ok,
            "note": note,
            "session_key": if session_key.is_empty() { None } else { Some(session_key) },
            "segment_index": if segment_total > 0 { Some(segment_index) } else { None },
            "segment_total": if segment_total > 0 { Some(segment_total) } else { None },
        }))
        .send()
        .await
        .map_err(|e| format!("写记录失败: {} | device={} path={} size={}", e, device_id, file_path, size_bytes))?;
    let status = res.status();
    let raw = res.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "写记录失败: HTTP {} {} | device={} path={} size={}",
            status.as_u16(), raw.chars().take(300).collect::<String>(), device_id, file_path, size_bytes
        ));
    }
    // 提取新记录 id，供失败队列重试成功后标记
    let id = serde_json::from_str::<Vec<Value>>(&raw).ok()
        .and_then(|v| v.first().and_then(|o| o.get("id")).and_then(|x| x.as_i64()))
        .unwrap_or(0);
    Ok(id)
}
