//! PDFページレンダリング
//!
//! Windows.Data.Pdf API を使ってPDFの各ページを画像にレンダリングする。
//! WinRT APIはスレッドセーフではないため、呼び出しごとにPdfDocumentを新規オープンする。
//!
//! ページの描画には`PdfPage::RenderToStreamAsync`系を使わず、gvが作成した
//! Direct3D 11デバイスへ`IPdfRendererNative::RenderPageToSurface`で描画する。
//! デバイスは描画スレッドで作成し、同じスレッドで描画を終えた時点で解放する。
//! `RenderToStreamAsync`系はOS部品（Windows.Data.Pdf）内部の静的オブジェクトが
//! Direct3Dデバイスを保持し、プロセス終了時のDLL解放でそのデバイスを破棄する。
//! WARPデバイスはこの破棄で停止済みのスレッドプールへ処理を投げるため、
//! 全処理の成功後でもプロセスが0xc000000d（STATUS_INVALID_PARAMETER）で異常終了する。
//! OS部品の静的オブジェクトへデバイスの寿命を委ねないことで、終了時の破棄を避ける。

use std::path::Path;

use anyhow::{Context as _, Result, bail};
use windows::Data::Pdf::{PdfDocument, PdfPage};
use windows::Storage::StorageFile;
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::{D2D_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::Win32::System::WinRT::Pdf::{PDF_RENDER_PARAMS, PdfCreateRenderer};
use windows::core::{IUnknown, Interface as _};

use crate::image::DecodedImage;

const DPI_SCALE: f64 = 1.5625;
/// 描画先・読み取り用テクスチャとCPUバッファの画素データを各64MiB、合計192MiB以内にする。 (pyfltr: allow-comment)
const MAX_RENDER_SIDE: f64 = 4096.0;

pub fn get_pdf_page_count(pdf_path: &Path) -> Result<u32> {
    let clean_path = crate::util::strip_extended_length_prefix(pdf_path);
    let path_str = clean_path.to_str().unwrap_or("");
    if path_str.is_empty() {
        anyhow::bail!("無効なパス: {}", pdf_path.display());
    }

    let hstring = windows::core::HSTRING::from(path_str);
    let file = StorageFile::GetFileFromPathAsync(&hstring)
        .context("StorageFile取得失敗")?
        .join()
        .context("StorageFile非同期取得失敗")?;

    let doc = PdfDocument::LoadFromFileAsync(&file)
        .context("PdfDocument読み込み失敗")?
        .join()
        .context("PdfDocument非同期読み込み失敗")?;

    doc.PageCount().context("ページ数取得失敗")
}

pub fn render_pdf_page(pdf_path: &Path, page_index: u32) -> Result<DecodedImage> {
    let clean_path = crate::util::strip_extended_length_prefix(pdf_path);
    let path_str = clean_path.to_str().unwrap_or("");
    if path_str.is_empty() {
        anyhow::bail!("無効なパス: {}", pdf_path.display());
    }

    let hstring = windows::core::HSTRING::from(path_str);
    let file = StorageFile::GetFileFromPathAsync(&hstring)
        .context("StorageFile取得失敗")?
        .join()
        .context("StorageFile非同期取得失敗")?;

    let doc = PdfDocument::LoadFromFileAsync(&file)
        .context("PdfDocument読み込み失敗")?
        .join()
        .context("PdfDocument非同期読み込み失敗")?;

    let page_count = doc.PageCount().context("ページ数取得失敗")?;
    if page_index >= page_count {
        bail!("ページインデックスが範囲外: {page_index} (総ページ数: {page_count})");
    }

    let page = doc.GetPage(page_index).context("ページ取得失敗")?;
    let size = page.Size().context("ページサイズ取得失敗")?;

    let (width, height) = render_dimensions(size.Width, size.Height)?;
    render_page_to_rgba(&page, width, height)
}

fn render_dimensions(width: f32, height: f32) -> Result<(u32, u32)> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        bail!("PDFのページサイズが不正です。PDFの作成元でページ設定を確認してください");
    }

    let width = f64::from(width) * DPI_SCALE;
    let height = f64::from(height) * DPI_SCALE;
    let longest = width.max(height);
    if longest < MAX_RENDER_SIDE + 1.0 {
        return Ok(((width as u32).max(1), (height as u32).max(1)));
    }

    let scaled = |side: f64| (side / longest * MAX_RENDER_SIDE).round().max(1.0) as u32;
    Ok((scaled(width), scaled(height)))
}

fn create_d3d_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device = None;
        let mut context = None;
        let created = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                Some(&raw mut context),
            )
        };
        if let (Ok(()), Some(device), Some(context)) = (created, device, context) {
            return Ok((device, context));
        }
    }
    bail!("Direct3Dデバイス作成失敗")
}

