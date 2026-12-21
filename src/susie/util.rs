use anyhow::{Result, bail};
use windows::Win32::Foundation::HLOCAL;
use windows::Win32::System::Memory::{LocalLock, LocalSize, LocalUnlock};

pub fn to_ansi(s: &str) -> Vec<u8> {
    use windows::Win32::Globalization::{CP_ACP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};

    let wide: Vec<u16> = s.encode_utf16().collect();
    if wide.is_empty() {
        return vec![0];
    }

    // SAFETY: Win32 WideCharToMultiByte の規定通り、まず len 取得呼び出しで必要バイト数を確認し、
    // その +1 サイズの buf を渡してエンコードする。出力先バッファは buf スライスで境界が保証される。
    unsafe {
        let len = WideCharToMultiByte(CP_ACP, WC_NO_BEST_FIT_CHARS, &wide, None, None, None);
        if len == 0 {
            return vec![0];
        }

        let mut buf = vec![0u8; len as usize + 1];
        WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            &wide,
            Some(&mut buf),
            None,
            None,
        );
        if !buf.is_empty() && *buf.last().unwrap() != 0 {
            buf.push(0);
        }
        buf
    }
}

pub fn from_ansi(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{CP_ACP, MB_PRECOMPOSED, MultiByteToWideChar};

    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let ansi = &bytes[..end];
    if ansi.is_empty() {
        return String::new();
    }

    // SAFETY: Win32 MultiByteToWideChar の規定通り、まず wlen 取得呼び出しで必要ワイド文字数を
    // 確認し、その分の Vec<u16> を渡してデコードする。
    unsafe {
        let wlen = MultiByteToWideChar(CP_ACP, MB_PRECOMPOSED, ansi, None);
        if wlen == 0 {
            return String::new();
        }

        let mut wide = vec![0u16; wlen as usize];
        MultiByteToWideChar(CP_ACP, MB_PRECOMPOSED, ansi, Some(&mut wide));

        String::from_utf16_lossy(&wide)
    }
}

pub struct HLocalGuard(pub HLOCAL);

impl Drop for HLocalGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: プラグインが確保して所有を渡したハンドルを、このガードが1回だけ解放する。 (pyfltr: allow-comment)
            unsafe {
                windows::Win32::Foundation::LocalFree(Some(self.0));
            }
        }
    }
}

pub fn hlocal_from_isize(val: isize) -> HLOCAL {
    HLOCAL(val as *mut _)
}

fn with_local_lock<F, R>(handle: HLOCAL, f: F) -> R
where
    F: FnOnce(*mut core::ffi::c_void) -> R,
{
    // SAFETY: LocalLockとLocalUnlockはハンドルだけを受け取り、無効なハンドルにはnullと失敗を返す。 (pyfltr: allow-comment)
    let ptr = unsafe { LocalLock(handle) };
    let result = f(ptr);
    // SAFETY: 同上。fが終わるまでロックを保ち、ロックした回数だけ解除する。 (pyfltr: allow-comment)
    unsafe {
        let _ = LocalUnlock(handle);
    }
    result
}

/// プラグインが`LocalAlloc`で確保して返したメモリを、`LocalSize`が示す範囲のバイト列として読む。 (pyfltr: allow-comment)
/// 範囲の外を読まないよう、ヘッダーなどが宣言する長さはこのバイト列の長さと比べてから使う。 (pyfltr: allow-comment)
pub fn with_local_bytes<R>(handle: HLOCAL, f: impl FnOnce(&[u8]) -> R) -> Result<R> {
    // SAFETY: LocalSizeはハンドルだけを受け取り、無効なハンドルには0を返す。 (pyfltr: allow-comment)
    let size = unsafe { LocalSize(handle) };
    if size == 0 {
        bail!("プラグインが返したメモリの大きさを取得できない");
    }
    with_local_lock(handle, |ptr| {
        if ptr.is_null() {
            bail!("プラグインが返したメモリをロックできない");
        }
        // SAFETY: ロック中のptrはsizeバイトの確保領域の先頭を指し、u8は整列を要しない。 (pyfltr: allow-comment)
        // プラグインの関数は戻っており、この間に領域を書き換えない。スライスはfの中でだけ使い、解除の後へ持ち出さない。 (pyfltr: allow-comment)
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>().cast_const(), size) };
        Ok(f(bytes))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_roundtrip_ascii() {
        let original = "hello.jpg";
        let ansi = to_ansi(original);
        let back = from_ansi(&ansi);
        assert_eq!(back, original);
    }

    #[test]
    fn from_ansi_empty() {
        assert_eq!(from_ansi(&[0]), "");
        assert_eq!(from_ansi(&[]), "");
    }
}
