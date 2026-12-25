//! Image encoding that is not tied to a GPU render target.

use std::ffi::c_void;

use dimple_core::Bitmap;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapEncoderNoCache, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::Error;

use crate::error::{RenderError, RenderResultExt};

/// WIC must materialize the decoded source before scaling it down. Reject
/// decompression bombs before creating the scaler or allocating target pixels.
const MAX_DECODED_SOURCE_PIXELS: u64 = 64_000_000;

fn check_source_pixel_budget(width: u32, height: u32) -> Result<(), RenderError> {
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_DECODED_SOURCE_PIXELS {
        return Err(RenderError::InvalidDimensions { width, height });
    }
    Ok(())
}

/// Encodes an image to PNG using WIC and an in-memory stream.
///
/// The calling thread must have COM initialized. PNG stores straight alpha,
/// while the canonical Dimple bitmap is premultiplied, so partially transparent
/// pixels are converted back to straight alpha before encoding.
pub fn encode_png(image: &Bitmap) -> Result<Vec<u8>, RenderError> {
    if image.is_empty() {
        return Err(RenderError::InvalidDimensions {
            width: image.width(),
            height: image.height(),
        });
    }

    // SAFETY: SHCreateMemStream returns a new in-memory IStream or null. The
    // stream receives data written by the WIC encoder below.
    let stream = unsafe { SHCreateMemStream(None) }.ok_or_else(|| {
        RenderError::api(
            "SHCreateMemStream",
            Error::from_hresult(windows::Win32::Foundation::E_OUTOFMEMORY),
        )
    })?;
    // SAFETY: COM is initialized by the caller; WIC's in-proc factory is
    // requested without an outer object.
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .context("CoCreateInstance(WICImagingFactory)")?;
    // SAFETY: The PNG container GUID is static and no vendor GUID is needed.
    let encoder = unsafe { factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()) }
        .context("IWICImagingFactory::CreateEncoder(PNG)")?;
    // SAFETY: The encoder owns a reference to the stream for its lifetime.
    unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }
        .context("IWICBitmapEncoder::Initialize")?;

    let mut frame = None;
    // SAFETY: The output slot is valid and the encoder accepts null options.
    unsafe { encoder.CreateNewFrame(&mut frame, std::ptr::null_mut()) }
        .context("IWICBitmapEncoder::CreateNewFrame")?;
    let frame = frame.ok_or_else(|| {
        RenderError::api(
            "IWICBitmapEncoder::CreateNewFrame",
            Error::new(E_FAIL, "no frame encoder was returned"),
        )
    })?;
    // SAFETY: No property bag is required for a plain PNG frame.
    unsafe { frame.Initialize(None) }.context("IWICBitmapFrameEncode::Initialize")?;
    // SAFETY: Dimensions are validated as non-zero above.
    unsafe { frame.SetSize(image.width(), image.height()) }
        .context("IWICBitmapFrameEncode::SetSize")?;
    let mut pixel_format = GUID_WICPixelFormat32bppBGRA;
    // SAFETY: The encoder may adjust the requested format through this pointer.
    unsafe { frame.SetPixelFormat(&mut pixel_format) }
        .context("IWICBitmapFrameEncode::SetPixelFormat")?;
    let stride = u32::try_from(image.stride()).map_err(|_| RenderError::InvalidDimensions {
        width: image.width(),
        height: image.height(),
    })?;
    let straight;
    let pixels = if image.data().as_chunks::<4>().0.iter().any(|p| p[3] != 255) {
        let mut converted = image.data().to_vec();
        for pixel in converted.as_chunks_mut::<4>().0 {
            let alpha = pixel[3] as u32;
            if alpha == 255 {
                continue;
            }
            if alpha == 0 {
                pixel[0] = 0;
                pixel[1] = 0;
                pixel[2] = 0;
                continue;
            }
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
        straight = converted;
        straight.as_slice()
    } else {
        image.data()
    };
    // SAFETY: The pixel buffer has exactly height * stride bytes.
    unsafe { frame.WritePixels(image.height(), stride, pixels) }
        .context("IWICBitmapFrameEncode::WritePixels")?;
    // SAFETY: This completes the frame and then the container.
    unsafe { frame.Commit() }.context("IWICBitmapFrameEncode::Commit")?;
    // SAFETY: Commit flushes the encoded PNG bytes into the stream.
    unsafe { encoder.Commit() }.context("IWICBitmapEncoder::Commit")?;

    let mut size = 0u64;
    // SAFETY: The stream is live and the output pointer is valid.
    unsafe { stream.Seek(0, STREAM_SEEK_END, Some(&mut size)) }.context("IStream::Seek(end)")?;
    // SAFETY: The seek origin is valid.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.context("IStream::Seek(start)")?;

    let length = usize::try_from(size).map_err(|_| RenderError::InvalidDimensions {
        width: image.width(),
        height: image.height(),
    })?;
    let mut bytes = vec![0u8; length];
    let mut read = 0u32;
    // SAFETY: The destination buffer has `length` bytes. The length parameter
    // is bounded by u32 because the stream is an in-memory PNG for one image.
    let read_result = unsafe {
        stream.Read(
            bytes.as_mut_ptr().cast::<c_void>(),
            u32::try_from(length).unwrap_or(u32::MAX),
            Some(&mut read),
        )
    };
    read_result.ok().context("IStream::Read")?;
    bytes.truncate(read as usize);
    if bytes.is_empty() {
        return Err(RenderError::api(
            "IStream::Read",
            Error::new(E_FAIL, "WIC produced no PNG bytes"),
        ));
    }
    Ok(bytes)
}

