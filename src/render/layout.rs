/// 拡大操作で到達できる最大の倍率。拡大を続けても描画の座標が浮動小数点の精度や範囲を外れないようにする。 (pyfltr: allow-comment)
pub const MAX_ZOOM: f32 = 64.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DisplayMode {
    AutoShrink,
    AutoFit,
    AutoEnlarge,
    Original,
    Fixed(f32),
}

pub(crate) enum LayoutChange {
    ToggleMargin,
    ZoomReset,
    ZoomOut {
        image: (u32, u32),
        window: (f32, f32),
    },
    ZoomIn {
        image: (u32, u32),
        window: (f32, f32),
    },
    AutoFit,
    AutoShrink,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

pub struct Layout {
    pub mode: DisplayMode,
    pub margin_enabled: bool,
    pub margin_amount: f32,
    pub ui_scale: f32,
}

impl Layout {
    #[cfg(test)]
    pub fn new() -> Self {
        Self {
            mode: DisplayMode::AutoFit,
            margin_enabled: false,
            margin_amount: 64.0,
            ui_scale: 1.0,
        }
    }

    pub fn from_config(mode: DisplayMode, margin_amount: f32) -> Self {
        Self {
            mode,
            margin_enabled: false,
            margin_amount,
            ui_scale: 1.0,
        }
    }

    pub(crate) fn apply_change(&mut self, change: LayoutChange) {
        match change {
            LayoutChange::ToggleMargin => self.toggle_margin(),
            LayoutChange::ZoomReset => self.zoom_reset(),
            LayoutChange::ZoomOut {
                image: (iw, ih),
                window: (ww, wh),
            } => {
                self.zoom_out(iw, ih, ww, wh);
            }
            LayoutChange::ZoomIn {
                image: (iw, ih),
                window: (ww, wh),
            } => {
                self.zoom_in(iw, ih, ww, wh);
            }
            LayoutChange::AutoFit => self.mode = DisplayMode::AutoFit,
            LayoutChange::AutoShrink => self.mode = DisplayMode::AutoShrink,
        }
    }

    pub fn calculate(
        &self,
        image_width: u32,
        image_height: u32,
        window_width: f32,
        window_height: f32,
    ) -> DrawRect {
        let scale = self.effective_scale(image_width, image_height, window_width, window_height);
        let width = (image_width as f32 * scale).round().max(1.0);
        let height = (image_height as f32 * scale).round().max(1.0);
        DrawRect {
            x: ((window_width - width) / 2.0).floor(),
            y: ((window_height - height) / 2.0).floor(),
            width,
            height,
        }
    }

    pub fn effective_scale(
        &self,
        image_width: u32,
        image_height: u32,
        window_width: f32,
        window_height: f32,
    ) -> f32 {
        let img_w = image_width as f32;
        let img_h = image_height as f32;

        let margin = if self.margin_enabled {
            (self.margin_amount * self.ui_scale).min(window_width.min(window_height) / 4.0)
        } else {
            0.0
        };
        let avail_w = (window_width - margin * 2.0).max(1.0);
        let avail_h = (window_height - margin * 2.0).max(1.0);

        let fit = (avail_w / img_w).min(avail_h / img_h);
        match self.mode {
            DisplayMode::AutoShrink => fit.min(1.0),
            DisplayMode::AutoFit => fit,
            DisplayMode::AutoEnlarge => fit.max(1.0),
            DisplayMode::Original => 1.0,
            DisplayMode::Fixed(s) => s,
        }
    }

    pub fn zoom_in(
        &mut self,
        image_width: u32,
        image_height: u32,
        window_width: f32,
        window_height: f32,
    ) {
        let current = self.effective_scale(image_width, image_height, window_width, window_height);
        // 自動調整で既に上限を超えている時は縮めない。 (pyfltr: allow-comment)
        self.mode = DisplayMode::Fixed((current * 1.4).min(MAX_ZOOM.max(current)));
    }

    pub fn zoom_out(
        &mut self,
        image_width: u32,
        image_height: u32,
        window_width: f32,
        window_height: f32,
    ) {
        let current = self.effective_scale(image_width, image_height, window_width, window_height);
        self.mode = DisplayMode::Fixed(current * 0.7);
    }

    pub fn zoom_reset(&mut self) {
        self.mode = DisplayMode::Fixed(1.0);
    }

