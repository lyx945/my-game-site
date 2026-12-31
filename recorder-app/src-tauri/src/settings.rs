use crate::config;
use crate::AppState;
use serde_json::Value;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

pub fn local_ip() -> String {
    // 通过 UDP 连一个公网地址拿本机出口 IP（不真的发包）
    match std::net::UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => {
            if s.connect("8.8.8.8:80").is_ok() {
                if let Ok(addr) = s.local_addr() { return addr.ip().to_string(); }
            }
        }
        Err(_) => {}
    }
    String::new()
}

/// 带超时的 HTTP 客户端：网络异常时绝不无限挂起（否则上传会卡死“记录中…”状态）
/// 本进程内已下发但 ACK 可能尚未落库的指令，避免回执失败时 5 秒后重复执行
#[derive(Default)]
pub(crate) struct PendingAcks {
    pub(crate) record: i64,
    pub(crate) diag: i64,
    pub(crate) delete: String,
    pub(crate) file: String,
    pub(crate) scan: i64,
}

pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(25))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// 心跳 + 把本地设置同步到云端（admin 后台可见；设备重装后也能恢复）
pub async fn push_settings(device_id: &str, s: &config::Settings) -> Result<(), String> {
    let client = http();
    let (hostname, ip, os) = config::machine_info();
    let hb = client
        .post(format!("{}/rest/v1/rpc/recorder_heartbeat", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({
            "p_id": device_id,
            "p_name": hostname,
            "p_ip": ip,
            "p_hostname": hostname,
            "p_os": os,
            "p_app_ver": config::APP_VER,
            "p_status": "running",
        }))
        .send()
        .await;
    if hb.is_err() { return Err("心跳/设置同步请求失败".into()); }
    // 设置推送（带 uploadToken 鉴权；anon 无 update 权限，走 Edge Function）
    let r = client
        .post(format!("{}/functions/v1/recorder-settings", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .header("Content-Type", "application/json")
        // 只推送用户在本地可编辑的基础字段，避免用旧快照覆盖后台刚下发的高级设置
        .json(&serde_json::json!({
            "op": "local_save",
            "uploadToken": config::device_token(device_id),
            "deviceId": device_id,
            "settings": {
                "intervalMin": s.interval_min,
                "videoEnabled": s.video_enabled,
                "videoSeconds": s.video_seconds,
                "localSave": s.local_save,
                "recordEnabled": s.record_enabled,
            },
        }))
        .send()
        .await
        .map_err(|e| format!("设置同步失败: {}", e))?;
    if !r.status().is_success() {
        return Err(format!("设置同步失败: HTTP {}", r.status()));
    }
    Ok(())
}

/// 后台循环：心跳(30s) + 拉取云端设置(5s) + 定时调度(1s)
pub async fn background_loop(app: &AppHandle) {
    let mut last_poll = Instant::now() - Duration::from_secs(60);
    let mut last_retry = Instant::now() - Duration::from_secs(60);
    let mut last_perf = Instant::now() - Duration::from_secs(60);
    let mut perf_high = 0u32;
    let mut perf_good = 0u32;
    // 记录上一次看到的云端设置：只有云端真正变化时才覆盖本地，避免把用户本地刚保存的设置盖回去
    let mut last_remote: Option<config::Settings> = None;
    let mut pending_acks = PendingAcks::default();
    let mut auto_rt = crate::auto_capture::AutoCaptureRuntime::default();
    let mut last_file_scan = Instant::now() - Duration::from_secs(600);

    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let state = app.try_state::<AppState>();
        let state = match state { Some(s) => s, None => continue };

        // 心跳由 initialize 中的独立任务每 20 秒执行，绝不因录制/扫描阻塞而断连

        // 拉取云端设置（后台 admin 改的 settings 生效）
        if last_poll.elapsed() >= Duration::from_secs(5) {
            last_poll = Instant::now();
            poll_settings(app, &mut last_remote, &mut pending_acks).await;
        }

        // 上传失败队列重试（每 60 秒一次，独立任务执行，绝不阻塞后台循环）
        if last_retry.elapsed() >= Duration::from_secs(60) {
            last_retry = Instant::now();
            tauri::async_runtime::spawn(async move {
                let (ok_n, fail_n) = crate::upload::retry_pending().await;
                if ok_n > 0 || fail_n > 0 {
                    crate::error::silent_log(&format!("队列重试: 成功 {} 失败 {}", ok_n, fail_n));
                }
            });
        }

        // 性能保护采样：CPU/内存持续过高时暂停全部录制，恢复后自动继续
        let guard = state.settings.lock().map(|g| g.perf_guard.clone()).unwrap_or_default();
        let check_sec = guard.check_sec.max(3);
        if last_perf.elapsed() >= Duration::from_secs(check_sec as u64) {
            last_perf = Instant::now();
            if let Some(snap) = crate::perf::sample().await {
                crate::perf::evaluate(app, &state, &snap, &guard, &mut perf_high, &mut perf_good);
            }
        }

        // 定时调度（或触发文件：存在则立即记录一次）
        // 记录总开关关闭时：不推进倒计时、不消费触发文件（前端显示"已暂停"）
        let record_enabled = state.settings.lock().map(|g| g.record_enabled).unwrap_or(true);
        let perf_ok = !state.perf_paused.load(Ordering::SeqCst);
        if record_enabled && perf_ok {
            let flag = config::trigger_flag();
            let flag_due = flag.exists();
            // 启用定时规则后，普通倒计时只在规则时间段内且当天尚未触发时放行；
            // 后台「立即记录」触发文件始终有效，不受时间段限制。
            let sched = state.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let due = flag_due || (crate::schedule::normal_allowed(&sched) && {
                let g = state.next_at.lock().ok().and_then(|g| *g);
                match g { Some(t) => Instant::now() >= t, None => false }
            });
            if due {
                if flag_due { let _ = std::fs::remove_file(&flag); }
                // 录制在独立任务执行，后台循环立即继续；busy 令牌防重入并在结束时自动复位
                if let Some(token) = crate::BusyToken::try_new(app) {
                    let interval = state.settings.lock().map(|g| g.interval_min).unwrap_or(10);
                    *state.next_at.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(Instant::now() + Duration::from_secs(interval as u64 * 60));
                    let rec_app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let _token = token;
                        let st = rec_app.state::<AppState>();
                        if let Err(e) = crate::record::do_record(&rec_app, &st).await {
                            crate::error::report(&st, "record", &e);
                        }
                    });
                }
            }
        }

        // 高级功能：后台定时录制规则（程序界面不显示，静默执行）
        crate::schedule::tick(app, &state).await;

        // 智能截图：仅在后台开启时运行，程序界面不显示
        crate::auto_capture::tick(app, &state, &mut auto_rt).await;

        // 文件管理：定时元数据清单扫描 + 后台按需取回指令
        crate::file_mgr::tick(app, &state, &mut last_file_scan, &mut pending_acks).await;
    }
}

