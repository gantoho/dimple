//! CPU-only downsampling and Gaussian blur for backdrop snapshots.

use dimple_core::Bitmap;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::core::Error;

use crate::error::RenderError;

/// Bounds the kernel span so a degenerate large sigma cannot block a worker.
const MAX_BLUR_RADIUS: i32 = 64;

/// Downsamples an opaque BGRA bitmap to fit `max_dimension` and applies a
/// separable Gaussian blur. `sigma` is in source pixels; the result is the
/// small blurred bitmap used as a cached backdrop.
pub fn gaussian_blur_downsampled(
    image: &Bitmap,
    sigma: f32,
    max_dimension: u32,
) -> Result<Bitmap, RenderError> {
    if image.is_empty() {
        return Err(RenderError::InvalidDimensions {
            width: image.width(),
            height: image.height(),
        });
    }
    if max_dimension == 0 {
        return Err(RenderError::api(
            "gaussian_blur_downsampled(max_dimension)",
            Error::new(E_INVALIDARG, "max dimension must be positive"),
        ));
    }
    if !sigma.is_finite() || sigma <= 0.0 {
        return Err(RenderError::api(
            "gaussian_blur_downsampled(sigma)",
            Error::new(E_INVALIDARG, "sigma must be finite and positive"),
        ));
    }

    let max_side = image.width().max(image.height());
    let factor = max_side.div_ceil(max_dimension).max(1);
    let target_width = image.width().div_ceil(factor).max(1);
    let target_height = image.height().div_ceil(factor).max(1);
    let downsampled = downsample_box(image, target_width, target_height, factor);
    let blurred = blur_separable(
        &downsampled,
        target_width,
        target_height,
        (sigma / factor as f32).max(0.1),
    );
    Bitmap::from_bgra8(target_width, target_height, blurred).map_err(|_| {
        RenderError::InvalidDimensions {
            width: target_width,
            height: target_height,
        }
    })
}

fn downsample_box(image: &Bitmap, width: u32, height: u32, factor: u32) -> Vec<[f32; 4]> {
    let source_width = image.width() as usize;
    let source_height = image.height() as usize;
    let stride = factor as usize;
    let target_width = width as usize;
    let target_height = height as usize;
    let data = image.data();
    let mut output = Vec::with_capacity(target_width.saturating_mul(target_height));
    for ty in 0..target_height {
        let y0 = ty.saturating_mul(stride);
        let y1 = y0.saturating_add(stride).min(source_height);
        for tx in 0..target_width {
            let x0 = tx.saturating_mul(stride);
            let x1 = x0.saturating_add(stride).min(source_width);
            let mut sums = [0f64; 4];
            let mut count = 0u64;
            for sy in y0..y1 {
                let row = sy * source_width;
                for sx in x0..x1 {
                    let index = (row + sx) * 4;
                    let Some(pixel) = data.get(index..index + 4) else {
                        continue;
                    };
                    for (channel, sum) in sums.iter_mut().enumerate() {
                        *sum += f64::from(pixel[channel]);
                    }
                    count += 1;
                }
            }
            let scale = if count == 0 { 0.0 } else { 1.0 / count as f64 };
            output.push([
                (sums[0] * scale) as f32,
                (sums[1] * scale) as f32,
                (sums[2] * scale) as f32,
                (sums[3] * scale) as f32,
            ]);
        }
    }
    output
}