    pub fn toggle_margin(&mut self) {
        self.margin_enabled = !self.margin_enabled;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_shrink_scales_down_large_image() {
        let layout = Layout {
            mode: DisplayMode::AutoShrink,
            margin_enabled: false,
            margin_amount: 64.0,
            ui_scale: 1.0,
        };
        let rect = layout.calculate(2000, 1000, 800.0, 600.0);
        for (actual, expected) in [
            (rect.width, 800.0),
            (rect.height, 400.0),
            (rect.x, 0.0),
            (rect.y, 100.0),
        ] {
            assert!((actual - expected).abs() < 0.01);
        }
    }

    #[test]
    fn auto_shrink_does_not_enlarge_small_image() {
        let layout = Layout {
            mode: DisplayMode::AutoShrink,
            margin_enabled: false,
            margin_amount: 64.0,
            ui_scale: 1.0,
        };
        let rect = layout.calculate(100, 100, 800.0, 600.0);
        assert!((rect.width - 100.0).abs() < 0.01);
        assert!((rect.height - 100.0).abs() < 0.01);
    }

    #[test]
    fn auto_fit_enlarges_small_image() {
        let layout = Layout {
            mode: DisplayMode::AutoFit,
            ..Layout::new()
        };
        let rect = layout.calculate(100, 100, 800.0, 600.0);
        assert!((rect.width - 600.0).abs() < 0.01);
        assert!((rect.height - 600.0).abs() < 0.01);
    }

    #[test]
    fn original_mode_keeps_1x() {
        let layout = Layout {
            mode: DisplayMode::Original,
            ..Layout::new()
        };
        let rect = layout.calculate(400, 300, 800.0, 600.0);
        assert!((rect.width - 400.0).abs() < 0.01);
        assert!((rect.height - 300.0).abs() < 0.01);
    }

    #[test]
    fn fixed_mode_applies_scale() {
        let layout = Layout {
            mode: DisplayMode::Fixed(2.0),
            ..Layout::new()
        };
        let rect = layout.calculate(100, 100, 800.0, 600.0);
        assert!((rect.width - 200.0).abs() < 0.01);
        assert!((rect.height - 200.0).abs() < 0.01);
    }

    #[test]
    fn auto_enlarge_only_enlarges() {
        let layout = Layout {
            mode: DisplayMode::AutoEnlarge,
            ..Layout::new()
        };
        let rect = layout.calculate(100, 100, 800.0, 600.0);
        assert!((rect.width - 600.0).abs() < 0.01);
        let rect2 = layout.calculate(2000, 1000, 800.0, 600.0);
        assert!((rect2.width - 2000.0).abs() < 0.01);
    }

    #[test]
    fn margin_shrinks_available_area() {
        let layout = Layout {
            mode: DisplayMode::AutoFit,
            margin_enabled: true,
            margin_amount: 64.0,
            ui_scale: 1.0,
        };
        let rect = layout.calculate(672, 472, 800.0, 600.0);
        assert!(rect.width <= 672.0 + 0.01);
        assert!(rect.height <= 472.0 + 0.01);
        assert!((rect.x - 64.0).abs() < 0.01);
        assert!((rect.y - 64.0).abs() < 0.01);
    }

    #[test]
    fn margin_leaves_half_of_a_narrow_viewport_for_the_image() {
        for mode in [DisplayMode::AutoFit, DisplayMode::AutoShrink] {
            let mut layout = Layout::from_config(mode, 64.0);
            layout.toggle_margin();
            let rect = layout.calculate(120, 160, 120.0, 317.0);
            assert_eq!((rect.x, rect.width, rect.height), (30.0, 60.0, 80.0));
            let rect = layout.calculate(160, 120, 317.0, 120.0);
            assert_eq!((rect.y, rect.width, rect.height), (30.0, 80.0, 60.0));
        }
    }

    #[test]
    fn fractional_fit_keeps_pixels_aligned_and_zoom_uses_unrounded_scale() {
        let mut layout = Layout::new();
        assert_eq!(
            layout.calculate(3, 2, 100.0, 100.0),
            DrawRect {
                x: 0.0,
                y: 16.0,
                width: 100.0,
                height: 67.0,
            }
        );
        let thin = layout.calculate(1, 1000, 100.0, 100.0);
        assert_eq!((thin.width, thin.height), (1.0, 100.0));
        layout.zoom_reset();
        for _ in 0..2 {
            layout.zoom_in(1, 100, 200.0, 200.0);
        }
        let zoomed = layout.calculate(1, 100, 200.0, 200.0);
        assert_eq!((zoomed.width, zoomed.height), (2.0, 196.0));
    }

    #[test]
    fn zoom_in_increases_scale() {
        let mut layout = Layout::new();
        layout.zoom_in(200, 200, 800.0, 600.0);
        let rect = layout.calculate(200, 200, 800.0, 600.0);
        assert!((rect.width - 840.0).abs() < 0.01);
    }

    #[test]
    fn zoom_in_stops_at_max_zoom() {
        let mut layout = Layout::new();
        layout.mode = DisplayMode::Fixed(1.0);
        for _ in 0..100 {
            layout.zoom_in(6000, 4000, 1920.0, 1080.0);
        }
        assert_eq!(layout.mode, DisplayMode::Fixed(MAX_ZOOM));

        layout.mode = DisplayMode::AutoFit;
        layout.zoom_in(1, 1, 1920.0, 1080.0);
        assert_eq!(layout.mode, DisplayMode::Fixed(1080.0));
    }

    #[test]
    fn zoom_out_decreases_scale() {
        let mut layout = Layout::new();
        layout.zoom_out(200, 200, 800.0, 600.0);
        let rect = layout.calculate(200, 200, 800.0, 600.0);
        assert!((rect.width - 420.0).abs() < 0.01);
    }

    #[test]
    fn margin_scales_with_ui_scale_while_original_stays_1x() {
        let mut layout = Layout::from_config(DisplayMode::AutoFit, 64.0);
        layout.toggle_margin();
        layout.ui_scale = 1.5;
        let rect = layout.calculate(608, 408, 800.0, 600.0);
        assert!((rect.x - 96.0).abs() < 0.01);
        assert!((rect.y - 96.0).abs() < 0.01);
        assert!((rect.width - 608.0).abs() < 0.01);
        assert!((rect.height - 408.0).abs() < 0.01);

        layout.mode = DisplayMode::Original;
        let orig = layout.calculate(200, 100, 800.0, 600.0);
        assert!((orig.width - 200.0).abs() < 0.01);
        assert!((orig.height - 100.0).abs() < 0.01);
    }

    #[test]
    fn zoom_reset_sets_1x() {
        let mut layout = Layout {
            mode: DisplayMode::Fixed(2.0),
            ..Layout::new()
        };
        layout.zoom_reset();
        let rect = layout.calculate(200, 100, 800.0, 600.0);
        assert!((rect.width - 200.0).abs() < 0.01);
        assert!((rect.height - 100.0).abs() < 0.01);
    }
}
