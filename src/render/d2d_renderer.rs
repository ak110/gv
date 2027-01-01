use std::borrow::Cow;

use anyhow::{Context as _, Result};
use fast_image_resize as fr;
use rayon::prelude::*;
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
#[cfg(not(test))]
use windows::Win32::Graphics::Direct2D::D2D1_PRESENT_OPTIONS_NONE;
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS, D2D1_RENDER_TARGET_PROPERTIES, D2D1CreateFactory, ID2D1Bitmap,
    ID2D1BitmapBrush, ID2D1Factory, ID2D1HwndRenderTarget,
};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_BRUSH_PROPERTIES, D2D1_EXTEND_MODE_WRAP};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use super::layout::{DrawRect, Layout, LayoutChange};
use crate::config::DisplayConfig;
use crate::image::DecodedImage;
use crate::selection::{self, PixelRect};

#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlphaBackground {
    White,
    Black,
    #[default]
    Checker,
}

struct PrescaledEntry {
    width: u32,
    height: u32,
    region: Option<VisibleRegion>,
    bitmap: ID2D1Bitmap,
}

/// 拡大などで画像の一部だけが表示範囲に入る時に、表示範囲に入る部分だけを拡縮するための範囲。 (pyfltr: allow-comment)
/// ビットマップの寸法とCPU上のバッファを表示範囲の大きさまでに抑え、`GetMaximumBitmapSize`の超過や巨大な確保を避ける。 (pyfltr: allow-comment)
#[derive(Debug, Clone, Copy, PartialEq)]
struct VisibleRegion {
    /// 描画先の矩形（描画矩形と表示範囲の共通部分）。 (pyfltr: allow-comment)
    dest: DrawRect,
    /// 拡縮後のビットマップの寸法。 (pyfltr: allow-comment)
    width: u32,
    height: u32,
    /// `dest`に対応する元画像の範囲（左、上、幅、高さ。単位は元画像の画素）。 (pyfltr: allow-comment)
    source: (f64, f64, f64, f64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Visibility {
    Full,
    Partial(VisibleRegion),
    Hidden,
}

const GRID_LINE_HALF_WIDTH: f32 = 0.25;

/// 線の幅が`start`から`end`の範囲に掛かる線の番号を返す。 (pyfltr: allow-comment)
/// 線の中心だけで判定すると、座標の丸め誤差で画像の端の線が範囲の外と判定される。 (pyfltr: allow-comment)
fn grid_lines(
    origin: f32,
    start: f32,
    end: f32,
    scale: f32,
    pixels: u32,
    half_width: f32,
) -> std::ops::RangeInclusive<u32> {
    let first = ((start - half_width - origin) / scale).ceil() as u32;
    let last = ((end + half_width - origin) / scale).floor() as u32;
    first..=last.min(pixels)
}

/// `viewport`は左、上、右、下の順。 (pyfltr: allow-comment)
fn visibility(
    draw_rect: &DrawRect,
    viewport: (f32, f32, f32, f32),
    image_width: u32,
    image_height: u32,
) -> Visibility {
    let (view_left, view_top, view_right, view_bottom) = viewport;
    let right = draw_rect.x + draw_rect.width;
    let bottom = draw_rect.y + draw_rect.height;
    if draw_rect.x >= view_left
        && draw_rect.y >= view_top
        && right <= view_right
        && bottom <= view_bottom
    {
        return Visibility::Full;
    }
    let left = draw_rect.x.max(view_left);
    let top = draw_rect.y.max(view_top);
    let right = right.min(view_right);
    let bottom = bottom.min(view_bottom);
    if !(right > left && bottom > top) {
        return Visibility::Hidden;
    }
    let scale_x = f64::from(draw_rect.width) / f64::from(image_width);
    let scale_y = f64::from(draw_rect.height) / f64::from(image_height);
    let to_source = |position: f32, origin: f32, scale: f64, limit: u32| {
        ((f64::from(position) - f64::from(origin)) / scale).clamp(0.0, f64::from(limit))
    };
    let source_left = to_source(left, draw_rect.x, scale_x, image_width);
    let source_top = to_source(top, draw_rect.y, scale_y, image_height);
    let source_right = to_source(right, draw_rect.x, scale_x, image_width);
    let source_bottom = to_source(bottom, draw_rect.y, scale_y, image_height);
    if !(source_right > source_left && source_bottom > source_top) {
        return Visibility::Hidden;
    }
    Visibility::Partial(VisibleRegion {
        dest: DrawRect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        },
        width: ((right - left).round() as u32).max(1),
        height: ((bottom - top).round() as u32).max(1),
        source: (
            source_left,
            source_top,
            source_right - source_left,
            source_bottom - source_top,
        ),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawOutcome {
    Drawn,
    TargetLost,
}

struct TargetResources {
    render_target: ID2D1HwndRenderTarget,
    cached_bitmap: Option<ID2D1Bitmap>,
    prescaled: Option<PrescaledEntry>,
    checker_brush: Option<(u32, ID2D1BitmapBrush)>,
}

struct FrameParams<'a> {
    image: Option<&'a DecodedImage>,
    selection_rect: Option<&'a PixelRect>,
    layout: &'a Layout,
    alpha_bg: AlphaBackground,
    draw_offset_x: f32,
    ui_scale: f32,
}

struct FrameResult {
    draw_rect: Option<DrawRect>,
    content: Result<()>,
    end_draw: windows::core::Result<()>,
}

pub struct D2DRenderer {
    factory: ID2D1Factory,
    hwnd: HWND,
    target: Option<TargetResources>,
    layout: Layout,
    alpha_bg: AlphaBackground,
    draw_offset_x: f32,
    last_draw_rect: Option<DrawRect>,
    #[cfg(test)]
    injected_end_draw_error: Option<windows::core::Error>,
    #[cfg(test)]
    fail_next_target_creation: bool,
}

#[cfg(not(test))]
const PRESENT_OPTIONS: D2D1_PRESENT_OPTIONS = D2D1_PRESENT_OPTIONS_NONE;
/// 試験が描画後の画素を読み戻せるように、描画先の内容を残す。 (pyfltr: allow-comment)
#[cfg(test)]
const PRESENT_OPTIONS: D2D1_PRESENT_OPTIONS =
    windows::Win32::Graphics::Direct2D::D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS;

const BG_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.2,
    g: 0.2,
    b: 0.2,
    a: 1.0,
};

impl D2DRenderer {
    pub fn new(hwnd: HWND, display_config: &DisplayConfig) -> Result<Self> {
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .context("D2D1Factory作成失敗")?;
        let layout = Layout::from_config(display_config.to_display_mode(), display_config.margin);

        let mut renderer = Self {
            factory,
            hwnd,
            target: None,
            layout,
            alpha_bg: display_config.alpha_background,
            draw_offset_x: 0.0,
            last_draw_rect: None,
            #[cfg(test)]
            injected_end_draw_error: None,
            #[cfg(test)]
            fail_next_target_creation: false,
        };
        renderer.target = Some(renderer.create_target_resources()?);
        Ok(renderer)
    }

    fn create_target_resources(&mut self) -> Result<TargetResources> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_target_creation) {
            anyhow::bail!("HwndRenderTarget作成失敗 (試験経路)");
        }
        let render_target = unsafe { Self::create_render_target(&self.factory, self.hwnd)? };
        Ok(TargetResources {
            render_target,
            cached_bitmap: None,
            prescaled: None,
            checker_brush: None,
        })
    }