fn blur_separable(pixels: &[[f32; 4]], width: u32, height: u32, sigma: f32) -> Vec<u8> {
    let width = width as usize;
    let height = height as usize;
    let sigma = f64::from(sigma.max(0.1));
    let radius = ((sigma * 3.0).ceil() as i32).clamp(0, MAX_BLUR_RADIUS);
    let mut kernel = Vec::with_capacity((radius * 2 + 1) as usize);
    let mut weight_sum = 0f64;
    for offset in -radius..=radius {
        let x = f64::from(offset);
        let weight = (-(x * x) / (2.0 * sigma * sigma)).exp();
        kernel.push(weight);
        weight_sum += weight;
    }
    for weight in &mut kernel {
        *weight /= weight_sum;
    }

    let mut horizontal = vec![[0f32; 4]; width * height];
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0f64; 4];
            for (index, &weight) in kernel.iter().enumerate() {
                let offset = index as isize - radius as isize;
                let sx = (x as isize + offset).clamp(0, width as isize - 1) as usize;
                let pixel = pixels[y * width + sx];
                for channel in 0..4 {
                    acc[channel] += f64::from(pixel[channel]) * weight;
                }
            }
            horizontal[y * width + x] =
                [acc[0] as f32, acc[1] as f32, acc[2] as f32, acc[3] as f32];
        }
    }

    let mut output = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0f64; 4];
            for (index, &weight) in kernel.iter().enumerate() {
                let offset = index as isize - radius as isize;
                let sy = (y as isize + offset).clamp(0, height as isize - 1) as usize;
                let pixel = horizontal[sy * width + x];
                for channel in 0..4 {
                    acc[channel] += f64::from(pixel[channel]) * weight;
                }
            }
            let alpha = quantize(acc[3]);
            let blue = quantize(acc[0]).min(alpha);
            let green = quantize(acc[1]).min(alpha);
            let red = quantize(acc[2]).min(alpha);
            output.extend_from_slice(&[blue, green, red, alpha]);
        }
    }
    output
}

fn quantize(value: f64) -> u8 {
    (value + 0.5).clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: u32, height: u32, pixel: [u8; 4]) -> Bitmap {
        Bitmap::from_bgra8(width, height, pixel.repeat((width * height) as usize))
            .expect("valid solid bitmap")
    }

    #[test]
    fn blur_downsample_preserves_uniform_color() {
        let image = solid(8, 8, [10, 20, 30, 255]);
        let blurred = gaussian_blur_downsampled(&image, 2.0, 4).expect("blur");
        assert_eq!((blurred.width(), blurred.height()), (4, 4));
        assert!(
            blurred
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [10, 20, 30, 255])
        );
    }

    #[test]
    fn blur_spreads_an_impulse_symmetrically() {
        let mut data = vec![0u8; 9 * 9 * 4];
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        let center = (4 * 9 + 4) * 4;
        data[center..center + 4].copy_from_slice(&[255, 255, 255, 255]);
        let image = Bitmap::from_bgra8(9, 9, data).expect("impulse bitmap");
        let blurred = gaussian_blur_downsampled(&image, 1.5, 9).expect("blur");
        assert_eq!((blurred.width(), blurred.height()), (9, 9));
        let pixel = |x: usize, y: usize| {
            let index = (y * 9 + x) * 4;
            [
                blurred.data()[index],
                blurred.data()[index + 1],
                blurred.data()[index + 2],
                blurred.data()[index + 3],
            ]
        };
        let middle = pixel(4, 4);
        let left = pixel(3, 4);
        let right = pixel(5, 4);
        let above = pixel(4, 3);
        let below = pixel(4, 5);
        assert!(middle[0] > left[0] && left[0] > 0);
        assert_eq!(left, right);
        assert_eq!(above, below);
        assert_eq!(pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(middle[3], 255);
    }

    #[test]
    fn blur_downsample_keeps_target_dimensions_within_limit() {
        let image = solid(100, 50, [90, 60, 30, 255]);
        let blurred = gaussian_blur_downsampled(&image, 4.0, 16).expect("blur");
        assert!(blurred.width() <= 16 && blurred.height() <= 16);
        assert_eq!((blurred.width(), blurred.height()), (15, 8));
    }

    #[test]
    fn blur_rejects_invalid_inputs() {
        let valid = solid(2, 2, [0, 0, 0, 255]);
        assert!(gaussian_blur_downsampled(&valid, 0.0, 8).is_err());
        assert!(gaussian_blur_downsampled(&valid, -1.0, 8).is_err());
        assert!(gaussian_blur_downsampled(&valid, f32::NAN, 8).is_err());
        assert!(gaussian_blur_downsampled(&valid, 1.0, 0).is_err());
        let empty = Bitmap::new(0, 0).expect("empty bitmap");
        assert!(gaussian_blur_downsampled(&empty, 1.0, 8).is_err());
    }
}
