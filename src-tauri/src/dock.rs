use std::{fs, io, path::PathBuf};

use windows::{
    Win32::{
        Foundation::{HWND, POINT, RECT},
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                CWP_SKIPINVISIBLE, ChildWindowFromPointEx, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT,
                HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
                HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOSENDCHANGING, SetWindowPos,
                WMSZ_BOTTOMLEFT, WMSZ_LEFT, WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT,
            },
        },
    },
    core::Result,
};

pub const MIN_WIDTH: i32 = 320;
pub const MIN_HEIGHT: i32 = 370;
const RESIZE_GRIP: i32 = 7;
const SNAP_DISTANCE: i32 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(isize)]
pub enum Side {
    Right,
    Left,
    Top,
    Bottom,
}

impl Side {
    const ALL: [Self; 4] = [Self::Right, Self::Left, Self::Top, Self::Bottom];

    fn name(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Left => "left",
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }

    pub fn from_index(index: isize) -> Self {
        Self::ALL
            .get(index as usize)
            .copied()
            .unwrap_or(Self::Right)
    }

    fn vertical_edge(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    fn gap(self, bounds: RECT, work: RECT) -> i32 {
        match self {
            Self::Right => work.right - bounds.right,
            Self::Left => bounds.left - work.left,
            Self::Top => bounds.top - work.top,
            Self::Bottom => work.bottom - bounds.bottom,
        }
    }

    pub fn outside(self, bounds: RECT, point: POINT) -> POINT {
        match self {
            Self::Right => POINT {
                x: bounds.right,
                ..point
            },
            Self::Left => POINT {
                x: bounds.left - 1,
                ..point
            },
            Self::Top => POINT {
                y: bounds.top - 1,
                ..point
            },
            Self::Bottom => POINT {
                y: bounds.bottom,
                ..point
            },
        }
    }

    pub fn strip(self, work: RECT, thickness: i32) -> RECT {
        let span = if self.vertical_edge() {
            width(work)
        } else {
            height(work)
        };
        self.clip(work, thickness.clamp(1, span))
    }

    fn clip(self, bounds: RECT, extent: i32) -> RECT {
        match self {
            Self::Right => RECT {
                left: bounds.right - extent,
                ..bounds
            },
            Self::Left => RECT {
                right: bounds.left + extent,
                ..bounds
            },
            Self::Top => RECT {
                bottom: bounds.top + extent,
                ..bounds
            },
            Self::Bottom => RECT {
                top: bounds.bottom - extent,
                ..bounds
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placement {
    Edge(Side, Option<i32>),
    Floating { x: i32, y: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    width: i32,
    height: i32,
    placement: Placement,
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            width: 400,
            height: 650 + crate::native_ui::TOOLBAR_HEIGHT,
            placement: Placement::Edge(Side::Right, None),
        }
    }
}

impl Geometry {
    fn parse(text: &str) -> Option<Self> {
        let mut fields = text.split_whitespace();
        let width: i32 = fields.next()?.parse().ok()?;
        let height: i32 = fields.next()?.parse().ok()?;
        if !(MIN_WIDTH..=16384).contains(&width) || !(MIN_HEIGHT..=16384).contains(&height) {
            return None;
        }
        let parse_offset = |value: &str| {
            value
                .parse::<i32>()
                .ok()
                .filter(|value| (0..=131072).contains(value))
        };
        let mode = fields.next()?;
        let placement = if mode == "floating" {
            Placement::Floating {
                x: parse_offset(fields.next()?)?,
                y: parse_offset(fields.next()?)?,
            }
        } else if let Some(side) = Side::ALL.into_iter().find(|side| side.name() == mode) {
            let offset = fields.next()?;
            Placement::Edge(
                side,
                if offset == "center" {
                    None
                } else {
                    Some(parse_offset(offset)?)
                },
            )
        } else {
            Placement::Edge(Side::Right, Some(parse_offset(mode)?))
        };
        fields.next().is_none().then_some(Self {
            width,
            height,
            placement,
        })
    }

    pub fn side(self) -> Option<Side> {
        match self.placement {
            Placement::Edge(side, _) => Some(side),
            Placement::Floating { .. } => None,
        }
    }

    pub fn in_work_area(self, work: RECT, dpi: u32) -> RECT {
        let width = scale(self.width, dpi).min(work.right - work.left);
        let height = scale(self.height, dpi).min(work.bottom - work.top);
        let remaining_x = work.right - work.left - width;
        let remaining_y = work.bottom - work.top - height;
        let along = |offset: Option<i32>, remaining| {
            offset.map_or(remaining / 2, |offset| {
                scale(offset, dpi).clamp(0, remaining)
            })
        };
        let (x, y) = match self.placement {
            Placement::Edge(Side::Right, offset) => (remaining_x, along(offset, remaining_y)),
            Placement::Edge(Side::Left, offset) => (0, along(offset, remaining_y)),
            Placement::Edge(Side::Top, offset) => (along(offset, remaining_x), 0),
            Placement::Edge(Side::Bottom, offset) => (along(offset, remaining_x), remaining_y),
            Placement::Floating { x, y } => {
                (along(Some(x), remaining_x), along(Some(y), remaining_y))
            }
        };
        RECT {
            left: work.left + x,
            top: work.top + y,
            right: work.left + x + width,
            bottom: work.top + y + height,
        }
    }

    pub fn moved(self, bounds: RECT, work: RECT, dpi: u32, cursor: Option<POINT>) -> Self {
        self.position(bounds, work, dpi, nearest_edge(bounds, work, dpi, cursor))
    }

    pub fn resized(self, bounds: RECT, work: RECT, dpi: u32) -> Self {
        let geometry = Self {
            width: unscale(width(bounds), dpi).clamp(MIN_WIDTH, 16384),
            height: unscale(height(bounds), dpi).clamp(MIN_HEIGHT, 16384),
            ..self
        };
        geometry.position(bounds, work, dpi, self.side())
    }

    fn position(self, bounds: RECT, work: RECT, dpi: u32, side: Option<Side>) -> Self {
        let x = unscale((bounds.left - work.left).max(0), dpi);
        let y = unscale((bounds.top - work.top).max(0), dpi);
        let placement = match side {
            Some(side) => Placement::Edge(side, Some(if side.vertical_edge() { y } else { x })),
            None => Placement::Floating { x, y },
        };
        Self { placement, ..self }
    }
}

fn nearest_edge(bounds: RECT, work: RECT, dpi: u32, cursor: Option<POINT>) -> Option<Side> {
    let range = scale(SNAP_DISTANCE, dpi);
    let cursor_rect = cursor.map(|point| RECT {
        left: point.x,
        right: point.x,
        top: point.y,
        bottom: point.y,
    });
    Side::ALL
        .into_iter()
        .filter_map(|side| {
            let gap = side.gap(bounds, work);
            let pointer_gap = cursor_rect.map_or(i32::MAX, |point| side.gap(point, work).abs());
            let free = if side.vertical_edge() {
                width(work) - width(bounds)
            } else {
                height(work) - height(bounds)
            };
            (pointer_gap <= range || (gap <= range && free > range * 2))
                .then_some(((gap.max(0).min(pointer_gap), pointer_gap), side))
        })
        .min_by_key(|&(distance, _)| distance)
        .map(|(_, side)| side)
}

pub fn width(bounds: RECT) -> i32 {
    bounds.right - bounds.left
}
pub fn height(bounds: RECT) -> i32 {
    bounds.bottom - bounds.top
}

pub fn slide_bounds(bounds: RECT, side: Option<Side>, fraction: f64) -> RECT {
    side.map_or(bounds, |side| {
        let span = if side.vertical_edge() {
            width(bounds)
        } else {
            height(bounds)
        };
        side.clip(bounds, ((f64::from(span) * fraction).round() as i32).max(1))
    })
}

pub struct Dock {
    file: PathBuf,
    geometry: Geometry,
}

impl Dock {
    pub fn load(file: PathBuf) -> Self {
        let geometry = fs::read_to_string(&file)
            .ok()
            .and_then(|value| Geometry::parse(&value))
            .unwrap_or_default();
        Self { file, geometry }
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    pub fn save(&mut self, geometry: Geometry) -> io::Result<()> {
        if self.geometry != geometry {
            self.geometry = geometry;
            self.store(geometry)?;
        }
        Ok(())
    }

    fn store(&self, geometry: Geometry) -> io::Result<()> {
        let temporary = self
            .file
            .with_extension(format!("{}.tmp", std::process::id()));
        let position = match geometry.placement {
            Placement::Edge(side, offset) => format!(
                "{} {}",
                side.name(),
                offset.map_or_else(|| "center".into(), |offset| offset.to_string())
            ),
            Placement::Floating { x, y } => format!("floating {x} {y}"),
        };
        let body = format!("{} {} {position}\n", geometry.width, geometry.height);
        let result = fs::write(&temporary, body).and_then(|()| fs::rename(&temporary, &self.file));
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }
}

pub fn place(window: HWND, geometry: Geometry, work: RECT) -> Result<RECT> {
    let initial = geometry.in_work_area(work, window_dpi(window));
    place_frame(window, initial)?;
    let scaled = geometry.in_work_area(work, window_dpi(window));
    if scaled != initial {
        place_frame(window, scaled)?;
    }
    Ok(scaled)
}

fn place_frame(window: HWND, target: RECT) -> Result<()> {
    // SAFETY: This changes only the position, size and topmost band of our own window.
    unsafe {
        SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            target.left,
            target.top,
            target.right - target.left,
            target.bottom - target.top,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOSENDCHANGING,
        )
    }
}

pub fn limit_resize(
    window: HWND,
    work: RECT,
    side: Option<Side>,
    sizing: u32,
    proposed: &mut RECT,
) {
    let (min_width, min_height) = min_pixels(window);
    let min_width = min_width.min(width(work));
    let min_height = min_height.min(height(work));
    if side == Some(Side::Right)
        || (side != Some(Side::Left)
            && matches!(sizing, WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT))
    {
        proposed.right = if side == Some(Side::Right) {
            work.right
        } else {
            proposed.right.clamp(work.left + min_width, work.right)
        };
        proposed.left = proposed.left.clamp(work.left, proposed.right - min_width);
    } else {
        proposed.left = if side == Some(Side::Left) {
            work.left
        } else {
            proposed.left.clamp(work.left, work.right - min_width)
        };
        proposed.right = proposed.right.clamp(proposed.left + min_width, work.right);
    }
    if side == Some(Side::Bottom)
        || (side != Some(Side::Top) && matches!(sizing, WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT))
    {
        proposed.bottom = if side == Some(Side::Bottom) {
            work.bottom
        } else {
            proposed.bottom.clamp(work.top + min_height, work.bottom)
        };
        proposed.top = proposed.top.clamp(work.top, proposed.bottom - min_height);
    } else {
        proposed.top = if side == Some(Side::Top) {
            work.top
        } else {
            proposed.top.clamp(work.top, work.bottom - min_height)
        };
        proposed.bottom = proposed
            .bottom
            .clamp(proposed.top + min_height, work.bottom);
    }
}

pub fn hit_test(window: HWND, side: Option<Side>, lparam: isize) -> u32 {
    let mut bounds = RECT::default();
    // SAFETY: The current top-level window owns the nonclient hit-test message.
    if unsafe { GetWindowRect(window, &mut bounds) }.is_err() {
        return HTCLIENT;
    }
    let x = lparam as u16 as i16 as i32;
    let y = (lparam >> 16) as u16 as i16 as i32;
    let grip = resize_pixels(window);
    let left = side != Some(Side::Left) && x - bounds.left < grip;
    let right = side != Some(Side::Right) && bounds.right - 1 - x < grip;
    let top = side != Some(Side::Top) && y - bounds.top < grip;
    let bottom = side != Some(Side::Bottom) && bounds.bottom - 1 - y < grip;
    match (left, right, top, bottom) {
        (true, _, true, _) => return HTTOPLEFT,
        (_, true, true, _) => return HTTOPRIGHT,
        (true, _, _, true) => return HTBOTTOMLEFT,
        (_, true, _, true) => return HTBOTTOMRIGHT,
        (_, _, true, _) => return HTTOP,
        (_, _, _, true) => return HTBOTTOM,
        (true, _, _, _) => return HTLEFT,
        (_, true, _, _) => return HTRIGHT,
        _ => (),
    }
    if y - bounds.top < crate::native_ui::toolbar_pixels(window) {
        // SAFETY: The frameless window's client area matches its outer bounds. A native button must receive client input.
        let child = unsafe {
            ChildWindowFromPointEx(
                window,
                POINT {
                    x: x - bounds.left,
                    y: y - bounds.top,
                },
                CWP_SKIPINVISIBLE,
            )
        };
        if child == window || child.is_invalid() {
            HTCAPTION
        } else {
            HTCLIENT
        }
    } else {
        HTCLIENT
    }
}

#[cfg(debug_assertions)]
pub fn matches_right_edge(bounds: RECT, work: RECT) -> bool {
    bounds.right == work.right
        && bounds.left >= work.left
        && bounds.top >= work.top
        && bounds.bottom <= work.bottom
}

pub fn min_pixels(window: HWND) -> (i32, i32) {
    let dpi = window_dpi(window);
    (scale(MIN_WIDTH, dpi), scale(MIN_HEIGHT, dpi))
}

pub fn resize_pixels(window: HWND) -> i32 {
    scale(RESIZE_GRIP, window_dpi(window))
}

pub fn window_dpi(window: HWND) -> u32 {
    // SAFETY: Read the DPI of this app's live top-level window.
    unsafe { GetDpiForWindow(window).max(96) }
}

pub fn scale(dip: i32, dpi: u32) -> i32 {
    ((dip as i64 * dpi as i64 + 48) / 96) as i32
}

fn unscale(pixels: i32, dpi: u32) -> i32 {
    ((pixels as i64 * 96 + dpi as i64 / 2) / dpi as i64) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_dock_respects_the_work_area_and_dpi() {
        let work = RECT {
            left: 48,
            top: 20,
            right: 1920,
            bottom: 1040,
        };
        let bounds = Geometry::default().in_work_area(work, 144);
        assert_eq!(
            bounds,
            RECT {
                left: 1320,
                top: 20,
                right: 1920,
                bottom: 1040
            }
        );
    }

    #[test]
    fn saved_offsets_clamp_when_the_work_area_shrinks() {
        let work = RECT {
            left: -900,
            top: -100,
            right: -100,
            bottom: 400,
        };
        let saved = Geometry::parse("410 390 360").unwrap();
        assert_eq!(
            saved.in_work_area(work, 96),
            RECT {
                left: -510,
                top: 10,
                right: -100,
                bottom: 400
            }
        );
        assert!(Geometry::parse("-1 390 0").is_none());
    }

    #[test]
    fn a_portrait_display_above_the_primary_keeps_logical_size_when_the_taskbar_moves() {
        let saved = Geometry::parse("400 650 50").unwrap();
        let top_taskbar = RECT {
            left: 100,
            top: -1800,
            right: 1180,
            bottom: 0,
        };
        let right_taskbar = RECT {
            left: 100,
            top: -1920,
            right: 1110,
            bottom: 0,
        };
        let old = saved.in_work_area(top_taskbar, 144);
        let new = saved.in_work_area(right_taskbar, 144);
        assert_eq!(
            new,
            RECT {
                left: 510,
                top: -1845,
                right: 1110,
                bottom: -870
            }
        );
        assert_eq!(old.right - old.left, new.right - new.left);
        assert_eq!(old.bottom - old.top, new.bottom - new.top);
        let unscaled = saved.in_work_area(right_taskbar, 96);
        assert_eq!(unscaled.right - unscaled.left, 400);
    }

    #[test]
    fn moves_snap_within_the_scaled_range_and_float_outside_it() {
        let geometry = Geometry::parse("400 420 200").unwrap();
        let work = RECT {
            left: -2000,
            top: -100,
            right: 0,
            bottom: 1100,
        };
        let bounds = RECT {
            left: -1964,
            top: 180,
            right: -1364,
            bottom: 810,
        };
        assert_eq!(
            geometry.moved(bounds, work, 144, None).side(),
            Some(Side::Left)
        );
        let bounds = RECT {
            left: -1963,
            ..bounds
        };
        let floating = geometry.moved(bounds, work, 144, None);
        assert_eq!(floating.side(), None);
        let restored = floating.in_work_area(work, 144);
        assert!((restored.left - bounds.left).abs() <= 1);
        assert!((restored.top - bounds.top).abs() <= 1);
    }

    #[test]
    fn confined_window_can_still_float_and_snap_when_the_pointer_reaches_an_edge() {
        let work = RECT {
            left: -1200,
            top: 20,
            right: 0,
            bottom: 720,
        };
        let bounds = RECT {
            left: -850,
            right: -450,
            ..work
        };
        let geometry = Geometry::default();
        assert_eq!(geometry.moved(bounds, work, 96, None).side(), None);
        assert_eq!(
            geometry
                .moved(bounds, work, 96, Some(POINT { x: -800, y: 30 }))
                .side(),
            Some(Side::Top)
        );
        assert_eq!(
            geometry
                .moved(bounds, work, 96, Some(POINT { x: -800, y: 709 }))
                .side(),
            Some(Side::Bottom)
        );
    }

    #[test]
    fn all_slides_and_hit_strips_touch_their_own_boundary() {
        let work = RECT {
            left: -200,
            top: -90,
            right: 600,
            bottom: 510,
        };
        for side in Side::ALL {
            let clipped = slide_bounds(work, Some(side), 0.5);
            let strip = side.strip(work, 8);
            assert_eq!(side.gap(clipped, work), 0);
            assert_eq!(side.gap(strip, work), 0);
            if side.vertical_edge() {
                assert_eq!(
                    (width(clipped), height(clipped), width(strip)),
                    (400, 600, 8)
                );
            } else {
                assert_eq!(
                    (width(clipped), height(clipped), height(strip)),
                    (800, 300, 8)
                );
            }
        }
        assert_eq!(slide_bounds(work, None, 0.0), work);
    }

    #[test]
    fn current_and_legacy_geometry_records_load() {
        let old = Geometry::parse("410 390 360").unwrap();
        assert_eq!(old, Geometry::parse("410 390 right 360").unwrap());
        assert_eq!(
            Geometry::parse("410 390 bottom 120").unwrap().side(),
            Some(Side::Bottom)
        );
        let free = Geometry::parse("410 390 floating 200 150").unwrap();
        assert_eq!(free.side(), None);
        assert!(Geometry::parse("410 390 floating 200 -150").is_none());
    }
}
