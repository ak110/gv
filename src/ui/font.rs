use windows::Win32::Graphics::Gdi::{
    CLIP_DEFAULT_PRECIS, CreateFontIndirectW, CreateFontW, DEFAULT_CHARSET, DeleteObject,
    FF_MODERN, FIXED_PITCH, HFONT, OUT_DEFAULT_PRECIS, PROOF_QUALITY,
};
use windows::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows::Win32::UI::WindowsAndMessaging::{NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS};

const BASE_MONOSPACE_SIZE: i32 = 16;

pub struct MonospaceFont {
    hfont: HFONT,
}

impl MonospaceFont {
    pub fn for_dpi(dpi: u32) -> Self {
        let dpi = if dpi == 0 { 96 } else { dpi };
        let size = (BASE_MONOSPACE_SIZE as f32 * dpi as f32 / 96.0)
            .round()
            .max(1.0) as i32;
        Self::new(size)
    }

    fn new(size: i32) -> Self {
        let hfont = unsafe {
            CreateFontW(
                size,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                PROOF_QUALITY,
                (FF_MODERN.0 | FIXED_PITCH.0) as u32,
                windows::core::w!("Consolas"),
            )
        };
        Self { hfont }
    }

    pub fn hfont(&self) -> HFONT {
        self.hfont
    }
}

impl Drop for MonospaceFont {
    fn drop(&mut self) {
        if !self.hfont.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.hfont.into());
            }
        }
    }
}

pub struct UiFont {
    hfont: HFONT,
}

impl UiFont {
    pub fn for_dpi(dpi: u32) -> Self {
        let dpi = if dpi == 0 { 96 } else { dpi };
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        let hfont = unsafe {
            if SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some(std::ptr::from_mut(&mut metrics).cast()),
                0,
                dpi,
            )
            .is_ok()
            {
                CreateFontIndirectW(std::ptr::from_ref(&metrics.lfMessageFont))
            } else {
                let height = -((9.0 * dpi as f32 / 72.0).round().max(1.0) as i32);
                CreateFontW(
                    height,
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    PROOF_QUALITY,
                    0,
                    windows::core::w!("Segoe UI"),
                )
            }
        };
        Self { hfont }
    }

    pub fn hfont(&self) -> HFONT {
        self.hfont
    }
}

impl Drop for UiFont {
    fn drop(&mut self) {
        if !self.hfont.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.hfont.into());
            }
        }
    }
}
