use crate::SIDE;
use image::{DynamicImage, Rgb, RgbImage};

// Use image::thumbnail's f32 box boundaries, including its rounding on very wide images.
// Callers use the general interpolation path when either dimension is smaller than SIDE.
fn bounds(index: u32, size: u32) -> std::ops::Range<usize> {
    let step = size as f32 / SIDE as f32;
    let left = index as f32 * step;
    (left.ceil() as u32).min(size - 1) as usize..((left + step).ceil() as u32).min(size) as usize
}

pub fn reduce<const N: usize>(data: &[u8], width: u32, height: u32) -> DynamicImage {
    let stride = width as usize * N;
    let columns: [_; SIDE as usize] = std::array::from_fn(|x| bounds(x as u32, width));
    let mut out = RgbImage::new(SIDE, SIDE);
    for y in 0..SIDE {
        let rows = bounds(y, height);
        let (top, bottom) = (rows.start, rows.end);
        let mut sums = [[0u64; 3]; SIDE as usize];
        for row in data[top * stride..bottom * stride].chunks_exact(stride) {
            for (x, total) in sums.iter_mut().enumerate() {
                let pixels = &row[columns[x].start * N..columns[x].end * N];
                let mut partial = [0u64; 3];
                for p in pixels.as_chunks::<N>().0 {
                    for c in 0..3 {
                        let v = u32::from(p[c]);
                        let channel = if N == 4 {
                            // Composite each sample on white before accumulating its box.
                            255 - ((255 - v) * u32::from(p[3]) + 127) / 255
                        } else {
                            v
                        };
                        partial[c] += u64::from(channel);
                    }
                }
                for (sum, add) in total.iter_mut().zip(partial) {
                    *sum += add;
                }
            }
        }
        for (x, total) in sums.into_iter().enumerate() {
            let count = (columns[x].len() * (bottom - top)) as u64;
            out.put_pixel(
                x as u32,
                y,
                Rgb(total.map(|s| ((s + count / 2) / count) as u8)),
            );
        }
    }
    DynamicImage::ImageRgb8(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Fingerprint;
    use image::{Rgba, RgbaImage};

    #[test]
    fn box_sums_match_reference_for_uneven_sizes_and_transparency() {
        for (w, h) in [(32, 32), (33, 47), (95, 132), (1001, 701)] {
            let rgba = RgbaImage::from_fn(w, h, |x, y| {
                Rgba([x as u8, (3 * y) as u8, (x ^ y) as u8, (x * y) as u8])
            });
            let rgb = DynamicImage::ImageRgba8(rgba.clone()).into_rgb8();
            for (original, optimized) in [
                (
                    DynamicImage::ImageRgb8(rgb.clone()),
                    reduce::<3>(&rgb, w, h),
                ),
                (
                    DynamicImage::ImageRgba8(rgba.clone()),
                    reduce::<4>(&rgba, w, h),
                ),
            ] {
                assert_eq!(
                    optimized.into_rgb8(),
                    Fingerprint::general_thumbnail(original).into_rgb8()
                );
            }
        }
    }
}