    unsafe fn create_render_target(
        factory: &ID2D1Factory,
        hwnd: HWND,
    ) -> Result<ID2D1HwndRenderTarget> {
        unsafe {
            let mut rc = std::mem::zeroed();
            GetClientRect(hwnd, std::ptr::from_mut(&mut rc))?;

            let size = D2D_SIZE_U {
                width: (rc.right - rc.left) as u32,
                height: (rc.bottom - rc.top) as u32,
            };

            // 既定のDPI 0はシステムDPIになり、100%以外では座標がDIPとして拡大される。 (pyfltr: allow-comment)
            // マウス座標・パネル幅・画像の画素と単位をそろえるため、96に固定して物理ピクセルで描く。 (pyfltr: allow-comment)
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: size,
                presentOptions: PRESENT_OPTIONS,
            };

            factory
                .CreateHwndRenderTarget(
                    std::ptr::from_ref(&rt_props),
                    std::ptr::from_ref(&hwnd_props),
                )
                .context("HwndRenderTarget作成失敗")
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let Some(target) = &self.target else {
            return Ok(());
        };
        let size = D2D_SIZE_U { width, height };
        match unsafe { target.render_target.Resize(std::ptr::from_ref(&size)) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
                self.target = None;
                Ok(())
            }
            Err(e) => Err(anyhow::Error::from(e).context("描画領域のリサイズに失敗しました")),
        }
    }

    pub fn draw(
        &mut self,
        image: Option<&DecodedImage>,
        selection_rect: Option<&PixelRect>,
    ) -> Result<DrawOutcome> {
        if self.target.is_none() {
            self.target = Some(self.create_target_resources()?);
        }
        let ui_scale = crate::ui::window::dpi_scale(self.hwnd);
        self.layout.ui_scale = ui_scale;
        let target = self.target.as_mut().expect("target was just ensured");
        let params = FrameParams {
            image,
            selection_rect,
            layout: &self.layout,
            alpha_bg: self.alpha_bg,
            draw_offset_x: self.draw_offset_x,
            ui_scale,
        };
        let frame = unsafe { target.draw_frame(&params) };
        self.last_draw_rect = frame.draw_rect;

        #[cfg(test)]
        let end_draw = match self.injected_end_draw_error.take() {
            Some(e) => Err(e),
            None => frame.end_draw,
        };
        #[cfg(not(test))]
        let end_draw = frame.end_draw;

        match end_draw {
            Ok(()) => {}
            Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
                self.target = None;
                return Ok(DrawOutcome::TargetLost);
            }
            Err(e) => return Err(anyhow::Error::from(e).context("描画の確定に失敗しました")),
        }
        frame.content?;
        Ok(DrawOutcome::Drawn)
    }

    /// 描画する画像を替えたら呼び、前の画像から作ったビットマップを捨てる (pyfltr: allow-comment)
    pub fn image_changed(&mut self) {
        if let Some(target) = &mut self.target {
            target.cached_bitmap = None;
            target.prescaled = None;
        }
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub(crate) fn update_layout(&mut self, change: LayoutChange) {
        self.layout.ui_scale = crate::ui::window::dpi_scale(self.hwnd);
        self.layout.apply_change(change);
    }

    pub fn cycle_alpha_background(&mut self) {
        self.alpha_bg = match self.alpha_bg {
            AlphaBackground::White => AlphaBackground::Black,
            AlphaBackground::Black => AlphaBackground::Checker,
            AlphaBackground::Checker => AlphaBackground::White,
        };
    }

    pub fn set_draw_offset(&mut self, offset_x: f32) {
        self.draw_offset_x = offset_x;
    }

    pub fn last_draw_rect(&self) -> Option<&DrawRect> {
        self.last_draw_rect.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn simulate_target_loss_on_next_draw(&mut self) {
        self.injected_end_draw_error = Some(D2DERR_RECREATE_TARGET.into());
    }

    #[cfg(test)]
    pub(crate) fn fail_next_target_creation(&mut self) {
        self.fail_next_target_creation = true;
    }

    #[cfg(test)]
    pub(crate) fn drawn_pixel(&self, x: u32, y: u32) -> [u8; 3] {
        use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_U;
        use windows::Win32::Graphics::Direct2D::{
            D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_PROPERTIES1,
            D2D1_MAP_OPTIONS_READ, ID2D1DeviceContext,
        };
        use windows::core::Interface as _;

        let target = &self.target.as_ref().expect("描画先がある").render_target;
        let context: ID2D1DeviceContext = target.cast().expect("デバイスコンテキスト");
        let source = D2D_RECT_U {
            left: x,
            top: y,
            right: x + 1,
            bottom: y + 1,
        };
        let size = D2D_SIZE_U {
            width: 1,
            height: 1,
        };
        // SAFETY: Mapが返すbitsは、描画先と同じ32ビット形式の1画素（4バイト）をUnmapまで読み取れる。
        unsafe {
            let properties = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: target.GetPixelFormat(),
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let bitmap = context
                .CreateBitmap(size, None, 0, &raw const properties)
                .expect("読み取り用ビットマップ");
            bitmap
                .CopyFromRenderTarget(None, target, Some(&raw const source))
                .expect("描画結果の複製");
            let mapped = bitmap
                .Map(D2D1_MAP_OPTIONS_READ)
                .expect("描画結果の読み取り");
            let [b, g, r, _] = mapped.bits.cast::<[u8; 4]>().read();
            bitmap.Unmap().expect("読み取りの終了");
            [r, g, b]
        }
    }

    #[cfg(test)]
    pub(crate) fn target_snapshot(&self) -> Option<TargetSnapshot> {
        self.target.as_ref().map(|t| TargetSnapshot {
            has_bitmap: t.cached_bitmap.is_some() || t.prescaled.is_some(),
            has_checker_brush: t.checker_brush.is_some(),
        })
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TargetSnapshot {
    pub(crate) has_bitmap: bool,
    pub(crate) has_checker_brush: bool,
}

impl TargetResources {
    unsafe fn draw_frame(&mut self, params: &FrameParams<'_>) -> FrameResult {
        unsafe {
            self.render_target.BeginDraw();

            let size = self.render_target.GetSize();

            let has_clip = params.draw_offset_x > 0.0;
            if has_clip {
                let clip = D2D_RECT_F {
                    left: params.draw_offset_x,
                    top: 0.0,
                    right: size.width,
                    bottom: size.height,
                };
                self.render_target.PushAxisAlignedClip(
                    std::ptr::from_ref(&clip),
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                );
            }

            self.render_target.Clear(Some(&BG_COLOR));

            let mut draw_rect_out = None;
            let content = if let Some(img) = params.image {
                let avail_width = size.width - params.draw_offset_x;
                let mut draw_rect =
                    params
                        .layout
                        .calculate(img.width, img.height, avail_width, size.height);
                draw_rect.x += params.draw_offset_x;
                draw_rect_out = Some(draw_rect);
                self.draw_image(img, &draw_rect, params)
            } else {
                Ok(())
            };

            if has_clip {
                self.render_target.PopAxisAlignedClip();
            }

            let end_draw = self.render_target.EndDraw(None, None);
            FrameResult {
                draw_rect: draw_rect_out,
                content,
                end_draw,
            }
        }
    }

    unsafe fn draw_image(
        &mut self,
        img: &DecodedImage,
        draw_rect: &DrawRect,
        params: &FrameParams<'_>,
    ) -> Result<()> {
        unsafe {
            self.draw_alpha_background(draw_rect, params.alpha_bg, params.ui_scale)?;

            let size = self.render_target.GetSize();
            let viewport = (params.draw_offset_x, 0.0, size.width, size.height);
            let visible = match visibility(draw_rect, viewport, img.width, img.height) {
                Visibility::Full => {
                    let target_w = (draw_rect.width as u32).max(1);
                    let target_h = (draw_rect.height as u32).max(1);
                    let bitmap = self.get_prescaled_bitmap(img, target_w, target_h)?;
                    self.draw_bitmap(&bitmap, draw_rect);
                    Some(*draw_rect)
                }
                Visibility::Partial(region) => {
                    let bitmap = self.get_region_bitmap(img, &region)?;
                    self.draw_bitmap(&bitmap, &region.dest);
                    Some(region.dest)
                }
                Visibility::Hidden => None,
            };

            let scale = draw_rect.width / img.width as f32;
            if scale >= 8.0
                && let Some(visible) = visible
            {
                self.draw_pixel_grid(
                    draw_rect,
                    &visible,
                    img.width,
                    img.height,
                    scale,
                    params.ui_scale,
                );
            }

            if let Some(sel_rect) = params.selection_rect {
                self.draw_selection_overlay(
                    sel_rect,
                    draw_rect,
                    img.width,
                    img.height,
                    params.ui_scale,
                );
            }
            Ok(())
        }
    }

    unsafe fn get_or_create_bitmap(&mut self, image: &DecodedImage) -> Result<ID2D1Bitmap> {
        if let Some(bitmap) = &self.cached_bitmap {
            return Ok(bitmap.clone());
        }

        let bitmap = unsafe { self.create_bitmap_from_image(image)? };
        self.cached_bitmap = Some(bitmap.clone());
        Ok(bitmap)
    }

    unsafe fn get_prescaled_bitmap(
        &mut self,
        image: &DecodedImage,
        target_width: u32,
        target_height: u32,
    ) -> Result<ID2D1Bitmap> {
        if let Some(ref entry) = self.prescaled
            && entry.region.is_none()
            && entry.width == target_width
            && entry.height == target_height
        {
            return Ok(entry.bitmap.clone());
        }

        if target_width == image.width && target_height == image.height {
            return unsafe { self.get_or_create_bitmap(image) };
        }

        let scale = (f64::from(target_width) / f64::from(image.width))
            .min(f64::from(target_height) / f64::from(image.height));
        let resized_data = if scale >= 1.0 {
            fir_resize(
                &image.data,
                image.width,
                image.height,
                target_width,
                target_height,
                fr::ResizeAlg::Convolution(fr::FilterType::Lanczos3),
            )?
        } else if scale >= 0.5 {
            fir_resize(
                &image.data,
                image.width,
                image.height,
                target_width,
                target_height,
                fr::ResizeAlg::Convolution(fr::FilterType::Mitchell),
            )?
        } else {
            fir_resize_multistage(
                &image.data,
                image.width,
                image.height,
                target_width,
                target_height,
            )?
        };

        let prescaled = DecodedImage {
            data: resized_data,
            width: target_width,
            height: target_height,
        };

        let bitmap = unsafe { self.create_bitmap_from_image(&prescaled)? };
        self.prescaled = Some(PrescaledEntry {
            width: target_width,
            height: target_height,
            region: None,
            bitmap: bitmap.clone(),
        });
        Ok(bitmap)
    }

    unsafe fn get_region_bitmap(
        &mut self,
        image: &DecodedImage,
        region: &VisibleRegion,
    ) -> Result<ID2D1Bitmap> {
        if let Some(ref entry) = self.prescaled
            && entry.region.as_ref() == Some(region)
        {
            return Ok(entry.bitmap.clone());
        }
        let data = fir_resize_region(&image.data, image.width, image.height, region)?;
        let scaled = DecodedImage {
            data,
            width: region.width,
            height: region.height,
        };
        let bitmap = unsafe { self.create_bitmap_from_image(&scaled)? };
        self.prescaled = Some(PrescaledEntry {
            width: region.width,
            height: region.height,
            region: Some(*region),
            bitmap: bitmap.clone(),
        });
        Ok(bitmap)
    }

    unsafe fn create_bitmap_from_image(&self, image: &DecodedImage) -> Result<ID2D1Bitmap> {
        let max_size = unsafe { self.render_target.GetMaximumBitmapSize() };
        if image.width > max_size || image.height > max_size {
            anyhow::bail!(
                "画像が大きすぎて描画できない ({}×{}、描画できるのは1辺{max_size}ピクセルまで)",
                image.width,
                image.height
            );
        }
        let bgra_data = rgba_to_premultiplied_bgra(&image.data);

        let size = D2D_SIZE_U {
            width: image.width,
            height: image.height,
        };
        let pixel_format = D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        };
        let bitmap_props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: pixel_format,
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let pitch = image.width * 4;

        // SAFETY: D2D は (pitch * height) バイトをコピーする。bgra_data は
        // rgba_to_premultiplied_bgra で `image.data.len()` (= width*height*4) バイトを返すため
        // pitch (= width*4) × height = bgra_data.len() を満たす。CreateBitmap は同期コピーで
        // 戻った時点で bgra_data の参照は不要になるため寿命の問題もない。
        unsafe {
            self.render_target
                .CreateBitmap(
                    size,
                    Some(bgra_data.as_ptr().cast::<core::ffi::c_void>()),
                    pitch,
                    std::ptr::from_ref(&bitmap_props),
                )
                .context("D2Dビットマップ作成失敗")
        }
    }

    unsafe fn draw_alpha_background(
        &mut self,
        rect: &DrawRect,
        alpha_bg: AlphaBackground,
        ui_scale: f32,
    ) -> Result<()> {
        let dest = D2D_RECT_F {
            left: rect.x,
            top: rect.y,
            right: rect.x + rect.width,
            bottom: rect.y + rect.height,
        };

        unsafe {
            let solid = |r: f32, g: f32, b: f32| D2D1_COLOR_F { r, g, b, a: 1.0 };
            match alpha_bg {
                AlphaBackground::White | AlphaBackground::Black => {
                    let color = if alpha_bg == AlphaBackground::White {
                        solid(1.0, 1.0, 1.0)
                    } else {
                        solid(0.0, 0.0, 0.0)
                    };
                    let brush = self
                        .render_target
                        .CreateSolidColorBrush(std::ptr::from_ref(&color), None)
                        .context("α背景ブラシ作成失敗")?;
                    self.render_target
                        .FillRectangle(std::ptr::from_ref(&dest), &brush);
                }
                AlphaBackground::Checker => {
                    let brush = self.ensure_checker_brush(ui_scale)?;
                    self.render_target
                        .FillRectangle(std::ptr::from_ref(&dest), &brush);
                }
            }
        }
        Ok(())
    }

    fn ensure_checker_brush(&mut self, ui_scale: f32) -> Result<ID2D1BitmapBrush> {
        let block_size = (8.0 * ui_scale).round().max(1.0) as u32;
        if let Some((cached_block, brush)) = &self.checker_brush
            && *cached_block == block_size
        {
            return Ok(brush.clone());
        }
        let brush = unsafe { self.create_checker_brush(block_size)? };
        self.checker_brush = Some((block_size, brush.clone()));
        Ok(brush)
    }

    unsafe fn create_checker_brush(&self, block_size: u32) -> Result<ID2D1BitmapBrush> {
        let tile_size = block_size * 2;
        let mut pixels = vec![0u8; (tile_size * tile_size * 4) as usize];
        for y in 0..tile_size {
            for x in 0..tile_size {
                let offset = ((y * tile_size + x) * 4) as usize;
                let is_light = ((x / block_size) + (y / block_size)).is_multiple_of(2);
                let color: u8 = if is_light { 0xFF } else { 0xCC };
                pixels[offset] = color;
                pixels[offset + 1] = color;
                pixels[offset + 2] = color;
                pixels[offset + 3] = 0xFF;
            }
        }

        let size = D2D_SIZE_U {
            width: tile_size,
            height: tile_size,
        };
        let pixel_format = D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        };
        let bitmap_props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: pixel_format,
            dpiX: 96.0,
            dpiY: 96.0,
        };

        // SAFETY: CreateBitmapは (pitch * height) バイトを同期コピーする。pixelsは (tile_size * tile_size * 4) バイト確保済みで、pitch (= tile_size * 4) × tile_size = pixels.len() を満たす。戻り時点でpixelsの参照は不要。
        unsafe {
            let tile_bitmap = self
                .render_target
                .CreateBitmap(
                    size,
                    Some(pixels.as_ptr().cast::<core::ffi::c_void>()),
                    tile_size * 4,
                    std::ptr::from_ref(&bitmap_props),
                )
                .context("チェッカータイルビットマップ作成失敗")?;

            let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES {
                extendModeX: D2D1_EXTEND_MODE_WRAP,
                extendModeY: D2D1_EXTEND_MODE_WRAP,
                interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            };
            self.render_target
                .CreateBitmapBrush(&tile_bitmap, Some(std::ptr::from_ref(&brush_props)), None)
                .context("チェッカーブラシ作成失敗")
        }
    }

    unsafe fn draw_bitmap(&self, bitmap: &ID2D1Bitmap, rect: &DrawRect) {
        unsafe {
            let dest = D2D_RECT_F {
                left: rect.x,
                top: rect.y,
                right: rect.x + rect.width,
                bottom: rect.y + rect.height,
            };
            self.render_target.DrawBitmap(
                bitmap,
                Some(std::ptr::from_ref(&dest)),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
    }

    unsafe fn draw_pixel_grid(
        &self,
        draw_rect: &DrawRect,
        visible: &DrawRect,
        img_width: u32,
        img_height: u32,
        scale: f32,
        ui_scale: f32,
    ) {
        unsafe {
            let Ok(brush) = self.render_target.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.5,
                    g: 0.5,
                    b: 0.5,
                    a: 0.3,
                },
                None,
            ) else {
                return;
            };

            let half = GRID_LINE_HALF_WIDTH * ui_scale;

            let right = visible.x + visible.width;
            let bottom = visible.y + visible.height;
            for x in grid_lines(draw_rect.x, visible.x, right, scale, img_width, half) {
                let sx = draw_rect.x + x as f32 * scale;
                let rect = D2D_RECT_F {
                    left: sx - half,
                    top: visible.y,
                    right: sx + half,
                    bottom,
                };
                self.render_target
                    .FillRectangle(std::ptr::from_ref(&rect), &brush);
            }

            let scale_y = draw_rect.height / img_height as f32;
            for y in grid_lines(draw_rect.y, visible.y, bottom, scale_y, img_height, half) {
                let sy = draw_rect.y + y as f32 * scale_y;
                let rect = D2D_RECT_F {
                    left: visible.x,
                    top: sy - half,
                    right,
                    bottom: sy + half,
                };
                self.render_target
                    .FillRectangle(std::ptr::from_ref(&rect), &brush);
            }
        }
    }

    unsafe fn draw_selection_overlay(
        &self,
        sel_rect: &PixelRect,
        draw_rect: &DrawRect,
        img_width: u32,
        img_height: u32,
        ui_scale: f32,
    ) {
        unsafe {
            let (left, top) = selection::image_to_screen(
                sel_rect.x, sel_rect.y, draw_rect, img_width, img_height,
            );
            let (right, bottom) = selection::image_to_screen(
                sel_rect.right(),
                sel_rect.bottom(),
                draw_rect,
                img_width,
                img_height,
            );

            let (handles, compact) =
                selection::screen_handles(sel_rect, draw_rect, img_width, img_height, ui_scale);
            let outline = |offset: f32| D2D_RECT_F {
                left: left - offset,
                top: top - offset,
                right: right + offset,
                bottom: bottom + offset,
            };

            let Ok(black_brush) = self.render_target.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.8,
                },
                None,
            ) else {
                return;
            };
            self.render_target.DrawRectangle(
                &outline(if compact { ui_scale } else { 0.0 }),
                &black_brush,
                2.0 * ui_scale,
                None,
            );

            if let Ok(white_brush) = self.render_target.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.9,
                },
                None,
            ) {
                self.render_target.DrawRectangle(
                    &outline(if compact { 1.5 * ui_scale } else { 0.0 }),
                    &white_brush,
                    1.0 * ui_scale,
                    None,
                );

                for handle in &handles {
                    let handle_rect = D2D_RECT_F {
                        left: handle.x - handle.half_size,
                        top: handle.y - handle.half_size,
                        right: handle.x + handle.half_size,
                        bottom: handle.y + handle.half_size,
                    };
                    self.render_target
                        .FillRectangle(std::ptr::from_ref(&handle_rect), &white_brush);
                    if compact {
                        self.render_target.DrawRectangle(
                            &D2D_RECT_F {
                                left: handle_rect.left + ui_scale / 2.0,
                                top: handle_rect.top + ui_scale / 2.0,
                                right: handle_rect.right - ui_scale / 2.0,
                                bottom: handle_rect.bottom - ui_scale / 2.0,
                            },
                            &black_brush,
                            ui_scale,
                            None,
                        );
                    }
                }
            }
        }
    }
}

