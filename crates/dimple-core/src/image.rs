use crate::error::ImageError;
use crate::geometry::RectI;

/// Bytes per pixel in the canonical internal format.
pub const BYTES_PER_PIXEL: usize = 4;

/// A tightly-packed, top-down BGRA8 image with premultiplied alpha.
///
/// Screenshot pixels are opaque (`alpha == 255`). Stickers decoded from PNG can
/// retain alpha. Keeping one format avoids converting between capture, drawing,
/// clipboard, and layered-window paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl Bitmap {
    /// Creates a transparent-black bitmap.
    pub fn new(width: u32, height: u32) -> Result<Self, ImageError> {
        let len = byte_len(width, height)?;
        Ok(Self {
            width,
            height,
            data: vec![0; len],
        })
    }

    /// Wraps an existing BGRA8 buffer after validating its dimensions.
    pub fn from_bgra8(width: u32, height: u32, data: Vec<u8>) -> Result<Self, ImageError> {
        let expected = byte_len(width, height)?;
        if data.len() != expected {
            return Err(ImageError::BufferLength {
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Row stride in bytes. Rows are tightly packed; width * 4 is always
    /// aligned for 32-bit pixels.
    pub const fn stride(&self) -> usize {
        self.width as usize * BYTES_PER_PIXEL
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Reads one pixel as `[r, g, b]`; out-of-bounds coordinates return `None`.
    pub fn rgb(&self, x: i32, y: i32) -> Option<[u8; 3]> {
        let width = i32::try_from(self.width).ok()?;
        let height = i32::try_from(self.height).ok()?;
        if x < 0 || y < 0 || x >= width || y >= height {
            return None;
        }
        let offset = y as usize * self.stride() + x as usize * BYTES_PER_PIXEL;
        let pixel = &self.data[offset..offset + BYTES_PER_PIXEL];
        Some([pixel[2], pixel[1], pixel[0]])
    }

    /// Copies a half-open pixel rectangle out of the bitmap.
    pub fn crop(&self, rect: RectI) -> Result<Self, ImageError> {
        let in_bounds = rect.left >= 0
            && rect.top >= 0
            && rect.right <= i32::try_from(self.width).unwrap_or(i32::MAX)
            && rect.bottom <= i32::try_from(self.height).unwrap_or(i32::MAX)
            && rect.width() > 0
            && rect.height() > 0;
        if !in_bounds {
            return Err(ImageError::CropOutOfBounds {
                rect,
                width: self.width,
                height: self.height,
            });
        }

        let width = rect.width() as u32;
        let height = rect.height() as u32;
        let row_bytes = width as usize * BYTES_PER_PIXEL;
        let mut data = Vec::with_capacity(byte_len(width, height)?);
        for y in rect.top..rect.bottom {
            let start = y as usize * self.stride() + rect.left as usize * BYTES_PER_PIXEL;
            data.extend_from_slice(&self.data[start..start + row_bytes]);
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }
}

/// Computes the byte length of a tightly-packed BGRA8 image.
pub fn byte_len(width: u32, height: u32) -> Result<usize, ImageError> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or(ImageError::TooLarge { width, height })?;
    pixels
        .checked_mul(BYTES_PER_PIXEL)
        .ok_or(ImageError::TooLarge { width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_allocates_zeroed_rows() {
        let image = Bitmap::new(3, 2).expect("valid size");
        assert_eq!(image.stride(), 12);
        assert_eq!(image.data().len(), 24);
        assert!(image.data().iter().all(|byte| *byte == 0));
    }

    #[test]
    fn from_bgra8_rejects_wrong_length() {
        let err = Bitmap::from_bgra8(2, 2, vec![0; 15]).unwrap_err();
        assert_eq!(
            err,
            ImageError::BufferLength {
                expected: 16,
                actual: 15
            }
        );
    }

    #[test]
    fn empty_images_are_reported() {
        let image = Bitmap::new(0, 5).expect("zero width is valid");
        assert!(image.is_empty());
        assert_eq!(image.data().len(), 0);
    }

    #[test]
    fn rgb_reads_bgra_pixels_and_rejects_out_of_bounds() {
        let image = Bitmap::from_bgra8(
            2,
            2,
            vec![
                10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
            ],
        )
        .expect("valid size");
        assert_eq!(image.rgb(0, 0), Some([30, 20, 10]));
        assert_eq!(image.rgb(1, 0), Some([60, 50, 40]));
        assert_eq!(image.rgb(0, 1), Some([90, 80, 70]));
        assert_eq!(image.rgb(1, 1), Some([120, 110, 100]));
        assert_eq!(image.rgb(-1, 0), None);
        assert_eq!(image.rgb(2, 1), None);
        assert_eq!(image.rgb(0, 2), None);
    }

    #[test]
    fn crop_copies_the_requested_subrectangle() {
        let mut image = Bitmap::new(4, 3).expect("valid size");
        for (index, pixel) in image
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            pixel[0] = index as u8;
            pixel[1] = 10;
            pixel[2] = 20;
            pixel[3] = 255;
        }

        let cropped = image.crop(RectI::new(1, 1, 3, 3)).expect("inside bounds");
        assert_eq!(cropped.width(), 2);
        assert_eq!(cropped.height(), 2);
        assert_eq!(&cropped.data()[0..4], &[5, 10, 20, 255]);
        assert_eq!(&cropped.data()[4..8], &[6, 10, 20, 255]);
        assert_eq!(&cropped.data()[8..12], &[9, 10, 20, 255]);
        assert_eq!(&cropped.data()[12..16], &[10, 10, 20, 255]);

        assert!(matches!(
            image.crop(RectI::new(3, 0, 5, 1)),
            Err(ImageError::CropOutOfBounds { .. })
        ));
        assert!(matches!(
            image.crop(RectI::new(0, 0, 0, 1)),
            Err(ImageError::CropOutOfBounds { .. })
        ));
    }
}
