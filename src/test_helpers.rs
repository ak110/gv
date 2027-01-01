use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::archive::ArchiveManager;
use crate::document::{Document, DocumentEvent, ZipBuffer};
use crate::extension_registry::ExtensionRegistry;
use crate::file_info::{FileInfo, FileSource};
use crate::file_list::SortOrder;
use crate::image::{DecodedImage, DecoderChain, StandardDecoder};
use std::io::Write as _;

#[path = "test_desktop_isolation.rs"]
mod test_desktop_isolation;

pub use test_desktop_isolation::{
    ISOLATED_ENV_VAR, assert_isolated_desktop, current_desktop_name, current_window_station_name,
};

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(stem: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        for sequence in 0u64.. {
            let path = std::env::temp_dir().join(format!(
                "gv_test_{stem}_{}_{nanos}_{sequence}",
                std::process::id()
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("テスト用フォルダを作成できません: {e}"),
            }
        }
        unreachable!("一時フォルダの連番が上限に達しました")
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.path()
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 設定ファイルやクリップボードをほかの試験とユーザーから分けるため、試験`name`を`exe`の別プロセスで動かす。 (pyfltr: allow-comment)
/// 別プロセスの中で呼ばれた時だけ`true`を返す。 (pyfltr: allow-comment)
pub fn in_child_process(name: &str, exe: &Path) -> bool {
    const CHILD: &str = "GV_TEST_CHILD";
    if std::env::var_os(CHILD).is_some_and(|child| child == name) {
        return true;
    }
    let output = std::process::Command::new(exe)
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, name)
        .env_remove(ISOLATED_ENV_VAR)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

/// ごみ箱は、元の場所を記録した`$I…`と中身の`$R…`を、同じ名前の組で置く。 (pyfltr: allow-comment)
pub fn take_from_recycle_bin(original: &Path) -> Option<Vec<u8>> {
    let utf16 =
        |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let folder = original.parent()?.parent()?.file_name()?.to_str()?;
    let name = original.file_name()?.to_str()?;
    let (folder, name) = (utf16(folder), utf16(&format!("\\{name}\0")));
    let contains = |data: &[u8], part: &[u8]| data.windows(part.len()).any(|window| window == part);
    let root = original.ancestors().last()?.join("$Recycle.Bin");
    let entries = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|user| std::fs::read_dir(user.path()).ok())
        .flat_map(Iterator::flatten);
    for entry in entries {
        let record = entry.path();
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix("$I"))
            .map(str::to_string)
        else {
            continue;
        };
        let Ok(origin) = std::fs::read(&record) else {
            continue;
        };
        if contains(&origin, &folder) && contains(&origin, &name) {
            let content = record.with_file_name(format!("$R{id}"));
            let data = std::fs::read(&content).ok();
            let _ = std::fs::remove_file(content);
            let _ = std::fs::remove_file(record);
            return data;
        }
    }
    None
}

pub fn solid_image(width: u32, height: u32, rgba: [u8; 4]) -> DecodedImage {
    DecodedImage {
        data: rgba.repeat((width * height) as usize),
        width,
        height,
    }
}

pub fn write_png(path: &Path, image: &DecodedImage) {
    image
        .rgba_buffer()
        .expect("テスト素材の画素数が寸法と一致すること")
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
}

pub fn test_decoder() -> Arc<DecoderChain> {
    Arc::new(DecoderChain::new(vec![Box::new(StandardDecoder::new())]))
}

pub fn test_archive_manager(registry: &Arc<ExtensionRegistry>) -> ArchiveManager {
    ArchiveManager::new(Arc::clone(registry))
}

pub fn test_zip_buffers() -> Arc<RwLock<HashMap<PathBuf, ZipBuffer>>> {
    Arc::new(RwLock::new(HashMap::new()))
}