struct MappedTexture<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);

impl Drop for MappedTexture<'_> {
    fn drop(&mut self) {
        unsafe { self.0.Unmap(self.1, 0) };
    }
}

fn render_page_to_rgba(page: &PdfPage, width: u32, height: u32) -> Result<DecodedImage> {
    let (device, context) = create_d3d_device()?;

    let target_desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut target: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&raw const target_desc, None, Some(&raw mut target)) }
        .context("描画先テクスチャ作成失敗")?;
    let target = target.context("描画先テクスチャ作成失敗")?;

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..target_desc
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&raw const staging_desc, None, Some(&raw mut staging)) }
        .context("読み取り用テクスチャ作成失敗")?;
    let staging = staging.context("読み取り用テクスチャ作成失敗")?;

    let renderer = unsafe { PdfCreateRenderer(&device.cast::<IDXGIDevice>()?) }
        .context("PDFレンダラー作成失敗")?;
    let params = PDF_RENDER_PARAMS {
        SourceRect: D2D_RECT_F::default(),
        DestinationWidth: width,
        DestinationHeight: height,
        BackgroundColor: D2D_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        },
        IgnoreHighContrast: false,
    };
    unsafe {
        renderer.RenderPageToSurface(
            &page.cast::<IUnknown>()?,
            &target.cast::<IDXGISurface>()?,
            POINT { x: 0, y: 0 },
            Some(&raw const params),
        )
    }
    .context("レンダリング失敗")?;

    unsafe { context.CopyResource(&staging, &target) };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped)) }
        .context("描画結果の読み取り失敗")?;
    let _mapping = MappedTexture(&context, &staging);
    let row_bytes = width as usize * 4;
    let mut data = Vec::new();
    data.try_reserve_exact(row_bytes * height as usize)
        .context(
            "PDFの描画結果を保存するメモリを確保できません。他のアプリを閉じて再度開いてください",
        )?;
    for y in 0..height as usize {
        // SAFETY: Mapが成功したため、pDataはUnmapまで有効で、各行はRowPitchバイト間隔に並ぶ。
        // RowPitchは1行の画素のバイト数（width * 4）以上であり、y < heightの行の先頭から
        // row_bytesバイトはマップされた領域内に収まる。
        let row = unsafe {
            std::slice::from_raw_parts(
                mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize),
                row_bytes,
            )
        };
        for px in row.chunks_exact(4) {
            data.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }

    Ok(DecodedImage {
        data,
        width,
        height,
    })
}

/// STAメインスレッドから安全にPDFページ数を取得する
/// WinRT非同期APIはSTAでブロッキング待ちするとデッドロックするため、
/// MTAスレッドに委譲して実行する。
pub fn get_pdf_page_count_safe(pdf_path: &Path) -> Result<u32> {
    let path = pdf_path.to_path_buf();
    std::thread::spawn(move || {
        let _com = crate::util::MtaGuard::init().context("PDFスレッドのCOM初期化失敗")?;
        get_pdf_page_count(&path)
    })
    .join()
    .map_err(|_| anyhow::anyhow!("PDFスレッドがパニック"))?
}

pub fn render_pdf_page_safe(pdf_path: &Path, page_index: u32) -> Result<DecodedImage> {
    let path = pdf_path.to_path_buf();
    std::thread::spawn(move || {
        let _com = crate::util::MtaGuard::init().context("PDFスレッドのCOM初期化失敗")?;
        render_pdf_page(&path, page_index)
    })
    .join()
    .map_err(|_| anyhow::anyhow!("PDFスレッドがパニック"))?
}

#[cfg(test)]
mod tests {
    use super::render_dimensions;

    #[test]
    fn ordinary_pages_keep_truncated_dimensions() {
        assert_eq!(render_dimensions(816.0, 1055.0).unwrap(), (1275, 1648));
        assert_eq!(render_dimensions(2622.0, 100.0).unwrap(), (4096, 156));
        assert_eq!(render_dimensions(0.1, 0.1).unwrap(), (1, 1));
    }

    #[test]
    fn oversized_pages_fit_without_clipping() {
        assert_eq!(render_dimensions(19200.0, 19200.0).unwrap(), (4096, 4096));
        assert_eq!(render_dimensions(9600.0, 19200.0).unwrap(), (2048, 4096));
        assert_eq!(
            render_dimensions(f32::MAX, f32::MAX / 4.0).unwrap(),
            (4096, 1024)
        );
        assert_eq!(render_dimensions(1.0, f32::MAX).unwrap(), (1, 4096));
    }

    #[test]
    fn invalid_page_dimensions_are_rejected() {
        for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(render_dimensions(invalid, 1.0).is_err());
            assert!(render_dimensions(1.0, invalid).is_err());
        }
    }
}
