//! DIB（BITMAPINFOHEADER系のヘッダー、色テーブル、ピクセル列）をRGBAへ変換する。 (pyfltr: allow-comment)
//! (pyfltr: allow-comment)
//! Susieプラグインとクリップボードから受け取るDIBは外部のプログラムが作るため、 (pyfltr: allow-comment)
//! 寸法・ヘッダー長・色テーブルの数・ピクセル列の長さを受け取ったバイト列の範囲で検査してから読む。 (pyfltr: allow-comment)

use anyhow::{Context as _, Result, bail};

use super::DecodedImage;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
const INFO_HEADER_SIZE: usize = 40;
const V4_HEADER_SIZE: usize = 108;
const ALPHA_MASK_OFFSET: usize = 52;

/// アルファの有無をヘッダーで宣言しない32bitのDIB（BITMAPINFOHEADERのBI_RGB・BI_BITFIELDS）で、 (pyfltr: allow-comment)
/// 各画素の4バイト目をどう扱うか。 (pyfltr: allow-comment)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndeclaredAlpha {
    /// 仕様どおり予約領域とみなし、不透明にする。 (pyfltr: allow-comment)
    Opaque,
    /// アルファとして使う。Susieプラグインは宣言せずにアルファを入れて返すことがある。 (pyfltr: allow-comment)
    FourthByte,
}

struct Header {
    size: usize,
    width: u32,
    height: u32,
    top_down: bool,
    bit_count: u16,
    compression: u32,
    colors_used: u32,
    alpha_mask: u32,
}

impl Header {
    fn parse(info: &[u8]) -> Result<Self> {
        if info.len() < INFO_HEADER_SIZE {
            bail!("DIBヘッダーが短い ({}バイト)", info.len());
        }
        let size = read_u32(info, 0) as usize;
        if size < INFO_HEADER_SIZE || size > info.len() {
            bail!(
                "DIBヘッダーの長さが不正: {size} (受け取ったデータは{}バイト)",
                info.len()
            );
        }
        let width = read_i32(info, 4);
        let height = read_i32(info, 8);
        let bit_count = u16::from_le_bytes([info[14], info[15]]);
        let compression = read_u32(info, 16);
        let colors_used = read_u32(info, 32);
        if width <= 0 || height == 0 {
            bail!("DIBの寸法が不正: 幅{width}、高さ{height}");
        }
        if !matches!(bit_count, 1 | 4 | 8 | 24 | 32) {
            bail!("未対応のDIBビット深度: {bit_count}");
        }
        match compression {
            BI_RGB => {}
            BI_BITFIELDS | BI_ALPHABITFIELDS if bit_count == 32 => {}
            _ => bail!("未対応のDIB圧縮形式: {compression} (ビット深度{bit_count})"),
        }
        if bit_count <= 8 && colors_used > 1 << bit_count {
            bail!("DIBの色テーブルの数が不正: {colors_used} (ビット深度{bit_count})");
        }
        let alpha_mask = if size >= V4_HEADER_SIZE {
            read_u32(info, ALPHA_MASK_OFFSET)
        } else {
            0
        };
        Ok(Self {
            size,
            width: width.unsigned_abs(),
            height: height.unsigned_abs(),
            top_down: height < 0,
            bit_count,
            compression,
            colors_used,
            alpha_mask,
        })
    }

    /// BITMAPINFOHEADERのビットフィールドはヘッダーの直後に置かれ、V4以降はヘッダー内に含まれる。 (pyfltr: allow-comment)
    fn color_table_offset(&self) -> usize {
        if self.size == INFO_HEADER_SIZE {
            match self.compression {
                BI_BITFIELDS => INFO_HEADER_SIZE + 12,
                BI_ALPHABITFIELDS => INFO_HEADER_SIZE + 16,
                _ => INFO_HEADER_SIZE,
            }
        } else {
            self.size
        }
    }

    fn color_table_len(&self) -> usize {
        if self.bit_count <= 8 && self.colors_used == 0 {
            1 << self.bit_count
        } else {
            self.colors_used as usize
        }
    }

    fn declares_alpha(&self) -> bool {
        if self.size == INFO_HEADER_SIZE {
            self.compression == BI_ALPHABITFIELDS
        } else {
            self.alpha_mask != 0
        }
    }

