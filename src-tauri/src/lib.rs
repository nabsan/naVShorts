mod core;
mod media;

use std::collections::HashMap;
use base64::Engine;
use std::fs;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use core::{
    alternating_zoom_envelope, analyze_beats_from_video, decay_envelope,
    dynamic_loop_zoom_envelope, normalize_beat_map, BeatPoint,
};
use media::{
    build_cine_motion_filtergraph, build_filtergraph, build_reframe_filtergraph, detect_hardware_encoders, estimate_face_track_points, estimate_manual_assist_track_points, estimate_person_bytetrack_arcface_points, estimate_person_track_points, finalize_reframe_track_points, ReframeTrackPoint,
    create_preview_proxy, create_preview_proxy_with_audio, inspect_preview_proxy, ffmpeg_binary, ffprobe_binary, probe_video, render_with_ffmpeg, render_with_ffmpeg_segment, score_face_folder_with_onnx_python, tool_version_line, verify_onnx_assets,
};
use rfd::FileDialog;
use serde::{Deserialize, Serialize};
use tauri::State;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoInfo {
    pub path: String,
    pub duration_sec: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub has_audio: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeatMap {
    pub points: Vec<BeatPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ZoomMode {
    None,
    ZoomIn,
    ZoomOut,
    ZoomInOutBeat,
    ZoomInOutLoop,
    ZoomSineSmooth,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectsConfig {
    pub zoom_mode: ZoomMode,
    pub zoom_strength: f64,
    pub bounce_strength: f64,
    pub beat_sensitivity: f64,
    #[serde(default)]
    pub motion_blur_strength: f64,
}

impl Default for EffectsConfig {
    fn default() -> Self {
        Self {
            zoom_mode: ZoomMode::ZoomIn,
            zoom_strength: 0.18,
            bounce_strength: 0.16,
            beat_sensitivity: 0.55,
            motion_blur_strength: 0.0,
        }
    }
}

impl EffectsConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(0.0..=1.0).contains(&self.zoom_strength) {
            return Err("zoom_strength must be between 0.0 and 1.0".to_string());
        }
        if !(0.0..=1.0).contains(&self.bounce_strength) {
            return Err("bounce_strength must be between 0.0 and 1.0".to_string());
        }
        if !(0.0..=1.0).contains(&self.beat_sensitivity) {
            return Err("beat_sensitivity must be between 0.0 and 1.0".to_string());
        }
        if !(0.0..=1.0).contains(&self.motion_blur_strength) {
            return Err("motion_blur_strength must be between 0.0 and 1.0".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectState {
    pub input_video: Option<String>,
    pub video_info: Option<VideoInfo>,
    pub effects: EffectsConfig,
    pub beat_map: Option<BeatMap>,
}

impl Default for ProjectState {
    fn default() -> Self {
        Self {
            input_video: None,
            video_info: None,
            effects: EffectsConfig::default(),
            beat_map: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportPreset {
    Shorts1080x1920,
    Reels1080x1920,
    #[serde(rename = "vertical4k2160x3840")]
    Vertical4K2160x3840,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VideoEncoder {
    Auto,
    Cpu,
    Nvidia,
    Intel,
    Amd,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReframeTrackingEngine {
    FaceIdentity,
    YoloDeepsortPerson,
    YoloBytetrackArcface,
    ManualAssistJson,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReframeRenderRequest {
    pub input_path: String,
    pub output_path: String,
    pub target_face_path: Option<String>,
    pub assist_json_path: Option<String>,
    pub preview: bool,
    pub encoder: Option<VideoEncoder>,
    #[serde(default = "default_tracking_strength")]
    pub tracking_strength: f64,
    #[serde(default = "default_identity_threshold")]
    pub identity_threshold: f64,
    #[serde(default = "default_stability")]
    pub stability: f64,
    #[serde(default = "default_reframe_tracking_engine")]
    pub tracking_engine: ReframeTrackingEngine,
}

fn default_tracking_strength() -> f64 {
    0.72
}

fn default_identity_threshold() -> f64 {
    0.58
}

fn default_stability() -> f64 {
    0.68
}

fn default_reframe_tracking_engine() -> ReframeTrackingEngine {
    ReframeTrackingEngine::FaceIdentity
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualAssistAnchor {
    pub time_sec: f64,
    pub center_x_ratio: f64,
    pub rect_x_ratio: f64,
    pub rect_y_ratio: f64,
    pub rect_w_ratio: f64,
    pub rect_h_ratio: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualReframeAssistRequest {
    pub input_path: String,
    pub output_path: String,
    pub preview: bool,
    pub encoder: Option<VideoEncoder>,
    #[serde(default = "default_stability")]
    pub stability: f64,
    #[serde(default)]
    pub anchors: Vec<ManualAssistAnchor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualAssistProject {
    pub source_video: Option<String>,
    #[serde(default)]
    pub target_face_path: Option<String>,
    #[serde(default)]
    pub assist_tracking_engine: Option<String>,
    pub anchors: Vec<ManualAssistAnchor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CineMotionEventType {
    Zoom,
    Pan,
    CursorFocus,
    HitPush,
    BreathingZoom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MotionEasing {
    EaseOutCubic,
    EaseOutQuart,
}

fn default_cine_strength() -> f64 {
    1.05
}

fn default_cine_attack_sec() -> f64 {
    0.15
}

fn default_cine_release_sec() -> f64 {
    1.0
}

fn default_cine_period_sec() -> f64 {
    4.0
}

fn default_motion_easing() -> MotionEasing {
    MotionEasing::EaseOutCubic
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CineMotionEvent {
    pub time_sec: f64,
    #[serde(rename = "type", alias = "eventType")]
    pub event_type: CineMotionEventType,
    #[serde(default = "default_cine_strength")]
    pub strength: f64,
    #[serde(default = "default_cine_attack_sec")]
    pub attack_sec: f64,
    #[serde(default = "default_cine_release_sec")]
    pub release_sec: f64,
    #[serde(default = "default_motion_easing")]
    pub easing: MotionEasing,
    #[serde(default)]
    pub offset_x: f64,
    #[serde(default)]
    pub offset_y: f64,
    #[serde(default)]
    pub focus_x_ratio: Option<f64>,
    #[serde(default)]
    pub focus_y_ratio: Option<f64>,
    #[serde(default)]
    pub end_sec: Option<f64>,
    #[serde(default = "default_cine_period_sec")]
    pub period_sec: f64,
}

impl CineMotionEvent {
    pub fn validate(&self) -> Result<(), String> {
        if !self.time_sec.is_finite() || self.time_sec < 0.0 {
            return Err("cine motion event time_sec must be >= 0".to_string());
        }
        if !self.strength.is_finite() || !(1.0..=1.10).contains(&self.strength) {
            return Err("cine motion event strength must be between 1.00 and 1.10".to_string());
        }
        if !self.attack_sec.is_finite() || !(0.03..=1.0).contains(&self.attack_sec) {
            return Err("cine motion event attack_sec must be between 0.03 and 1.0".to_string());
        }
        if !self.release_sec.is_finite() || !(0.10..=4.0).contains(&self.release_sec) {
            return Err("cine motion event release_sec must be between 0.10 and 4.0".to_string());
        }
        if !self.offset_x.is_finite() || self.offset_x.abs() > 0.10 {
            return Err("cine motion event offset_x must be between -0.10 and 0.10".to_string());
        }
        if !self.offset_y.is_finite() || self.offset_y.abs() > 0.10 {
            return Err("cine motion event offset_y must be between -0.10 and 0.10".to_string());
        }
        if let Some(v) = self.focus_x_ratio {
            if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                return Err("cine motion event focus_x_ratio must be between 0.0 and 1.0".to_string());
            }
        }
        if let Some(v) = self.focus_y_ratio {
            if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                return Err("cine motion event focus_y_ratio must be between 0.0 and 1.0".to_string());
            }
        }
        if matches!(self.event_type, CineMotionEventType::BreathingZoom) {
            let Some(end_sec) = self.end_sec else {
                return Err("breathing zoom event must have end_sec; press Q again to close the interval before rendering".to_string());
            };
            if !end_sec.is_finite() || end_sec <= self.time_sec + 0.25 {
                return Err("breathing zoom event end_sec must be at least 0.25 sec after time_sec".to_string());
            }
            if !self.period_sec.is_finite() || !(1.0..=12.0).contains(&self.period_sec) {
                return Err("breathing zoom event period_sec must be between 1.0 and 12.0".to_string());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CineMotionRenderRequest {
    pub input_path: String,
    pub output_path: String,
    pub preset: ExportPreset,
    pub preview: bool,
    pub encoder: Option<VideoEncoder>,
    #[serde(default)]
    pub preview_start_sec: Option<f64>,
    #[serde(default)]
    pub preview_duration_sec: Option<f64>,
    #[serde(default)]
    pub events: Vec<CineMotionEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderRequest {
    pub output_path: String,
    pub preset: ExportPreset,
    pub preview: bool,
    pub encoder: Option<VideoEncoder>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RenderState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderStatus {
    pub job_id: String,
    pub state: RenderState,
    pub progress: f64,
    pub message: String,
    pub output_path: Option<String>,
}

#[derive(Default)]
struct AppState {
    project: Mutex<ProjectState>,
    renders: Mutex<HashMap<String, Arc<Mutex<RenderStatus>>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfigPayload {
    pub target_face_folder: String,
    #[serde(default = "default_work_dir_value")]
    pub work_dir: String,
    #[serde(default = "default_work_dir_cleanup_limit_gb")]
    pub work_dir_cleanup_limit_gb: f64,
    pub assist_json_dir: String,
    pub preview_proxy_dir: String,
    pub pre_reframe_default_engine: String,
    pub reframe_default_engine: String,
    pub effects_default_zoom_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfigResponse {
    pub target_face_folder: String,
    pub work_dir: String,
    pub work_dir_cleanup_limit_gb: f64,
    pub assist_json_dir: String,
    pub preview_proxy_dir: String,
    pub pre_reframe_default_engine: String,
    pub reframe_default_engine: String,
    pub effects_default_zoom_mode: String,
    pub config_path: String,
    pub config_scope: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiStateBackupResponse {
    pub backup_path: String,
    pub backup_scope: String,
}

fn default_target_face_folder_value() -> String {
    let default_dir = PathBuf::from(r"S:\tools\codex\waka_images");
    if default_dir.exists() {
        default_dir.display().to_string()
    } else {
        String::new()
    }
}

fn default_work_dir_value() -> String {
    PathBuf::from(r"S:\tools\codex\workdir\naVShorts")
        .display()
        .to_string()
}

fn default_work_dir_cleanup_limit_gb() -> f64 {
    20.0
}

fn default_app_config_payload() -> AppConfigPayload {
    AppConfigPayload {
        target_face_folder: default_target_face_folder_value(),
        work_dir: default_work_dir_value(),
        work_dir_cleanup_limit_gb: default_work_dir_cleanup_limit_gb(),
        assist_json_dir: String::new(),
        preview_proxy_dir: String::new(),
        pre_reframe_default_engine: "yoloBytetrackArcface".to_string(),
        reframe_default_engine: "manualAssistJson".to_string(),
        effects_default_zoom_mode: "zoomSineSmooth".to_string(),
    }
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn primary_app_config_path() -> PathBuf {
    exe_dir().join("naVShorts.config")
}

fn fallback_app_config_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("naVShorts")
        .join("naVShorts.config")
}

fn config_scope_for_path(path: &Path) -> &'static str {
    if path == primary_app_config_path() {
        "exe-dir"
    } else {
        "localappdata"
    }
}

fn load_app_config_internal() -> Result<(AppConfigPayload, PathBuf, String), String> {
    let primary = primary_app_config_path();
    let fallback = fallback_app_config_path();
    let path = if primary.exists() {
        primary.clone()
    } else if fallback.exists() {
        fallback.clone()
    } else {
        primary.clone()
    };

    if !path.exists() {
        let scope = config_scope_for_path(&path).to_string();
        return Ok((default_app_config_payload(), path, scope));
    }

    let text = fs::read_to_string(&path).map_err(|e| format!("failed to read app config: {e}"))?;
    let mut payload = serde_json::from_str::<AppConfigPayload>(&text)
        .map_err(|e| format!("invalid app config json: {e}"))?;
    if payload.target_face_folder.trim().is_empty() {
        payload.target_face_folder = default_target_face_folder_value();
    }
    if payload.work_dir.trim().is_empty() {
        payload.work_dir = default_work_dir_value();
    }
    if !payload.work_dir_cleanup_limit_gb.is_finite() || payload.work_dir_cleanup_limit_gb <= 0.0 {
        payload.work_dir_cleanup_limit_gb = default_work_dir_cleanup_limit_gb();
    }
    if payload.pre_reframe_default_engine.trim().is_empty() {
        payload.pre_reframe_default_engine = "yoloBytetrackArcface".to_string();
    }
    if payload.reframe_default_engine.trim().is_empty() {
        payload.reframe_default_engine = "manualAssistJson".to_string();
    }
    if payload.effects_default_zoom_mode.trim().is_empty() {
        payload.effects_default_zoom_mode = "zoomSineSmooth".to_string();
    }
    let scope = config_scope_for_path(&path).to_string();
    Ok((payload, path, scope))
}

fn app_config_response(payload: AppConfigPayload, path: PathBuf, scope: String) -> AppConfigResponse {
    AppConfigResponse {
        target_face_folder: payload.target_face_folder,
        work_dir: payload.work_dir,
        work_dir_cleanup_limit_gb: payload.work_dir_cleanup_limit_gb,
        assist_json_dir: payload.assist_json_dir,
        preview_proxy_dir: payload.preview_proxy_dir,
        pre_reframe_default_engine: payload.pre_reframe_default_engine,
        reframe_default_engine: payload.reframe_default_engine,
        effects_default_zoom_mode: payload.effects_default_zoom_mode,
        config_path: path.display().to_string(),
        config_scope: scope,
    }
}

fn save_app_config_internal(mut payload: AppConfigPayload) -> Result<AppConfigResponse, String> {
    if payload.target_face_folder.trim().is_empty() {
        payload.target_face_folder = default_target_face_folder_value();
    }
    if payload.work_dir.trim().is_empty() {
        payload.work_dir = default_work_dir_value();
    }
    if !payload.work_dir_cleanup_limit_gb.is_finite() || payload.work_dir_cleanup_limit_gb <= 0.0 {
        payload.work_dir_cleanup_limit_gb = default_work_dir_cleanup_limit_gb();
    }
    fs::create_dir_all(payload.work_dir.trim())
        .map_err(|e| format!("failed to create work directory: {e}"))?;
    if payload.pre_reframe_default_engine.trim().is_empty() {
        payload.pre_reframe_default_engine = "yoloBytetrackArcface".to_string();
    }
    if payload.reframe_default_engine.trim().is_empty() {
        payload.reframe_default_engine = "manualAssistJson".to_string();
    }
    if payload.effects_default_zoom_mode.trim().is_empty() {
        payload.effects_default_zoom_mode = "zoomSineSmooth".to_string();
    }

    let primary = primary_app_config_path();
    let fallback = fallback_app_config_path();
    let target = if primary.exists() {
        primary.clone()
    } else if fallback.exists() {
        fallback.clone()
    } else {
        primary.clone()
    };

    let json = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("failed to serialize app config: {e}"))?;

    let write_to = |path: &Path| -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create config directory: {e}"))?;
        }
        fs::write(path, &json).map_err(|e| format!("failed to write app config: {e}"))
    };

    match write_to(&target) {
        Ok(()) => Ok(app_config_response(payload, target.clone(), config_scope_for_path(&target).to_string())),
        Err(err) => {
            if target == fallback {
                Err(err)
            } else {
                write_to(&fallback)?;
                Ok(app_config_response(payload, fallback.clone(), config_scope_for_path(&fallback).to_string()))
            }
        }
    }
}

fn configured_preview_root() -> PathBuf {
    load_app_config_internal()
        .ok()
        .map(|(cfg, _, _)| {
            if cfg.preview_proxy_dir.trim().is_empty() {
                PathBuf::from(cfg.work_dir)
            } else {
                PathBuf::from(cfg.preview_proxy_dir)
            }
        })
        .unwrap_or_else(|| PathBuf::from(default_work_dir_value()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkDirCleanupResult {
    pub work_dir: String,
    pub limit_bytes: u64,
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub deleted_files: usize,
    pub deleted_bytes: u64,
}

#[derive(Debug, Clone)]
struct WorkDirFile {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

fn collect_work_dir_files(root: &Path, files: &mut Vec<WorkDirFile>) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }

    for entry in fs::read_dir(root).map_err(|e| format!("failed to read work directory: {e}"))? {
        let entry = entry.map_err(|e| format!("failed to read work directory entry: {e}"))?;
        let path = entry.path();
        let meta = entry
            .metadata()
            .map_err(|e| format!("failed to stat work directory entry: {e}"))?;
        if meta.is_dir() {
            collect_work_dir_files(&path, files)?;
        } else if meta.is_file() {
            files.push(WorkDirFile {
                path,
                size: meta.len(),
                modified: meta.modified().unwrap_or(UNIX_EPOCH),
            });
        }
    }
    Ok(())
}

fn cleanup_work_dir_internal() -> Result<WorkDirCleanupResult, String> {
    let (cfg, _, _) = load_app_config_internal()?;
    let work_dir = PathBuf::from(cfg.work_dir.trim());
    if work_dir.as_os_str().is_empty() {
        return Err("work directory is empty".to_string());
    }
    fs::create_dir_all(&work_dir).map_err(|e| format!("failed to create work directory: {e}"))?;

    let limit_gb = if cfg.work_dir_cleanup_limit_gb.is_finite() && cfg.work_dir_cleanup_limit_gb > 0.0 {
        cfg.work_dir_cleanup_limit_gb
    } else {
        default_work_dir_cleanup_limit_gb()
    };
    let limit_bytes = (limit_gb * 1024.0 * 1024.0 * 1024.0).round() as u64;
    let mut files = Vec::new();
    collect_work_dir_files(&work_dir, &mut files)?;
    let before_bytes = files.iter().map(|file| file.size).sum::<u64>();
    let mut after_bytes = before_bytes;
    let mut deleted_files = 0usize;
    let mut deleted_bytes = 0u64;

    if after_bytes > limit_bytes {
        files.sort_by_key(|file| file.modified);
        for file in files {
            if after_bytes <= limit_bytes {
                break;
            }
            match fs::remove_file(&file.path) {
                Ok(()) => {
                    after_bytes = after_bytes.saturating_sub(file.size);
                    deleted_files += 1;
                    deleted_bytes = deleted_bytes.saturating_add(file.size);
                }
                Err(_) => {
                    // Best effort cleanup: skip files currently locked by playback/rendering.
                }
            }
        }
    }

    Ok(WorkDirCleanupResult {
        work_dir: work_dir.display().to_string(),
        limit_bytes,
        before_bytes,
        after_bytes,
        deleted_files,
        deleted_bytes,
    })
}

#[tauri::command]
fn cleanup_work_dir() -> Result<WorkDirCleanupResult, String> {
    cleanup_work_dir_internal()
}

#[tauri::command]
fn move_file_to_path(source_path: String, target_path: String) -> Result<String, String> {
    let source = PathBuf::from(source_path.trim());
    let target = PathBuf::from(target_path.trim());
    if source.as_os_str().is_empty() {
        return Err("source path is empty".to_string());
    }
    if target.as_os_str().is_empty() {
        return Err("target path is empty".to_string());
    }
    if !source.exists() {
        return Err(format!("source file does not exist: {}", source.display()));
    }
    if target.exists() {
        return Err(format!("target file already exists: {}", target.display()));
    }
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create target directory: {e}"))?;
        }
    }

    match fs::rename(&source, &target) {
        Ok(()) => Ok(target.display().to_string()),
        Err(_) => {
            fs::copy(&source, &target).map_err(|e| format!("failed to copy rendered file to target: {e}"))?;
            fs::remove_file(&source).map_err(|e| format!("failed to remove temporary rendered file: {e}"))?;
            Ok(target.display().to_string())
        }
    }
}

#[tauri::command]
fn get_app_config() -> Result<AppConfigResponse, String> {
    let (payload, path, scope) = load_app_config_internal()?;
    Ok(app_config_response(payload, path, scope))
}

#[tauri::command]
fn save_app_config(config: AppConfigPayload) -> Result<AppConfigResponse, String> {
    save_app_config_internal(config)
}

#[tauri::command]
fn backup_ui_state_snapshot(snapshot: serde_json::Value) -> Result<UiStateBackupResponse, String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file_name = format!("naVShorts.ui-state-backup-{}.json", stamp);
    let primary = exe_dir().join(&file_name);
    let fallback_root = fallback_app_config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let fallback = fallback_root.join(&file_name);
    let json = serde_json::to_string_pretty(&snapshot)
        .map_err(|e| format!("failed to serialize ui state backup: {e}"))?;

    let write_to = |path: &Path| -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create backup directory: {e}"))?;
        }
        fs::write(path, &json).map_err(|e| format!("failed to write ui state backup: {e}"))
    };

    match write_to(&primary) {
        Ok(()) => Ok(UiStateBackupResponse {
            backup_path: primary.display().to_string(),
            backup_scope: "exe-dir".to_string(),
        }),
        Err(err) => {
            if write_to(&fallback).is_ok() {
                Ok(UiStateBackupResponse {
                    backup_path: fallback.display().to_string(),
                    backup_scope: "localappdata".to_string(),
                })
            } else {
                Err(err)
            }
        }
    }
}


#[tauri::command]
fn pick_video_file() -> Result<Option<String>, String> {
    let picked = FileDialog::new()
        .add_filter("Video", &["mp4", "mov", "mkv", "avi", "webm"])
        .pick_file();

    Ok(picked.map(|p| p.display().to_string()))
}

#[tauri::command]
fn pick_image_file() -> Result<Option<String>, String> {
    let picked = FileDialog::new()
        .add_filter("Image", &["png", "jpg", "jpeg", "webp", "bmp"])
        .pick_file();

    Ok(picked.map(|p| p.display().to_string()))
}

#[tauri::command]
fn pick_folder() -> Result<Option<String>, String> {
    pick_folder_with_default(None)
}

#[tauri::command]
fn pick_folder_with_default(start_dir: Option<String>) -> Result<Option<String>, String> {
    let mut dialog = FileDialog::new();
    let configured = start_dir
        .and_then(|s| {
            let trimmed = s.trim().to_string();
            if trimmed.is_empty() { None } else { Some(trimmed) }
        })
        .or_else(|| load_app_config_internal().ok().map(|(cfg, _, _)| cfg.target_face_folder))
        .unwrap_or_else(default_target_face_folder_value);
    if !configured.trim().is_empty() {
        let dir = PathBuf::from(configured.trim());
        if dir.exists() {
            dialog = dialog.set_directory(&dir);
        }
    }
    let picked = dialog.pick_folder();
    Ok(picked.map(|p| p.display().to_string()))
}

#[tauri::command]
fn pick_json_file() -> Result<Option<String>, String> {
    pick_json_file_with_default(None)
}

#[tauri::command]
fn pick_json_file_with_default(start_dir: Option<String>) -> Result<Option<String>, String> {
    let mut dialog = FileDialog::new().add_filter("JSON", &["json"]);
    let configured = start_dir
        .and_then(|s| {
            let trimmed = s.trim().to_string();
            if trimmed.is_empty() { None } else { Some(trimmed) }
        })
        .or_else(|| {
            load_app_config_internal().ok().map(|(cfg, _, _)| {
                if cfg.assist_json_dir.trim().is_empty() {
                    cfg.work_dir
                } else {
                    cfg.assist_json_dir
                }
            })
        })
        .unwrap_or_else(default_work_dir_value);
    if !configured.trim().is_empty() {
        let dir = PathBuf::from(configured.trim());
        if dir.exists() {
            dialog = dialog.set_directory(&dir);
        }
    }
    let picked = dialog.pick_file();
    Ok(picked.map(|p| p.display().to_string()))
}


fn make_ascii_safe_temp_copy_if_needed(input: &Path, prefix: &str) -> Result<(PathBuf, Option<PathBuf>), String> {
    let needs_ascii_copy = input
        .to_string_lossy()
        .chars()
        .any(|ch| !ch.is_ascii());

    if !needs_ascii_copy {
        return Ok((input.to_path_buf(), None));
    }

    let ext = input
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("tmp");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let temp_root = std::env::temp_dir().join("naVShorts_ascii_input");
    fs::create_dir_all(&temp_root)
        .map_err(|e| format!("failed to create temp input directory: {e}"))?;
    let temp_path = temp_root.join(format!("{prefix}_{stamp}.{ext}"));
    fs::copy(input, &temp_path)
        .map_err(|e| format!("failed to create ASCII-safe temp copy: {e}"))?;

    Ok((temp_path.clone(), Some(temp_path)))
}
fn load_manual_assist_project(path: &Path) -> Result<ManualAssistProject, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("failed to read assist json: {e}"))?;
    serde_json::from_str::<ManualAssistProject>(&text).map_err(|e| format!("invalid assist json: {e}"))
}

#[tauri::command]
fn save_manual_assist_json(
    path: String,
    source_video: Option<String>,
    target_face_path: Option<String>,
    assist_tracking_engine: Option<String>,
    anchors: Vec<ManualAssistAnchor>,
) -> Result<ManualAssistProject, String> {
    let output = PathBuf::from(path.trim());
    if output.as_os_str().is_empty() {
        return Err("Assist JSON path is empty".to_string());
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create assist json directory: {e}"))?;
        }
    }
    let project = ManualAssistProject { source_video, target_face_path, assist_tracking_engine, anchors };
    let json = serde_json::to_string_pretty(&project).map_err(|e| format!("failed to serialize assist json: {e}"))?;
    fs::write(&output, json).map_err(|e| format!("failed to write assist json: {e}"))?;
    Ok(project)
}

#[tauri::command]
fn load_manual_assist_json(path: String) -> Result<ManualAssistProject, String> {
    let input = PathBuf::from(path.trim());
    if input.as_os_str().is_empty() {
        return Err("Assist JSON path is empty".to_string());
    }
    load_manual_assist_project(&input)
}

#[tauri::command]
fn open_video(path: String, state: State<AppState>) -> Result<VideoInfo, String> {
    let input = PathBuf::from(&path);
    if !input.exists() {
        return Err(format!("Input file does not exist: {path}"));
    }

    let ffprobe = ffprobe_binary().map_err(|e| format!("{e:#}"))?;
    let info = probe_video(&ffprobe, &input).map_err(|e| format!("{e:#}"))?;

    let mut project = state.project.lock().map_err(|_| "State lock poisoned")?;
    project.input_video = Some(path.clone());
    project.video_info = Some(info.clone());
    project.beat_map = None;

    Ok(info)
}

#[tauri::command]
fn create_preview_video(path: String) -> Result<String, String> {
    let input = PathBuf::from(path.trim());
    if !input.exists() {
        return Err(format!("Input file does not exist: {}", path));
    }
    let ffmpeg = ffmpeg_binary().map_err(|e| format!("{e:#}"))?;
    let preview_root = configured_preview_root();
    let preview = create_preview_proxy(&ffmpeg, &input, Some(preview_root.as_path())).map_err(|e| format!("{e:#}"))?;
    Ok(preview.display().to_string())
}

#[tauri::command]
fn create_preview_video_with_audio(path: String) -> Result<String, String> {
    let input = PathBuf::from(path.trim());
    if !input.exists() {
        return Err(format!("Input file does not exist: {}", path));
    }
    let ffmpeg = ffmpeg_binary().map_err(|e| format!("{e:#}"))?;
    let preview_root = configured_preview_root();
    let preview = create_preview_proxy_with_audio(&ffmpeg, &input, Some(preview_root.as_path()), true)
        .map_err(|e| format!("{e:#}"))?;
    Ok(preview.display().to_string())
}


#[tauri::command]
fn inspect_preview_video(path: String) -> Result<serde_json::Value, String> {
    let input = PathBuf::from(path.trim());
    if input.as_os_str().is_empty() {
        return Err("Preview path is empty".to_string());
    }
    let ffprobe = ffprobe_binary().map_err(|e| format!("{e:#}"))?;
    inspect_preview_proxy(&ffprobe, &input).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn read_preview_video_base64(path: String) -> Result<serde_json::Value, String> {
    let input = PathBuf::from(path.trim());
    if input.as_os_str().is_empty() {
        return Err("Preview path is empty".to_string());
    }
    let bytes = fs::read(&input).map_err(|e| format!("failed to read preview video: {e}"))?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(serde_json::json!({
        "path": input.display().to_string(),
        "base64": encoded
    }))
}

#[tauri::command]
fn analyze_beats(path: String, sensitivity: f64, state: State<AppState>) -> Result<BeatMap, String> {
    let sensitivity = sensitivity.clamp(0.0, 1.0);
    let ffmpeg = ffmpeg_binary().map_err(|e| format!("{e:#}"))?;
    let input_path = PathBuf::from(path.trim());
    let (analysis_input, cleanup_path) = make_ascii_safe_temp_copy_if_needed(&input_path, "beats_input")?;
    let raw_result = analyze_beats_from_video(&ffmpeg, &analysis_input, sensitivity).map_err(|e| format!("{e:#}"));
    if let Some(temp_path) = cleanup_path {
        let _ = fs::remove_file(temp_path);
    }
    let raw = raw_result?;
    let normalized = normalize_beat_map(&raw);

    let beat_map = BeatMap { points: normalized };
    let mut project = state.project.lock().map_err(|_| "State lock poisoned")?;
    project.beat_map = Some(beat_map.clone());

    Ok(beat_map)
}

#[tauri::command]
fn set_effects(config: EffectsConfig, state: State<AppState>) -> Result<ProjectState, String> {
    config.validate()?;

    let mut project = state.project.lock().map_err(|_| "State lock poisoned")?;
    project.effects = config;
    Ok(project.clone())
}

#[tauri::command]
fn get_project(state: State<AppState>) -> Result<ProjectState, String> {
    let project = state.project.lock().map_err(|_| "State lock poisoned")?;
    Ok(project.clone())
}

fn preset_frame_rate(preset: &ExportPreset) -> u32 {
    match preset {
        ExportPreset::Shorts1080x1920 => 30,
        ExportPreset::Reels1080x1920 => 30,
        ExportPreset::Vertical4K2160x3840 => 30,
    }
}

fn preset_dimensions(preset: &ExportPreset) -> (u32, u32) {
    match preset {
        ExportPreset::Shorts1080x1920 => (1080, 1920),
        ExportPreset::Reels1080x1920 => (1080, 1920),
        ExportPreset::Vertical4K2160x3840 => (2160, 3840),
    }
}

#[tauri::command]
fn render(request: RenderRequest, state: State<AppState>) -> Result<String, String> {
    let project = state.project.lock().map_err(|_| "State lock poisoned")?.clone();
    let input_video = project
        .input_video
        .clone()
        .ok_or_else(|| "No input video loaded".to_string())?;

    let info = project
        .video_info
        .clone()
        .ok_or_else(|| "Video metadata missing; re-open the input video".to_string())?;

    project.effects.validate()?;

    let output_path = request.output_path.trim().to_string();
    if output_path.is_empty() {
        return Err("Output path is empty".to_string());
    }
    if input_video.eq_ignore_ascii_case(&output_path) {
        return Err("Output path must be different from input video path".to_string());
    }

    let ffmpeg = ffmpeg_binary().map_err(|e| format!("{e:#}"))?;
    let ffmpeg_ver = tool_version_line(&ffmpeg).unwrap_or_else(|_| "unknown".to_string());
    let available_hw = detect_hardware_encoders(&ffmpeg).map_err(|e| format!("{e:#}"))?;
    let requested_encoder = request.encoder.clone().unwrap_or(VideoEncoder::Auto);
    let chosen_encoder = resolve_encoder(requested_encoder.clone(), &available_hw)?;
    let frame_rate = if request.preview { 24 } else { preset_frame_rate(&request.preset) };
    let (out_width, out_height) = if request.preview {
        (540, 960)
    } else {
        preset_dimensions(&request.preset)
    };

    let beat_points = project
        .beat_map
        .as_ref()
        .map(|m| m.points.len())
        .unwrap_or(0);

    let bounce_expr = match &project.beat_map {
        Some(map) => decay_envelope(&map.points, project.effects.bounce_strength, 0.20),
        None => "0".to_string(),
    };
    let beat_zoom_expr = match project.effects.zoom_mode {
        ZoomMode::ZoomInOutBeat => project
            .beat_map
            .as_ref()
            .map(|map| alternating_zoom_envelope(&map.points, project.effects.zoom_strength, 0.24)),
        ZoomMode::ZoomInOutLoop => Some(dynamic_loop_zoom_envelope(
            project.beat_map.as_ref().map(|m| m.points.as_slice()),
            project.effects.zoom_strength,
        )),
        _ => None,
    };

    let filtergraph = build_filtergraph(
        &project.effects.zoom_mode,
        project.effects.zoom_strength,
        beat_zoom_expr.as_deref(),
        project.effects.motion_blur_strength,
        &bounce_expr,
        out_width,
        out_height,
    );

    let job_id = Uuid::new_v4().to_string();
    let status = Arc::new(Mutex::new(RenderStatus {
        job_id: job_id.clone(),
        state: RenderState::Queued,
        progress: 0.0,
        message: "Queued".to_string(),
        output_path: None,
    }));

    {
        let mut renders = state.renders.lock().map_err(|_| "State lock poisoned")?;
        renders.insert(job_id.clone(), status.clone());
    }

    let effects_for_log = project.effects.clone();
    let preset_for_log = request.preset.clone();

    std::thread::spawn(move || {
        let started_at = SystemTime::now();
        let started_timer = Instant::now();

        {
            if let Ok(mut s) = status.lock() {
                s.state = RenderState::Running;
                s.message = "Rendering started".to_string();
            }
        }

        let mut effective_encoder = chosen_encoder.clone();
        let mut render_result = render_with_ffmpeg(
            &ffmpeg,
            Path::new(&input_video),
            Path::new(&output_path),
            &filtergraph,
            out_width,
            out_height,
            !request.preview,
            frame_rate,
            info.duration_sec,
            effective_encoder.clone(),
            |progress: f64, message: String| {
                if let Ok(mut s) = status.lock() {
                    s.progress = progress.clamp(0.0, 1.0);
                    s.message = message;
                }
            },
        );

        if matches!(requested_encoder, VideoEncoder::Auto)
            && matches!(effective_encoder, VideoEncoder::Nvidia)
            && render_result.as_ref().err().map(|e| is_nvenc_runtime_driver_error(&format!("{e:#}"))).unwrap_or(false)
        {
            if let Ok(mut s) = status.lock() {
                s.message = "NVENC driver mismatch detected. Retrying with CPU (libx264)...".to_string();
            }
            effective_encoder = VideoEncoder::Cpu;
            render_result = render_with_ffmpeg(
                &ffmpeg,
                Path::new(&input_video),
                Path::new(&output_path),
                &filtergraph,
                out_width,
                out_height,
                !request.preview,
                frame_rate,
                info.duration_sec,
                effective_encoder.clone(),
                |progress: f64, message: String| {
                    if let Ok(mut s) = status.lock() {
                        s.progress = progress.clamp(0.0, 1.0);
                        s.message = format!("CPU fallback: {message}");
                    }
                },
            );
        }

        let elapsed_sec = started_timer.elapsed().as_secs_f64();
        let finished_at = SystemTime::now();

        let mut final_message = String::new();
        let mut final_ok = false;

        if let Ok(mut s) = status.lock() {
            match &render_result {
                Ok(_) => {
                    s.state = RenderState::Completed;
                    s.progress = 1.0;
                    s.message = "Render completed".to_string();
                    s.output_path = Some(output_path.clone());
                    final_message = s.message.clone();
                    final_ok = true;
                }
                Err(err) => {
                    s.state = RenderState::Failed;
                    s.message = format!("Render failed: {err:#}");
                    final_message = s.message.clone();
                }
            }
        }

        let _ = write_export_log(
            &output_path,
            LogSnapshot {
                success: final_ok,
                status_message: final_message,
                started_at,
                finished_at,
                elapsed_sec,
                input_video: input_video.clone(),
                output_video: output_path.clone(),
                ffmpeg_path: ffmpeg.display().to_string(),
                ffmpeg_version: ffmpeg_ver.clone(),
                requested_encoder,
                chosen_encoder,
                available_hw,
                preset: preset_for_log,
                width: out_width,
                height: out_height,
                frame_rate,
                effects: effects_for_log,
                beat_points,
                filter_len: filtergraph.len(),
                render_report: render_result.ok(),
            },
        );
    });

    Ok(job_id)
}

#[tauri::command]
fn render_cine_motion(request: CineMotionRenderRequest, state: State<AppState>) -> Result<String, String> {
    let input_video = request.input_path.trim().to_string();
    let output_path = request.output_path.trim().to_string();
    if input_video.is_empty() {
        return Err("Input path is empty".to_string());
    }
    if output_path.is_empty() {
        return Err("Output path is empty".to_string());
    }
    if input_video.eq_ignore_ascii_case(&output_path) {
        return Err("Output path must be different from input video path".to_string());
    }
    if request.events.is_empty() {
        return Err("Add at least one Cine Motion event before rendering.".to_string());
    }
    for event in &request.events {
        event.validate()?;
    }

    let ffmpeg = ffmpeg_binary().map_err(|e| format!("{e:#}"))?;
    let ffprobe = ffprobe_binary().map_err(|e| format!("{e:#}"))?;
    let info = probe_video(&ffprobe, Path::new(&input_video)).map_err(|e| format!("{e:#}"))?;
    let ffmpeg_ver = tool_version_line(&ffmpeg).unwrap_or_else(|_| "unknown".to_string());
    let available_hw = detect_hardware_encoders(&ffmpeg).map_err(|e| format!("{e:#}"))?;
    let requested_encoder = request.encoder.clone().unwrap_or(VideoEncoder::Auto);
    let chosen_encoder = resolve_encoder(requested_encoder.clone(), &available_hw)?;
    let frame_rate = if request.preview { 15 } else { preset_frame_rate(&request.preset) };
    let (out_width, out_height) = if request.preview {
        (360, 640)
    } else {
        preset_dimensions(&request.preset)
    };
    let preview_start_sec = if request.preview {
        let requested = request.preview_start_sec.unwrap_or(0.0);
        Some(requested.clamp(0.0, info.duration_sec.max(0.0)))
    } else {
        None
    };
    let preview_duration_sec = if request.preview {
        let requested = request.preview_duration_sec.unwrap_or(8.0);
        let remaining = (info.duration_sec - preview_start_sec.unwrap_or(0.0)).max(0.1);
        Some(requested.clamp(2.0, 12.0).min(remaining))
    } else {
        None
    };
    let filtergraph = build_cine_motion_filtergraph(&request.events, out_width, out_height);

    let job_id = Uuid::new_v4().to_string();
    let status = Arc::new(Mutex::new(RenderStatus {
        job_id: job_id.clone(),
        state: RenderState::Queued,
        progress: 0.0,
        message: "Queued".to_string(),
        output_path: None,
    }));

    {
        let mut renders = state.renders.lock().map_err(|_| "State lock poisoned")?;
        renders.insert(job_id.clone(), status.clone());
    }

    std::thread::spawn(move || {
        let started_at = SystemTime::now();
        let started_timer = Instant::now();

        if let Ok(mut s) = status.lock() {
            s.state = RenderState::Running;
            s.progress = 0.08;
            s.message = format!("Preparing Cine Motion render (events={})...", request.events.len());
        }

        let mut effective_encoder = chosen_encoder.clone();
        let mut render_result = render_with_ffmpeg_segment(
            &ffmpeg,
            Path::new(&input_video),
            Path::new(&output_path),
            &filtergraph,
            out_width,
            out_height,
            !request.preview,
            frame_rate,
            info.duration_sec,
            preview_start_sec,
            preview_duration_sec,
            effective_encoder.clone(),
            |progress: f64, message: String| {
                if let Ok(mut s) = status.lock() {
                    s.progress = (0.12 + progress.clamp(0.0, 1.0) * 0.88).clamp(0.0, 1.0);
                    s.message = message;
                }
            },
        );

        if matches!(requested_encoder, VideoEncoder::Auto)
            && matches!(effective_encoder, VideoEncoder::Nvidia)
            && render_result.as_ref().err().map(|e| is_nvenc_runtime_driver_error(&format!("{e:#}"))).unwrap_or(false)
        {
            if let Ok(mut s) = status.lock() {
                s.message = "NVENC driver mismatch detected. Retrying Cine Motion render with CPU (libx264)...".to_string();
            }
            effective_encoder = VideoEncoder::Cpu;
            render_result = render_with_ffmpeg_segment(
                &ffmpeg,
                Path::new(&input_video),
                Path::new(&output_path),
                &filtergraph,
                out_width,
                out_height,
                !request.preview,
                frame_rate,
                info.duration_sec,
                preview_start_sec,
                preview_duration_sec,
                effective_encoder.clone(),
                |progress: f64, message: String| {
                    if let Ok(mut s) = status.lock() {
                        s.progress = (0.12 + progress.clamp(0.0, 1.0) * 0.88).clamp(0.0, 1.0);
                        s.message = format!("CPU fallback: {message}");
                    }
                },
            );
        }

        let elapsed_sec = started_timer.elapsed().as_secs_f64();
        let finished_at = SystemTime::now();

        let mut final_message = String::new();
        let mut final_ok = false;

        if let Ok(mut s) = status.lock() {
            match &render_result {
                Ok(_) => {
                    s.state = RenderState::Completed;
                    s.progress = 1.0;
                    s.message = format!("Cine Motion render completed (events={})", request.events.len());
                    s.output_path = Some(output_path.clone());
                    final_message = s.message.clone();
                    final_ok = true;
                }
                Err(err) => {
                    s.state = RenderState::Failed;
                    s.message = format!("Render failed: {err:#}");
                    final_message = s.message.clone();
                }
            }
        }

        let _ = write_export_log(
            &output_path,
            LogSnapshot {
                success: final_ok,
                status_message: final_message,
                started_at,
                finished_at,
                elapsed_sec,
                input_video: input_video.clone(),
                output_video: output_path.clone(),
                ffmpeg_path: ffmpeg.display().to_string(),
                ffmpeg_version: ffmpeg_ver.clone(),
                requested_encoder,
                chosen_encoder: effective_encoder,
                available_hw,
                preset: request.preset.clone(),
                width: out_width,
                height: out_height,
                frame_rate,
                effects: EffectsConfig {
                    zoom_mode: ZoomMode::None,
                    zoom_strength: 0.0,
                    bounce_strength: 0.0,
                    beat_sensitivity: 0.0,
                    motion_blur_strength: 0.0,
                },
                beat_points: request.events.len(),
                filter_len: filtergraph.len(),
                render_report: render_result.ok(),
            },
        );
    });

    Ok(job_id)
}

#[tauri::command]
fn render_reframe(request: ReframeRenderRequest, state: State<AppState>) -> Result<String, String> {
    let input_video = request.input_path.trim().to_string();
    let output_path = request.output_path.trim().to_string();

    if input_video.is_empty() {
        return Err("Input path is empty".to_string());
    }
    if output_path.is_empty() {
        return Err("Output path is empty".to_string());
    }
    if input_video.eq_ignore_ascii_case(&output_path) {
        return Err("Output path must be different from input video path".to_string());
    }

    let input_path = PathBuf::from(&input_video);
    if !input_path.exists() {
        return Err(format!("Input file does not exist: {input_video}"));
    }

    let job_id = Uuid::new_v4().to_string();
    let status = Arc::new(Mutex::new(RenderStatus {
        job_id: job_id.clone(),
        state: RenderState::Queued,
        progress: 0.0,
        message: "Queued (preparing reframe job)".to_string(),
        output_path: None,
    }));

    {
        let mut renders = state.renders.lock().map_err(|_| "State lock poisoned")?;
        renders.insert(job_id.clone(), status.clone());
    }

    let preview = request.preview;
    let requested_encoder = request.encoder.clone().unwrap_or(VideoEncoder::Auto);
    let tracking_strength = request.tracking_strength.clamp(0.0, 1.0);
    let identity_threshold = request.identity_threshold.clamp(0.0, 1.0);
    let stability = request.stability.clamp(0.0, 1.0);
    let target_face_path = request.target_face_path.clone();
    let assist_json_path = request.assist_json_path.clone();
    let tracking_engine = request.tracking_engine.clone();

    std::thread::spawn(move || {
        let started_at = SystemTime::now();
        let started_timer = Instant::now();

        let mut ffmpeg_path_for_log = "(not resolved)".to_string();
        let mut ffmpeg_ver_for_log = "unknown".to_string();
        let mut available_hw_for_log: Vec<String> = Vec::new();
        let mut chosen_encoder_for_log = requested_encoder.clone();
        let mut width_for_log = 1080u32;
        let mut height_for_log = 1920u32;
        let mut frame_rate_for_log = if preview { 24 } else { 30 };
        let mut beat_points_for_log = 0usize;
        let mut filter_len_for_log = 0usize;
        let mut render_report_for_log: Option<media::RenderExecutionReport> = None;

        if let Ok(mut s) = status.lock() {
            s.state = RenderState::Running;
            s.progress = 0.02;
            s.message = "Starting reframe pipeline...".to_string();
        }

        let ffmpeg = match ffmpeg_binary() {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err:#}");
                }
                return;
            }
        };
        let ffprobe = match ffprobe_binary() {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err:#}");
                }
                return;
            }
        };

        ffmpeg_path_for_log = ffmpeg.display().to_string();
        ffmpeg_ver_for_log = tool_version_line(&ffmpeg).unwrap_or_else(|_| "unknown".to_string());

        if let Ok(mut s) = status.lock() {
            s.progress = 0.06;
            s.message = "Reading source metadata...".to_string();
        }
        let info = match probe_video(&ffprobe, &input_path) {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err:#}");
                }
                return;
            }
        };

        if let Ok(mut s) = status.lock() {
            s.progress = 0.10;
            s.message = "Detecting available encoders...".to_string();
        }
        let available_hw = match detect_hardware_encoders(&ffmpeg) {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err:#}");
                }
                return;
            }
        };
        available_hw_for_log = available_hw.clone();

        let chosen_encoder = match resolve_encoder(requested_encoder.clone(), &available_hw) {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err}");
                }
                return;
            }
        };
        chosen_encoder_for_log = chosen_encoder.clone();

        let frame_rate = if preview { 24 } else { 30 };
        frame_rate_for_log = frame_rate;
        let high_res_source = info.width >= 3000 || info.height >= 1700;
        let (out_width, out_height) = if preview {
            (540, 960)
        } else if high_res_source {
            (2160, 3840)
        } else {
            (1080, 1920)
        };
        width_for_log = out_width;
        height_for_log = out_height;

        let mut track_points = Vec::new();
        match tracking_engine {
            ReframeTrackingEngine::FaceIdentity => {
                if let Some(face_path_raw) = target_face_path.as_ref() {
                    let face_path_trim = face_path_raw.trim();
                    if !face_path_trim.is_empty() {
                        let face_path = PathBuf::from(face_path_trim);
                        if face_path.exists() {
                            if let Ok(mut s) = status.lock() {
                                s.progress = 0.16;
                                s.message = format!(
                                    "Analyzing face track points... (strength={:.2}, id={:.2}, stab={:.2})",
                                    tracking_strength, identity_threshold, stability
                                );
                            }
                            track_points = match estimate_face_track_points(
                                &ffmpeg,
                                &input_path,
                                &face_path,
                                info.width,
                                info.height,
                                tracking_strength,
                                identity_threshold,
                                stability,
                            ) {
                                Ok(v) => v,
                                Err(err) => {
                                    if let Ok(mut s) = status.lock() {
                                        s.state = RenderState::Failed;
                                        s.progress = 0.0;
                                        s.message = format!("face tracking analysis failed: {err:#}");
                                    }
                                    return;
                                }
                            };
                        }
                    }
                }
            }
            ReframeTrackingEngine::YoloDeepsortPerson => {
                if let Ok(mut s) = status.lock() {
                    s.progress = 0.16;
                    s.message = format!(
                        "Analyzing person track points (YOLO+DeepSORT)... (strength={:.2}, stab={:.2})",
                        tracking_strength, stability
                    );
                }
                track_points = match estimate_person_track_points(
                    &input_path,
                    info.width,
                    info.height,
                    tracking_strength,
                    stability,
                    target_face_path.as_ref().map(Path::new),
                    identity_threshold,
                ) {
                    Ok(v) => v,
                    Err(err) => {
                        if let Ok(mut s) = status.lock() {
                            s.state = RenderState::Failed;
                            s.progress = 0.0;
                            s.message = format!("person tracking analysis failed: {err:#}");
                        }
                        return;
                    }
                };
            }
            ReframeTrackingEngine::YoloBytetrackArcface => {
                if let Ok(mut s) = status.lock() {
                    s.progress = 0.16;
                    s.message = format!(
                        "Analyzing person track points (YOLO+ByteTrack+ArcFace)... (strength={:.2}, id={:.2}, stab={:.2})",
                        tracking_strength, identity_threshold, stability
                    );
                }
                track_points = match estimate_person_bytetrack_arcface_points(
                    &input_path,
                    info.width,
                    info.height,
                    tracking_strength,
                    stability,
                    target_face_path.as_ref().map(Path::new),
                    identity_threshold,
                ) {
                    Ok(v) => v,
                    Err(err) => {
                        if let Ok(mut s) = status.lock() {
                            s.state = RenderState::Failed;
                            s.progress = 0.0;
                            s.message = format!("person tracking analysis failed: {err:#}");
                        }
                        return;
                    }
                };
            }
            ReframeTrackingEngine::ManualAssistJson => {
                let assist_json_raw = assist_json_path.as_ref().map(|s| s.trim()).unwrap_or("");
                if assist_json_raw.is_empty() {
                    if let Ok(mut s) = status.lock() {
                        s.state = RenderState::Failed;
                        s.progress = 0.0;
                        s.message = "Manual Assist JSON path is empty".to_string();
                    }
                    return;
                }
                let assist_json_file = PathBuf::from(assist_json_raw);
                let assist_project = match load_manual_assist_project(&assist_json_file) {
                    Ok(v) => v,
                    Err(err) => {
                        if let Ok(mut s) = status.lock() {
                            s.state = RenderState::Failed;
                            s.progress = 0.0;
                            s.message = format!("assist json load failed: {err}");
                        }
                        return;
                    }
                };
                if let Ok(mut s) = status.lock() {
                    s.progress = 0.16;
                    s.message = format!(
                        "Analyzing manual assist anchors... (anchors={}, stab={:.2})",
                        assist_project.anchors.len(), stability
                    );
                }
                let assist_target_face_path = assist_project
                    .target_face_path
                    .as_ref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                let assist_tracking_engine = assist_project
                    .assist_tracking_engine
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                track_points = match estimate_manual_assist_track_points(
                    &ffmpeg,
                    &input_path,
                    info.width,
                    info.height,
                    &assist_project.anchors,
                    stability,
                    assist_target_face_path.as_deref().or_else(|| target_face_path.as_ref().map(Path::new)),
                    assist_tracking_engine,
                ) {
                    Ok(v) => v,
                    Err(err) => {
                        if let Ok(mut s) = status.lock() {
                            s.state = RenderState::Failed;
                            s.progress = 0.0;
                            s.message = format!("assist tracking analysis failed: {err:#}");
                        }
                        return;
                    }
                };
            }
        }
        beat_points_for_log = track_points.len();

        if let Ok(mut s) = status.lock() {
            s.progress = 0.24;
            s.message = if track_points.is_empty() {
                format!(
                    "Preparing FFmpeg filtergraph (center reframe, {}x{})...",
                    out_width, out_height
                )
            } else {
                format!(
                    "Preparing FFmpeg filtergraph ({}x{}, track points={})...",
                    out_width,
                    out_height,
                    track_points.len()
                )
            };
        }
        let filtergraph = build_reframe_filtergraph(out_width, out_height, &track_points);
        filter_len_for_log = filtergraph.len();

        if let Ok(mut s) = status.lock() {
            s.progress = 0.36;
            s.message = "Starting FFmpeg render...".to_string();
        }
        let render_result = render_with_ffmpeg(
            &ffmpeg,
            Path::new(&input_video),
            Path::new(&output_path),
            &filtergraph,
            out_width,
            out_height,
            !preview,
            frame_rate,
            info.duration_sec,
            chosen_encoder.clone(),
            |progress: f64, message: String| {
                if let Ok(mut s) = status.lock() {
                    s.progress = (0.30 + progress.clamp(0.0, 1.0) * 0.70).clamp(0.0, 1.0);
                    s.message = message;
                }
            },
        );
        if let Ok(report) = &render_result {
            render_report_for_log = Some(report.clone());
        }

        let elapsed_sec = started_timer.elapsed().as_secs_f64();
        let finished_at = SystemTime::now();

        let mut final_message = String::new();
        let mut final_ok = false;

        if let Ok(mut s) = status.lock() {
            match &render_result {
                Ok(_) => {
                    s.state = RenderState::Completed;
                    s.progress = 1.0;
                    s.message = if track_points.is_empty() {
                        format!("Reframe completed (center, {}x{})", out_width, out_height)
                    } else {
                        format!(
                            "Reframe completed ({}x{}, tracked, points={}, strength={:.2}, id={:.2}, stab={:.2}, engine={:?})",
                            out_width,
                            out_height,
                            track_points.len(),
                            tracking_strength,
                            identity_threshold,
                            stability,
                            tracking_engine
                        )
                    };
                    s.output_path = Some(output_path.clone());
                    final_message = s.message.clone();
                    final_ok = true;
                }
                Err(err) => {
                    s.state = RenderState::Failed;
                    s.message = format!("Render failed: {err:#}");
                    final_message = s.message.clone();
                }
            }
        }

        let _ = write_export_log(
            &output_path,
            LogSnapshot {
                success: final_ok,
                status_message: final_message,
                started_at,
                finished_at,
                elapsed_sec,
                input_video: input_video.clone(),
                output_video: output_path.clone(),
                ffmpeg_path: ffmpeg_path_for_log,
                ffmpeg_version: ffmpeg_ver_for_log,
                requested_encoder,
                chosen_encoder: chosen_encoder_for_log,
                available_hw: available_hw_for_log,
                preset: ExportPreset::Shorts1080x1920,
                width: width_for_log,
                height: height_for_log,
                frame_rate: frame_rate_for_log,
                effects: EffectsConfig {
                    zoom_mode: ZoomMode::None,
                    zoom_strength: 0.0,
                    bounce_strength: 0.0,
                    beat_sensitivity: 0.5,
                    motion_blur_strength: 0.0,
                },
                beat_points: beat_points_for_log,
                filter_len: filter_len_for_log,
                render_report: render_report_for_log,
            },
        );
    });

    Ok(job_id)
}

fn manual_anchors_to_track_points(anchors: &[ManualAssistAnchor], stability: f64) -> Result<Vec<ReframeTrackPoint>, String> {
    if anchors.is_empty() {
        return Err("No manual anchors were provided".to_string());
    }

    let mut points: Vec<ReframeTrackPoint> = anchors
        .iter()
        .filter_map(|a| {
            if !a.time_sec.is_finite() || !a.center_x_ratio.is_finite() {
                return None;
            }
            Some(ReframeTrackPoint {
                time_sec: a.time_sec.max(0.0),
                center_x_ratio: a.center_x_ratio.clamp(0.1, 0.9),
            })
        })
        .collect();

    if points.len() < 2 {
        return Err("At least 2 manual anchors are required".to_string());
    }

    points.sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap_or(std::cmp::Ordering::Equal));
    Ok(finalize_reframe_track_points(&points, stability, 180))
}

#[tauri::command]
fn render_reframe_assist(request: ManualReframeAssistRequest, state: State<AppState>) -> Result<String, String> {
    let input_video = request.input_path.trim().to_string();
    let output_path = request.output_path.trim().to_string();

    if input_video.is_empty() {
        return Err("Input path is empty".to_string());
    }
    if output_path.is_empty() {
        return Err("Output path is empty".to_string());
    }
    if input_video.eq_ignore_ascii_case(&output_path) {
        return Err("Output path must be different from input video path".to_string());
    }

    let input_path = PathBuf::from(&input_video);
    if !input_path.exists() {
        return Err(format!("Input file does not exist: {input_video}"));
    }

    let preview = request.preview;
    let stability = request.stability.clamp(0.0, 1.0);
    let requested_encoder = request.encoder.clone().unwrap_or(VideoEncoder::Auto);
    manual_anchors_to_track_points(&request.anchors, stability)?;
    let assist_anchors = request.anchors.clone();
    let anchor_count = assist_anchors.len();

    let job_id = Uuid::new_v4().to_string();
    let status = Arc::new(Mutex::new(RenderStatus {
        job_id: job_id.clone(),
        state: RenderState::Queued,
        progress: 0.0,
        message: "Queued (preparing assist reframe job)".to_string(),
        output_path: None,
    }));

    {
        let mut renders = state.renders.lock().map_err(|_| "State lock poisoned")?;
        renders.insert(job_id.clone(), status.clone());
    }

    std::thread::spawn(move || {
        let started_at = SystemTime::now();
        let started_timer = Instant::now();

        let mut ffmpeg_path_for_log = "(not resolved)".to_string();
        let mut ffmpeg_ver_for_log = "unknown".to_string();
        let mut available_hw_for_log: Vec<String> = Vec::new();
        let mut chosen_encoder_for_log = requested_encoder.clone();
        let mut width_for_log = 1080u32;
        let mut height_for_log = 1920u32;
        let mut frame_rate_for_log = if preview { 24 } else { 30 };
        let mut beat_points_for_log = 0usize;
        let mut filter_len_for_log = 0usize;
        let mut render_report_for_log: Option<media::RenderExecutionReport> = None;

        if let Ok(mut s) = status.lock() {
            s.state = RenderState::Running;
            s.progress = 0.02;
            s.message = format!("Starting assist reframe pipeline... (anchors={})", anchor_count);
        }

        let ffmpeg = match ffmpeg_binary() {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err:#}");
                }
                return;
            }
        };
        let ffprobe = match ffprobe_binary() {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err:#}");
                }
                return;
            }
        };

        ffmpeg_path_for_log = ffmpeg.display().to_string();
        ffmpeg_ver_for_log = tool_version_line(&ffmpeg).unwrap_or_else(|_| "unknown".to_string());

        if let Ok(mut s) = status.lock() {
            s.progress = 0.06;
            s.message = "Reading source metadata...".to_string();
        }
        let info = match probe_video(&ffprobe, &input_path) {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err:#}");
                }
                return;
            }
        };

        if let Ok(mut s) = status.lock() {
            s.progress = 0.10;
            s.message = format!("Analyzing assist anchors... (anchors={})", anchor_count);
        }
        let manual_track_points = match estimate_manual_assist_track_points(
            &ffmpeg,
            &input_path,
            info.width,
            info.height,
            &assist_anchors,
            stability,
            None,
            None,
        ) {
            Ok(v) => v,
            Err(_) => match manual_anchors_to_track_points(&assist_anchors, stability) {
                Ok(v) => v,
                Err(err) => {
                    if let Ok(mut s) = status.lock() {
                        s.state = RenderState::Failed;
                        s.progress = 0.0;
                        s.message = format!("Render failed: {err}");
                    }
                    return;
                }
            },
        };
        beat_points_for_log = manual_track_points.len();

        if let Ok(mut s) = status.lock() {
            s.progress = 0.14;
            s.message = format!("Assist track ready. sampled points={}", manual_track_points.len());
        }

        if let Ok(mut s) = status.lock() {
            s.progress = 0.18;
            s.message = "Detecting available encoders...".to_string();
        }
        let available_hw = match detect_hardware_encoders(&ffmpeg) {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err:#}");
                }
                return;
            }
        };
        available_hw_for_log = available_hw.clone();

        let chosen_encoder = match resolve_encoder(requested_encoder.clone(), &available_hw) {
            Ok(v) => v,
            Err(err) => {
                if let Ok(mut s) = status.lock() {
                    s.state = RenderState::Failed;
                    s.progress = 0.0;
                    s.message = format!("Render failed: {err}");
                }
                return;
            }
        };
        chosen_encoder_for_log = chosen_encoder.clone();

        let frame_rate = if preview { 24 } else { 30 };
        frame_rate_for_log = frame_rate;
        let high_res_source = info.width >= 3000 || info.height >= 1700;
        let (out_width, out_height) = if preview {
            (540, 960)
        } else if high_res_source {
            (2160, 3840)
        } else {
            (1080, 1920)
        };
        width_for_log = out_width;
        height_for_log = out_height;


        if let Ok(mut s) = status.lock() {
            s.progress = 0.30;
            s.message = format!("Building FFmpeg filtergraph ({}x{}, points={})...", out_width, out_height, manual_track_points.len());
        }
        let filtergraph = build_reframe_filtergraph(out_width, out_height, &manual_track_points);
        filter_len_for_log = filtergraph.len();

        if let Ok(mut s) = status.lock() {
            s.progress = 0.36;
            s.message = "Starting FFmpeg render...".to_string();
        }
        let render_result = render_with_ffmpeg(
            &ffmpeg,
            Path::new(&input_video),
            Path::new(&output_path),
            &filtergraph,
            out_width,
            out_height,
            !preview,
            frame_rate,
            info.duration_sec,
            chosen_encoder.clone(),
            |progress: f64, message: String| {
                if let Ok(mut s) = status.lock() {
                    s.progress = (0.30 + progress.clamp(0.0, 1.0) * 0.70).clamp(0.0, 1.0);
                    s.message = message;
                }
            },
        );
        if let Ok(report) = &render_result {
            render_report_for_log = Some(report.clone());
        }

        let elapsed_sec = started_timer.elapsed().as_secs_f64();
        let finished_at = SystemTime::now();

        let mut final_message = String::new();
        let mut final_ok = false;

        if let Ok(mut s) = status.lock() {
            match &render_result {
                Ok(_) => {
                    s.state = RenderState::Completed;
                    s.progress = 1.0;
                    s.message = format!(
                        "Assist reframe completed ({}x{}, manual anchors={}, points={})",
                        out_width,
                        out_height,
                        anchor_count,
                        manual_track_points.len()
                    );
                    s.output_path = Some(output_path.clone());
                    final_message = s.message.clone();
                    final_ok = true;
                }
                Err(err) => {
                    s.state = RenderState::Failed;
                    s.message = format!("Render failed: {err:#}");
                    final_message = s.message.clone();
                }
            }
        }

        let _ = write_export_log(
            &output_path,
            LogSnapshot {
                success: final_ok,
                status_message: final_message,
                started_at,
                finished_at,
                elapsed_sec,
                input_video: input_video.clone(),
                output_video: output_path.clone(),
                ffmpeg_path: ffmpeg_path_for_log,
                ffmpeg_version: ffmpeg_ver_for_log,
                requested_encoder,
                chosen_encoder: chosen_encoder_for_log,
                available_hw: available_hw_for_log,
                preset: ExportPreset::Shorts1080x1920,
                width: width_for_log,
                height: height_for_log,
                frame_rate: frame_rate_for_log,
                effects: EffectsConfig {
                    zoom_mode: ZoomMode::None,
                    zoom_strength: 0.0,
                    bounce_strength: 0.0,
                    beat_sensitivity: 0.5,
                    motion_blur_strength: 0.0,
                },
                beat_points: beat_points_for_log,
                filter_len: filter_len_for_log,
                render_report: render_report_for_log,
            },
        );
    });

    Ok(job_id)
}

