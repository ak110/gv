use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use libloading::Library;

use super::ffi::*;
use super::util::{HLocalGuard, from_ansi, hlocal_from_isize, to_ansi, with_local_bytes};
use crate::image::DecodedImage;
use crate::image::dib::{UndeclaredAlpha, dib_to_rgba};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SusiePluginType {
    Image,
    Archive,
}

/// Susieプラグインの関数ポインタ群
/// `Library`をDrop順で最後に解放するためフィールド順序に注意
pub struct SusiePlugin {
    pub plugin_type: SusiePluginType,
    pub path: std::path::PathBuf,
    get_plugin_info: GetPluginInfoFn,
    is_supported: IsSupportedFn,
    get_picture: Option<GetPictureFn>,
    get_archive_info: Option<GetArchiveInfoFn>,
    get_file: Option<GetFileFn>,
    _lib: Library,
}

// SAFETY: SusiePlugin は内部に Library (HMODULE) と関数ポインタを保持する。
// プラグイン側は単一の DLL ロードに対してスレッド安全とは限らないが、本アプリでは
// `Arc<Mutex<SusiePlugin>>` で包んで全呼び出しを直列化する前提のため Send は安全。
// Sync は実装せず、必ず Mutex 経由でアクセスすること。
unsafe impl Send for SusiePlugin {}

const IS_SUPPORTED_HEADER_SIZE: usize = 2048;
const MAX_ARCHIVE_ENTRIES: usize = 10000;

/// プラグインは長さを受け取らず先頭2KBまで読むため、仕様どおり短いデータは0で埋めて渡す。 (pyfltr: allow-comment)
fn padded_header(data: &[u8]) -> [u8; IS_SUPPORTED_HEADER_SIZE] {
    let mut header = [0u8; IS_SUPPORTED_HEADER_SIZE];
    let len = data.len().min(IS_SUPPORTED_HEADER_SIZE);
    header[..len].copy_from_slice(&data[..len]);
    header
}