/// Decodes a PNG using WIC into a premultiplied BGRA bitmap.
///
/// When `max_dimension` is non-zero and either source side is larger, the
/// image is scaled down with a high-quality cubic filter while keeping its
/// aspect ratio. The calling thread must have COM initialized.
pub fn decode_png_scaled(bytes: &[u8], max_dimension: u32) -> Result<Bitmap, RenderError> {
    if bytes.is_empty() {
        return Err(RenderError::api(
            "decode_png",
            Error::new(E_FAIL, "empty PNG input"),
        ));
    }
    // SAFETY: SHCreateMemStream copies the input slice into a new in-memory
    // stream that WIC reads from below.
    let stream = unsafe { SHCreateMemStream(Some(bytes)) }.ok_or_else(|| {
        RenderError::api(
            "SHCreateMemStream",
            Error::new(windows::Win32::Foundation::E_OUTOFMEMORY, "no stream"),
        )
    })?;
    // SAFETY: COM is initialized by the caller; WIC's in-proc factory is
    // requested without an outer object.
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .context("CoCreateInstance(WICImagingFactory)")?;
    // SAFETY: The stream is live and no vendor GUID is needed for PNG.
    let decoder = unsafe {
        factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
    }
    .context("IWICImagingFactory::CreateDecoderFromStream")?;
    // SAFETY: The embedded PNG has at least one frame; frame 0 is the image.
    let frame = unsafe { decoder.GetFrame(0) }.context("IWICBitmapDecoder::GetFrame(0)")?;
    let (mut source_width, mut source_height) = (0u32, 0u32);
    // SAFETY: Both pointers are valid out-parameters for GetSize.
    unsafe { frame.GetSize(&mut source_width, &mut source_height) }
        .context("IWICBitmapFrameDecode::GetSize")?;
    check_source_pixel_budget(source_width, source_height)?;
    let (target_width, target_height) = fit_dimensions(source_width, source_height, max_dimension);
    if target_width == 0 || target_height == 0 {
        return Err(RenderError::InvalidDimensions {
            width: target_width,
            height: target_height,
        });
    }

    // SAFETY: The source frame and target dimensions are validated above.
    let scaler = unsafe { factory.CreateBitmapScaler() }.context("CreateBitmapScaler")?;
    // SAFETY: The scaler owns a reference to the frame for its lifetime.
    unsafe {
        scaler.Initialize(
            &frame,
            target_width,
            target_height,
            WICBitmapInterpolationModeHighQualityCubic,
        )
    }
    .context("IWICBitmapScaler::Initialize")?;
    // SAFETY: The scaler is live and the output format GUID is static.
    let converter = unsafe { factory.CreateFormatConverter() }.context("CreateFormatConverter")?;
    // SAFETY: The scaler stays alive while the converter holds a reference.
    unsafe {
        converter.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }
    .context("IWICFormatConverter::Initialize(PBGRA)")?;

    let stride = target_width
        .checked_mul(4)
        .ok_or(RenderError::InvalidDimensions {
            width: target_width,
            height: target_height,
        })?;
    let byte_len = usize::try_from(stride)
        .ok()
        .and_then(|stride| {
            usize::try_from(target_height)
                .ok()
                .and_then(|height| stride.checked_mul(height))
        })
        .ok_or(RenderError::InvalidDimensions {
            width: target_width,
            height: target_height,
        })?;
    let mut pixels = vec![0u8; byte_len];
    // SAFETY: The buffer length matches stride * height for the converted image.
    unsafe { converter.CopyPixels(std::ptr::null(), stride, &mut pixels) }
        .context("IWICBitmapSource::CopyPixels(PBGRA)")?;
    Bitmap::from_bgra8(target_width, target_height, pixels).map_err(|_| {
        RenderError::InvalidDimensions {
            width: target_width,
            height: target_height,
        }
    })
}