#[test]
fn temp_dir_is_unique_and_removed_during_unwind() {
    let first = TempDir::new("guard");
    let second = TempDir::new("guard");
    assert_ne!(first.path(), second.path());
    let path = second.to_path_buf();
    let created_file = path.join("image.png");
    let marker = first.join("marker");
    std::fs::write(&marker, b"keep").unwrap();
    std::fs::write(created_file, b"partial").unwrap();
    let result = std::panic::catch_unwind(move || {
        let _owned = second;
        panic!("テスト失敗の巻き戻し");
    });
    let panic = result.expect_err("intentional unwind");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"テスト失敗の巻き戻し"));
    assert_eq!(std::fs::read(marker).unwrap(), b"keep");
    assert!(!path.exists());
}

pub fn test_document() -> (Document, crossbeam_channel::Receiver<DocumentEvent>) {
    let (sender, receiver) = crossbeam_channel::unbounded();
    let registry = Arc::new(ExtensionRegistry::new());
    let decoder = test_decoder();
    let archive_manager = test_archive_manager(&registry);
    let doc = Document::new(
        sender,
        decoder,
        registry,
        archive_manager,
        SortOrder::default(),
    );
    (doc, receiver)
}

pub fn create_1x1_white_png() -> Vec<u8> {
    use image::{ImageBuffer, Rgba};
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_pixel(1, 1, Rgba([255, 255, 255, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

pub fn exif_with_orientation(orientation: u16) -> Vec<u8> {
    exif_with_entries(&[ExifEntry::new(
        ExifIfd::Primary,
        0x0112,
        ExifValue::Short(orientation),
    )])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExifIfd {
    Primary,
    Exif,
    Gps,
}

#[derive(Debug, Clone)]
pub enum ExifValue {
    Ascii(&'static str),
    Short(u16),
    Long(u32),
    Rational(Vec<(u32, u32)>),
}

#[derive(Debug, Clone)]
pub struct ExifEntry {
    pub ifd: ExifIfd,
    pub tag: u16,
    pub value: ExifValue,
}

impl ExifEntry {
    pub fn new(ifd: ExifIfd, tag: u16, value: ExifValue) -> Self {
        Self { ifd, tag, value }
    }
}

pub fn exif_with_entries(entries: &[ExifEntry]) -> Vec<u8> {
    const EXIF_POINTER: u16 = 0x8769;
    const GPS_POINTER: u16 = 0x8825;

    let raw_entries = |ifd: ExifIfd| -> Vec<(u16, u16, u32, Vec<u8>)> {
        entries
            .iter()
            .filter(|e| e.ifd == ifd)
            .map(|e| {
                let (typ, count, raw) = match &e.value {
                    ExifValue::Ascii(s) => {
                        let mut raw = s.as_bytes().to_vec();
                        raw.push(0);
                        (2u16, raw.len() as u32, raw)
                    }
                    ExifValue::Short(v) => (3, 1, v.to_le_bytes().to_vec()),
                    ExifValue::Long(v) => (4, 1, v.to_le_bytes().to_vec()),
                    ExifValue::Rational(values) => (
                        5,
                        values.len() as u32,
                        values
                            .iter()
                            .flat_map(|(num, denom)| {
                                num.to_le_bytes().into_iter().chain(denom.to_le_bytes())
                            })
                            .collect(),
                    ),
                };
                (e.tag, typ, count, raw)
            })
            .collect()
    };
    let exif_entries = raw_entries(ExifIfd::Exif);
    let gps_entries = raw_entries(ExifIfd::Gps);
    let primary_with_pointers = |exif_offset: u32, gps_offset: u32| {
        let mut primary = raw_entries(ExifIfd::Primary);
        if !exif_entries.is_empty() {
            primary.push((EXIF_POINTER, 4, 1, exif_offset.to_le_bytes().to_vec()));
        }
        if !gps_entries.is_empty() {
            primary.push((GPS_POINTER, 4, 1, gps_offset.to_le_bytes().to_vec()));
        }
        primary
    };

    let ifd0_len = build_ifd(8, primary_with_pointers(0, 0)).len() as u32;
    let exif_offset = 8 + ifd0_len;
    let exif_ifd = build_ifd(exif_offset, exif_entries.clone());
    let exif_len = if exif_entries.is_empty() {
        0
    } else {
        exif_ifd.len() as u32
    };
    let gps_offset = exif_offset + exif_len;

    let mut tiff = b"II*\0".to_vec();
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend(build_ifd(8, primary_with_pointers(exif_offset, gps_offset)));
    if !exif_entries.is_empty() {
        tiff.extend(exif_ifd);
    }
    if !gps_entries.is_empty() {
        tiff.extend(build_ifd(gps_offset, gps_entries));
    }
    tiff
}

fn build_ifd(start: u32, mut entries: Vec<(u16, u16, u32, Vec<u8>)>) -> Vec<u8> {
    entries.sort_by_key(|(tag, ..)| *tag);
    let data_start = start + 2 + 12 * entries.len() as u32 + 4;
    let mut ifd = Vec::new();
    let mut data = Vec::new();
    ifd.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, typ, count, raw) in entries {
        ifd.extend_from_slice(&tag.to_le_bytes());
        ifd.extend_from_slice(&typ.to_le_bytes());
        ifd.extend_from_slice(&count.to_le_bytes());
        if raw.len() <= 4 {
            let mut inline = raw;
            inline.resize(4, 0);
            ifd.extend_from_slice(&inline);
        } else {
            let offset = data_start + data.len() as u32;
            ifd.extend_from_slice(&offset.to_le_bytes());
            data.extend_from_slice(&raw);
            if data.len() % 2 == 1 {
                data.push(0);
            }
        }
    }
    ifd.extend_from_slice(&0u32.to_le_bytes());
    ifd.extend(data);
    ifd
}

pub fn asymmetric_rgba(width: u32, height: u32) -> image::RgbaImage {
    image::RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([(x * 60) as u8, (y * 90) as u8, (x + y * width) as u8, 255])
    })
}

pub fn encode_with_exif(
    img: &image::RgbaImage,
    format: image::ImageFormat,
    exif: Option<Vec<u8>>,
) -> Vec<u8> {
    use image::ImageEncoder as _;
    let mut buf = Vec::new();
    match format {
        image::ImageFormat::Png => {
            let mut encoder = image::codecs::png::PngEncoder::new(&mut buf);
            if let Some(exif) = exif {
                encoder.set_exif_metadata(exif).unwrap();
            }
            encoder
                .write_image(
                    img.as_raw(),
                    img.width(),
                    img.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .unwrap();
        }
        image::ImageFormat::Jpeg => {
            let rgb = image::DynamicImage::ImageRgba8(img.clone()).into_rgb8();
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 95);
            if let Some(exif) = exif {
                encoder.set_exif_metadata(exif).unwrap();
            }
            encoder
                .write_image(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .unwrap();
        }
        other => panic!("unsupported test format: {other:?}"),
    }
    buf
}

pub fn expected_oriented(src: &image::RgbaImage, orientation: u16) -> image::RgbaImage {
    let (w, h) = src.dimensions();
    let swapped = orientation >= 5;
    let (ow, oh) = if swapped { (h, w) } else { (w, h) };
    let mut out = image::RgbaImage::new(ow, oh);
    for (x, y, px) in src.enumerate_pixels() {
        let (dx, dy) = match orientation {
            2 => (w - 1 - x, y),
            3 => (w - 1 - x, h - 1 - y),
            4 => (x, h - 1 - y),
            5 => (y, x),
            6 => (h - 1 - y, x),
            7 => (h - 1 - y, w - 1 - x),
            8 => (y, w - 1 - x),
            _ => (x, y),
        };
        out.put_pixel(dx, dy, *px);
    }
    out
}

pub fn create_1x1_png_with_text() -> Vec<u8> {
    use png::text_metadata::{ITXtChunk, TEXtChunk, ZTXtChunk};

    let mut buf = Vec::new();
    {
        let mut encoder = png::Encoder::new(std::io::Cursor::new(&mut buf), 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .add_text_chunk("Author".into(), "TestAuthor".into())
            .unwrap();
        encoder
            .add_ztxt_chunk("Title".into(), "Landscape".into())
            .unwrap();
        encoder
            .add_itxt_chunk("Description".into(), "山".into())
            .unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[255, 255, 255, 255]).unwrap();
        writer
            .write_text_chunk(&TEXtChunk::new("Source", "Camera"))
            .unwrap();
        writer
            .write_text_chunk(&ZTXtChunk::new("Comment", "Sunrise"))
            .unwrap();
        writer
            .write_text_chunk(&ITXtChunk::new("Location", "東京"))
            .unwrap();
    }
    buf
}

pub fn test_registry() -> Arc<ExtensionRegistry> {
    Arc::new(ExtensionRegistry::new())
}

pub fn create_test_files(dir: &Path, names: &[&str]) {
    let _ = std::fs::create_dir_all(dir);
    for name in names {
        let mut f = std::fs::File::create(dir.join(name)).unwrap();
        f.write_all(b"dummy").unwrap();
    }
}

pub fn make_archive_file_info(archive: &str, entry: &str, file_name: &str) -> FileInfo {
    FileInfo {
        file_name: file_name.to_string(),
        file_size: 100,
        modified: std::time::SystemTime::UNIX_EPOCH,
        marked: false,
        load_failed: false,
        source: FileSource::ArchiveEntry {
            archive: std::path::PathBuf::from(archive),
            entry: entry.to_string(),
            on_demand: false,
            temp_path: None,
            entry_index: None,
        },
    }
}

pub fn make_pending_container_info(container_path: &str) -> FileInfo {
    FileInfo {
        file_name: container_path.to_string(),
        file_size: 0,
        modified: std::time::SystemTime::UNIX_EPOCH,
        marked: false,
        load_failed: false,
        source: FileSource::PendingContainer {
            container_path: std::path::PathBuf::from(container_path),
        },
    }
}

pub fn make_file_info_with_source(
    source: FileSource,
    size: u64,
    modified: std::time::SystemTime,
) -> FileInfo {
    let path = match &source {
        FileSource::File(p) => p.clone(),
        FileSource::ArchiveEntry { archive, entry, .. } => archive.join(entry),
        FileSource::PdfPage {
            pdf_path,
            page_index,
        } => pdf_path.with_file_name(format!("page{page_index}.png")),
        FileSource::PendingContainer { container_path } => container_path.clone(),
    };
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    FileInfo {
        file_name,
        file_size: size,
        modified,
        marked: false,
        load_failed: false,
        source,
    }
}

pub fn create_test_7z(path: &Path, entries: &[(&str, &[u8])]) {
    let mut writer = sevenz_rust2::ArchiveWriter::create(path).unwrap();
    for (name, data) in entries {
        writer
            .push_archive_entry(sevenz_rust2::ArchiveEntry::new_file(name), Some(*data))
            .unwrap();
    }
    writer.finish().unwrap();
}

/// RARを作れるクレートがないため、無圧縮のRAR 4形式（<https://www.rarlab.com/technote.htm>の旧版）を組み立てる (pyfltr: allow-comment)
#[cfg(not(gv_no_rar))]
pub fn create_test_rar(path: &Path, entries: &[(&str, &[u8])]) {
    fn block(body: &[u8]) -> Vec<u8> {
        let crc = crc32(body) as u16;
        [&crc.to_le_bytes(), body].concat()
    }
    let mut rar = b"Rar!\x1a\x07\x00".to_vec();
    rar.extend(block(&[0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0]));
    for (name, data) in entries {
        let size = (data.len() as u32).to_le_bytes();
        let mut header = vec![0x74, 0x00, 0x80];
        header.extend((32 + name.len() as u16).to_le_bytes());
        header.extend(size);
        header.extend(size);
        header.push(2);
        header.extend(crc32(data).to_le_bytes());
        header.extend(0x5100_0000u32.to_le_bytes());
        header.extend([20, 0x30]);
        header.extend((name.len() as u16).to_le_bytes());
        header.extend(0x20u32.to_le_bytes());
        header.extend(name.as_bytes());
        rar.extend(block(&header));
        rar.extend(*data);
    }
    rar.extend(block(&[0x7b, 0x00, 0x40, 7, 0]));
    std::fs::write(path, rar).unwrap();
}

pub fn png_bytes(rgba: [u8; 4]) -> Vec<u8> {
    crate::image::encode_png(&solid_image(1, 1, rgba)).unwrap()
}

pub fn create_test_zip(path: &Path, entries: &[(&str, &[u8])]) {
    write_test_zip(
        std::fs::File::create(path).unwrap(),
        entries,
        stored_options(),
    );
}

pub fn create_test_zip_from_files(path: &Path, files: &[(String, Vec<u8>)]) {
    let entries: Vec<_> = files
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();
    create_test_zip(path, &entries);
}

pub fn create_test_zip_buffer(entries: &[(&str, &[u8])]) -> Vec<u8> {
    write_test_zip(std::io::Cursor::new(Vec::new()), entries, stored_options()).into_inner()
}

fn stored_options() -> zip::write::SimpleFileOptions {
    zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
}

pub fn single_entry_zip(name: &str, data: &[u8]) -> Vec<u8> {
    write_test_zip(
        std::io::Cursor::new(Vec::new()),
        &[(name, data)],
        zip::write::SimpleFileOptions::default(),
    )
    .into_inner()
}

pub fn write_test_zip<W: std::io::Write + std::io::Seek>(
    output: W,
    entries: &[(&str, &[u8])],
    options: zip::write::SimpleFileOptions,
) -> W {
    let mut writer = zip::ZipWriter::new(output);
    for (name, data) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap()
}

/// ファイル名フィールドにCP932バイト列を直接書き込んだ最小ZIPバイナリを組み立てる
///
/// 目的: zipクレートの`ZipWriter`はファイル名をUTF-8で書き込み汎用ビットフラグの
/// 第11ビット (UTF-8) を設定するため、後処理ではCP932記録ZIPを再現できない。
/// 本関数はZIP仕様 (APPNOTE 4.3) に従い、ローカルファイルヘッダー・セントラル
/// ディレクトリ・EOCDの長さとオフセットを整合させた上で、ファイル名フィールドへ
/// CP932バイト列をそのまま書き込む。
///
/// データはStored (無圧縮) で書き込み、CRC32は標準的なIEEEテーブルで計算する。
pub fn build_cp932_zip(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut central_dir_records = Vec::new();
    let mut central_dir_offset_per_entry = Vec::new();

    for (name, data) in entries {
        let crc = crc32(data);
        let local_header_offset = buf.len() as u32;
        central_dir_offset_per_entry.push(local_header_offset);

        buf.extend_from_slice(&0x04034b50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&crc.to_le_bytes());
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(name);
        buf.extend_from_slice(data);

        let mut cd = Vec::new();
        cd.extend_from_slice(&0x02014b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&local_header_offset.to_le_bytes());
        cd.extend_from_slice(name);
        central_dir_records.push(cd);
    }

    let central_dir_start = buf.len() as u32;
    let mut central_dir_size: u32 = 0;
    for cd in &central_dir_records {
        buf.extend_from_slice(cd);
        central_dir_size += cd.len() as u32;
    }

    buf.extend_from_slice(&0x06054b50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    buf.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    buf.extend_from_slice(&central_dir_size.to_le_bytes());
    buf.extend_from_slice(&central_dir_start.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf
}

fn crc32(data: &[u8]) -> u32 {
    const POLY: u32 = 0xEDB88320;
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 { POLY ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

pub fn decode_file(path: &Path) -> DecodedImage {
    let rgba = image::open(path).unwrap().into_rgba8();
    let (width, height) = rgba.dimensions();
    DecodedImage {
        data: rgba.into_raw(),
        width,
        height,
    }
}

pub fn assert_same_image(actual: &DecodedImage, expected: &DecodedImage) {
    assert_eq!(
        (actual.width, actual.height),
        (expected.width, expected.height)
    );
    assert_eq!(actual.data, expected.data);
}

pub fn setup_test_dir(name: &str, count: usize) -> TempDir {
    let dir = TempDir::new(name);
    std::fs::create_dir_all(&dir).unwrap();
    let png_data = create_1x1_white_png();
    for i in 0..count {
        let path = dir.join(format!("image_{i:03}.png"));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(&png_data).unwrap();
    }
    dir
}

pub fn persistent_filter_image() -> DecodedImage {
    DecodedImage {
        data: vec![100, 150, 200, 255],
        width: 1,
        height: 1,
    }
}

pub fn color_filter_image() -> DecodedImage {
    DecodedImage {
        data: vec![100, 150, 200, 255, 50, 100, 150, 128],
        width: 2,
        height: 1,
    }
}

pub fn cache_image(size: usize) -> DecodedImage {
    DecodedImage {
        data: vec![0u8; size],
        width: 1,
        height: 1,
    }
}

pub fn test_is_archive(p: &Path) -> bool {
    crate::extension_registry::ExtensionRegistry::new().is_archive_extension(&p.to_string_lossy())
}

pub fn to_utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

pub fn test_draw_rect() -> crate::render::layout::DrawRect {
    crate::render::layout::DrawRect {
        x: 10.0,
        y: 10.0,
        width: 200.0,
        height: 200.0,
    }
}

pub fn benchmark_trial(
    input: &str,
    scenario: &str,
    ms: f64,
    drawn: bool,
) -> crate::app::benchmark::Trial {
    crate::app::benchmark::Trial {
        input: input.to_string(),
        scenario: scenario.to_string(),
        round: 0,
        step: 0,
        index: 0,
        ms,
        drawn,
        cached: false,
    }
}

pub fn uniform_image(w: u32, h: u32, value: u8) -> DecodedImage {
    let data = vec![[value, value, value, 255u8]; (w * h) as usize]
        .into_iter()
        .flatten()
        .collect();
    DecodedImage {
        data,
        width: w,
        height: h,
    }
}

pub fn checker_image(w: u32, h: u32, c1: u8, c2: u8) -> DecodedImage {
    let mut data = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let offset = ((y * w + x) * 4) as usize;
            let v = if (x + y) % 2 == 0 { c1 } else { c2 };
            data[offset] = v;
            data[offset + 1] = v;
            data[offset + 2] = v;
            data[offset + 3] = 255;
        }
    }
    DecodedImage {
        data,
        width: w,
        height: h,
    }
}

pub fn translucent_image() -> DecodedImage {
    DecodedImage {
        data: [200, 100, 50, 128].repeat(8 * 6),
        width: 8,
        height: 6,
    }
}

pub fn rect_tuple(rect: &crate::render::layout::DrawRect) -> (f32, f32, f32, f32) {
    (rect.x, rect.y, rect.width, rect.height)
}

pub struct HiddenWindow(pub windows::Win32::Foundation::HWND);

impl HiddenWindow {
    pub fn new() -> Self {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WS_OVERLAPPED,
        };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                None,
                WS_OVERLAPPED,
                0,
                0,
                320,
                240,
                None,
                None,
                None,
                None,
            )
        }
        .expect("テスト用ウィンドウの作成に失敗しました");
        Self(hwnd)
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
        }
    }
}

pub fn minimal_pdf() -> Vec<u8> {
    pdf_with_page_sizes(&["3 1.5"])
}

pub fn pdf_with_page_sizes(sizes: &[&str]) -> Vec<u8> {
    let mut output = b"%PDF-1.4\n".to_vec();
    let pages: Vec<_> = (4..sizes.len() + 4).map(|id| format!("{id} 0 R")).collect();
    let pages = pages.join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Kids [{pages}] /Count {} >>", sizes.len()),
        "<< /Length 0 >>\nstream\n\nendstream".to_string(),
    ];
    objects.extend(sizes.iter().map(|size| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {size}] /Resources << >> /Contents 3 0 R >>"
        )
    }));
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(output.len());
        output.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = output.len();
    let count = objects.len() + 1;
    output.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        output.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    output.extend_from_slice(
        format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    output
}