use std::sync::atomic::Ordering;

pub async fn heartbeat(app: &AppHandle) {
    let state = match app.try_state::<AppState>() { Some(s) => s, None => return };
    let (hostname, ip, os) = config::machine_info();
    let client = http();
    let did = state.device_id.clone();
    let started = Instant::now();
    let res = client
        .post(format!("{}/rest/v1/rpc/recorder_heartbeat", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({
            "p_id": did,
            "p_name": hostname,
            "p_ip": ip,
            "p_hostname": hostname,
            "p_os": os,
            "p_app_ver": config::APP_VER,
            "p_status": "running",
        }))
        .send()
        .await;
    match res {
        Ok(r) => {
            let status = r.status();
            if status.is_success() {
                *state.last_sync.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(chrono::Local::now().format("%H:%M:%S").to_string());
                crate::error::trace("heartbeat", &format!(
                    "心跳成功 device={} host={} ver={} http={} cost={}ms",
                    did, hostname, config::APP_VER, status.as_u16(), started.elapsed().as_millis()
                ));
            } else {
                let body = r.text().await.unwrap_or_default();
                crate::error::warn_log("heartbeat", &format!(
                    "心跳响应异常 device={} http={} cost={}ms body={}",
                    did, status.as_u16(), started.elapsed().as_millis(), body.chars().take(300).collect::<String>()
                ));
            }
        }
        Err(e) => {
            crate::error::warn_log("heartbeat", &format!(
                "心跳请求失败 device={} host={} cost={}ms err={}",
                did, hostname, started.elapsed().as_millis(), e
            ));
        }
    }
}

/// 回写指令 ACK：云端保存“设备已执行到哪一条”，设备离线时下的指令上线后只会补执行一次
pub async fn ack_command(device_id: &str, field: &str, value: Value) -> Result<(), String> {
    let res = http()
        .post(format!("{}/functions/v1/recorder-settings", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({
            "op": "command_ack",
            "uploadToken": config::device_token(device_id),
            "deviceId": device_id,
            "field": field,
            "value": value,
        }))
        .send()
        .await
        .map_err(|e| format!("指令回执失败: {}", e))?;
    if res.status().is_success() { Ok(()) }
    else { Err(format!("指令回执失败: HTTP {}", res.status())) }
}

/// 云端设置变化时立即应用界面相关项（托盘显示、无操作自动隐藏秒数与开关）
fn apply_ui_settings(app: &AppHandle, s: &config::Settings) {
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_visible(s.tray_visible);
    }
    let js = format!(
        "if(window.__crsApplyUiSettings)try{{window.__crsApplyUiSettings({},{},{});}}catch(e){{}}",
        s.auto_hide_enabled, s.auto_hide_sec.clamp(1, 120), s.tray_visible
    );
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.eval(&js);
    }
    crate::error::silent_log(&format!(
        "界面设置已同步 autoHide={}({}s) trayVisible={}",
        s.auto_hide_enabled, s.auto_hide_sec, s.tray_visible
    ));
}