/// Decodes an uncompressed DIB (`BITMAPINFOHEADER` and later headers) into a
/// premultiplied BGRA bitmap. Supports 24-bit BI_RGB and 32-bit BI_RGB or
/// BI_BITFIELDS payloads in either row orientation.
pub fn decode_dib(bytes: &[u8]) -> Result<Bitmap, RenderError> {
    let invalid = || RenderError::api("decode_dib", Error::new(E_FAIL, "invalid DIB payload"));
    if bytes.len() < 40 {
        return Err(invalid());
    }
    let u32_at = |offset: usize| -> Option<u32> {
        bytes
            .get(offset..offset + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let i32_at = |offset: usize| -> Option<i32> { u32_at(offset).map(|v| v as i32) };
    let header_size = u32_at(0).ok_or_else(invalid)? as usize;
    if header_size < 40 || header_size > bytes.len() {
        return Err(invalid());
    }
    let header_width = i32_at(4).ok_or_else(invalid)?;
    let raw_height = i32_at(8).ok_or_else(invalid)?;
    let planes = u16::from_le_bytes(bytes[12..14].try_into().map_err(|_| invalid())?);
    let bit_count = u16::from_le_bytes(bytes[14..16].try_into().map_err(|_| invalid())?);
    let compression = u32_at(16).ok_or_else(invalid)?;
    if header_width <= 0 || raw_height == 0 || raw_height == i32::MIN || planes != 1 {
        return Err(invalid());
    }
    let width = u32::try_from(header_width).map_err(|_| invalid())?;
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs();
    check_source_pixel_budget(width, height)?;
    if bit_count != 24 && bit_count != 32 {
        return Err(invalid());
    }
    const BI_RGB: u32 = 0;
    const BI_BITFIELDS: u32 = 3;
    if compression != BI_RGB && compression != BI_BITFIELDS {
        return Err(invalid());
    }

    let mut red_mask = 0x00FF_0000u32;
    let mut green_mask = 0x0000_FF00u32;
    let mut blue_mask = 0x0000_00FFu32;
    let mut alpha_mask = 0u32;
    let mut pixel_offset = header_size;
    if bit_count == 32 {
        match compression {
            BI_RGB => {
                if header_size >= 108 {
                    let declared_alpha = u32_at(52).unwrap_or(0);
                    if declared_alpha != 0 {
                        alpha_mask = declared_alpha;
                    }
                }
            }
            BI_BITFIELDS => {
                if header_size >= 56 {
                    red_mask = u32_at(40).ok_or_else(invalid)?;
                    green_mask = u32_at(44).ok_or_else(invalid)?;
                    blue_mask = u32_at(48).ok_or_else(invalid)?;
                    alpha_mask = u32_at(52).ok_or_else(invalid)?;
                } else if header_size == 40 {
                    if bytes.len() < 52 {
                        return Err(invalid());
                    }
                    red_mask = u32_at(40).ok_or_else(invalid)?;
                    green_mask = u32_at(44).ok_or_else(invalid)?;
                    blue_mask = u32_at(48).ok_or_else(invalid)?;
                    let row_bits = width as usize * 32;
                    let min_pixels = row_bits.div_ceil(32) * 4 * height as usize;
                    if let (Some(candidate), true) = (
                        u32_at(52),
                        bytes
                            .len()
                            .checked_sub(56)
                            .is_some_and(|remaining| remaining >= min_pixels),
                    ) {
                        pixel_offset = 56;
                        alpha_mask = candidate;
                    } else {
                        pixel_offset = 52;
                    }
                } else {
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
    }
    if red_mask == 0 || green_mask == 0 || blue_mask == 0 {
        return Err(invalid());
    }

    let bytes_per_pixel = usize::from(bit_count / 8);
    let row_bits = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(usize::from(bit_count)))
        .ok_or_else(invalid)?;
    let row_stride = row_bits.div_ceil(32) * 4;
    let data_len = row_stride
        .checked_mul(height as usize)
        .ok_or_else(invalid)?;
    let pixel_end = pixel_offset.checked_add(data_len).ok_or_else(invalid)?;
    let pixels = bytes.get(pixel_offset..pixel_end).ok_or_else(invalid)?;

    let mut output = vec![0u8; (width as usize) * (height as usize) * 4];
    let extract = |value: u32, mask: u32| -> u8 {
        if mask == 0 {
            return 0;
        }
        let shift = mask.trailing_zeros();
        let max = mask >> shift;
        let masked = (value >> shift) & max;
        ((u64::from(masked) * 255 + u64::from(max) / 2) / u64::from(max)) as u8
    };
    for y in 0..height as usize {
        let source_y = if top_down { y } else { height as usize - 1 - y };
        let row = &pixels[source_y * row_stride..source_y * row_stride + row_stride];
        for x in 0..width as usize {
            let pixel = &row[x * bytes_per_pixel..x * bytes_per_pixel + bytes_per_pixel];
            let (blue, green, red, alpha) = if bit_count == 32 {
                let value = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]]);
                let alpha = if alpha_mask != 0 {
                    extract(value, alpha_mask)
                } else {
                    255
                };
                (
                    extract(value, blue_mask),
                    extract(value, green_mask),
                    extract(value, red_mask),
                    alpha,
                )
            } else {
                (pixel[0], pixel[1], pixel[2], 255u8)
            };
            let a = u32::from(alpha);
            let premultiply = |channel: u8| -> u8 {
                if a == 255 {
                    channel
                } else {
                    ((u32::from(channel) * a + 127) / 255) as u8
                }
            };
            let target = (y * width as usize + x) * 4;
            output[target] = premultiply(blue);
            output[target + 1] = premultiply(green);
            output[target + 2] = premultiply(red);
            output[target + 3] = alpha;
        }
    }
    Bitmap::from_bgra8(width, height, output)
        .map_err(|_| RenderError::InvalidDimensions { width, height })
}

/// Resamples a bitmap to an exact target size with WIC's high-quality cubic
/// scaler. The target uses the same premultiplied BGRA format.
pub fn scale_bitmap(image: &Bitmap, width: u32, height: u32) -> Result<Bitmap, RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidDimensions { width, height });
    }
    if image.width() == width && image.height() == height {
        return Ok(image.clone());
    }
    // SAFETY: COM is initialized by the caller.
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .context("CoCreateInstance(WICImagingFactory)")?;
    let stride = u32::try_from(image.stride()).map_err(|_| RenderError::InvalidDimensions {
        width: image.width(),
        height: image.height(),
    })?;
    // SAFETY: The dimensions and stride match the source buffer.
    let source = unsafe {
        factory.CreateBitmapFromMemory(
            image.width(),
            image.height(),
            &GUID_WICPixelFormat32bppPBGRA,
            stride,
            image.data(),
        )
    }
    .context("CreateBitmapFromMemory(PBGRA)")?;
    // SAFETY: The source bitmap is live and target dimensions are validated.
    let scaler = unsafe { factory.CreateBitmapScaler() }.context("CreateBitmapScaler")?;
    // SAFETY: The scaler holds a reference to the source bitmap.
    unsafe {
        scaler.Initialize(
            &source,
            width,
            height,
            WICBitmapInterpolationModeHighQualityCubic,
        )
    }
    .context("IWICBitmapScaler::Initialize")?;
    // SAFETY: The scaler is live and the output format is a static GUID.
    let converter = unsafe { factory.CreateFormatConverter() }.context("CreateFormatConverter")?;
    // SAFETY: The converter holds a reference to the scaler.
    unsafe {
        converter.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }
    .context("IWICFormatConverter::Initialize(PBGRA)")?;
    let target_stride = width
        .checked_mul(4)
        .ok_or(RenderError::InvalidDimensions { width, height })?;
    let byte_len = usize::try_from(target_stride)
        .ok()
        .and_then(|s| usize::try_from(height).ok().and_then(|h| s.checked_mul(h)))
        .ok_or(RenderError::InvalidDimensions { width, height })?;
    let mut pixels = vec![0u8; byte_len];
    // SAFETY: `pixels` matches stride * height of the converted output.
    unsafe { converter.CopyPixels(std::ptr::null(), target_stride, &mut pixels) }
        .context("IWICBitmapSource::CopyPixels(scaled)")?;
    Bitmap::from_bgra8(width, height, pixels)
        .map_err(|_| RenderError::InvalidDimensions { width, height })
}