    fn palette(&self, info: &[u8]) -> Result<Vec<[u8; 3]>> {
        if self.bit_count > 8 {
            return Ok(Vec::new());
        }
        let offset = self.color_table_offset();
        let table = offset
            .checked_add(self.color_table_len() * 4)
            .and_then(|end| info.get(offset..end))
            .with_context(|| {
                format!(
                    "DIBの色テーブルが受け取ったデータの外にある: {}色 (データは{}バイト)",
                    self.color_table_len(),
                    info.len()
                )
            })?;
        Ok(table
            .chunks_exact(4)
            .map(|entry| [entry[2], entry[1], entry[0]])
            .collect())
    }
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn read_i32(data: &[u8], offset: usize) -> i32 {
    read_u32(data, offset).cast_signed()
}

/// ヘッダーと色テーブルを`info`、ピクセル列を`bits`として別々に受け取ったDIBを変換する。 (pyfltr: allow-comment)
pub fn dib_to_rgba(info: &[u8], bits: &[u8], undeclared: UndeclaredAlpha) -> Result<DecodedImage> {
    let header = Header::parse(info)?;
    let palette = header.palette(info)?;
    convert(&header, &palette, bits, undeclared)
}

/// ヘッダー、色テーブル、ピクセル列が連続するDIB（クリップボードの`CF_DIB`）を変換する。 (pyfltr: allow-comment)
pub fn packed_dib_to_rgba(data: &[u8], undeclared: UndeclaredAlpha) -> Result<DecodedImage> {
    let header = Header::parse(data)?;
    let palette = header.palette(data)?;
    let bits = header
        .color_table_len()
        .checked_mul(4)
        .and_then(|table| header.color_table_offset().checked_add(table))
        .and_then(|pixel_offset| data.get(pixel_offset..))
        .context("DIBのピクセル列の開始位置がデータの外にある")?;
    convert(&header, &palette, bits, undeclared)
}

fn convert(
    header: &Header,
    palette: &[[u8; 3]],
    bits: &[u8],
    undeclared: UndeclaredAlpha,
) -> Result<DecodedImage> {
    let width = header.width as usize;
    let height = header.height as usize;
    let stride = (width as u64 * u64::from(header.bit_count)).div_ceil(32) * 4;
    let required = stride
        .checked_mul(height as u64)
        .filter(|&required| required <= bits.len() as u64)
        .with_context(|| {
            format!(
                "DIBのピクセル列が足りない: {}×{} {}bit (ピクセル列は{}バイト)",
                header.width,
                header.height,
                header.bit_count,
                bits.len()
            )
        })?;
    let stride = stride as usize;
    let output_len = (width as u64)
        .checked_mul(height as u64)
        .and_then(|pixels| pixels.checked_mul(4))
        .and_then(|len| usize::try_from(len).ok())
        .context("DIBの寸法が大きすぎる")?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(output_len).with_context(|| {
        format!(
            "DIBの変換に必要なメモリを確保できない: {}×{}",
            header.width, header.height
        )
    })?;
    rgba.resize(output_len, 0);
    let bits = &bits[..required as usize];

    let use_alpha = header.bit_count == 32
        && (header.declares_alpha() || undeclared == UndeclaredAlpha::FourthByte);
    let mut has_visible_alpha = false;
    for (y, dst_row) in rgba.chunks_exact_mut(width * 4).enumerate() {
        let src_y = if header.top_down { y } else { height - 1 - y };
        let src_row = &bits[src_y * stride..(src_y + 1) * stride];
        for (x, dst) in dst_row.chunks_exact_mut(4).enumerate() {
            let (rgb, alpha) = match header.bit_count {
                32 => {
                    let src = &src_row[x * 4..x * 4 + 4];
                    has_visible_alpha |= src[3] != 0;
                    (
                        [src[2], src[1], src[0]],
                        if use_alpha { src[3] } else { 255 },
                    )
                }
                24 => {
                    let src = &src_row[x * 3..x * 3 + 3];
                    ([src[2], src[1], src[0]], 255)
                }
                bit_count => {
                    let per_byte = 8 / bit_count as usize;
                    let shift = 8 - bit_count as usize * (x % per_byte + 1);
                    let mask = ((1u16 << bit_count) - 1) as u8;
                    let index = (src_row[x / per_byte] >> shift) & mask;
                    (
                        palette.get(index as usize).copied().unwrap_or([0, 0, 0]),
                        255,
                    )
                }
            };
            dst[..3].copy_from_slice(&rgb);
            dst[3] = alpha;
        }
    }
    // アルファを使うと宣言しながら4バイト目がすべて0のDIBは、透明な画像ではなく不透明として扱う。 (pyfltr: allow-comment)
    if use_alpha && !has_visible_alpha {
        for pixel in rgba.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }

    Ok(DecodedImage {
        data: rgba,
        width: header.width,
        height: header.height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(size: u32, width: i32, height: i32, bit_count: u16, compression: u32) -> Vec<u8> {
        let mut data = vec![0u8; size as usize];
        data[0..4].copy_from_slice(&size.to_le_bytes());
        data[4..8].copy_from_slice(&width.to_le_bytes());
        data[8..12].copy_from_slice(&height.to_le_bytes());
        data[12..14].copy_from_slice(&1u16.to_le_bytes());
        data[14..16].copy_from_slice(&bit_count.to_le_bytes());
        data[16..20].copy_from_slice(&compression.to_le_bytes());
        data
    }

    fn set_colors_used(info: &mut [u8], colors: u32) {
        info[32..36].copy_from_slice(&colors.to_le_bytes());
    }

    /// 32bitの1×2画素（上段が赤で4バイト目`top_alpha`、下段が緑で4バイト目`bottom_alpha`）のボトムアップのピクセル列。 (pyfltr: allow-comment)
    fn bits32(top_alpha: u8, bottom_alpha: u8) -> Vec<u8> {
        vec![0, 255, 0, bottom_alpha, 0, 0, 255, top_alpha]
    }

    fn v5_bitfields(alpha_mask: u32) -> Vec<u8> {
        let mut info = header(124, 1, 2, 32, BI_BITFIELDS);
        info[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        info[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        info[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        info[52..56].copy_from_slice(&alpha_mask.to_le_bytes());
        info
    }

    #[test]
    fn converts_24bit_bottom_up_with_row_padding() {
        let info = header(40, 2, 2, 24, BI_RGB);
        #[rustfmt::skip]
        let bits = [
            0, 0, 255,  0, 255, 0,  0, 0,
            255, 0, 0,  255, 255, 255,  0, 0,
        ];
        let image = dib_to_rgba(&info, &bits, UndeclaredAlpha::FourthByte).unwrap();
        assert_eq!((image.width, image.height), (2, 2));
        assert_eq!(
            image.data,
            [
                0, 0, 255, 255, 255, 255, 255, 255, 255, 0, 0, 255, 0, 255, 0, 255
            ]
        );
    }

    #[test]
    fn converts_top_down_rows_in_order() {
        let info = header(40, 1, -2, 32, BI_RGB);
        let image = dib_to_rgba(&info, &bits32(255, 255), UndeclaredAlpha::Opaque).unwrap();
        assert_eq!(image.data, [0, 255, 0, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn reads_palette_after_header_of_any_size() {
        for size in [40u32, 108, 124] {
            let mut info = header(size, 3, 1, 8, BI_RGB);
            set_colors_used(&mut info, 2);
            info.extend_from_slice(&[255, 0, 0, 0, 0, 0, 255, 0]);
            let bits = [1, 0, 1, 0];
            let image = dib_to_rgba(&info, &bits, UndeclaredAlpha::Opaque).unwrap();
            assert_eq!(
                image.data,
                [255, 0, 0, 255, 0, 0, 255, 255, 255, 0, 0, 255],
                "header size {size}"
            );
        }
    }

    #[test]
    fn converts_1bit_and_4bit_indices() {
        let mut info = header(40, 9, 1, 1, BI_RGB);
        info.extend_from_slice(&[0, 0, 0, 0, 255, 255, 255, 0]);
        let bits = [0b1010_0000, 0b1000_0000, 0, 0];
        let image = dib_to_rgba(&info, &bits, UndeclaredAlpha::Opaque).unwrap();
        let values: Vec<u8> = image.data.chunks_exact(4).map(|p| p[0]).collect();
        assert_eq!(values, [255, 0, 255, 0, 0, 0, 0, 0, 255]);

        let mut info = header(40, 3, 1, 4, BI_RGB);
        set_colors_used(&mut info, 3);
        info.extend_from_slice(&[0, 0, 10, 0, 0, 0, 20, 0, 0, 0, 30, 0]);
        let bits = [0x21, 0x00, 0, 0];
        let image = dib_to_rgba(&info, &bits, UndeclaredAlpha::Opaque).unwrap();
        let values: Vec<u8> = image.data.chunks_exact(4).map(|p| p[0]).collect();
        assert_eq!(values, [30, 20, 10]);
    }

    #[test]
    fn rgb32_fourth_byte_follows_policy_and_all_zero_is_opaque() {
        let info = header(40, 1, 2, 32, BI_RGB);
        let translucent = bits32(128, 64);
        let image = dib_to_rgba(&info, &translucent, UndeclaredAlpha::FourthByte).unwrap();
        assert_eq!((image.data[3], image.data[7]), (128, 64));
        let image = dib_to_rgba(&info, &translucent, UndeclaredAlpha::Opaque).unwrap();
        assert_eq!((image.data[3], image.data[7]), (255, 255));
        let zero = bits32(0, 0);
        let image = dib_to_rgba(&info, &zero, UndeclaredAlpha::FourthByte).unwrap();
        assert_eq!(image.data, [255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[test]
    fn v5_header_keeps_colors_and_declared_alpha() {
        let mut packed = v5_bitfields(0xFF00_0000);
        packed.extend_from_slice(&bits32(128, 255));
        let image = packed_dib_to_rgba(&packed, UndeclaredAlpha::Opaque).unwrap();
        assert_eq!(image.data, [255, 0, 0, 128, 0, 255, 0, 255]);

        let mut packed = v5_bitfields(0xFF00_0000);
        packed.extend_from_slice(&bits32(0, 0));
        let image = packed_dib_to_rgba(&packed, UndeclaredAlpha::Opaque).unwrap();
        assert_eq!(image.data, [255, 0, 0, 255, 0, 255, 0, 255]);

        let mut packed = v5_bitfields(0);
        packed.extend_from_slice(&bits32(128, 64));
        let image = packed_dib_to_rgba(&packed, UndeclaredAlpha::Opaque).unwrap();
        assert_eq!((image.data[3], image.data[7]), (255, 255));
    }

    #[test]
    fn packed_pixel_offset_follows_masks_and_color_table() {
        for (compression, masks, declared) in
            [(BI_BITFIELDS, 12, false), (BI_ALPHABITFIELDS, 16, true)]
        {
            let mut packed = header(40, 1, 2, 32, compression);
            packed.extend(std::iter::repeat_n(0xEE, masks));
            packed.extend_from_slice(&bits32(128, 64));
            let image = packed_dib_to_rgba(&packed, UndeclaredAlpha::Opaque).unwrap();
            assert_eq!(&image.data[..3], [255, 0, 0]);
            assert_eq!(image.data[3] == 128, declared);
        }
        let mut packed = header(40, 1, 2, 24, BI_RGB);
        set_colors_used(&mut packed, 1);
        packed.extend_from_slice(&[0xEE; 4]);
        packed.extend_from_slice(&[0, 255, 0, 0, 0, 0, 255, 0]);
        let image = packed_dib_to_rgba(&packed, UndeclaredAlpha::Opaque).unwrap();
        assert_eq!(image.data, [255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[test]
    fn rejects_invalid_dimensions_and_formats() {
        for (width, height, bit_count, compression) in [
            (-1, 1, 24, BI_RGB),
            (0, 1, 24, BI_RGB),
            (1, 0, 24, BI_RGB),
            (i32::MIN, 1, 32, BI_RGB),
            (1, 1, 16, BI_RGB),
            (1, 1, 8, 1),
            (1, 1, 24, BI_BITFIELDS),
        ] {
            let mut packed = header(40, width, height, bit_count, compression);
            packed.extend_from_slice(&[0; 1024]);
            assert!(
                packed_dib_to_rgba(&packed, UndeclaredAlpha::Opaque).is_err(),
                "{width}×{height} {bit_count}bit compression {compression}"
            );
        }
    }

    #[test]
    fn rejects_data_shorter_than_declared() {
        assert!(dib_to_rgba(&[0; 39], &[0; 64], UndeclaredAlpha::Opaque).is_err());
        let truncated_header = header(124, 1, 1, 24, BI_RGB);
        assert!(dib_to_rgba(&truncated_header[..108], &[0; 4], UndeclaredAlpha::Opaque).is_err());

        let info = header(40, 2, 2, 24, BI_RGB);
        assert!(dib_to_rgba(&info, &[0; 15], UndeclaredAlpha::Opaque).is_err());
        assert!(dib_to_rgba(&info, &[0; 16], UndeclaredAlpha::Opaque).is_ok());

        let info = header(40, i32::MAX, i32::MAX, 32, BI_RGB);
        assert!(dib_to_rgba(&info, &[0; 64], UndeclaredAlpha::Opaque).is_err());

        let mut info = header(40, 1, 1, 8, BI_RGB);
        set_colors_used(&mut info, 2);
        info.extend_from_slice(&[0; 4]);
        assert!(dib_to_rgba(&info, &[0; 4], UndeclaredAlpha::Opaque).is_err());
        set_colors_used(&mut info, 257);
        info.extend_from_slice(&[0; 1024]);
        assert!(dib_to_rgba(&info, &[0; 4], UndeclaredAlpha::Opaque).is_err());

        let mut packed = header(40, 1, 1, 24, BI_RGB);
        set_colors_used(&mut packed, u32::MAX);
        packed.extend_from_slice(&[0; 64]);
        assert!(packed_dib_to_rgba(&packed, UndeclaredAlpha::Opaque).is_err());
    }
}