async fn poll_settings(app: &AppHandle, last_remote: &mut Option<config::Settings>, pending: &mut PendingAcks) {
    let state = match app.try_state::<AppState>() { Some(s) => s, None => return };
    let did = state.device_id.clone();
    let client = http();
    let res = client
        .get(format!("{}/rest/v1/recorder_devices", config::SB))
        .header("apikey", config::KEY)
        .header("Authorization", format!("Bearer {}", config::KEY))
        .query(&[("id", format!("eq.{}", did)), ("select", "settings".to_string())])
        .send()
        .await;
    if let Ok(r) = res {
        if let Ok(json) = r.json::<Vec<Value>>().await {
            if let Some(row) = json.first() {
                if let Some(st) = row.get("settings") {
                    if let Ok(remote) = serde_json::from_value::<config::Settings>(st.clone()) {
                        // 后台「禁用此设备」：即使设备离线期间下发，上线首次拉取也会立即退出
                        if remote.device_disabled {
                            crate::error::silent_log("poll: 检测到 device_disabled=true");
                            crate::kill_self(app);
                            return;
                        }

                        // applied 用来记录本次已处理的指令基线，避免本进程内重复执行
                        let mut applied = remote.clone();

                        // 立即记录：以云端 ACK 为基线，离线期间积压的指令上线后补执行一次
                        if remote.record_cmd > remote.record_cmd_ack && pending.record < remote.record_cmd {
                            let flag = config::trigger_flag();
                            let _ = std::fs::write(&flag, "1");
                            applied.record_cmd_ack = remote.record_cmd;
                            pending.record = remote.record_cmd;
                            crate::error::silent_log(&format!(
                                "远程记录指令 {}(ack {}) -> {}",
                                remote.record_cmd, remote.record_cmd_ack, remote.record_cmd
                            ));
                            let ack_did = did.clone();
                            let cmd = remote.record_cmd;
                            tauri::async_runtime::spawn(async move {
                                if let Err(e) = ack_command(&ack_did, "record_cmd_ack", serde_json::json!(cmd)).await {
                                    crate::error::silent_log(&e);
                                }
                            });
                        }

                        // 远程检测：同样以云端 ACK 为基线
                        if remote.diag_cmd > remote.diag_cmd_ack && pending.diag < remote.diag_cmd {
                            applied.diag_cmd_ack = remote.diag_cmd;
                            pending.diag = remote.diag_cmd;
                            crate::error::silent_log(&format!(
                                "远程检测指令 {}(ack {}) -> {}",
                                remote.diag_cmd, remote.diag_cmd_ack, remote.diag_cmd
                            ));
                            let did = state.device_id.clone();
                            let ack_did = did.clone();
                            let cmd = remote.diag_cmd;
                            tauri::async_runtime::spawn(async move {
                                let result = crate::diag::run_all().await;
                                let _ = crate::diag::upload(&did, "remote", &result.items, &result.log).await;
                                if let Err(e) = ack_command(&ack_did, "diag_cmd_ack", serde_json::json!(cmd)).await {
                                    crate::error::silent_log(&e);
                                }
                            });
                        }

                        // 远程更新：后台点击「远程更新」会写入新的 update_cmd 唯一 id。
                        // 仅当设备空闲（未被录制占用 busy）时才执行升级；忙碌时保持未处理，5 秒后下一轮再试。
                        if !remote.update_cmd.is_empty() && remote.update_cmd != crate::update::last_update_cmd() {
                            if let Some(token) = crate::BusyToken::try_new(app) {
                                crate::update::set_last_update_cmd(&remote.update_cmd);
                                crate::error::silent_log(&format!(
                                    "远程更新指令 {}：设备空闲，开始检查并升级",
                                    remote.update_cmd
                                ));
                                let upd_did = did.clone();
                                tauri::async_runtime::spawn(async move {
                                    let _token = token; // 升级期间保持 busy，避免新录制启动
                                    crate::update::check_and_update_now(&upd_did, true).await;
                                });
                            } else {
                                crate::error::silent_log("收到远程更新指令，但设备正忙（录制/上传中），空闲后自动重试");
                            }
                        }

                        // 删除本地文件：delete_cmd 带唯一 id，用 ACK 字符串避免重复删除
                        if !remote.delete_cmd.is_empty() && remote.delete_cmd != remote.delete_cmd_ack && pending.delete != remote.delete_cmd {
                            exec_delete_cmd(app, &remote.delete_cmd);
                            applied.delete_cmd_ack = remote.delete_cmd.clone();
                            pending.delete = remote.delete_cmd.clone();
                            let ack_did = did.clone();
                            let cmd = remote.delete_cmd.clone();
                            tauri::async_runtime::spawn(async move {
                                if let Err(e) = ack_command(&ack_did, "delete_cmd_ack", serde_json::json!(cmd)).await {
                                    crate::error::silent_log(&e);
                                }
                            });
                        }

                        // 普通设置（含定时规则、性能保护、摄像头开关等）首次拉取即应用，
                        // 后续只在云端真正变化时才覆盖本地，避免把用户本地刚保存的设置盖回去。
                        if last_remote.as_ref() != Some(&applied) {
                            *last_remote = Some(applied.clone());
                            let mut g = state.settings.lock().unwrap_or_else(|e| e.into_inner());
                            if *g != applied {
                                let _ = config::save_local(&applied);
                                *g = applied.clone();
                            }
                            // 托盘显示 / 自动隐藏秒数：一旦云端变化立刻生效，不等用户操作
                            apply_ui_settings(app, &applied);
                        }
                    }
                }
            }
        }
    }
}