fn rgba_to_premultiplied_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = rgba.to_vec();
    let row_bytes = 4 * 256;
    bgra.par_chunks_mut(row_bytes).for_each(|chunk| {
        for pixel in chunk.chunks_exact_mut(4) {
            let r = pixel[0];
            let g = pixel[1];
            let b = pixel[2];
            let a = pixel[3] as u16;
            pixel[0] = ((b as u16 * a) / 255) as u8;
            pixel[1] = ((g as u16 * a) / 255) as u8;
            pixel[2] = ((r as u16 * a) / 255) as u8;
        }
    });
    bgra
}

fn fir_resize(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    resize_alg: fr::ResizeAlg,
) -> Result<Vec<u8>> {
    let src_image = fr::images::ImageRef::new(src_w, src_h, src, fr::PixelType::U8x4)
        .context("リサイズ用ソース画像作成失敗")?;
    let mut dst_image = fr::images::Image::new(dst_w, dst_h, fr::PixelType::U8x4);
    let options = fr::ResizeOptions::new().resize_alg(resize_alg);
    let mut resizer = fr::Resizer::new();
    resizer
        .resize(&src_image, &mut dst_image, &options)
        .context("画像リサイズ失敗")?;
    Ok(dst_image.into_vec())
}

/// 元画像の`region.source`の範囲を`region`の寸法へ拡縮する。拡大はLanczos3、縮小はMitchellを使う。 (pyfltr: allow-comment)
fn fir_resize_region(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    region: &VisibleRegion,
) -> Result<Vec<u8>> {
    let src_image = fr::images::ImageRef::new(src_w, src_h, src, fr::PixelType::U8x4)
        .context("リサイズ用ソース画像作成失敗")?;
    let mut dst_image = fr::images::Image::new(region.width, region.height, fr::PixelType::U8x4);
    let (left, top, width, height) = region.source;
    let filter = if f64::from(region.width) >= width {
        fr::FilterType::Lanczos3
    } else {
        fr::FilterType::Mitchell
    };
    let options = fr::ResizeOptions::new()
        .resize_alg(fr::ResizeAlg::Convolution(filter))
        .crop(left, top, width, height);
    fr::Resizer::new()
        .resize(&src_image, &mut dst_image, &options)
        .context("画像リサイズ失敗")?;
    Ok(dst_image.into_vec())
}