fn fit_dimensions(source_width: u32, source_height: u32, max_dimension: u32) -> (u32, u32) {
    if max_dimension == 0 || (source_width <= max_dimension && source_height <= max_dimension) {
        return (source_width, source_height);
    }
    if source_width >= source_height {
        let height = ((u64::from(source_height) * u64::from(max_dimension)
            + u64::from(source_width) / 2)
            / u64::from(source_width))
        .max(1) as u32;
        (max_dimension, height)
    } else {
        let width = ((u64::from(source_width) * u64::from(max_dimension)
            + u64::from(source_height) / 2)
            / u64::from(source_height))
        .max(1) as u32;
        (width, max_dimension)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    #[test]
    fn png_encoding_has_a_png_signature() {
        // SAFETY: This test thread initializes COM before calling WIC.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let image = Bitmap::from_bgra8(2, 2, vec![255; 16]).expect("valid image");
        let png = encode_png(&image).expect("encode PNG");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        assert!(png.len() > 8);
    }

    #[test]
    fn png_decoding_scales_and_keeps_aspect_ratio() {
        // SAFETY: This test thread initializes COM before calling WIC.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut data = vec![0u8; 4 * 2 * 4];
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[40, 120, 220, 255]);
        }
        let image = Bitmap::from_bgra8(4, 2, data).expect("valid image");
        let png = encode_png(&image).expect("encode PNG");
        let full = decode_png_scaled(&png, 0).expect("decode full");
        assert_eq!((full.width(), full.height()), (4, 2));
        assert_eq!(&full.data()[0..4], &[40, 120, 220, 255]);
        let scaled = decode_png_scaled(&png, 2).expect("decode scaled");
        assert_eq!((scaled.width(), scaled.height()), (2, 1));
        assert_eq!(&scaled.data()[0..4], &[40, 120, 220, 255]);
        assert!(decode_png_scaled(&[], 0).is_err());
    }

    #[test]
    fn transparent_png_roundtrip_preserves_premultiplied_pixels() {
        // SAFETY: This test thread initializes COM before calling WIC.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let image = Bitmap::from_bgra8(1, 1, vec![64, 32, 16, 128]).expect("valid image");
        let png = encode_png(&image).expect("encode PNG");
        let decoded = decode_png_scaled(&png, 0).expect("decode PNG");
        assert_eq!(decoded.data(), &[64, 32, 16, 128]);
    }

    #[test]
    fn decode_dib_reads_24_bit_bottom_up_rows_with_padding() {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&4u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        dib.extend_from_slice(&[10, 20, 30, 0]);
        let image = decode_dib(&dib).expect("decode DIB");
        assert_eq!((image.width(), image.height()), (1, 1));
        assert_eq!(image.data(), &[10, 20, 30, 255]);
    }

    #[test]
    fn decode_dib_reads_32_bit_bitfields_alpha() {
        let mut dib = Vec::new();
        dib.extend_from_slice(&108u32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&3u32.to_le_bytes());
        dib.extend_from_slice(&4u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        dib.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
        dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        dib.extend_from_slice(&0xFF00_0000u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 52]);
        dib.extend_from_slice(&[100, 50, 20, 128]);
        let image = decode_dib(&dib).expect("decode DIB");
        assert_eq!(image.data(), &[50, 25, 10, 128]);
    }

    #[test]
    fn source_pixel_budget_rejects_decompression_bombs() {
        assert!(check_source_pixel_budget(8000, 8000).is_ok());
        assert!(matches!(
            check_source_pixel_budget(10_000, 10_000),
            Err(RenderError::InvalidDimensions { .. })
        ));
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&20_000i32.to_le_bytes());
        dib.extend_from_slice(&20_000i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        assert!(matches!(
            decode_dib(&dib),
            Err(RenderError::InvalidDimensions { .. })
        ));
    }

    #[test]
    fn scale_bitmap_resamples_to_requested_size() {
        // SAFETY: This test thread initializes COM before calling WIC.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut data = vec![0u8; 2 * 2 * 4];
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[10, 20, 30, 255]);
        }
        let image = Bitmap::from_bgra8(2, 2, data).expect("image");
        let scaled = scale_bitmap(&image, 4, 4).expect("scale");
        assert_eq!((scaled.width(), scaled.height()), (4, 4));
        assert_eq!(&scaled.data()[0..4], &[10, 20, 30, 255]);
        let same = scale_bitmap(&image, 2, 2).expect("same size");
        assert_eq!(same, image);
    }
}
