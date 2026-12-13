use anyhow::{Context as _, Result, bail};
use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::CF_DIB;

unsafe extern "system" {
    safe fn GlobalFree(hmem: HGLOBAL) -> HGLOBAL;
}

use crate::image::DecodedImage;
use crate::util::to_wide;

const CF_UNICODETEXT: u32 = 13;

struct Clipboard;

impl Clipboard {
    fn open(hwnd: HWND) -> Result<Self> {
        unsafe { OpenClipboard(Some(hwnd)) }.context("クリップボードを開けない")?;
        Ok(Self)
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct OwnedMemory(HGLOBAL);

impl Drop for OwnedMemory {
    fn drop(&mut self) {
        let _ = GlobalFree(self.0);
    }
}

struct GlobalLockGuard(HGLOBAL);

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = GlobalUnlock(self.0);
        }
    }
}

fn copy_bytes(hwnd: HWND, format: u32, bytes: &[u8]) -> Result<()> {
    // SAFETY: bytes と同じ長さの独立した領域を確保し、ロック中だけ書き込む。
    // SAFETY: SetClipboardData の成功時だけ所有権が移るので、失敗時は OwnedMemory が解放する。
    unsafe {
        let memory =
            OwnedMemory(GlobalAlloc(GMEM_MOVEABLE, bytes.len()).context("GlobalAlloc失敗")?);
        let ptr = GlobalLock(memory.0);
        if ptr.is_null() {
            bail!("GlobalLock失敗");
        }
        let lock = GlobalLockGuard(memory.0);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        drop(lock);
        let _clipboard = Clipboard::open(hwnd)?;
        EmptyClipboard().context("クリップボードを空にできません")?;
        let handle = windows::Win32::Foundation::HANDLE(memory.0.0.cast());
        SetClipboardData(format, Some(handle)).context("SetClipboardData失敗")?;
        std::mem::forget(memory);
    }
    Ok(())
}

pub fn copy_text_to_clipboard(hwnd: HWND, text: &str) -> Result<()> {
    let wide = to_wide(text);
    // SAFETY: 初期化済みの u16 配列を元の配列の生存中にバイト列として読み取る。
    let bytes = unsafe {
        std::slice::from_raw_parts(wide.as_ptr().cast(), std::mem::size_of_val(wide.as_slice()))
    };
    copy_bytes(hwnd, CF_UNICODETEXT, bytes)
}

pub fn copy_image_to_clipboard(hwnd: HWND, image: &DecodedImage) -> Result<()> {
    let header_size: usize = 40;
    let row_stride = (image.width as usize * 3).div_ceil(4) * 4;
    let pixel_size = row_stride * image.height as usize;
    let total_size = header_size + pixel_size;

    let mut dib = vec![0u8; total_size];

    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&image.width.to_le_bytes());
    dib[8..12].copy_from_slice(&image.height.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&24u16.to_le_bytes());

    for y in 0..image.height as usize {
        let src_row = y * image.width as usize * 4;
        let dst_row = header_size + (image.height as usize - 1 - y) * row_stride;
        for x in 0..image.width as usize {
            let src = src_row + x * 4;
            let dst = dst_row + x * 3;
            dib[dst] = image.data[src + 2];
            dib[dst + 1] = image.data[src + 1];
            dib[dst + 2] = image.data[src];
        }
    }

    copy_bytes(hwnd, CF_DIB.0 as u32, &dib)
}

