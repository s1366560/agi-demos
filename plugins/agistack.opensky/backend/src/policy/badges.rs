//! Non-overlapping numbered badge layout engine (capped strictly at 48 badges).

use serde::{Deserialize, Serialize};

pub const MAX_NUMBERED_BADGES: usize = 48;
const BADGE_WIDTH: f64 = 28.0;
const BADGE_HEIGHT: f64 = 24.0;
const BADGE_GAP: f64 = 4.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlRect {
    pub control_ref: String,
    pub label: String,
    pub role: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NumberedBadge {
    pub number: u32,
    pub control_ref: String,
    pub label: String,
    pub role: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub target_x: f64,
    pub target_y: f64,
}

#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn overlaps(self, other: Rect) -> bool {
        self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }
}

fn is_valid_control(ctrl: &ControlRect) -> bool {
    ctrl.x.is_finite()
        && ctrl.y.is_finite()
        && ctrl.width.is_finite()
        && ctrl.height.is_finite()
        && ctrl.width > 0.0
        && ctrl.height > 0.0
}

/// Lay out up to `max_count.min(48)` numbered badges beside controls while
/// strictly preventing any overlapping badge rectangles.
pub fn layout_numbered_badges(controls: &[ControlRect], max_count: usize) -> Vec<NumberedBadge> {
    let cap = max_count.min(MAX_NUMBERED_BADGES);
    if cap == 0 || controls.is_empty() {
        return Vec::new();
    }

    let mut ordered: Vec<&ControlRect> = controls
        .iter()
        .filter(|ctrl| is_valid_control(ctrl))
        .collect();
    ordered.sort_by(|a, b| {
        a.y.total_cmp(&b.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.control_ref.cmp(&b.control_ref))
    });

    let control_rects: Vec<Rect> = ordered
        .iter()
        .map(|c| Rect {
            x: c.x,
            y: c.y,
            w: c.width,
            h: c.height,
        })
        .collect();

    let mut placed_rects: Vec<Rect> = Vec::with_capacity(cap);
    let mut badges: Vec<NumberedBadge> = Vec::with_capacity(cap);

    for ctrl in ordered {
        if badges.len() >= cap {
            break;
        }
        let target_x = ctrl.x + ctrl.width / 2.0;
        let target_y = ctrl.y + ctrl.height / 2.0;

        let beside_candidates = [
            (
                ctrl.x - BADGE_WIDTH - BADGE_GAP,
                target_y - BADGE_HEIGHT / 2.0,
            ),
            (
                ctrl.x + ctrl.width + BADGE_GAP,
                target_y - BADGE_HEIGHT / 2.0,
            ),
            (
                target_x - BADGE_WIDTH / 2.0,
                ctrl.y + ctrl.height + BADGE_GAP,
            ),
            (
                target_x - BADGE_WIDTH / 2.0,
                ctrl.y - BADGE_HEIGHT - BADGE_GAP,
            ),
        ];

        let fallback_candidates = [
            (ctrl.x.max(0.0), ctrl.y.max(0.0)),
            (
                (ctrl.x + ctrl.width - BADGE_WIDTH).max(0.0),
                ctrl.y.max(0.0),
            ),
            (
                ctrl.x.max(0.0),
                (ctrl.y + ctrl.height - BADGE_HEIGHT).max(0.0),
            ),
            ((ctrl.x + BADGE_WIDTH + 2.0).max(0.0), ctrl.y.max(0.0)),
            (ctrl.x.max(0.0), (ctrl.y + BADGE_HEIGHT + 2.0).max(0.0)),
        ];

        let is_clear_of_badges = |rect: Rect| {
            rect.x >= 0.0
                && rect.y >= 0.0
                && !placed_rects.iter().any(|existing| rect.overlaps(*existing))
        };

        let make_rect = |(x, y): (f64, f64)| Rect {
            x: x.round(),
            y: y.round(),
            w: BADGE_WIDTH,
            h: BADGE_HEIGHT,
        };

        // Prefer beside-control slots that avoid both badges and control labels.
        let chosen = beside_candidates
            .iter()
            .copied()
            .map(make_rect)
            .find(|&r| is_clear_of_badges(r) && !control_rects.iter().any(|c| r.overlaps(*c)))
            .or_else(|| {
                beside_candidates
                    .iter()
                    .copied()
                    .map(make_rect)
                    .find(|&r| is_clear_of_badges(r))
            })
            .or_else(|| {
                fallback_candidates
                    .iter()
                    .copied()
                    .map(make_rect)
                    .find(|&r| is_clear_of_badges(r))
            });

        let Some(rect) = chosen else {
            continue;
        };

        placed_rects.push(rect);
        badges.push(NumberedBadge {
            number: (badges.len() + 1) as u32,
            control_ref: ctrl.control_ref.clone(),
            label: ctrl.label.clone(),
            role: ctrl.role.clone(),
            x: rect.x,
            y: rect.y,
            width: rect.w,
            height: rect.h,
            target_x,
            target_y,
        });
    }

    badges
}
