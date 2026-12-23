//! Guard inspection queries, coordinate mapping, pixel-patch hashing,
//! post-approval drift verification, and optical-flow `scrollCheck`.

use std::io::Cursor;

use agistack_opensky_contracts::DesktopActionDto;
use agistack_runtime::{
    DesktopInspectRequest, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use image::{DynamicImage, GenericImageView, ImageFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::policy::escape_hidden_chars;

pub use super::sanitize::{
    clean_name, generate_frame_prefix, is_password_role, ControlRefEntry, ControlRefTable,
    SanitizedControlView,
};

const PATCH_RADIUS_PX: u32 = 24;
const PREVIEW_RADIUS_PX: u32 = 64;
const MAX_OPTICAL_FLOW_SHIFT_PX: i32 = 24;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoundsRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawControlNode {
    pub id: String,
    pub role: String,
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
    pub bounds: BoundsRect,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub is_password: bool,
    #[serde(default)]
    pub actions: Vec<String>,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayGeometry {
    pub id: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    #[serde(default)]
    pub primary: bool,
}

impl Default for DisplayGeometry {
    fn default() -> Self {
        Self {
            id: "display-1".into(),
            name: "Primary".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundIdentityDto {
    pub window_id: String,
    pub app_id: String,
    pub title: String,
    pub pid: u32,
    pub identity_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedFrameDto {
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub data_base64: String,
    #[serde(default)]
    pub display_id: Option<String>,
    #[serde(default)]
    pub window_id: Option<String>,
}

/// Converts normalized `0..=1000` coordinates to absolute display pixels.
pub fn normalized_to_display_point(nx: f64, ny: f64, display: &DisplayGeometry) -> (f64, f64) {
    let sx = f64::from(display.x) + (nx.clamp(0.0, 1000.0) / 1000.0) * f64::from(display.width);
    let sy = f64::from(display.y) + (ny.clamp(0.0, 1000.0) / 1000.0) * f64::from(display.height);
    (sx, sy)
}

/// Converts absolute display pixels back to normalized `0..=1000` coordinates.
pub fn display_point_to_normalized(sx: f64, sy: f64, display: &DisplayGeometry) -> (f64, f64) {
    let w = f64::from(display.width.max(1));
    let h = f64::from(display.height.max(1));
    let nx = ((sx - f64::from(display.x)) / w * 1000.0).clamp(0.0, 1000.0);
    let ny = ((sy - f64::from(display.y)) / h * 1000.0).clamp(0.0, 1000.0);
    (nx, ny)
}

/// Converts absolute screen coordinates `(sx, sy)` into window-local normalized
/// `0..=1000` coordinates for window-scoped captures.
pub fn bounds_point_to_normalized(sx: f64, sy: f64, bounds: &BoundsRect) -> (f64, f64) {
    let w = bounds.width.max(1.0);
    let h = bounds.height.max(1.0);
    let nx = ((sx - bounds.x) / w * 1000.0).clamp(0.0, 1000.0);
    let ny = ((sy - bounds.y) / h * 1000.0).clamp(0.0, 1000.0);
    (nx, ny)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Computes a deterministic SHA-256 request hash for `DesktopConsentProposal`.
pub fn compute_request_hash(
    step: &DesktopActionDto,
    fg_hash: &str,
    patch_hash: Option<&str>,
) -> String {
    let payload = serde_json::json!({
        "action": step.action,
        "effect": step.effect,
        "x": step.x,
        "y": step.y,
        "to_x": step.to_x,
        "to_y": step.to_y,
        "text": step.text,
        "control_ref": step.control_ref,
        "fg_hash": fg_hash,
        "patch_hash": patch_hash,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    format!("sha256:{}", sha256_hex(&bytes))
}

fn decode_frame_image(frame: &CapturedFrameDto) -> Option<DynamicImage> {
    let raw = BASE64_STANDARD.decode(frame.data_base64.trim()).ok()?;
    image::load_from_memory(&raw).ok()
}

fn crop_rect_around(
    img: &DynamicImage,
    norm_x: f64,
    norm_y: f64,
    radius: u32,
) -> (u32, u32, u32, u32) {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return (0, 0, 0, 0);
    }
    let cx = ((norm_x.clamp(0.0, 1000.0) / 1000.0) * f64::from(w.saturating_sub(1))).round() as u32;
    let cy = ((norm_y.clamp(0.0, 1000.0) / 1000.0) * f64::from(h.saturating_sub(1))).round() as u32;
    let x0 = cx.saturating_sub(radius);
    let y0 = cy.saturating_sub(radius);
    let x1 = cx
        .saturating_add(radius)
        .min(w)
        .max(x0.saturating_add(1).min(w));
    let y1 = cy
        .saturating_add(radius)
        .min(h)
        .max(y0.saturating_add(1).min(h));
    (
        x0,
        y0,
        x1.saturating_sub(x0).max(1),
        y1.saturating_sub(y0).max(1),
    )
}

/// Computes target pixel patch SHA-256 hash and base64 PNG preview crop around `(norm_x, norm_y)`.
pub fn patch_hash_and_preview(
    frame: &CapturedFrameDto,
    norm_x: f64,
    norm_y: f64,
) -> (Option<String>, Option<String>) {
    let Some(img) = decode_frame_image(frame) else {
        return (None, None);
    };
    let (px, py, pw, ph) = crop_rect_around(&img, norm_x, norm_y, PATCH_RADIUS_PX);
    if pw == 0 || ph == 0 {
        return (None, None);
    }
    let patch_rgba = img.crop_imm(px, py, pw, ph).to_rgba8();
    let patch_hash = sha256_hex(patch_rgba.as_raw());

    let (vx, vy, vw, vh) = crop_rect_around(&img, norm_x, norm_y, PREVIEW_RADIUS_PX);
    let preview_crop = img.crop_imm(vx, vy, vw, vh);
    let mut buf = Cursor::new(Vec::new());
    let preview_b64 = preview_crop
        .write_to(&mut buf, ImageFormat::Png)
        .ok()
        .map(|()| BASE64_STANDARD.encode(buf.into_inner()));
    (Some(patch_hash), preview_b64)
}

/// Finds the first accessibility control whose bounding box contains `(sx, sy)`.
pub fn find_control_at_point(
    controls: &[RawControlNode],
    sx: f64,
    sy: f64,
) -> Option<&RawControlNode> {
    controls.iter().find(|c| {
        sx >= c.bounds.x
            && sx <= c.bounds.x + c.bounds.width
            && sy >= c.bounds.y
            && sy <= c.bounds.y + c.bounds.height
    })
}

/// Snapshot of a clicked accessibility target control for post-approval drift verification.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetControlSnapshot {
    pub id: String,
    pub name: String,
    pub bounds: BoundsRect,
}

/// Parameters controlling what pre-approval state must be snapshotted.
#[derive(Debug, Clone)]
pub struct SnapshotTarget {
    pub display_id: Option<String>,
    pub window_id: Option<String>,
    pub norm_x: f64,
    pub norm_y: f64,
    pub screen_x: f64,
    pub screen_y: f64,
    pub expected_control_id: Option<String>,
    pub is_pointer_action: bool,
    pub require_capture: bool,
}

/// Pre-approval local desktop state snapshot used to detect post-approval drift.
#[derive(Debug, Clone)]
pub struct TargetSnapshot {
    pub epoch: Option<u64>,
    pub foreground: ForegroundIdentityDto,
    pub focused_control_id: Option<String>,
    pub focused_control_name: Option<String>,
    pub focused_control_bounds: Option<BoundsRect>,
    pub target_control: Option<TargetControlSnapshot>,
    pub is_pointer_action: bool,
    pub require_capture: bool,
    pub screen_x: f64,
    pub screen_y: f64,
    pub norm_x: f64,
    pub norm_y: f64,
    pub patch_norm_x: f64,
    pub patch_norm_y: f64,
    pub window_bounds: Option<BoundsRect>,
    pub pixel_patch_hash: Option<String>,
    pub preview_image_base64: Option<String>,
}

/// Captures epoch, foreground identity hash, focused AX control, target AX control,
/// and target pixel patch hash. Fails closed when `require_capture` is true and
/// capture/patch hashing fails or when an expected `control_id` is missing.
pub async fn capture_target_snapshot(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    target: SnapshotTarget,
) -> RuntimeResult<TargetSnapshot> {
    let epoch = query_desktop_epoch(host, principal).await;
    let foreground = query_foreground_identity(host, principal).await?;
    let controls = query_active_controls(host, principal, target.window_id.clone()).await?;
    let focused = controls.iter().find(|c| c.focused);
    let focused_control_id = focused.map(|c| c.id.clone());
    let focused_control_name = focused.map(|c| c.name.clone());
    let focused_control_bounds = focused.map(|c| c.bounds.clone());

    let target_control = if let Some(ref cid) = target.expected_control_id {
        let matched = controls.iter().find(|c| c.id == *cid).ok_or_else(|| {
            RuntimeError::Other(format!(
                "post_approval_target_drift: target control '{cid}' is no longer present"
            ))
        })?;
        Some(TargetControlSnapshot {
            id: matched.id.clone(),
            name: matched.name.clone(),
            bounds: matched.bounds.clone(),
        })
    } else if target.is_pointer_action {
        find_control_at_point(&controls, target.screen_x, target.screen_y).map(|c| {
            TargetControlSnapshot {
                id: c.id.clone(),
                name: c.name.clone(),
                bounds: c.bounds.clone(),
            }
        })
    } else {
        None
    };

    let window_bounds = match target.window_id.as_deref() {
        Some(wid) => query_window_bounds(host, principal, wid).await,
        None => None,
    };
    let (patch_norm_x, patch_norm_y) = match window_bounds.as_ref() {
        Some(bounds) => bounds_point_to_normalized(target.screen_x, target.screen_y, bounds),
        None => (target.norm_x, target.norm_y),
    };

    let (pixel_patch_hash, preview_image_base64) = if target.require_capture {
        let frame =
            query_capture_frame(host, principal, target.display_id, target.window_id).await?;
        let (hash, preview) = patch_hash_and_preview(&frame, patch_norm_x, patch_norm_y);
        if hash.is_none() {
            return Err(RuntimeError::Other(
                "capture_snapshot_failed: unable to compute target pixel patch hash for consent-gated action"
                    .into(),
            ));
        }
        (hash, preview)
    } else {
        let frame = query_capture_frame(host, principal, target.display_id, target.window_id)
            .await
            .ok();
        frame
            .as_ref()
            .map(|f| patch_hash_and_preview(f, patch_norm_x, patch_norm_y))
            .unwrap_or((None, None))
    };

    Ok(TargetSnapshot {
        epoch,
        foreground,
        focused_control_id,
        focused_control_name,
        focused_control_bounds,
        target_control,
        is_pointer_action: target.is_pointer_action,
        require_capture: target.require_capture,
        screen_x: target.screen_x,
        screen_y: target.screen_y,
        norm_x: target.norm_x,
        norm_y: target.norm_y,
        patch_norm_x,
        patch_norm_y,
        window_bounds,
        pixel_patch_hash,
        preview_image_base64,
    })
}

/// Re-verifies epoch, foreground window identity hash, focused AX control,
/// clicked target AX control, and target pixel patch hash AFTER approval returns.
/// Any mismatch or unavailable epoch/capture fails closed with ZERO retries.
pub async fn verify_post_approval_no_drift(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    before: &TargetSnapshot,
    display_id: Option<String>,
    window_id: Option<String>,
) -> Result<(), String> {
    let epoch_now = query_desktop_epoch(host, principal).await;
    match (before.epoch, epoch_now) {
        (Some(e0), Some(e1)) if e0 != e1 => {
            return Err(format!(
                "post_approval_drift: desktop epoch bumped ({e0} -> {e1}); aborted without retry"
            ));
        }
        (Some(_), None) => {
            return Err(
                "post_approval_drift: desktop epoch unavailable after approval; aborted without retry"
                    .into(),
            );
        }
        _ => {}
    }

    let fg_now = query_foreground_identity(host, principal)
        .await
        .map_err(|e| format!("post_approval_drift: foreground inspection failed: {e}"))?;
    if fg_now.window_id != before.foreground.window_id
        || fg_now.identity_hash != before.foreground.identity_hash
    {
        return Err(format!(
            "post_approval_focus_drift: foreground window changed ('{}' -> '{}'); aborted without retry",
            escape_hidden_chars(&before.foreground.window_id),
            escape_hidden_chars(&fg_now.window_id),
        ));
    }

    let controls_now = query_active_controls(host, principal, window_id.clone())
        .await
        .map_err(|e| format!("post_approval_drift: active controls check failed: {e}"))?;
    let focused_now = controls_now.iter().find(|c| c.focused);
    if focused_now.map(|c| c.id.as_str()) != before.focused_control_id.as_deref()
        || focused_now.map(|c| c.name.as_str()) != before.focused_control_name.as_deref()
        || focused_now.map(|c| &c.bounds) != before.focused_control_bounds.as_ref()
    {
        return Err(
            "post_approval_focus_drift: focused accessibility control changed; aborted without retry"
                .into(),
        );
    }

    if let Some(ref target_before) = before.target_control {
        let matched = controls_now
            .iter()
            .find(|c| c.id == target_before.id)
            .is_some_and(|c| c.name == target_before.name && c.bounds == target_before.bounds);
        if !matched {
            return Err(
                "post_approval_target_drift: target accessibility control changed or moved after approval; aborted without retry"
                    .into(),
            );
        }
    } else if before.is_pointer_action
        && find_control_at_point(&controls_now, before.screen_x, before.screen_y).is_some()
    {
        return Err(
            "post_approval_target_drift: unexpected accessibility control appeared at click target after approval; aborted without retry"
                .into(),
        );
    }

    if before.require_capture && before.pixel_patch_hash.is_none() {
        return Err(
            "post_approval_pixel_drift: missing pre-approval pixel snapshot; aborted without retry"
                .into(),
        );
    }
    if let Some(expected_hash) = before.pixel_patch_hash.as_deref() {
        if let (Some(wid), Some(prev_bounds)) =
            (window_id.as_deref(), before.window_bounds.as_ref())
        {
            let cur_bounds = query_window_bounds(host, principal, wid).await;
            if cur_bounds.as_ref() != Some(prev_bounds) {
                return Err(
                    "post_approval_pixel_drift: locked window moved or resized after approval; aborted without retry"
                        .into(),
                );
            }
        }
        let frame_now = query_capture_frame(host, principal, display_id, window_id)
            .await
            .map_err(|e| format!("post_approval_pixel_drift: frame re-capture failed: {e}"))?;
        let (now_hash, _) =
            patch_hash_and_preview(&frame_now, before.patch_norm_x, before.patch_norm_y);
        if now_hash.as_deref() != Some(expected_hash) {
            return Err(
                "post_approval_pixel_drift: target pixel patch changed after approval; aborted without retry"
                    .into(),
            );
        }
    }

    Ok(())
}

/// Result of optical-flow vertical displacement verification for scroll actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScrollCheckResult {
    pub moved: bool,
    pub direction_matches: bool,
    pub diff_ratio: f64,
    pub estimated_dy_px: i32,
}

/// Computes vertical optical-flow displacement and changed-pixel ratio between
/// pre-scroll and post-scroll captured frames.
pub fn check_scroll_optical_flow(
    before: &CapturedFrameDto,
    after: &CapturedFrameDto,
    expected_dy: i32,
) -> ScrollCheckResult {
    let (Some(img_a), Some(img_b)) = (decode_frame_image(before), decode_frame_image(after)) else {
        return ScrollCheckResult {
            moved: false,
            direction_matches: false,
            diff_ratio: 0.0,
            estimated_dy_px: 0,
        };
    };
    let a = img_a.to_luma8();
    let b = img_b.to_luma8();
    let w = a.width().min(b.width());
    let h = a.height().min(b.height());
    if w == 0 || h == 0 {
        return ScrollCheckResult {
            moved: false,
            direction_matches: false,
            diff_ratio: 0.0,
            estimated_dy_px: 0,
        };
    }

    let mut changed = 0u64;
    let total = u64::from(w) * u64::from(h);
    let mut row_a = vec![0.0f64; h as usize];
    let mut row_b = vec![0.0f64; h as usize];
    for y in 0..h {
        let mut sa = 0.0f64;
        let mut sb = 0.0f64;
        for x in 0..w {
            let pa = a.get_pixel(x, y)[0];
            let pb = b.get_pixel(x, y)[0];
            if pa.abs_diff(pb) > 6 {
                changed += 1;
            }
            sa += f64::from(pa);
            sb += f64::from(pb);
        }
        row_a[y as usize] = sa / f64::from(w);
        row_b[y as usize] = sb / f64::from(w);
    }

    let diff_ratio = (changed as f64) / (total.max(1) as f64);
    if diff_ratio <= 0.005 {
        return ScrollCheckResult {
            moved: false,
            direction_matches: false,
            diff_ratio,
            estimated_dy_px: 0,
        };
    }

    let shift_err = |shift: i32| -> Option<f64> {
        let mut err = 0.0f64;
        let mut count = 0usize;
        for y in 0..(h as i32) {
            let y_b = y - shift;
            if y_b >= 0 && y_b < h as i32 {
                err += (row_a[y as usize] - row_b[y_b as usize]).abs();
                count += 1;
            }
        }
        (count > 0).then(|| err / (count as f64))
    };

    let max_shift = MAX_OPTICAL_FLOW_SHIFT_PX.min((h as i32) / 3);
    let zero_err = shift_err(0).unwrap_or(f64::INFINITY);
    let mut best_shift = 0i32;
    let mut best_err = zero_err;
    for shift in -max_shift..=max_shift {
        if shift == 0 {
            continue;
        }
        if let Some(mean_err) = shift_err(shift) {
            let is_better = if (mean_err - best_err).abs() <= 1e-6 {
                shift.abs() < best_shift.abs()
            } else {
                mean_err < best_err
            };
            if is_better {
                best_err = mean_err;
                best_shift = shift;
            }
        }
    }

    let min_improvement = (zero_err * 0.15).max(0.5);
    if best_shift != 0 && (zero_err - best_err) < min_improvement {
        best_shift = 0;
    }

    let direction_matches = if expected_dy == 0 {
        true
    } else if best_shift == 0 {
        false
    } else {
        (expected_dy > 0 && best_shift > 0) || (expected_dy < 0 && best_shift < 0)
    };

    ScrollCheckResult {
        moved: true,
        direction_matches,
        diff_ratio,
        estimated_dy_px: best_shift,
    }
}

pub async fn query_desktop_epoch(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
) -> Option<u64> {
    let resp = host
        .desktop_inspect_call(principal, DesktopInspectRequest::Capabilities)
        .await
        .ok()?;
    resp.ok
        .then(|| resp.data.get("epoch").and_then(Value::as_u64))
        .flatten()
}

pub async fn query_foreground_identity(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
) -> RuntimeResult<ForegroundIdentityDto> {
    let resp = host
        .desktop_inspect_call(principal, DesktopInspectRequest::ForegroundIdentity)
        .await?;
    if !resp.ok {
        return Err(RuntimeError::Other(
            resp.error
                .unwrap_or_else(|| "foreground identity unavailable".into()),
        ));
    }
    serde_json::from_value(resp.data)
        .map_err(|e| RuntimeError::Other(format!("invalid foreground identity payload: {e}")))
}

/// Queries active controls including password metadata flags strictly for local
/// Guard risk & learning-exclusion checks (values are cleared immediately).
#[derive(Debug, Clone, Default)]
pub struct ActiveControlsSnapshot {
    pub controls: Vec<RawControlNode>,
    pub focused_is_password: bool,
}

pub async fn query_active_controls_snapshot(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    window_id: Option<String>,
) -> RuntimeResult<ActiveControlsSnapshot> {
    let resp = host
        .desktop_inspect_call(
            principal,
            DesktopInspectRequest::ActiveControls {
                window_id,
                max_depth: Some(6),
            },
        )
        .await?;
    if !resp.ok {
        return Err(RuntimeError::Other(
            resp.error
                .unwrap_or_else(|| "active controls unavailable".into()),
        ));
    }
    let focused_is_password = resp
        .data
        .get("focused_is_password")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let controls_val = resp
        .data
        .get("controls")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let mut nodes: Vec<RawControlNode> = serde_json::from_value(controls_val)
        .map_err(|e| RuntimeError::Other(format!("invalid active controls payload: {e}")))?;
    for n in &mut nodes {
        if n.is_password || is_password_role(&n.role) {
            n.value = None;
        }
    }
    Ok(ActiveControlsSnapshot {
        controls: nodes,
        focused_is_password,
    })
}

pub async fn query_active_controls_raw(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    window_id: Option<String>,
) -> RuntimeResult<Vec<RawControlNode>> {
    Ok(query_active_controls_snapshot(host, principal, window_id)
        .await?
        .controls)
}

pub async fn query_active_controls(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    window_id: Option<String>,
) -> RuntimeResult<Vec<RawControlNode>> {
    let nodes = query_active_controls_raw(host, principal, window_id).await?;
    Ok(nodes
        .into_iter()
        .filter(|n| !n.is_password && !is_password_role(&n.role))
        .collect())
}

pub async fn query_displays(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
) -> RuntimeResult<Vec<DisplayGeometry>> {
    let resp = host
        .desktop_inspect_call(principal, DesktopInspectRequest::Displays)
        .await?;
    if !resp.ok {
        return Err(RuntimeError::Other(
            resp.error.unwrap_or_else(|| "displays unavailable".into()),
        ));
    }
    let arr = resp
        .data
        .get("displays")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    serde_json::from_value(arr)
        .map_err(|e| RuntimeError::Other(format!("invalid displays payload: {e}")))
}

pub async fn query_window_bounds(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    window_id: &str,
) -> Option<BoundsRect> {
    let resp = host
        .desktop_inspect_call(
            principal,
            DesktopInspectRequest::Windows {
                include_minimized: false,
            },
        )
        .await
        .ok()?;
    if !resp.ok {
        return None;
    }
    let windows = resp.data.get("windows")?.as_array()?;
    windows.iter().find_map(|w| {
        if w.get("id").and_then(Value::as_str)? != window_id {
            return None;
        }
        let bounds: BoundsRect = serde_json::from_value(w.get("bounds")?.clone()).ok()?;
        (bounds.x.is_finite()
            && bounds.y.is_finite()
            && bounds.width.is_finite()
            && bounds.height.is_finite()
            && bounds.width > 0.0
            && bounds.height > 0.0)
            .then_some(bounds)
    })
}

pub async fn query_capture_frame(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    display_id: Option<String>,
    window_id: Option<String>,
) -> RuntimeResult<CapturedFrameDto> {
    let resp = host
        .desktop_inspect_call(
            principal,
            DesktopInspectRequest::CaptureFrame {
                display_id,
                window_id,
                max_width: None,
                format: Some("png".into()),
            },
        )
        .await?;
    if !resp.ok {
        return Err(RuntimeError::Other(
            resp.error
                .unwrap_or_else(|| "screen capture unavailable".into()),
        ));
    }
    serde_json::from_value(resp.data)
        .map_err(|e| RuntimeError::Other(format!("invalid capture frame payload: {e}")))
}