#[tauri::command]
fn get_render_status(job_id: String, state: State<AppState>) -> Result<RenderStatus, String> {
    let renders = state.renders.lock().map_err(|_| "State lock poisoned")?;
    let status = renders
        .get(&job_id)
        .ok_or_else(|| format!("Unknown render job: {job_id}"))?;

    let snapshot = status.lock().map_err(|_| "Status lock poisoned")?.clone();
    Ok(snapshot)
}

#[tauri::command]
fn verify_runtime_tools() -> Result<Vec<String>, String> {
    let ffmpeg = ffmpeg_binary().map_err(|e| format!("{e:#}"))?;
    let ffprobe = ffprobe_binary().map_err(|e| format!("{e:#}"))?;

    Ok(vec![
        format!("ffmpeg={}", ffmpeg.display()),
        format!("ffmpeg_version={}", tool_version_line(&ffmpeg).map_err(|e| format!("{e:#}"))?),
        format!("ffprobe={}", ffprobe.display()),
        format!("ffprobe_version={}", tool_version_line(&ffprobe).map_err(|e| format!("{e:#}"))?),
    ])
}


#[tauri::command]
fn verify_onnx_runtime_assets() -> Result<Vec<String>, String> {
    Ok(verify_onnx_assets())
}

#[tauri::command]
fn score_face_folder(path: String) -> Result<serde_json::Value, String> {
    let folder = PathBuf::from(path.trim());
    if !folder.exists() || !folder.is_dir() {
        return Err("Target face folder does not exist or is not a directory".to_string());
    }
    score_face_folder_with_onnx_python(&folder).map_err(|e| format!("{e:#}"))
}#[tauri::command]
fn score_and_move_face_folder(path: String) -> Result<serde_json::Value, String> {
    let folder = PathBuf::from(path.trim());
    if !folder.exists() || !folder.is_dir() {
        return Err("Target face folder does not exist or is not a directory".to_string());
    }

    let score = score_face_folder_with_onnx_python(&folder).map_err(|e| format!("{e:#}"))?;
    let parent = folder.parent().map(PathBuf::from).unwrap_or_else(|| folder.clone());
    let botu_dir = parent.join("botu");
    fs::create_dir_all(&botu_dir).map_err(|e| format!("failed to create botu dir: {e}"))?;

    let mut moved: Vec<serde_json::Value> = Vec::new();
    let mut skipped: Vec<serde_json::Value> = Vec::new();
    let mut errors: Vec<serde_json::Value> = Vec::new();

    let items = score
        .get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    for item in items {
        let recommendation = item
            .get("recommendation")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if recommendation != "exclude" {
            continue;
        }

        let src_str = match item.get("path").and_then(|v| v.as_str()) {
            Some(v) => v,
            None => {
                errors.push(serde_json::json!({
                    "reason": "missing path in score item",
                    "item": item
                }));
                continue;
            }
        };

        let src = PathBuf::from(src_str);
        if !src.exists() || !src.is_file() {
            skipped.push(serde_json::json!({
                "path": src.display().to_string(),
                "reason": "file missing"
            }));
            continue;
        }
        if src.starts_with(&botu_dir) {
            skipped.push(serde_json::json!({
                "path": src.display().to_string(),
                "reason": "already under botu"
            }));
            continue;
        }

        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("invalid file name: {}", src.display()))?;

        let mut dst = botu_dir.join(name);
        if dst.exists() {
            let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
            let ext = src.extension().and_then(|s| s.to_str()).unwrap_or("");
            let mut i = 1u32;
            loop {
                let candidate = if ext.is_empty() {
                    format!("{stem}_{i}")
                } else {
                    format!("{stem}_{i}.{ext}")
                };
                dst = botu_dir.join(candidate);
                if !dst.exists() {
                    break;
                }
                i += 1;
            }
        }

        match fs::rename(&src, &dst) {
            Ok(_) => {
                moved.push(serde_json::json!({
                    "from": src.display().to_string(),
                    "to": dst.display().to_string()
                }));
            }
            Err(rename_err) => {
                match fs::copy(&src, &dst) {
                    Ok(_) => match fs::remove_file(&src) {
                        Ok(_) => {
                            moved.push(serde_json::json!({
                                "from": src.display().to_string(),
                                "to": dst.display().to_string(),
                                "via": "copy_remove"
                            }));
                        }
                        Err(remove_err) => {
                            errors.push(serde_json::json!({
                                "from": src.display().to_string(),
                                "to": dst.display().to_string(),
                                "reason": format!("copy ok but remove failed: {remove_err}")
                            }));
                        }
                    },
                    Err(copy_err) => {
                        errors.push(serde_json::json!({
                            "from": src.display().to_string(),
                            "to": dst.display().to_string(),
                            "reason": format!("rename failed: {rename_err}; copy failed: {copy_err}")
                        }));
                    }
                }
            }
        }
    }

    Ok(serde_json::json!({
        "folder": folder.display().to_string(),
        "botu": botu_dir.display().to_string(),
        "score": score,
        "moveSummary": {
            "movedCount": moved.len(),
            "skippedCount": skipped.len(),
            "errorCount": errors.len()
        },
        "moved": moved,
        "skipped": skipped,
        "errors": errors
    }))
}
#[tauri::command]
fn get_encoder_options() -> Result<Vec<String>, String> {
    let ffmpeg = ffmpeg_binary().map_err(|e| format!("{e:#}"))?;
    let available_hw = detect_hardware_encoders(&ffmpeg).map_err(|e| format!("{e:#}"))?;

    let mut out = vec!["auto".to_string(), "cpu".to_string()];
    out.extend(available_hw);
    Ok(out)
}

