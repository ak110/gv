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
use crate::image::dib::{UndeclaredAlpha, packed_dib_to_rgba};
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
    copy_bytes(hwnd, CF_DIB.0 as u32, &clipboard_dib(image))
}

fn clipboard_dib(image: &DecodedImage) -> Vec<u8> {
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
            let [r, g, b, _] = crate::filter::color::on_white(
                image.data[src],
                image.data[src + 1],
                image.data[src + 2],
                image.data[src + 3],
            );
            dib[dst..dst + 3].copy_from_slice(&[b, g, r]);
        }
    }

    dib
}

pub fn paste_image_from_clipboard(hwnd: HWND) -> Result<Option<DecodedImage>> {
    let _clipboard = Clipboard::open(hwnd)?;

    // SAFETY: クリップボードを開いている間、GetClipboardDataは所有者が持つハンドルを返す。 (pyfltr: allow-comment)
    let Ok(handle) = (unsafe { GetClipboardData(CF_DIB.0 as u32) }) else {
        return Ok(None);
    };
    let hglobal = HGLOBAL(handle.0.cast());
    // SAFETY: GlobalLockはハンドルだけを受け取り、無効なハンドルにはnullを返す。 (pyfltr: allow-comment)
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        bail!("GlobalLock失敗");
    }
    let _lock = GlobalLockGuard(hglobal);
    // SAFETY: GlobalSizeはハンドルだけを受け取り、無効なハンドルには0を返す。 (pyfltr: allow-comment)
    let data_size = unsafe { GlobalSize(hglobal) };
    // SAFETY: ロック中のptrはdata_sizeバイトの確保領域の先頭を指し、u8は整列を要しない。 (pyfltr: allow-comment)
    // スライスはロックとクリップボードを開いている間だけ使い、変換後の画像は複製したバイト列だけを持つ。 (pyfltr: allow-comment)
    let data = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>().cast_const(), data_size) };
    // CF_DIBの4バイト目は、ヘッダーがアルファを宣言した時だけ使う。 (pyfltr: allow-comment)
    packed_dib_to_rgba(data, UndeclaredAlpha::Opaque)
        .context("クリップボードの画像データが不正")
        .map(Some)
}

#[test]
fn copied_dib_blends_transparent_pixels_on_white() {
    let image = DecodedImage {
        width: 2,
        height: 2,
        data: vec![0, 0, 0, 0, 0, 0, 0, 255, 0, 128, 255, 128, 10, 20, 30, 255],
    };
    let pasted = packed_dib_to_rgba(&clipboard_dib(&image), UndeclaredAlpha::Opaque).unwrap();
    assert_eq!(
        pasted.data,
        [
            255, 255, 255, 255, 0, 0, 0, 255, 127, 191, 255, 255, 10, 20, 30, 255
        ]
    );
}