fn fir_resize_multistage(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>> {
    let mitchell = fr::ResizeAlg::Convolution(fr::FilterType::Mitchell);

    let mut current_data = Cow::Borrowed(src);
    let mut cur_w = src_w;
    let mut cur_h = src_h;

    while cur_w > dst_w * 2 && cur_h > dst_h * 2 {
        let next_w = (cur_w / 2).max(dst_w);
        let next_h = (cur_h / 2).max(dst_h);
        current_data = Cow::Owned(fir_resize(
            &current_data,
            cur_w,
            cur_h,
            next_w,
            next_h,
            mitchell,
        )?);
        cur_w = next_w;
        cur_h = next_h;
    }

    fir_resize(
        &current_data,
        cur_w,
        cur_h,
        dst_w,
        dst_h,
        fr::ResizeAlg::Convolution(fr::FilterType::Lanczos3),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::HiddenWindow;
    use crate::test_helpers::rect_tuple;
    use crate::test_helpers::translucent_image;

    #[test]
    fn recovers_after_target_loss_with_same_layout() {
        let window = HiddenWindow::new();
        let config = DisplayConfig {
            alpha_background: AlphaBackground::Checker,
            ..DisplayConfig::default()
        };
        let mut renderer = D2DRenderer::new(window.0, &config).unwrap();
        renderer.set_draw_offset(40.0);
        let image = translucent_image();
        let selection = PixelRect::from_two_points(1, 1, 5, 4);

        assert_eq!(
            renderer.draw(Some(&image), Some(&selection)).unwrap(),
            DrawOutcome::Drawn
        );
        let before = renderer.target_snapshot().expect("target exists");
        assert!(before.has_bitmap && before.has_checker_brush);
        let rect_before = rect_tuple(renderer.last_draw_rect().unwrap());

        renderer.simulate_target_loss_on_next_draw();
        assert_eq!(
            renderer.draw(Some(&image), Some(&selection)).unwrap(),
            DrawOutcome::TargetLost
        );
        assert!(renderer.target_snapshot().is_none());

        assert_eq!(
            renderer.draw(Some(&image), Some(&selection)).unwrap(),
            DrawOutcome::Drawn
        );
        let after = renderer.target_snapshot().expect("target recreated");
        assert!(after.has_bitmap && after.has_checker_brush);
        assert_eq!(rect_tuple(renderer.last_draw_rect().unwrap()), rect_before);
    }

    #[test]
    fn resize_without_target_is_deferred_to_next_draw() {
        let window = HiddenWindow::new();
        let mut renderer = D2DRenderer::new(window.0, &DisplayConfig::default()).unwrap();
        let image = translucent_image();
        renderer.simulate_target_loss_on_next_draw();
        assert_eq!(
            renderer.draw(Some(&image), None).unwrap(),
            DrawOutcome::TargetLost
        );
        renderer.resize(200, 100).unwrap();
        assert!(renderer.target_snapshot().is_none());
        assert_eq!(
            renderer.draw(Some(&image), None).unwrap(),
            DrawOutcome::Drawn
        );
    }

    #[test]
    fn render_target_uses_physical_pixels() {
        let window = HiddenWindow::new();
        let renderer = D2DRenderer::new(window.0, &DisplayConfig::default()).unwrap();
        let target = &renderer.target.as_ref().unwrap().render_target;
        let (mut dpi_x, mut dpi_y) = (0.0, 0.0);
        unsafe { target.GetDpi(&raw mut dpi_x, &raw mut dpi_y) };
        assert_eq!((dpi_x, dpi_y), (96.0, 96.0));
        let pixel = unsafe { target.GetPixelSize() };
        let size = unsafe { target.GetSize() };
        assert_eq!(
            (size.width, size.height),
            (pixel.width as f32, pixel.height as f32)
        );
    }

    #[test]
    fn original_pixels_survive_odd_viewport_and_panel() {
        let window = HiddenWindow::new();
        let mut renderer = D2DRenderer::new(window.0, &DisplayConfig::default()).unwrap();
        renderer.update_layout(LayoutChange::ZoomReset);
        let image = DecodedImage {
            data: (0..9).flat_map(|i| [255 * (i % 2), 0, 0, 255]).collect(),
            width: 3,
            height: 3,
        };
        for panel in [0, 41] {
            renderer.set_draw_offset(panel as f32);
            for width in [200, 201] {
                for height in [200, 201] {
                    renderer.resize(width, height).unwrap();
                    renderer.draw(Some(&image), None).unwrap();
                    let x = panel + (width - panel - 3) / 2;
                    let y = (height - 3) / 2;
                    for i in 0..9 {
                        let pixel = renderer.drawn_pixel(x + i % 3, y + i / 3);
                        assert_eq!(
                            pixel,
                            [255 * (i % 2) as u8, 0, 0],
                            "{width}x{height} panel={panel} i={i}"
                        );
                    }
                }
            }
            renderer.update_layout(LayoutChange::ToggleMargin);
        }
    }

    #[test]
    fn small_selection_keeps_inside_pixels_and_contrasts_with_background() {
        let window = HiddenWindow::new();
        let mut renderer = D2DRenderer::new(window.0, &DisplayConfig::default()).unwrap();
        renderer.update_layout(LayoutChange::ZoomReset);
        renderer.resize(100, 100).unwrap();
        let selection = PixelRect::from_two_points(43, 43, 57, 57);
        for color in [0, 255] {
            let image = crate::test_helpers::solid_image(100, 100, [color, color, color, 255]);
            renderer.image_changed();
            renderer.draw(Some(&image), Some(&selection)).unwrap();
            for y in 43..57 {
                for x in 43..57 {
                    assert_eq!(renderer.drawn_pixel(x, y), [color; 3], "x={x} y={y}");
                }
            }
            let scale = renderer.layout.ui_scale;
            let border = (2.0 * scale).ceil() as u32;
            let reach = (6.0 * scale).ceil() as u32;
            let check =
                |renderer: &D2DRenderer, x: std::ops::Range<u32>, y: std::ops::Range<u32>| {
                    let visible = x.clone().any(|i| {
                        y.clone()
                            .any(|j| renderer.drawn_pixel(i, j)[0].abs_diff(color) >= 100)
                    });
                    assert!(visible, "x={x:?} y={y:?} color={color} scale={scale}");
                };
            for handle in [43 - reach..43 - border, 57 + border..57 + reach] {
                check(&renderer, 49..51, handle.clone());
                check(&renderer, handle, 49..51);
            }

            // 高倍率では中央のつまみが辺の両端まで覆うため、輪郭は倍率に合わせた枠でも調べる。 (pyfltr: allow-comment)
            let mut sizes = vec![7, (7.0 * scale).round() as u32];
            sizes.dedup();
            for half in sizes {
                let (lo, hi) = (50 - half, 50 + half);
                if half != 7 {
                    let scaled =
                        PixelRect::from_two_points(lo as i32, lo as i32, hi as i32, hi as i32);
                    renderer.draw(Some(&image), Some(&scaled)).unwrap();
                }
                for end in [lo..lo + border, hi - border..hi] {
                    for edge in [lo - border..lo, hi..hi + border] {
                        check(&renderer, end.clone(), edge.clone());
                        check(&renderer, edge, end.clone());
                    }
                }
            }
        }
    }

    #[test]
    fn huge_zoom_draws_only_visible_region() {
        let window = HiddenWindow::new();
        let config = DisplayConfig::default();
        let mut renderer = D2DRenderer::new(window.0, &config).unwrap();
        renderer.resize(320, 240).unwrap();
        let image = DecodedImage {
            data: [10, 200, 30, 255].repeat(6000 * 4000),
            width: 6000,
            height: 4000,
        };
        assert_eq!(
            renderer.draw(Some(&image), None).unwrap(),
            DrawOutcome::Drawn
        );
        // 拡大操作を上限まで繰り返し、各段階で描画が成功してビットマップが表示範囲を超えないことを確かめる。 (pyfltr: allow-comment)
        for _ in 0..40 {
            renderer.update_layout(LayoutChange::ZoomIn {
                image: (image.width, image.height),
                window: (320.0, 240.0),
            });
            assert_eq!(
                renderer.draw(Some(&image), None).unwrap(),
                DrawOutcome::Drawn
            );
            let entry = renderer.target.as_ref().unwrap().prescaled.as_ref();
            assert!(entry.is_none_or(|entry| entry.width <= 320 && entry.height <= 240));
        }
        assert_eq!(
            renderer.layout().mode,
            super::super::layout::DisplayMode::Fixed(super::super::layout::MAX_ZOOM)
        );
        let entry = renderer
            .target
            .as_ref()
            .unwrap()
            .prescaled
            .as_ref()
            .unwrap();
        assert!(entry.region.is_some());
    }

    #[test]
    fn grid_lines_include_visible_edges_only() {
        assert_eq!(
            grid_lines(-8000.0, 40.0, 80.0, 8.0, 3000, GRID_LINE_HALF_WIDTH),
            1005..=1010
        );
        assert_eq!(
            grid_lines(-8000.0, 40.5, 79.5, 8.0, 3000, GRID_LINE_HALF_WIDTH),
            1006..=1009
        );
        assert!(grid_lines(0.0, 1.0, 7.0, 8.0, 1, GRID_LINE_HALF_WIDTH).is_empty());
    }

    #[test]
    fn grid_lines_include_all_edges_of_fully_visible_image() {
        use super::super::layout::DisplayMode;

        let assert_all_lines = |mode, pixels: u32, window: f32| {
            let draw_rect =
                Layout::from_config(mode, 64.0).calculate(pixels, pixels, window, window);
            let visible = match visibility(&draw_rect, (0.0, 0.0, window, window), pixels, pixels) {
                Visibility::Full => draw_rect,
                Visibility::Partial(region) => region.dest,
                Visibility::Hidden => panic!("visible image expected"),
            };
            let scale = draw_rect.width / pixels as f32;
            assert_eq!(
                grid_lines(
                    draw_rect.y,
                    visible.y,
                    visible.y + visible.height,
                    scale,
                    pixels,
                    GRID_LINE_HALF_WIDTH,
                ),
                0..=pixels,
                "mode={mode:?} pixels={pixels} window={window}"
            );
        };

        for window in [768.0, 900.0, 1000.0, 1017.0, 1040.0, 1080.0] {
            for pixels in (1..200).filter(|&pixels| window / pixels as f32 >= 8.0) {
                assert_all_lines(DisplayMode::AutoFit, pixels, window);
            }
        }
        let zoomed = (0..9).fold(1.0, |scale: f32, _| scale * 1.4);
        assert_all_lines(DisplayMode::Fixed(zoomed), 16, 1040.0);
    }

    #[test]
    fn visibility_full_partial_and_hidden() {
        let viewport = (40.0, 0.0, 240.0, 100.0);
        let inside = DrawRect {
            x: 50.0,
            y: 10.0,
            width: 100.0,
            height: 50.0,
        };
        assert_eq!(visibility(&inside, viewport, 10, 5), Visibility::Full);

        let zoomed = DrawRect {
            x: -860.0,
            y: -450.0,
            width: 2000.0,
            height: 1000.0,
        };
        let Visibility::Partial(region) = visibility(&zoomed, viewport, 20, 10) else {
            panic!("partial expected");
        };
        assert_eq!(
            region.dest,
            DrawRect {
                x: 40.0,
                y: 0.0,
                width: 200.0,
                height: 100.0
            }
        );
        assert_eq!((region.width, region.height), (200, 100));
        assert_eq!(region.source, (9.0, 4.5, 2.0, 1.0));

        let left_of_panel = DrawRect {
            x: 0.0,
            y: 0.0,
            width: 30.0,
            height: 30.0,
        };
        assert_eq!(
            visibility(&left_of_panel, viewport, 3, 3),
            Visibility::Hidden
        );
    }

    #[test]
    fn fir_resize_region_keeps_uniform_color() {
        let src = [200, 40, 80, 255].repeat(20 * 10);
        let region = VisibleRegion {
            dest: DrawRect {
                x: 0.0,
                y: 0.0,
                width: 200.0,
                height: 100.0,
            },
            width: 200,
            height: 100,
            source: (9.0, 4.5, 2.0, 1.0),
        };
        let result = fir_resize_region(&src, 20, 10, &region).unwrap();
        assert_eq!(result.len(), 200 * 100 * 4);
        assert!(result.chunks_exact(4).all(|pixel| {
            pixel
                .iter()
                .zip([200u8, 40, 80, 255])
                .all(|(a, b)| a.abs_diff(b) <= 1)
        }));
    }

    #[test]
    fn fir_resize_shrink_output_size() {
        let src = [[200, 40, 80, 255].repeat(2), [40, 200, 80, 255].repeat(2)]
            .concat()
            .repeat(4);
        let result = fir_resize(
            &src,
            4,
            4,
            2,
            2,
            fr::ResizeAlg::Convolution(fr::FilterType::Mitchell),
        )
        .unwrap();
        assert_eq!(result.len(), 2 * 2 * 4);
        for row in result.chunks_exact(2 * 4) {
            let left = &row[..4];
            let right = &row[row.len() - 4..];
            assert!(
                i16::from(left[0]) - i16::from(left[1]) > 40
                    && i16::from(right[1]) - i16::from(right[0]) > 40
            );
            assert!(left[2].abs_diff(80) <= 1 && right[2].abs_diff(80) <= 1);
            assert_eq!((left[3], right[3]), (255, 255));
        }
    }

    #[test]
    fn fir_resize_enlarge_output_size() {
        let src = [200, 40, 80, 255, 40, 200, 80, 255].repeat(2);
        let result = fir_resize(
            &src,
            2,
            2,
            4,
            4,
            fr::ResizeAlg::Convolution(fr::FilterType::Lanczos3),
        )
        .unwrap();
        assert_eq!(result.len(), 4 * 4 * 4);
        for row in result.chunks_exact(4 * 4) {
            let left = &row[..4];
            let right = &row[row.len() - 4..];
            assert!(
                i16::from(left[0]) - i16::from(left[1]) > 40
                    && i16::from(right[1]) - i16::from(right[0]) > 40
            );
            assert!(left[2].abs_diff(80) <= 1 && right[2].abs_diff(80) <= 1);
            assert_eq!((left[3], right[3]), (255, 255));
        }
    }

    #[test]
    fn fir_resize_uniform_shrink() {
        let src: Vec<u8> = [100, 150, 200, 255].repeat(16);
        let result = fir_resize(
            &src,
            4,
            4,
            2,
            2,
            fr::ResizeAlg::Convolution(fr::FilterType::Mitchell),
        )
        .unwrap();
        for pixel in result.chunks_exact(4) {
            assert_eq!(pixel, [100, 150, 200, 255]);
        }
    }

    #[test]
    fn fir_resize_alpha_no_halo() {
        let mut src = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4u32 {
            for _ in 0..4u32 {
                if y < 2 {
                    src.extend_from_slice(&[255, 0, 0, 255]);
                } else {
                    src.extend_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        let result = fir_resize(
            &src,
            4,
            4,
            2,
            2,
            fr::ResizeAlg::Convolution(fr::FilterType::Mitchell),
        )
        .unwrap();
        for pixel in result.chunks_exact(4) {
            let a = pixel[3] as u16;
            if a > 0 {
                assert!(
                    pixel[1] < 30 && pixel[2] < 30,
                    "ハロー検出: pixel={pixel:?}"
                );
            }
        }
    }

    #[test]
    fn fir_resize_multistage_matches_explicit_stages() {
        let src: Vec<u8> = (0..17 * 9).flat_map(|i| [i, 255 - i, i % 7, 200]).collect();
        let mitchell = fr::ResizeAlg::Convolution(fr::FilterType::Mitchell);
        let lanczos = fr::ResizeAlg::Convolution(fr::FilterType::Lanczos3);
        let half = fir_resize(&src, 17, 9, 8, 4, mitchell).unwrap();
        let quarter = fir_resize(&half, 8, 4, 4, 2, mitchell).unwrap();
        for (width, height, expected) in [
            (8, 5, fir_resize(&src, 17, 9, 8, 5, lanczos)),
            (4, 2, fir_resize(&half, 8, 4, 4, 2, lanczos)),
            (2, 1, fir_resize(&quarter, 4, 2, 2, 1, lanczos)),
        ] {
            let result = fir_resize_multistage(&src, 17, 9, width, height).unwrap();
            assert_eq!(result, expected.unwrap(), "{width}x{height}");
        }
    }

    #[test]
    fn fir_resize_multistage_output_size() {
        let src = [[200, 40, 80, 255].repeat(8), [40, 200, 80, 255].repeat(8)]
            .concat()
            .repeat(16);
        let result = fir_resize_multistage(&src, 16, 16, 2, 2).unwrap();
        assert_eq!(result.len(), 2 * 2 * 4);
        for row in result.chunks_exact(2 * 4) {
            let left = &row[..4];
            let right = &row[row.len() - 4..];
            assert!(
                i16::from(left[0]) - i16::from(left[1]) > 40
                    && i16::from(right[1]) - i16::from(right[0]) > 40
            );
            assert!(left[2].abs_diff(80) <= 1 && right[2].abs_diff(80) <= 1);
            assert_eq!((left[3], right[3]), (255, 255));
        }
    }

    #[test]
    fn fir_resize_multistage_uniform_color() {
        let src: Vec<u8> = [80, 120, 200, 255].repeat(32 * 32);
        let result = fir_resize_multistage(&src, 32, 32, 4, 4).unwrap();
        for pixel in result.chunks_exact(4) {
            assert!(
                (pixel[0] as i16 - 80).unsigned_abs() <= 1,
                "R: {}",
                pixel[0]
            );
            assert!(
                (pixel[1] as i16 - 120).unsigned_abs() <= 1,
                "G: {}",
                pixel[1]
            );
            assert!(
                (pixel[2] as i16 - 200).unsigned_abs() <= 1,
                "B: {}",
                pixel[2]
            );
            assert_eq!(pixel[3], 255);
        }
    }
}