fn resolve_encoder(requested: VideoEncoder, available_hw: &[String]) -> Result<VideoEncoder, String> {
    let has_nvidia = available_hw.iter().any(|x| x == "nvidia");
    let has_intel = available_hw.iter().any(|x| x == "intel");
    let has_amd = available_hw.iter().any(|x| x == "amd");

    let chosen = match requested {
        VideoEncoder::Auto => {
            if has_nvidia {
                VideoEncoder::Nvidia
            } else if has_intel {
                VideoEncoder::Intel
            } else if has_amd {
                VideoEncoder::Amd
            } else {
                VideoEncoder::Cpu
            }
        }
        VideoEncoder::Nvidia if !has_nvidia => {
            return Err("NVIDIA encoder is not available on this machine".to_string())
        }
        VideoEncoder::Intel if !has_intel => {
            return Err("Intel encoder is not available on this machine".to_string())
        }
        VideoEncoder::Amd if !has_amd => {
            return Err("AMD encoder is not available on this machine".to_string())
        }
        x => x,
    };

    Ok(chosen)
}

fn is_nvenc_runtime_driver_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("driver does not support the required nvenc api version")
        || lower.contains("minimum required nvidia driver for nvenc")
        || lower.contains("required nvenc api version")
}

#[derive(Clone)]
struct LogSnapshot {
    success: bool,
    status_message: String,
    started_at: SystemTime,
    finished_at: SystemTime,
    elapsed_sec: f64,
    input_video: String,
    output_video: String,
    ffmpeg_path: String,
    ffmpeg_version: String,
    requested_encoder: VideoEncoder,
    chosen_encoder: VideoEncoder,
    available_hw: Vec<String>,
    preset: ExportPreset,
    width: u32,
    height: u32,
    frame_rate: u32,
    effects: EffectsConfig,
    beat_points: usize,
    filter_len: usize,
    render_report: Option<media::RenderExecutionReport>,
}