impl SusiePlugin {
    pub fn try_load(path: &Path) -> Result<Self> {
        // 依存DLLをカレントディレクトリやPATHから読まないよう検索先を限る。DLL_LOAD_DIRは絶対パスを要求する。 (pyfltr: allow-comment)
        let path = &std::path::absolute(path)
            .with_context(|| format!("プラグインのパスを解決できない: {}", path.display()))?;
        // SAFETY: load_with_flags はネイティブコード (Susie プラグイン DLL) を読み込む。
        // ロード自体は OS のローダ任せで、副作用 (DllMain 実行) があるが、Susie 規約に
        // 準拠した DLL であることを前提とする。失敗時は Err を返してリソースは即解放される。
        let lib: Library = unsafe {
            libloading::os::windows::Library::load_with_flags(
                path,
                libloading::os::windows::LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
                    | libloading::os::windows::LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
            .with_context(|| format!("DLLロード失敗: {}", path.display()))?
            .into()
        };

        // SAFETY (以下の `lib.get::<Fn>` 系すべてに共通):
        // 取得するシンボル名と関数型 (GetPluginInfoFn / IsSupportedFn / GetPictureFn /
        // GetArchiveInfoFn / GetFileFn) のシグネチャは Susie プラグイン仕様
        // (32bit/64bit ABI) に準拠している。シグネチャ不一致の DLL を読み込んだ場合は
        // 呼び出し時に未定義動作になりうるが、これは Susie 規格自体の仮定。
        let get_plugin_info: GetPluginInfoFn = unsafe {
            *lib.get::<GetPluginInfoFn>(b"GetPluginInfo\0")
                .with_context(|| "GetPluginInfoが見つからない")?
        };
        // SAFETY: 上記 GetPluginInfo 取得と同じ前提 (Susie 仕様準拠のシグネチャ)。
        let is_supported: IsSupportedFn = unsafe {
            *lib.get::<IsSupportedFn>(b"IsSupported\0")
                .with_context(|| "IsSupportedが見つからない")?
        };

        let type_str = Self::call_get_plugin_info_static(get_plugin_info, 0);
        let plugin_type = if type_str.starts_with("00IN") || type_str.starts_with("00in") {
            SusiePluginType::Image
        } else if type_str.starts_with("00AM") || type_str.starts_with("00am") {
            SusiePluginType::Archive
        } else {
            bail!("未知のプラグイン種別: {type_str} ({})", path.display());
        };

        let get_picture: Option<GetPictureFn> = if plugin_type == SusiePluginType::Image {
            // SAFETY: 上記と同じ前提 (Susie 仕様準拠のシグネチャ)。
            Some(unsafe {
                *lib.get::<GetPictureFn>(b"GetPicture\0")
                    .with_context(|| "画像プラグインにGetPictureが存在しない")?
            })
        } else {
            None
        };

        let get_archive_info: Option<GetArchiveInfoFn> = if plugin_type == SusiePluginType::Archive
        {
            // SAFETY: 上記と同じ前提 (Susie 仕様準拠のシグネチャ)。
            Some(unsafe {
                *lib.get::<GetArchiveInfoFn>(b"GetArchiveInfo\0")
                    .with_context(|| "アーカイブプラグインにGetArchiveInfoが存在しない")?
            })
        } else {
            None
        };

        let get_file: Option<GetFileFn> = if plugin_type == SusiePluginType::Archive {
            // SAFETY: 上記と同じ前提 (Susie 仕様準拠のシグネチャ)。
            Some(unsafe {
                *lib.get::<GetFileFn>(b"GetFile\0")
                    .with_context(|| "アーカイブプラグインにGetFileが存在しない")?
            })
        } else {
            None
        };

        Ok(Self {
            plugin_type,
            path: path.clone(),
            get_plugin_info,
            is_supported,
            get_picture,
            get_archive_info,
            get_file,
            _lib: lib,
        })
    }

    fn call_get_plugin_info_static(func: GetPluginInfoFn, info_no: i32) -> String {
        let mut buf = vec![0u8; 256];
        // SAFETY: bufは呼び出しの間生存し、プラグインへ渡す長さはbufの長さと一致する。 (pyfltr: allow-comment)
        let len = unsafe { func(info_no, buf.as_mut_ptr(), buf.len() as i32) };
        if len > 0 {
            from_ansi(&buf)
        } else {
            String::new()
        }
    }

    fn get_plugin_info_str(&self, info_no: i32) -> String {
        Self::call_get_plugin_info_static(self.get_plugin_info, info_no)
    }

    pub fn supported_extensions(&self) -> Vec<String> {
        let mut exts = Vec::new();
        let mut info_no = 2;
        loop {
            let filter = self.get_plugin_info_str(info_no);
            if filter.is_empty() {
                break;
            }
            for part in filter.split(';') {
                let part = part.trim();
                if let Some(dot_pos) = part.rfind('.') {
                    let ext = format!(".{}", &part[dot_pos + 1..].to_lowercase());
                    if ext != ".*" && !exts.contains(&ext) {
                        exts.push(ext);
                    }
                }
            }
            info_no += 2;
        }
        exts
    }

    pub fn is_supported(&self, filename: &str, data_header: &[u8]) -> bool {
        let ansi_filename = to_ansi(filename);
        let header = padded_header(data_header);
        // SAFETY: NUL終端のansi_filenameと仕様の2KBを持つheaderは呼び出しの間生存し、プラグインは読むだけである。 (pyfltr: allow-comment)
        let result = unsafe { (self.is_supported)(ansi_filename.as_ptr(), header.as_ptr()) };
        result != 0
    }

    pub fn get_picture(&self, data: &[u8], filename: &str) -> Result<DecodedImage> {
        let get_picture = self
            .get_picture
            .context("このプラグインはGetPictureをサポートしない")?;

        let mut h_bm_info: isize = 0;
        let mut h_bm: isize = 0;

        // flag=1: メモリイメージモード (bufはデータポインタ、lenはデータサイズ)
        // SAFETY: dataと出力先の2変数は呼び出しの間生存し、lenはdataの長さと一致する。 (pyfltr: allow-comment)
        // プラグインは出力先へLocalAllocしたハンドルを書き、解放はHLocalGuardが受け持つ。 (pyfltr: allow-comment)
        let result = unsafe {
            get_picture(
                data.as_ptr(),
                data.len() as isize,
                1,
                std::ptr::from_mut(&mut h_bm_info),
                std::ptr::from_mut(&mut h_bm),
                0,
                0,
            )
        };

        if result != SUSIE_SUCCESS {
            bail!("GetPicture失敗 (code={result}): {filename}");
        }

        let h_info = hlocal_from_isize(h_bm_info);
        let h_bits = hlocal_from_isize(h_bm);
        let _guard_info = HLocalGuard(h_info);
        let _guard_bits = HLocalGuard(h_bits);

        // Susieプラグインは4バイト目をアルファと宣言せずに返すことがあるため、すべて0でなければ使う。 (pyfltr: allow-comment)
        let image = with_local_bytes(h_info, |info| {
            with_local_bytes(h_bits, |bits| {
                dib_to_rgba(info, bits, UndeclaredAlpha::FourthByte)
            })
        })
        .and_then(|result| result)
        .and_then(|result| result)
        .with_context(|| format!("DIB変換失敗: {filename}"))?;

        Ok(image)
    }

    pub fn get_archive_info(&self, archive_path: &str) -> Result<Vec<ArchiveFileInfo>> {
        let get_archive_info = self
            .get_archive_info
            .context("このプラグインはGetArchiveInfoをサポートしない")?;

        let ansi_path = to_ansi(archive_path);
        let mut h_inf: isize = 0;

        // SAFETY: NUL終端のansi_pathと出力先のh_infは呼び出しの間生存する。 (pyfltr: allow-comment)
        // プラグインは出力先へLocalAllocしたハンドルを書き、解放はHLocalGuardが受け持つ。 (pyfltr: allow-comment)
        let result =
            unsafe { get_archive_info(ansi_path.as_ptr(), 0, 0, std::ptr::from_mut(&mut h_inf)) };

        if result != SUSIE_SUCCESS {
            bail!("GetArchiveInfo失敗 (code={result}): {archive_path}");
        }

        let handle = hlocal_from_isize(h_inf);
        let _guard = HLocalGuard(handle);

        if handle.is_invalid() {
            return Ok(Vec::new());
        }
        // 終端の項目がなくても、LocalSizeの範囲の外は読まない。 (pyfltr: allow-comment)
        let entries = with_local_bytes(handle, |bytes| {
            bytes
                .chunks_exact(std::mem::size_of::<ArchiveFileInfo>())
                .take(MAX_ARCHIVE_ENTRIES)
                // SAFETY: chunkはArchiveFileInfoと同じ長さを持つ。packed(1)の整数とバイト配列だけの構造体で、 (pyfltr: allow-comment)
                // 任意のビット列が有効な値になり、read_unalignedは整列を要しない。 (pyfltr: allow-comment)
                .map(|chunk| unsafe {
                    std::ptr::read_unaligned(chunk.as_ptr().cast::<ArchiveFileInfo>())
                })
                .take_while(|entry| !entry.is_terminator())
                .collect::<Vec<_>>()
        })
        .with_context(|| format!("GetArchiveInfoの結果を読めない: {archive_path}"))?;

        Ok(entries)
    }

    pub fn get_file_to_memory(&self, archive_path: &str, position: u64) -> Result<Vec<u8>> {
        let get_file = self
            .get_file
            .context("このプラグインはGetFileをサポートしない")?;

        let ansi_path = to_ansi(archive_path);
        let mut h_dest: isize = 0;

        // SAFETY: NUL終端のansi_pathと出力先のh_destは呼び出しの間生存する。flag=0x0100はメモリ出力で、 (pyfltr: allow-comment)
        // プラグインはdestが指すh_destへLocalAllocしたハンドルを書く。解放はHLocalGuardが受け持つ。 (pyfltr: allow-comment)
        let result = unsafe {
            get_file(
                ansi_path.as_ptr(),
                position as isize,
                std::ptr::from_mut(&mut h_dest).cast::<u8>(),
                0x0100,
                0,
                0,
            )
        };

        if result != SUSIE_SUCCESS {
            bail!("GetFile失敗 (code={result}): {archive_path} position={position}");
        }

        if h_dest == 0 {
            bail!("GetFile: 出力ハンドルがnull");
        }

        let handle = hlocal_from_isize(h_dest);
        let _guard = HLocalGuard(handle);
        // 複製の前に、プラグインが返した大きさを展開量の上限と比べる。 (pyfltr: allow-comment)
        let data = with_local_bytes(handle, |bytes| {
            crate::archive::check_declared_size(bytes.len() as u64, archive_path)
                .map(|()| bytes.to_vec())
        })
        .with_context(|| format!("GetFileの結果を読めない: {archive_path}"))??;

        if data.is_empty() {
            bail!("GetFile: データが空");
        }

        Ok(data)
    }
}

pub type SharedPlugin = Arc<Mutex<SusiePlugin>>;

#[cfg(test)]
impl SusiePlugin {
    /// `1.png`・`2.png`・`3.txt`を持ち、`1.png`だけを取り出せるアーカイブのプラグイン。 (pyfltr: allow-comment)
    pub fn with_unreadable_second_image() -> Self {
        use windows::Win32::System::Memory::{LMEM_FIXED, LocalAlloc};

        fn alloc_copy(bytes: &[u8]) -> isize {
            // SAFETY: LMEM_FIXEDで確保したハンドルは領域の先頭を指すポインターで、成功時はbytesの長さを持つ。 (pyfltr: allow-comment)
            // 確保した直後の領域はbytesと重ならず、u8は整列を要しない。 (pyfltr: allow-comment)
            unsafe {
                let handle = LocalAlloc(LMEM_FIXED, bytes.len()).unwrap();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), handle.0.cast::<u8>(), bytes.len());
                handle.0 as isize
            }
        }
        unsafe extern "system" fn plugin_info(_: i32, _: *mut u8, _: i32) -> i32 {
            0
        }
        unsafe extern "system" fn is_supported(_: *const u8, _: *const u8) -> i32 {
            1
        }
        unsafe extern "system" fn archive_info(
            _: *const u8,
            _: isize,
            _: u32,
            result: *mut isize,
        ) -> SusieResult {
            const FILENAME: usize = std::mem::offset_of!(ArchiveFileInfo, filename);
            const POSITION: usize = std::mem::offset_of!(ArchiveFileInfo, position);
            let mut bytes = Vec::new();
            for (position, name) in ["1.png", "2.png", "3.txt"].iter().enumerate() {
                let mut entry = [0u8; std::mem::size_of::<ArchiveFileInfo>()];
                entry[POSITION..POSITION + 8].copy_from_slice(&(position as u64).to_le_bytes());
                entry[FILENAME..FILENAME + name.len()].copy_from_slice(name.as_bytes());
                bytes.extend(entry);
            }
            // SAFETY: 呼出側のget_archive_infoは、書き込めるisizeへのポインターを渡す。 (pyfltr: allow-comment)
            unsafe { result.write(alloc_copy(&bytes)) };
            SUSIE_SUCCESS
        }
        unsafe extern "system" fn get_file(
            _: *const u8,
            position: isize,
            result: *mut u8,
            _: u32,
            _: isize,
            _: isize,
        ) -> SusieResult {
            if position != 0 {
                return 4;
            }
            // SAFETY: 呼出側のget_file_to_memoryは、書き込めるisizeへのポインターをu8へのポインターとして渡す。 (pyfltr: allow-comment)
            unsafe { result.cast::<isize>().write_unaligned(alloc_copy(b"image")) };
            SUSIE_SUCCESS
        }
        Self {
            plugin_type: SusiePluginType::Archive,
            path: "fake.sph".into(),
            get_plugin_info: plugin_info,
            is_supported,
            get_picture: None,
            get_archive_info: Some(archive_info),
            get_file: Some(get_file),
            _lib: libloading::os::windows::Library::this().unwrap().into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_header_fills_short_data_with_zero() {
        let header = padded_header(b"abc");
        assert_eq!(&header[..3], b"abc");
        assert!(header[3..].iter().all(|&b| b == 0));
        assert!(padded_header(&[]).iter().all(|&b| b == 0));
    }

    #[test]
    fn padded_header_truncates_long_data() {
        let data: Vec<u8> = (0..4096u32).map(|i| i as u8).collect();
        assert_eq!(padded_header(&data)[..], data[..IS_SUPPORTED_HEADER_SIZE]);
    }
}