pub fn paste_image_from_clipboard(hwnd: HWND) -> Result<Option<DecodedImage>> {
    // SAFETY:
    // - GetClipboardData の戻り値 HGLOBAL に GlobalLock してから読み取る。GlobalSize で
    //   実バイト数を確認し、required_size を計算してバウンドチェック後にのみアクセスする。
    // - DIB ヘッダは pack されていないアライメントの可能性があるため `ptr::read_unaligned` で
    //   読み取る (フィールドはそれぞれ 4/4/2 バイト境界に並ばない場合がある)。
    // - ピクセルデータの読み込みも src_row + x*bytes_per_pixel が required_size 内に収まる
    //   ことを上で検証済みなので、`*src.add(...)` は確保領域内。
    // - V4/V5ヘッダのアルファマスク読み取り (header.add(52)) は data_size >= bi_size の
    //   バウンドチェック済みであり、bi_size >= 108 のとき確保領域内アクセスとなる。
    unsafe {
        let _clipboard = Clipboard::open(hwnd)?;

        let handle = GetClipboardData(CF_DIB.0 as u32);
        let Ok(handle) = handle else {
            return Ok(None);
        };

        let hglobal = windows::Win32::Foundation::HGLOBAL(handle.0.cast());
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            bail!("GlobalLock失敗");
        }

        let _lock = GlobalLockGuard(hglobal);
        let data_size = GlobalSize(hglobal);
        if data_size < 40 {
            bail!("DIBデータが不正 (サイズ不足)");
        }

        let header: *const u8 = ptr.cast();
        let width = i32::from_le_bytes(std::ptr::read_unaligned(header.add(4).cast::<[u8; 4]>()));
        let height = i32::from_le_bytes(std::ptr::read_unaligned(header.add(8).cast::<[u8; 4]>()));
        let bit_count =
            u16::from_le_bytes(std::ptr::read_unaligned(header.add(14).cast::<[u8; 2]>()));

        let abs_height = height.unsigned_abs();
        let top_down = height < 0;

        if bit_count != 24 && bit_count != 32 {
            bail!("未対応のDIBビット深度: {bit_count}");
        }

        let bi_size = u32::from_le_bytes(std::ptr::read_unaligned(header.cast::<[u8; 4]>()));
        let bi_compression =
            u32::from_le_bytes(std::ptr::read_unaligned(header.add(16).cast::<[u8; 4]>()));

        if bi_size < 40 {
            bail!("DIBヘッダサイズが不正: {bi_size}");
        }

        let alpha_mask = if bi_size >= 108 && data_size >= bi_size as usize {
            u32::from_le_bytes(std::ptr::read_unaligned(header.add(52).cast::<[u8; 4]>()))
        } else {
            0
        };
        let dib_has_alpha = has_dib_alpha(bi_size, bi_compression, alpha_mask);

        let bytes_per_pixel = (bit_count / 8) as usize;
        let src_row_stride = (width as usize * bytes_per_pixel).div_ceil(4) * 4;
        let pixel_offset = compute_dib_pixel_offset(bi_size, bi_compression);

        let required_size =
            pixel_offset.saturating_add(src_row_stride.saturating_mul(abs_height as usize));
        if required_size > data_size {
            bail!("DIBデータが不正 (ピクセルデータ不足)");
        }

        let mut rgba = vec![0u8; width as usize * abs_height as usize * 4];

        for y in 0..abs_height as usize {
            let src_y = if top_down {
                y
            } else {
                abs_height as usize - 1 - y
            };
            let src_row = pixel_offset + src_y * src_row_stride;
            let dst_row = y * width as usize * 4;

            for x in 0..width as usize {
                let src = header.add(src_row + x * bytes_per_pixel);
                let dst = dst_row + x * 4;
                rgba[dst] = *src.add(2);
                rgba[dst + 1] = *src.add(1);
                rgba[dst + 2] = *src;
                rgba[dst + 3] = if bit_count == 32 && dib_has_alpha {
                    *src.add(3)
                } else {
                    255
                };
            }
        }

        Ok(Some(DecodedImage {
            data: rgba,
            width: width as u32,
            height: abs_height,
        }))
    }
}

/// DIBヘッダ情報から32ビットDIBの4バイト目にあるアルファチャンネルの有効性を判定する。
///
/// 32ビットDIBの4バイト目は仕様上パディングであり、アルファチャンネルとして使用するには
/// ヘッダで明示的に宣言されている必要がある。BITMAPINFOHEADER(biSize=40)では
/// BI_ALPHABITFIELDS(6)のみアルファ有効とし、V4/V5ヘッダ(biSize≥108)では
/// bV4AlphaMask(オフセット52)が非ゼロの場合にアルファ有効とする。
fn has_dib_alpha(bi_size: u32, bi_compression: u32, alpha_mask: u32) -> bool {
    const BI_ALPHABITFIELDS: u32 = 6;

    if bi_size == 40 {
        bi_compression == BI_ALPHABITFIELDS
    } else {
        alpha_mask != 0
    }
}

fn compute_dib_pixel_offset(bi_size: u32, bi_compression: u32) -> usize {
    const BI_BITFIELDS: u32 = 3;
    const BI_ALPHABITFIELDS: u32 = 6;

    if bi_size == 40 {
        match bi_compression {
            BI_BITFIELDS => 40 + 12,
            BI_ALPHABITFIELDS => 40 + 16,
            _ => 40,
        }
    } else {
        bi_size as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_dib_pixel_offset_bi_rgb() {
        assert_eq!(compute_dib_pixel_offset(40, 0), 40);
    }

    #[test]
    fn test_compute_dib_pixel_offset_bi_bitfields() {
        assert_eq!(compute_dib_pixel_offset(40, 3), 52);
    }

    #[test]
    fn test_compute_dib_pixel_offset_bi_alphabitfields() {
        assert_eq!(compute_dib_pixel_offset(40, 6), 56);
    }

    #[test]
    fn test_compute_dib_pixel_offset_v4_header() {
        assert_eq!(compute_dib_pixel_offset(108, 0), 108);
        assert_eq!(compute_dib_pixel_offset(108, 3), 108);
    }

    #[test]
    fn test_compute_dib_pixel_offset_v5_header() {
        assert_eq!(compute_dib_pixel_offset(124, 0), 124);
        assert_eq!(compute_dib_pixel_offset(124, 3), 124);
    }

    #[test]
    fn test_has_dib_alpha_bi_rgb() {
        assert!(!has_dib_alpha(40, 0, 0));
    }

    #[test]
    fn test_has_dib_alpha_bi_bitfields() {
        assert!(!has_dib_alpha(40, 3, 0));
    }

    #[test]
    fn test_has_dib_alpha_bi_alphabitfields() {
        assert!(has_dib_alpha(40, 6, 0));
    }

    #[test]
    fn test_has_dib_alpha_v4_no_mask() {
        assert!(!has_dib_alpha(108, 0, 0));
    }

    #[test]
    fn test_has_dib_alpha_v4_with_mask() {
        assert!(has_dib_alpha(108, 0, 0xFF000000));
    }

    #[test]
    fn test_has_dib_alpha_v5_no_mask() {
        assert!(!has_dib_alpha(124, 0, 0));
    }

    #[test]
    fn test_has_dib_alpha_v5_with_mask() {
        assert!(has_dib_alpha(124, 0, 0xFF000000));
    }
}