fn write_export_log(output_path: &str, snap: LogSnapshot) -> Result<(), String> {
    let out_path = PathBuf::from(output_path);
    let log_path = out_path.with_extension("json");

    let started_epoch = snap
        .started_at
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let finished_epoch = snap
        .finished_at
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let command_line = snap
        .render_report
        .as_ref()
        .map(|r| r.command_line.clone())
        .unwrap_or_else(|| "(command unavailable due to startup failure)".to_string());
    let ffmpeg_exit = snap
        .render_report
        .as_ref()
        .map(|r| r.exit_status.clone())
        .unwrap_or_else(|| "(unknown)".to_string());
    let stderr_text = snap
        .render_report
        .as_ref()
        .map(|r| r.stderr_text.clone())
        .unwrap_or_default();

    let payload = serde_json::json!({
        "tool": "naVShorts",
        "status": if snap.success { "completed" } else { "failed" },
        "message": snap.status_message,
        "started_unix": started_epoch,
        "finished_unix": finished_epoch,
        "elapsed_sec": snap.elapsed_sec,
        "input": snap.input_video,
        "output": snap.output_video,
        "log_file": log_path.display().to_string(),
        "ffmpeg": {
            "path": snap.ffmpeg_path,
            "version": snap.ffmpeg_version,
            "exit_status": ffmpeg_exit,
            "command": command_line,
            "filter_script": snap.render_report.as_ref().and_then(|r| r.filter_script_path.clone()),
            "stderr": stderr_text
        },
        "encoder": {
            "requested": format!("{:?}", snap.requested_encoder),
            "chosen": format!("{:?}", snap.chosen_encoder),
            "available_hw": snap.available_hw
        },
        "preset": {
            "name": format!("{:?}", snap.preset),
            "width": snap.width,
            "height": snap.height,
            "frame_rate": snap.frame_rate
        },
        "effects": {
            "zoom_mode": format!("{:?}", snap.effects.zoom_mode),
            "zoom_strength": snap.effects.zoom_strength,
            "bounce_strength": snap.effects.bounce_strength,
            "beat_sensitivity": snap.effects.beat_sensitivity,
            "motion_blur_strength": snap.effects.motion_blur_strength,
            "beat_points": snap.beat_points,
            "filter_len": snap.filter_len
        }
    });

    let text = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("failed to serialize export log json: {e}"))?;

    fs::write(&log_path, text).map_err(|e| format!("failed to write export log json: {e}"))
}
pub fn run() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            pick_video_file,
            pick_image_file,
            pick_folder,
            pick_folder_with_default,
            pick_json_file,
            pick_json_file_with_default,
            get_app_config,
            save_app_config,
            cleanup_work_dir,
            move_file_to_path,
            backup_ui_state_snapshot,
            open_video,
            create_preview_video,
            create_preview_video_with_audio,
            inspect_preview_video,
            read_preview_video_base64,
            analyze_beats,
            set_effects,
            get_project,
            render,
            render_cine_motion,
            render_reframe,
            render_reframe_assist,
            save_manual_assist_json,
            load_manual_assist_json,
            get_render_status,
            verify_runtime_tools,
            verify_onnx_runtime_assets,
            score_face_folder,
            score_and_move_face_folder,
            get_encoder_options
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_defaults_are_valid() {
        assert!(EffectsConfig::default().validate().is_ok());
    }

    #[test]
    fn effects_validation_rejects_out_of_range() {
        let invalid = EffectsConfig {
            zoom_mode: ZoomMode::ZoomIn,
            zoom_strength: 1.2,
            bounce_strength: 0.2,
            beat_sensitivity: 0.5,
            motion_blur_strength: 0.0,
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn zoom_in_out_beat_mode_serializes() {
        let payload = EffectsConfig {
            zoom_mode: ZoomMode::ZoomInOutBeat,
            zoom_strength: 0.4,
            bounce_strength: 0.2,
            beat_sensitivity: 0.5,
            motion_blur_strength: 0.0,
        };
        let s = serde_json::to_string(&payload).expect("serialize");
        assert!(s.contains("zoomInOutBeat"));
    }

    #[test]
    fn zoom_in_out_loop_mode_serializes() {
        let payload = EffectsConfig {
            zoom_mode: ZoomMode::ZoomInOutLoop,
            zoom_strength: 0.5,
            bounce_strength: 0.2,
            beat_sensitivity: 0.5,
            motion_blur_strength: 0.0,
        };
        let s = serde_json::to_string(&payload).expect("serialize");
        assert!(s.contains("zoomInOutLoop"));
    }

    #[test]
    fn zoom_sine_smooth_mode_serializes() {
        let payload = EffectsConfig {
            zoom_mode: ZoomMode::ZoomSineSmooth,
            zoom_strength: 0.5,
            bounce_strength: 0.2,
            beat_sensitivity: 0.5,
            motion_blur_strength: 0.0,
        };
        let s = serde_json::to_string(&payload).expect("serialize");
        assert!(s.contains("zoomSineSmooth"));
    }
}



























































































