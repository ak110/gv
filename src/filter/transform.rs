use std::borrow::Cow;

use anyhow::{Context as _, Result};

use crate::image::DecodedImage;
use crate::selection::PixelRect;

fn crop_byte_offset(width: usize, x: usize, y: usize) -> usize {
    (y * width + x) * 4
}

pub fn crop(image: &DecodedImage, rect: &PixelRect) -> DecodedImage {
    let rect = rect.clamped(image.width, image.height);
    if !rect.is_valid() {
        return DecodedImage {
            data: image.data.clone(),
            width: image.width,
            height: image.height,
        };
    }

    let src_w = image.width as usize;
    let dst_w = rect.width as usize;
    let dst_h = rect.height as usize;
    let mut data = Vec::with_capacity(crop_byte_offset(dst_w, 0, dst_h));

    for row in 0..dst_h {
        let src_y = rect.y as usize + row;
        let src_offset = crop_byte_offset(src_w, rect.x as usize, src_y);
        let src_end = src_offset + dst_w * 4;
        data.extend_from_slice(&image.data[src_offset..src_end]);
    }

    DecodedImage {
        data,
        width: rect.width as u32,
        height: rect.height as u32,
    }
}

pub fn output_image(image: &DecodedImage, selection: Option<PixelRect>) -> Cow<'_, DecodedImage> {
    match selection {
        Some(rect) => Cow::Owned(crop(image, &rect)),
        None => Cow::Borrowed(image),
    }
}

pub fn flip_horizontal(image: &DecodedImage) -> DecodedImage {
    let w = image.width as usize;
    let h = image.height as usize;
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let dst = (y * w + (w - 1 - x)) * 4;
            data[dst..dst + 4].copy_from_slice(&image.data[src..src + 4]);
        }
    }
    DecodedImage {
        data,
        width: image.width,
        height: image.height,
    }
}

pub fn flip_vertical(image: &DecodedImage) -> DecodedImage {
    let w = image.width as usize;
    let h = image.height as usize;
    let row_bytes = w * 4;
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        let src_start = y * row_bytes;
        let dst_start = (h - 1 - y) * row_bytes;
        data[dst_start..dst_start + row_bytes]
            .copy_from_slice(&image.data[src_start..src_start + row_bytes]);
    }
    DecodedImage {
        data,
        width: image.width,
        height: image.height,
    }
}

pub fn rotate_90(image: &DecodedImage) -> DecodedImage {
    let w = image.width as usize;
    let h = image.height as usize;
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let dst = (x * h + (h - 1 - y)) * 4;
            data[dst..dst + 4].copy_from_slice(&image.data[src..src + 4]);
        }
    }
    DecodedImage {
        data,
        width: image.height,
        height: image.width,
    }
}

pub fn rotate_180(image: &DecodedImage) -> DecodedImage {
    let total = image.data.len();
    let mut data = vec![0u8; total];
    let pixel_count = total / 4;
    for i in 0..pixel_count {
        let src = i * 4;
        let dst = (pixel_count - 1 - i) * 4;
        data[dst..dst + 4].copy_from_slice(&image.data[src..src + 4]);
    }
    DecodedImage {
        data,
        width: image.width,
        height: image.height,
    }
}

pub fn rotate_270(image: &DecodedImage) -> DecodedImage {
    let w = image.width as usize;
    let h = image.height as usize;
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let dst = ((w - 1 - x) * h + y) * 4;
            data[dst..dst + 4].copy_from_slice(&image.data[src..src + 4]);
        }
    }
    DecodedImage {
        data,
        width: image.height,
        height: image.width,
    }
}

fn rotation_byte_offset(width: u32, x: u32, y: u32) -> usize {
    crop_byte_offset(width as usize, x as usize, y as usize)
}