#[cfg(test)]
pub struct StaComGuard(std::marker::PhantomData<std::rc::Rc<()>>);

#[cfg(test)]
impl StaComGuard {
    pub fn init() -> anyhow::Result<Self> {
        use windows::Win32::Foundation::{S_FALSE, S_OK};
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

        // SAFETY: 予約引数はNone。現在のテストスレッドをSTAとして初期化する。
        // 成功時だけガードを生成し、!Sendかつ!Syncの所有者が同じスレッドで一度解放する。
        let status = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if status == S_OK || status == S_FALSE {
            Ok(Self(std::marker::PhantomData))
        } else {
            Err(windows::core::Error::from_hresult(status).into())
        }
    }
}

#[cfg(test)]
impl Drop for StaComGuard {
    fn drop(&mut self) {
        // SAFETY: initがS_OK/S_FALSEを返した場合だけ生成されるガードである。
        // RcのPhantomDataにより別スレッドへ移動できず、成功した初期化1回へ解放1回を対応させる。
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
}

#[cfg(test)]
mod isolation_tests {
    use super::*;

    #[test]
    fn test_process_and_fresh_thread_run_on_isolated_desktop_without_helpers() {
        assert_isolated_desktop();
        let expected_station = current_window_station_name();
        let expected_desktop = current_desktop_name();

        let (station, desktop) =
            std::thread::spawn(|| (current_window_station_name(), current_desktop_name()))
                .join()
                .unwrap();
        assert_eq!(station, expected_station);
        assert_eq!(desktop, expected_desktop);
    }

