use crate::render::layout::DrawRect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PixelRect {
    pub fn from_two_points(x1: i32, y1: i32, x2: i32, y2: i32) -> Self {
        let (lx, rx) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
        let (ty, by) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
        Self {
            x: lx,
            y: ty,
            width: rx - lx,
            height: by - ty,
        }
    }

    pub fn clamped(&self, img_width: u32, img_height: u32) -> Self {
        let iw = img_width as i32;
        let ih = img_height as i32;
        let x = self.x.clamp(0, iw);
        let y = self.y.clamp(0, ih);
        let r = self.x.saturating_add(self.width).clamp(0, iw);
        let b = self.y.saturating_add(self.height).clamp(0, ih);
        Self {
            x,
            y,
            width: r - x,
            height: b - y,
        }
    }

    pub fn right(&self) -> i32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.height
    }

    pub fn is_valid(&self) -> bool {
        self.width > 0 && self.height > 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleKind {
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenHandle {
    pub kind: HandleKind,
    pub x: f32,
    pub y: f32,
    pub half_size: f32,
}

#[derive(Debug, Clone)]
pub enum SelectionState {
    None,
    Drawing {
        start_px: i32,
        start_py: i32,
        current_px: i32,
        current_py: i32,
    },
    Selected {
        rect: PixelRect,
    },
    Resizing {
        start_rect: PixelRect,
        rect: PixelRect,
        handle: HandleKind,
        start_px: i32,
        start_py: i32,
    },
    Moving {
        rect: PixelRect,
        start_px: i32,
        start_py: i32,
    },
}

pub struct Selection {
    state: SelectionState,
}

const HANDLE_HIT_RADIUS: f32 = 6.0;
const HANDLE_DRAW_SIZE: f32 = 5.0;

impl Selection {
    pub fn new() -> Self {
        Self {
            state: SelectionState::None,
        }
    }

    pub fn current_rect(&self) -> Option<PixelRect> {
        match &self.state {
            SelectionState::None => None,
            SelectionState::Drawing {
                start_px,
                start_py,
                current_px,
                current_py,
            } => {
                let rect =
                    PixelRect::from_two_points(*start_px, *start_py, *current_px, *current_py);
                if rect.is_valid() { Some(rect) } else { None }
            }
            SelectionState::Selected { rect }
            | SelectionState::Resizing { rect, .. }
            | SelectionState::Moving { rect, .. } => Some(*rect),
        }
    }

    pub fn is_selected(&self) -> bool {
        matches!(self.state, SelectionState::Selected { .. })
    }

    pub fn is_dragging(&self) -> bool {
        matches!(
            self.state,
            SelectionState::Drawing { .. }
                | SelectionState::Resizing { .. }
                | SelectionState::Moving { .. }
        )
    }

    pub fn deselect(&mut self) {
        self.state = SelectionState::None;
    }

    pub fn on_mouse_down(
        &mut self,
        sx: f32,
        sy: f32,
        draw_rect: &DrawRect,
        img_width: u32,
        img_height: u32,
        ui_scale: f32,
    ) {
        let (px, py) = screen_to_image(sx, sy, draw_rect, img_width, img_height);

        if let SelectionState::Selected { rect } = &self.state
            && let Some(handle) =
                hit_test_handle(sx, sy, rect, draw_rect, img_width, img_height, ui_scale)
        {
            self.state = SelectionState::Resizing {
                start_rect: *rect,
                rect: *rect,
                handle,
                start_px: px.clamp(0, img_width as i32),
                start_py: py.clamp(0, img_height as i32),
            };
            return;
        }

        if px < 0 || py < 0 || px >= img_width as i32 || py >= img_height as i32 {
            return;
        }

        match &self.state {
            SelectionState::Selected { rect }
                if rect.x <= px && px < rect.right() && rect.y <= py && py < rect.bottom() =>
            {
                self.state = SelectionState::Moving {
                    rect: *rect,
                    start_px: px,
                    start_py: py,
                };
            }
            _ => {
                self.state = SelectionState::Drawing {
                    start_px: px,
                    start_py: py,
                    current_px: px,
                    current_py: py,
                };
            }
        }
    }

    pub fn on_mouse_move(
        &mut self,
        sx: f32,
        sy: f32,
        draw_rect: &DrawRect,
        img_width: u32,
        img_height: u32,
    ) {
        let (px, py) = screen_to_image(sx, sy, draw_rect, img_width, img_height);
        let px = px.clamp(0, img_width as i32);
        let py = py.clamp(0, img_height as i32);

        match &mut self.state {
            SelectionState::Drawing {
                current_px,
                current_py,
                ..
            } => {
                *current_px = px;
                *current_py = py;
            }
            SelectionState::Resizing {
                start_rect,
                rect,
                handle,
                start_px,
                start_py,
            } => {
                let dx = px - *start_px;
                let dy = py - *start_py;
                *rect = apply_resize(*start_rect, *handle, dx, dy);
            }
            SelectionState::Moving {
                rect,
                start_px,
                start_py,
            } => {
                let dx = px - *start_px;
                let dy = py - *start_py;
                rect.x += dx;
                rect.y += dy;
                *start_px = px;
                *start_py = py;
            }
            _ => {}
        }
    }

    pub fn on_mouse_up(&mut self, img_width: u32, img_height: u32) {
        match &self.state {
            SelectionState::Drawing {
                start_px,
                start_py,
                current_px,
                current_py,
            } => {
                let rect =
                    PixelRect::from_two_points(*start_px, *start_py, *current_px, *current_py)
                        .clamped(img_width, img_height);
                if rect.is_valid() {
                    self.state = SelectionState::Selected { rect };
                } else {
                    self.state = SelectionState::None;
                }
            }
            SelectionState::Resizing { rect, .. } | SelectionState::Moving { rect, .. } => {
                let rect = rect.clamped(img_width, img_height);
                if rect.is_valid() {
                    self.state = SelectionState::Selected { rect };
                } else {
                    self.state = SelectionState::None;
                }
            }
            _ => {}
        }
    }

    pub fn hit_test_at(
        &self,
        sx: f32,
        sy: f32,
        draw_rect: &DrawRect,
        img_width: u32,
        img_height: u32,
        ui_scale: f32,
    ) -> HitTestResult {
        let SelectionState::Selected { rect } = &self.state else {
            return HitTestResult::Outside;
        };

        if let Some(handle) =
            hit_test_handle(sx, sy, rect, draw_rect, img_width, img_height, ui_scale)
        {
            return HitTestResult::Handle(handle);
        }

        let (px, py) = screen_to_image(sx, sy, draw_rect, img_width, img_height);
        if 0 <= px
            && px < img_width as i32
            && 0 <= py
            && py < img_height as i32
            && rect.x <= px
            && px < rect.right()
            && rect.y <= py
            && py < rect.bottom()
        {
            HitTestResult::Inside
        } else {
            HitTestResult::Outside
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTestResult {
    Outside,
    Inside,
    Handle(HandleKind),
}

pub fn screen_to_image(
    sx: f32,
    sy: f32,
    draw_rect: &DrawRect,
    img_width: u32,
    img_height: u32,
) -> (i32, i32) {
    if draw_rect.width <= 0.0 || draw_rect.height <= 0.0 {
        return (0, 0);
    }
    let px = (f64::from(sx - draw_rect.x) * f64::from(img_width) / f64::from(draw_rect.width))
        .floor() as i32;
    let py = (f64::from(sy - draw_rect.y) * f64::from(img_height) / f64::from(draw_rect.height))
        .floor() as i32;
    (px, py)
}

pub fn image_to_screen(
    px: i32,
    py: i32,
    draw_rect: &DrawRect,
    img_width: u32,
    img_height: u32,
) -> (f32, f32) {
    let sx = draw_rect.x + px as f32 * (draw_rect.width / img_width as f32);
    let sy = draw_rect.y + py as f32 * (draw_rect.height / img_height as f32);
    (sx, sy)
}

fn hit_test_handle(
    sx: f32,
    sy: f32,
    rect: &PixelRect,
    draw_rect: &DrawRect,
    img_width: u32,
    img_height: u32,
    ui_scale: f32,
) -> Option<HandleKind> {
    let (handles, _) = screen_handles(rect, draw_rect, img_width, img_height, ui_scale);
    let r = HANDLE_HIT_RADIUS * ui_scale;

    handles
        .into_iter()
        .filter(|h| (sx - h.x).abs() <= r && (sy - h.y).abs() <= r)
        .min_by(|a, b| {
            let da = (sx - a.x).powi(2) + (sy - a.y).powi(2);
            let db = (sx - b.x).powi(2) + (sy - b.y).powi(2);
            da.total_cmp(&db)
        })
        .map(|h| h.kind)
}

pub fn screen_handles(
    rect: &PixelRect,
    draw_rect: &DrawRect,
    img_width: u32,
    img_height: u32,
    ui_scale: f32,
) -> ([ScreenHandle; 8], bool) {
    let (left, top) = image_to_screen(rect.x, rect.y, draw_rect, img_width, img_height);
    let (right, bottom) = image_to_screen(
        rect.right(),
        rect.bottom(),
        draw_rect,
        img_width,
        img_height,
    );
    let mid_x = f32::midpoint(left, right);
    let mid_y = f32::midpoint(top, bottom);

    let hs = HANDLE_DRAW_SIZE * ui_scale;
    let compact = (right - left).min(bottom - top) <= 4.0 * hs;
    let (half_size, offset) = if compact {
        (hs / 2.0, hs / 2.0)
    } else {
        (hs, 0.0)
    };

    let make = |kind, x, y| ScreenHandle {
        kind,
        x,
        y,
        half_size,
    };
    let handles = [
        make(HandleKind::TopLeft, left - offset, top - offset),
        make(HandleKind::Top, mid_x, top - offset),
        make(HandleKind::TopRight, right + offset, top - offset),
        make(HandleKind::Left, left - offset, mid_y),
        make(HandleKind::Right, right + offset, mid_y),
        make(HandleKind::BottomLeft, left - offset, bottom + offset),
        make(HandleKind::Bottom, mid_x, bottom + offset),
        make(HandleKind::BottomRight, right + offset, bottom + offset),
    ];
    (handles, compact)
}

fn apply_resize(rect: PixelRect, handle: HandleKind, dx: i32, dy: i32) -> PixelRect {
    use HandleKind::{Bottom, BottomLeft, BottomRight, Left, Right, Top, TopLeft, TopRight};
    let mut resized = rect;
    if matches!(handle, TopLeft | Left | BottomLeft) {
        resized.x += dx.min(rect.width - 1);
        resized.width = rect.right() - resized.x;
    } else if matches!(handle, TopRight | Right | BottomRight) {
        resized.width = (rect.width + dx).max(1);
    }
    if matches!(handle, TopLeft | Top | TopRight) {
        resized.y += dy.min(rect.height - 1);
        resized.height = rect.bottom() - resized.y;
    } else if matches!(handle, BottomLeft | Bottom | BottomRight) {
        resized.height = (rect.height + dy).max(1);
    }
    resized
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::test_draw_rect;

    #[test]
    fn original_pixel_boundaries_round_trip() {
        let rect = DrawRect {
            x: 1.0,
            y: 2.0,
            width: 100.0,
            height: 100.0,
        };
        for i in 0..=100 {
            let (x, y) = image_to_screen(i, i, &rect, 100, 100);
            assert_eq!((x, y), ((i + 1) as f32, (i + 2) as f32));
            assert_eq!(screen_to_image(x, y, &rect, 100, 100), (i, i));
        }
    }

    #[test]
    fn screen_to_image_basic() {
        let dr = test_draw_rect();
        let (px, py) = screen_to_image(110.0, 110.0, &dr, 100, 100);
        assert_eq!(px, 50);
        assert_eq!(py, 50);
    }

    #[test]
    fn image_to_screen_basic() {
        let dr = test_draw_rect();
        let (sx, sy) = image_to_screen(50, 50, &dr, 100, 100);
        assert!((sx - 110.0).abs() < 0.01);
        assert!((sy - 110.0).abs() < 0.01);
    }

    #[test]
    fn pixel_rect_from_two_points_normalizes() {
        let rect = PixelRect::from_two_points(50, 60, 10, 20);
        assert_eq!(rect.x, 10);
        assert_eq!(rect.y, 20);
        assert_eq!(rect.width, 40);
        assert_eq!(rect.height, 40);
    }

    #[test]
    fn pixel_rect_clamp() {
        let rect = PixelRect {
            x: -10,
            y: -5,
            width: 200,
            height: 150,
        };
        let clamped = rect.clamped(100, 100);
        assert_eq!(clamped.x, 0);
        assert_eq!(clamped.y, 0);
        assert_eq!(clamped.width, 100);
        assert_eq!(clamped.height, 100);
    }

    #[test]
    fn selection_draw_and_release() {
        let dr = test_draw_rect();
        let mut sel = Selection::new();

        sel.on_mouse_down(30.0, 30.0, &dr, 100, 100, 1.0);
        assert!(sel.is_dragging());

        sel.on_mouse_move(130.0, 110.0, &dr, 100, 100);
        let expected = Some(PixelRect {
            x: 10,
            y: 10,
            width: 50,
            height: 40,
        });
        assert_eq!(sel.current_rect(), expected);

        sel.on_mouse_up(100, 100);
        assert!(sel.is_selected());
        assert_eq!(sel.current_rect(), expected);
    }

    #[test]
    fn selection_deselect() {
        let dr = test_draw_rect();
        let mut sel = Selection::new();
        sel.on_mouse_down(30.0, 30.0, &dr, 100, 100, 1.0);
        sel.on_mouse_move(130.0, 130.0, &dr, 100, 100);
        sel.on_mouse_up(100, 100);
        assert!(sel.is_selected());

        sel.deselect();
        assert!(!sel.is_selected());
        assert!(sel.current_rect().is_none());
    }

    #[test]
    fn apply_resize_bottom_right() {
        let rect = PixelRect {
            x: 10,
            y: 10,
            width: 50,
            height: 50,
        };
        let resized = apply_resize(rect, HandleKind::BottomRight, 10, 20);
        assert_eq!(resized.width, 60);
        assert_eq!(resized.height, 70);
        assert_eq!(resized.x, 10);
        assert_eq!(resized.y, 10);
    }

    #[test]
    fn apply_resize_top_left() {
        let rect = PixelRect {
            x: 10,
            y: 10,
            width: 50,
            height: 50,
        };
        let resized = apply_resize(rect, HandleKind::TopLeft, 5, 5);
        assert_eq!(resized.x, 15);
        assert_eq!(resized.y, 15);
        assert_eq!(resized.width, 45);
        assert_eq!(resized.height, 45);
    }

    #[test]
    fn apply_resize_top() {
        let rect = PixelRect {
            x: 10,
            y: 10,
            width: 50,
            height: 50,
        };
        let resized = apply_resize(rect, HandleKind::Top, 0, -5);
        assert_eq!(resized.x, 10);
        assert_eq!(resized.y, 5);
        assert_eq!(resized.width, 50);
        assert_eq!(resized.height, 55);
    }

    #[test]
    fn apply_resize_top_right() {
        let rect = PixelRect {
            x: 10,
            y: 10,
            width: 50,
            height: 50,
        };
        let resized = apply_resize(rect, HandleKind::TopRight, 10, -5);
        assert_eq!(resized.x, 10);
        assert_eq!(resized.y, 5);
        assert_eq!(resized.width, 60);
        assert_eq!(resized.height, 55);
    }

    #[test]
    fn apply_resize_left() {
        let rect = PixelRect {
            x: 10,
            y: 10,
            width: 50,
            height: 50,
        };
        let resized = apply_resize(rect, HandleKind::Left, -5, 0);
        assert_eq!(resized.x, 5);
        assert_eq!(resized.y, 10);
        assert_eq!(resized.width, 55);
        assert_eq!(resized.height, 50);
    }

    #[test]
    fn apply_resize_right() {
        let rect = PixelRect {
            x: 10,
            y: 10,
            width: 50,
            height: 50,
        };
        let resized = apply_resize(rect, HandleKind::Right, 15, 0);
        assert_eq!(resized.x, 10);
        assert_eq!(resized.y, 10);
        assert_eq!(resized.width, 65);
        assert_eq!(resized.height, 50);
    }

    #[test]
    fn apply_resize_bottom_left() {
        let rect = PixelRect {
            x: 10,
            y: 10,
            width: 50,
            height: 50,
        };
        let resized = apply_resize(rect, HandleKind::BottomLeft, -5, 10);
        assert_eq!(resized.x, 5);
        assert_eq!(resized.y, 10);
        assert_eq!(resized.width, 55);
        assert_eq!(resized.height, 60);
    }

    #[test]
    fn apply_resize_bottom() {
        let rect = PixelRect {
            x: 10,
            y: 10,
            width: 50,
            height: 50,
        };
        let resized = apply_resize(rect, HandleKind::Bottom, 0, 10);
        assert_eq!(resized.x, 10);
        assert_eq!(resized.y, 10);
        assert_eq!(resized.width, 50);
        assert_eq!(resized.height, 60);
    }

    #[test]
    fn apply_resize_clamps_to_minimum_size() {
        let rect = PixelRect {
            x: 10,
            y: 10,
            width: 5,
            height: 5,
        };
        let resized = apply_resize(rect, HandleKind::Right, -100, 0);
        assert_eq!(resized.width, 1);
        assert_eq!(resized.height, 5);

        let resized = apply_resize(rect, HandleKind::Bottom, 0, -100);
        assert_eq!(resized.width, 5);
        assert_eq!(resized.height, 1);
    }

    #[test]
    fn resizing_past_opposite_edge_tracks_the_original_handle() {
        let draw = DrawRect {
            x: 0.0,
            y: 0.0,
            width: 128.0,
            height: 128.0,
        };
        for (x, y) in [(16, 16), (16, 32), (16, 48), (32, 16), (48, 16)] {
            for end in [72, 40] {
                let mut selection = Selection::new();
                selection.on_mouse_down(16.0, 16.0, &draw, 128, 128, 1.0);
                selection.on_mouse_move(48.0, 48.0, &draw, 128, 128);
                selection.on_mouse_up(128, 128);
                selection.on_mouse_down(x as f32, y as f32, &draw, 128, 128, 1.0);
                for position in [80, 72, end] {
                    let drag = |start| {
                        if start == 16 {
                            position as f32
                        } else {
                            start as f32
                        }
                    };
                    selection.on_mouse_move(drag(x), drag(y), &draw, 128, 128);
                }
                selection.on_mouse_up(128, 128);
                let rect = selection.current_rect().unwrap();
                assert_eq!((rect.right(), rect.bottom()), (48, 48));
                let size = if end == 72 { 1 } else { 8 };
                assert_eq!(rect.width, if x == 16 { size } else { 32 });
                assert_eq!(rect.height, if y == 16 { size } else { 32 });
            }
        }
    }

    #[test]
    fn zero_width_rect_is_invalid() {
        let rect = PixelRect::from_two_points(50, 10, 50, 60);
        assert_eq!(rect.width, 0);
        assert_eq!(rect.height, 50);
        assert!(!rect.is_valid());
    }

    #[test]
    fn zero_height_rect_is_invalid() {
        let rect = PixelRect::from_two_points(10, 50, 60, 50);
        assert_eq!(rect.width, 50);
        assert_eq!(rect.height, 0);
        assert!(!rect.is_valid());
    }

    #[test]
    fn zero_size_drawing_releases_to_none() {
        let dr = test_draw_rect();
        let mut sel = Selection::new();

        sel.on_mouse_down(110.0, 110.0, &dr, 100, 100, 1.0);
        sel.on_mouse_up(100, 100);

        assert!(!sel.is_selected());
        assert!(sel.current_rect().is_none());
    }

    #[test]
    fn screen_to_image_zero_size_draw_rect() {
        let dr = DrawRect {
            x: 10.0,
            y: 10.0,
            width: 0.0,
            height: 0.0,
        };
        let (px, py) = screen_to_image(50.0, 50.0, &dr, 100, 100);
        assert_eq!(px, 0);
        assert_eq!(py, 0);
    }

    #[test]
    fn hit_test_inside_and_outside() {
        let dr = test_draw_rect();
        let mut sel = Selection::new();

        sel.on_mouse_down(50.0, 50.0, &dr, 100, 100, 1.0);
        sel.on_mouse_move(170.0, 170.0, &dr, 100, 100);
        sel.on_mouse_up(100, 100);

        let result = sel.hit_test_at(110.0, 110.0, &dr, 100, 100, 1.0);
        assert_eq!(result, HitTestResult::Inside);

        let result = sel.hit_test_at(15.0, 15.0, &dr, 100, 100, 1.0);
        assert_eq!(result, HitTestResult::Outside);
    }

    #[test]
    fn handle_hit_radius_follows_ui_scale() {
        let dr = test_draw_rect();
        let mut sel = Selection::new();
        sel.on_mouse_down(50.0, 50.0, &dr, 100, 100, 1.0);
        sel.on_mouse_move(170.0, 170.0, &dr, 100, 100);
        sel.on_mouse_up(100, 100);

        let corner = sel.current_rect().unwrap();
        let (cx, cy) = image_to_screen(corner.x, corner.y, &dr, 100, 100);
        let off = HANDLE_HIT_RADIUS * 1.25;
        assert_eq!(
            sel.hit_test_at(cx - off, cy - off, &dr, 100, 100, 1.0),
            HitTestResult::Outside
        );
        assert_eq!(
            sel.hit_test_at(cx - off, cy - off, &dr, 100, 100, 1.5),
            HitTestResult::Handle(HandleKind::TopLeft)
        );
    }

    #[test]
    fn full_image_selection_bottom_right_outside_handle_resizes() {
        let dr = DrawRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 80.0,
        };
        let mut sel = Selection {
            state: SelectionState::Selected {
                rect: PixelRect {
                    x: 0,
                    y: 0,
                    width: 100,
                    height: 80,
                },
            },
        };
        let sx = 113.0;
        let sy = 103.0;
        assert_eq!(
            sel.hit_test_at(sx, sy, &dr, 100, 80, 1.0),
            HitTestResult::Handle(HandleKind::BottomRight)
        );
        sel.on_mouse_down(sx, sy, &dr, 100, 80, 1.0);
        assert!(matches!(
            sel.state,
            SelectionState::Resizing {
                handle: HandleKind::BottomRight,
                ..
            }
        ));
        sel.on_mouse_move(90.0, 70.0, &dr, 100, 80);
        sel.on_mouse_up(100, 80);
        assert_eq!(
            sel.current_rect(),
            Some(PixelRect {
                x: 0,
                y: 0,
                width: 80,
                height: 50,
            })
        );
    }

    #[test]
    fn outside_image_without_handle_does_not_start_drawing() {
        let dr = DrawRect {
            x: 20.0,
            y: 20.0,
            width: 100.0,
            height: 100.0,
        };
        let mut sel = Selection::new();
        sel.on_mouse_down(5.0, 5.0, &dr, 100, 100, 1.0);
        assert!(!sel.is_dragging());
        assert!(sel.current_rect().is_none());

        sel.state = SelectionState::Selected {
            rect: PixelRect {
                x: 20,
                y: 20,
                width: 40,
                height: 40,
            },
        };
        sel.on_mouse_down(5.0, 5.0, &dr, 100, 100, 1.0);
        assert!(sel.is_selected());
        assert!(!sel.is_dragging());
    }

    #[test]
    fn small_selection_drawn_handle_centers_match_hit_test_and_mouse_down() {
        let img_w = 100u32;
        let img_h = 100u32;
        let dr = DrawRect {
            x: 20.0,
            y: 20.0,
            width: 100.0,
            height: 100.0,
        };
        for ui_scale in [1.0f32, 1.5, 2.0] {
            for size in [1i32, 2, 3, 5, 10, 20] {
                let positions = [
                    (0, 0),
                    (img_w as i32 - size, 0),
                    (0, img_h as i32 - size),
                    (img_w as i32 - size, img_h as i32 - size),
                    ((img_w as i32 - size) / 2, (img_h as i32 - size) / 2),
                ];
                for (rx, ry) in positions {
                    let rect = PixelRect {
                        x: rx,
                        y: ry,
                        width: size,
                        height: size,
                    };
                    let (handles, _) = screen_handles(&rect, &dr, img_w, img_h, ui_scale);
                    for h in handles {
                        let mut sel = Selection {
                            state: SelectionState::Selected { rect },
                        };
                        assert_eq!(
                            sel.hit_test_at(h.x, h.y, &dr, img_w, img_h, ui_scale),
                            HitTestResult::Handle(h.kind),
                            "hit_test_at mismatch: scale={ui_scale} size={size} pos=({rx},{ry}) handle={:?}",
                            h.kind
                        );
                        sel.on_mouse_down(h.x, h.y, &dr, img_w, img_h, ui_scale);
                        assert!(
                            matches!(
                                sel.state,
                                SelectionState::Resizing { handle, .. } if handle == h.kind
                            ),
                            "on_mouse_down mismatch: scale={ui_scale} size={size} pos=({rx},{ry}) expected={:?} got={:?}",
                            h.kind,
                            sel.state
                        );
                    }
                }
            }
        }
    }
}