pub fn rotate_arbitrary(image: &DecodedImage, degrees: f64) -> Result<DecodedImage> {
    match degrees.rem_euclid(360.0) {
        0.0 => return Ok(image.clone()),
        90.0 => return Ok(rotate_90(image)),
        180.0 => return Ok(rotate_180(image)),
        270.0 => return Ok(rotate_270(image)),
        _ => {}
    }
    let rad = degrees.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();
    let w = image.width as f64;
    let h = image.height as f64;

    let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)];
    let (mut min_x, mut min_y) = (f64::MAX, f64::MAX);
    let (mut max_x, mut max_y) = (f64::MIN, f64::MIN);
    for (cx, cy) in &corners {
        let rx = cx * cos - cy * sin;
        let ry = cx * sin + cy * cos;
        min_x = min_x.min(rx);
        min_y = min_y.min(ry);
        max_x = max_x.max(rx);
        max_y = max_y.max(ry);
    }

    let new_w = (max_x - min_x).ceil() as u32;
    let new_h = (max_y - min_y).ceil() as u32;
    if new_w == 0 || new_h == 0 {
        return Ok(DecodedImage {
            data: image.data.clone(),
            width: image.width,
            height: image.height,
        });
    }

    let src_w = image.width as usize;
    let len = rotation_byte_offset(new_w, 0, new_h);
    let mut data = Vec::new();
    data.try_reserve_exact(len)
        .context("回転後の画像用メモリーを確保できません")?;
    data.resize(len, 0u8);

    let cos_inv = cos;
    let sin_inv = -sin;
    for dy in 0..new_h {
        for dx in 0..new_w {
            let rx = dx as f64 + min_x;
            let ry = dy as f64 + min_y;
            let sx = rx * cos_inv - ry * sin_inv;
            let sy = rx * sin_inv + ry * cos_inv;

            let sx_floor = sx.floor();
            let sy_floor = sy.floor();
            let fx = sx - sx_floor;
            let fy = sy - sy_floor;
            let ix = sx_floor as i32;
            let iy = sy_floor as i32;

            if ix < 0 || iy < 0 || ix >= image.width as i32 || iy >= image.height as i32 {
                continue;
            }
            let next_x = (ix + 1).min(image.width as i32 - 1);
            let next_y = (iy + 1).min(image.height as i32 - 1);

            let dst = rotation_byte_offset(new_w, dx, dy);
            for ch in 0..4 {
                let get = |x: i32, y: i32| -> f64 {
                    image.data[(y as usize * src_w + x as usize) * 4 + ch] as f64
                };
                let v00 = get(ix, iy);
                let v10 = get(next_x, iy);
                let v01 = get(ix, next_y);
                let v11 = get(next_x, next_y);
                let v = v00 * (1.0 - fx) * (1.0 - fy)
                    + v10 * fx * (1.0 - fy)
                    + v01 * (1.0 - fx) * fy
                    + v11 * fx * fy;
                data[dst + ch] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    Ok(DecodedImage {
        data,
        width: new_w,
        height: new_h,
    })
}

pub fn resize(image: &DecodedImage, new_width: u32, new_height: u32) -> Result<DecodedImage> {
    if new_width == 0 || new_height == 0 {
        return Ok(DecodedImage {
            data: image.data.clone(),
            width: image.width,
            height: image.height,
        });
    }
    use fast_image_resize as fr;
    let src_image =
        fr::images::ImageRef::new(image.width, image.height, &image.data, fr::PixelType::U8x4)
            .context("リサイズ用ソース画像の作成に失敗")?;
    let mut dst_image = fr::images::Image::new(new_width, new_height, fr::PixelType::U8x4);
    let options =
        fr::ResizeOptions::new().resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Lanczos3));
    let mut resizer = fr::Resizer::new();
    resizer
        .resize(&src_image, &mut dst_image, &options)
        .context("画像リサイズに失敗")?;
    Ok(DecodedImage {
        data: dst_image.into_vec(),
        width: new_width,
        height: new_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_basic() {
        let img = DecodedImage {
            data: [30, 60, 90, 128].repeat(16),
            width: 4,
            height: 4,
        };
        let resized = resize(&img, 2, 2).expect("resize");
        assert_eq!(resized.width, 2);
        assert_eq!(resized.height, 2);
        assert_eq!(resized.data, [30, 60, 90, 128].repeat(4));
    }
}

#[cfg(test)]
mod exhaustive;