    #[test]
    fn child_process_inherits_isolated_window_station_and_desktop() {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        assert_isolated_desktop();
        let expected_station = current_window_station_name();
        let expected_desktop = current_desktop_name();

        let script = r#"
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public class Probe {
    [DllImport("user32.dll")] public static extern IntPtr GetProcessWindowStation();
    [DllImport("user32.dll")] public static extern IntPtr GetThreadDesktop(uint tid);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern bool GetUserObjectInformationW(IntPtr h, int idx, StringBuilder sb, int len, out int needed);
    public static string Name(IntPtr h) {
        var sb = new StringBuilder(256);
        int n;
        GetUserObjectInformationW(h, 2, sb, sb.Capacity * 2, out n);
        return sb.ToString();
    }
    public static void Main() {
        Console.WriteLine(Name(GetProcessWindowStation()) + "|" + Name(GetThreadDesktop(GetCurrentThreadId())));
    }
}
"@
[Probe]::Main()
"#;
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let line = String::from_utf8_lossy(&output.stdout).trim().to_string();
        assert_eq!(line, format!("{expected_station}|{expected_desktop}"));
    }

    #[test]
    fn all_integration_tests_include_desktop_isolation() {
        let tests_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let entries = std::fs::read_dir(&tests_dir).expect("testsディレクトリを読めない");
        let mut checked = 0usize;
        for entry in entries {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let content = std::fs::read_to_string(&path).unwrap();
            assert!(
                content.contains("test_desktop_isolation"),
                "{} が test_desktop_isolation を読み込んでいません。ユーザーの画面にウィンドウを出さないため隔離モジュールを読み込んでください",
                path.display()
            );
            checked += 1;
        }
        assert!(checked > 0, "tests/ に統合テストが見つかりません");
    }
}