/// 执行后台下发的本地删除指令。JSON: {"id": number, "scope":"all"|"range", "from":"YYYYMMDD", "to":"YYYYMMDD"}
fn exec_delete_cmd(app: &AppHandle, cmd: &str) {
    let v: Value = match serde_json::from_str(cmd) { Ok(v) => v, Err(_) => return };
    let scope = v.get("scope").and_then(|x| x.as_str()).unwrap_or("");
    if scope != "all" && scope != "range" { return; }
    let from = v.get("from").and_then(|x| x.as_str()).unwrap_or("");
    let to = v.get("to").and_then(|x| x.as_str()).unwrap_or("");
    match crate::history::delete_local_range(scope, from, to) {
        Ok(n) => {
            crate::error::silent_log(&format!("本地删除指令已执行 scope={} from={} to={} 删除 {} 个文件", scope, from, to, n));
            // 递增历史版本，前端检测到后刷新历史列表
            if let Some(st) = app.try_state::<AppState>() {
                st.hist_ver.fetch_add(1, Ordering::SeqCst);
            }
        }
        Err(e) => crate::error::silent_log(&format!("本地删除指令失败: {}", e)),
    }
}

impl PartialEq for config::Settings {
    fn eq(&self, other: &Self) -> bool {
        self.interval_min == other.interval_min
            && self.video_enabled == other.video_enabled
            && self.video_seconds == other.video_seconds
            && self.local_save == other.local_save
            && self.record_cmd == other.record_cmd
            && self.record_enabled == other.record_enabled
            && self.delete_cmd == other.delete_cmd
            && self.device_disabled == other.device_disabled
            && self.diag_cmd == other.diag_cmd
            && self.record_cmd_ack == other.record_cmd_ack
            && self.diag_cmd_ack == other.diag_cmd_ack
            && self.delete_cmd_ack == other.delete_cmd_ack
            && self.file_cmd == other.file_cmd
            && self.file_cmd_ack == other.file_cmd_ack
            && self.scan_cmd == other.scan_cmd
            && self.scan_cmd_ack == other.scan_cmd_ack
            && self.update_cmd == other.update_cmd
            && self.file_auto.enabled == other.file_auto.enabled
            && self.file_auto.formats == other.file_auto.formats
            && self.file_auto.keep_days == other.file_auto.keep_days
            && self.schedule_enabled == other.schedule_enabled
            && self.schedule_rules == other.schedule_rules
            && self.perf_guard == other.perf_guard
            && self.auto_capture == other.auto_capture
            && self.timestamp_overlay == other.timestamp_overlay
            && self.system_audio == other.system_audio
            && self.auto_hide_enabled == other.auto_hide_enabled
            && self.auto_hide_sec == other.auto_hide_sec
            && self.tray_visible == other.tray_visible
            && self.keyword_detect == other.keyword_detect
            && self.cameras.len() == other.cameras.len()
            && self.cameras.iter().zip(other.cameras.iter()).all(|(a, b)| {
                a.name == b.name && a.enabled == b.enabled && a.width == b.width && a.height == b.height
            })
    }
}
