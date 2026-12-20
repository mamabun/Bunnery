//! Windows codec helpers: WIC (Windows Imaging Component) for HEIC/HEIF/AVIF
//! and RAW photos, and the Windows Shell thumbnail provider for video frames.
//!
//! The `image` crate decodes JPEG, PNG, GIF, WebP and TIFF itself. HEIC, AVIF
//! and camera RAW formats need the codecs from the Windows store (HEIF and
//! Raw Image extensions), and video frames come from the thumbnail provider
//! installed with the video codecs.

use std::cell::Cell;
use std::path::Path;

use image::DynamicImage;

const MAX_IMAGE_SIDE: u32 = 32768;
const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;
const MAX_VIDEO_FRAME_BYTES: usize = 256 * 1024 * 1024;

/// First run of this function on a thread initializes COM for that thread.
#[cfg(windows)]
fn ensure_com() {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    thread_local! {
        static READY: Cell<bool> = const { Cell::new(false) };
    }
    READY.with(|ready| {
        if !ready.get() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            ready.set(true);
        }
    });
}

#[cfg(windows)]
fn wic_factory() -> Result<windows::Win32::Graphics::Imaging::IWICImagingFactory, String> {
    use windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    ensure_com();
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| format!("WIC is not available: {e}"))
}

/// Convert a WIC pixel source to a top-down RGBA image.
#[cfg(windows)]
unsafe fn wic_source_to_image(
    factory: &windows::Win32::Graphics::Imaging::IWICImagingFactory,
    source: &windows::Win32::Graphics::Imaging::IWICBitmapSource,
) -> Result<DynamicImage, String> {
    use windows::Win32::Graphics::Imaging::{
        GUID_WICPixelFormat32bppRGBA, IWICBitmapSource, IWICPalette, WICBitmapDitherTypeNone,
        WICBitmapPaletteTypeCustom,
    };
    use windows::core::Interface;
    unsafe {
        let mut width = 0u32;
        let mut height = 0u32;
        source
            .GetSize(&mut width, &mut height)
            .map_err(|e| format!("could not read the image size: {e}"))?;
        if width == 0 || height == 0 {
            return Err("the image has no pixels".to_string());
        }
        if width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
            return Err("the image is too large".to_string());
        }
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| "the image is too wide".to_string())?;
        let length = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "the image is too large".to_string())?;
        if length > MAX_IMAGE_BYTES {
            return Err("the image is too large".to_string());
        }
        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("could not create a pixel converter: {e}"))?;
        converter
            .Initialize(
                source,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None::<&IWICPalette>,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("could not convert the image pixels: {e}"))?;
        let converted: IWICBitmapSource = converter
            .cast()
            .map_err(|e| format!("could not read the converted image: {e}"))?;
        let mut pixels = vec![0u8; length];
        converted
            .CopyPixels(std::ptr::null(), stride, &mut pixels)
            .map_err(|e| format!("could not read the image pixels: {e}"))?;
        let rgba = image::RgbaImage::from_raw(width, height, pixels)
            .ok_or_else(|| "the pixel data does not fit the image size".to_string())?;
        Ok(DynamicImage::ImageRgba8(rgba))
    }
}

#[cfg(windows)]
unsafe fn open_wic_frame(
    path: &Path,
) -> Result<
    (
        windows::Win32::Graphics::Imaging::IWICImagingFactory,
        windows::Win32::Graphics::Imaging::IWICBitmapSource,
    ),
    String,
> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::{IWICBitmapSource, WICDecodeMetadataCacheOnLoad};
    use windows::core::{Interface, PCWSTR};
    let factory = wic_factory()?;
    let wide_path = crate::util::wide(&path.to_string_lossy());
    let decoder = unsafe {
        factory.CreateDecoderFromFilename(
            PCWSTR(wide_path.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnLoad,
        )
    }
    .map_err(|e| format!("no Windows decoder for this file: {e}"))?;
    let frame = unsafe { decoder.GetFrame(0) }
        .map_err(|e| format!("could not read the image frame: {e}"))?;
    let source: IWICBitmapSource = frame
        .cast()
        .map_err(|e| format!("could not read the image pixels: {e}"))?;
    Ok((factory, source))
}

/// Decode an image with the Windows codecs (HEIC, HEIF, AVIF, RAW).
pub fn decode_image(path: &Path) -> Result<DynamicImage, String> {
    #[cfg(windows)]
    {
        ensure_com();
        let (factory, source) = unsafe { open_wic_frame(path) }?;
        unsafe { wic_source_to_image(&factory, &source) }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("HEIC, HEIF and AVIF need the Windows image codecs.".to_string())
    }
}

/// Scale a WIC source to the requested size, then convert it to RGBA.
#[cfg(windows)]
unsafe fn wic_source_scaled_to_image(
    factory: &windows::Win32::Graphics::Imaging::IWICImagingFactory,
    source: &windows::Win32::Graphics::Imaging::IWICBitmapSource,
    width: u32,
    height: u32,
) -> Result<DynamicImage, String> {
    use windows::Win32::Graphics::Imaging::{IWICBitmapSource, WICBitmapInterpolationModeFant};
    use windows::core::Interface;
    unsafe {
        let mut source_width = 0u32;
        let mut source_height = 0u32;
        source
            .GetSize(&mut source_width, &mut source_height)
            .map_err(|e| format!("could not read the image size: {e}"))?;
        if width == 0 || height == 0 || width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
            return Err("the image is too large".to_string());
        }
        let target_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| "the image is too large".to_string())?;
        if target_bytes > MAX_IMAGE_BYTES {
            return Err("the image is too large".to_string());
        }
        if width == source_width && height == source_height {
            return wic_source_to_image(factory, source);
        }
        let scaler = factory
            .CreateBitmapScaler()
            .map_err(|e| format!("could not create an image scaler: {e}"))?;
        scaler
            .Initialize(source, width, height, WICBitmapInterpolationModeFant)
            .map_err(|e| format!("could not scale the image: {e}"))?;
        let scaled: IWICBitmapSource = scaler
            .cast()
            .map_err(|e| format!("could not read the scaled image: {e}"))?;
        wic_source_to_image(factory, &scaled)
    }
}

/// Decode an image with the Windows codecs and shrink it to `max_side` while
/// decoding when the codec supports it. This avoids a full-size pixel buffer
/// for very large photos.
pub fn decode_image_scaled(path: &Path, max_side: u32) -> Result<DynamicImage, String> {
    #[cfg(windows)]
    {
        ensure_com();
        let (factory, source) = unsafe { open_wic_frame(path) }?;
        let mut width = 0u32;
        let mut height = 0u32;
        unsafe { source.GetSize(&mut width, &mut height) }
            .map_err(|e| format!("could not read the image size: {e}"))?;
        if width == 0 || height == 0 {
            return Err("the image has no pixels".to_string());
        }
        let longest = width.max(height);
        if longest <= max_side {
            return unsafe { wic_source_to_image(&factory, &source) };
        }
        let scale = max_side as f64 / longest as f64;
        let new_width = ((width as f64 * scale).round() as u32).max(1);
        let new_height = ((height as f64 * scale).round() as u32).max(1);
        unsafe { wic_source_scaled_to_image(&factory, &source, new_width, new_height) }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, max_side);
        Err("Scaled image decoding needs Windows.".to_string())
    }
}

/// Decode an image with the Windows codecs and scale it to an exact size.
pub fn decode_image_scaled_to(
    path: &Path,
    width: u32,
    height: u32,
) -> Result<DynamicImage, String> {
    #[cfg(windows)]
    {
        ensure_com();
        let (factory, source) = unsafe { open_wic_frame(path) }?;
        unsafe { wic_source_scaled_to_image(&factory, &source, width.max(1), height.max(1)) }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, width, height);
        Err("Scaled image decoding needs Windows.".to_string())
    }
}

/// Image size from the Windows codec, without decoding the pixels.
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    #[cfg(windows)]
    {
        ensure_com();
        let (_, source) = unsafe { open_wic_frame(path) }.ok()?;
        let mut width = 0u32;
        let mut height = 0u32;
        unsafe { source.GetSize(&mut width, &mut height) }.ok()?;
        (width > 0 && height > 0).then_some((width, height))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Read a video's poster frame. The Windows Shell provider is fast for local
/// videos; Media Foundation is the fallback for files the Shell cannot read.
pub fn video_thumbnail(path: &Path, size: u32) -> Result<DynamicImage, String> {
    if size == 0 || size > 4096 {
        return Err("the thumbnail size is out of range".to_string());
    }
    #[cfg(windows)]
    {
        match shell_video_thumbnail(path, size) {
            Ok(image) => Ok(image),
            Err(shell_error) => match media_foundation_frame(path) {
                Ok(image) => Ok(image),
                Err(mf_error) => Err(format!("{shell_error}; fallback: {mf_error}")),
            },
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, size);
        Err("Video thumbnails need Windows.".to_string())
    }
}

#[cfg(windows)]
fn shell_video_thumbnail(path: &Path, size: u32) -> Result<DynamicImage, String> {
    {
        use windows::Win32::Foundation::SIZE;
        use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ, HPALETTE};
        use windows::Win32::Graphics::Imaging::{IWICBitmapSource, WICBitmapIgnoreAlpha};
        use windows::Win32::UI::Shell::{
            IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_BIGGERSIZEOK,
            SIIGBF_THUMBNAILONLY,
        };
        use windows::core::{Interface, PCWSTR};
        ensure_com();
        let factory = wic_factory()?;
        let wide_path = crate::util::wide(&path.to_string_lossy());
        unsafe {
            let item: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)
                    .map_err(|e| format!("Shell item failed: {e}"))?;
            let flags = SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_BIGGERSIZEOK.0);
            let bitmap = item
                .GetImage(
                    SIZE {
                        cx: size as i32,
                        cy: size as i32,
                    },
                    flags,
                )
                .map_err(|e| format!("no video frame is available: {e}"))?;
            let result = (|| -> Result<DynamicImage, String> {
                let wic_bitmap = factory
                    .CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapIgnoreAlpha)
                    .map_err(|e| format!("could not read the video frame: {e}"))?;
                let source: IWICBitmapSource = wic_bitmap
                    .cast()
                    .map_err(|e| format!("could not read the video frame: {e}"))?;
                wic_source_to_image(&factory, &source)
            })();
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            result
        }
    }
}

/// Decode the first video frame with Media Foundation. This handles H.264 and
/// HEVC videos that the Shell thumbnail provider refuses.
#[cfg(windows)]
fn media_foundation_frame(path: &Path) -> Result<DynamicImage, String> {
    use std::sync::OnceLock;
    use windows::Win32::Media::MediaFoundation::{
        IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSourceReader,
        MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
        MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
        MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION, MFCreateAttributes,
        MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video, MFSTARTUP_FULL,
        MFStartup, MFVideoFormat_RGB32,
    };
    use windows::core::PCWSTR;
    // MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING lets the source reader convert
    // the decoder output to RGB32 for the thumbnail.
    const ENABLE_VIDEO_PROCESSING: windows::core::GUID =
        windows::core::GUID::from_u128(0xfb394f3d_ccf1_42ee_bbb3_f9b845d5681d);
    static MF_READY: OnceLock<bool> = OnceLock::new();
    ensure_com();
    let ready = *MF_READY.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() });
    if !ready {
        return Err("Media Foundation is not available".to_string());
    }
    let wide_path = crate::util::wide(&path.to_string_lossy());
    unsafe {
        let mut attributes: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attributes, 2)
            .map_err(|e| format!("could not create reader attributes: {e}"))?;
        let attributes =
            attributes.ok_or_else(|| "could not create reader attributes".to_string())?;
        let _ = attributes.SetUINT32(&ENABLE_VIDEO_PROCESSING, 1);
        let reader: IMFSourceReader =
            MFCreateSourceReaderFromURL(PCWSTR(wide_path.as_ptr()), &attributes)
                .map_err(|e| format!("Media Foundation could not open the video: {e}"))?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        reader
            .SetStreamSelection(stream, true)
            .map_err(|e| format!("could not select the video stream: {e}"))?;
        let media_type: IMFMediaType =
            MFCreateMediaType().map_err(|e| format!("could not create a media type: {e}"))?;
        media_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("could not set the media major type: {e}"))?;
        media_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .map_err(|e| format!("could not set the media subtype: {e}"))?;
        reader
            .SetCurrentMediaType(stream, None, &media_type)
            .map_err(|e| format!("could not set the video output format: {e}"))?;
        let mut sample: Option<IMFSample> = None;
        for _ in 0..256 {
            let mut flags = 0u32;
            let mut current: Option<IMFSample> = None;
            reader
                .ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut current))
                .map_err(|e| format!("could not read the video frame: {e}"))?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err("the video decoder reported an error".to_string());
            }
            if let Some(current) = current {
                sample = Some(current);
                break;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        let sample = sample.ok_or_else(|| "no video frame found".to_string())?;
        let output_type = reader
            .GetCurrentMediaType(stream)
            .map_err(|e| format!("could not read the frame format: {e}"))?;
        let frame_size = output_type
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .map_err(|e| format!("could not read the frame size: {e}"))?;
        let width = (frame_size >> 32) as u32;
        let height = (frame_size & 0xffff_ffff) as u32;
        if width == 0 || height == 0 {
            return Err("the video frame has no size".to_string());
        }
        if width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
            return Err("the video frame is too large".to_string());
        }
        let default_stride = width
            .checked_mul(4)
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| "the video frame is too large".to_string())?;
        let stride = output_type
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|value| value as i32)
            .unwrap_or(default_stride);
        let row_bytes = (width as usize) * 4;
        let stride = if stride == 0 { default_stride } else { stride };
        let abs_stride = stride.unsigned_abs() as usize;
        if abs_stride < row_bytes {
            return Err("the video frame stride is too small".to_string());
        }
        let needed = abs_stride
            .checked_mul(height as usize)
            .ok_or_else(|| "the video frame is too large".to_string())?;
        let pixel_bytes = row_bytes
            .checked_mul(height as usize)
            .ok_or_else(|| "the video frame is too large".to_string())?;
        if needed > MAX_VIDEO_FRAME_BYTES || pixel_bytes > MAX_VIDEO_FRAME_BYTES {
            return Err("the video frame is too large".to_string());
        }
        let buffer: IMFMediaBuffer = sample
            .ConvertToContiguousBuffer()
            .map_err(|e| format!("could not read the frame buffer: {e}"))?;
        let mut pointer: *mut u8 = std::ptr::null_mut();
        let mut length = 0u32;
        buffer
            .Lock(&mut pointer, None, Some(&mut length))
            .map_err(|e| format!("could not lock the frame buffer: {e}"))?;
        let result = (|| -> Result<Vec<u8>, String> {
            if pointer.is_null() || (length as usize) < needed {
                return Err("the video frame is incomplete".to_string());
            }
            let mut pixels = vec![0u8; pixel_bytes];
            let source = std::slice::from_raw_parts(pointer, needed);
            for y in 0..height as usize {
                let src_row = if stride < 0 {
                    height as usize - 1 - y
                } else {
                    y
                };
                let src = &source[src_row * abs_stride..src_row * abs_stride + row_bytes];
                let dst = &mut pixels[y * row_bytes..(y + 1) * row_bytes];
                for (out, pixel) in dst
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<4>().0)
                {
                    out[0] = pixel[2];
                    out[1] = pixel[1];
                    out[2] = pixel[0];
                    out[3] = 255;
                }
            }
            Ok(pixels)
        })();
        let _ = buffer.Unlock();
        let pixels = result?;
        let rgba = image::RgbaImage::from_raw(width, height, pixels)
            .ok_or_else(|| "the frame data does not fit the frame size".to_string())?;
        let image = DynamicImage::ImageRgba8(rgba);
        Ok(if image.width() > 1024 || image.height() > 1024 {
            image.thumbnail(1024, 1024)
        } else {
            image
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_video_thumbnail_size() {
        let error = video_thumbnail(Path::new("missing.mp4"), 0).unwrap_err();
        assert!(error.contains("out of range"), "{error}");
        let error = video_thumbnail(Path::new("missing.mp4"), 4097).unwrap_err();
        assert!(error.contains("out of range"), "{error}");
    }

    #[test]
    #[ignore = "reads HEIC, RAW and video files from BUNNERY_TEST_PICTURES"]
    fn live_windows_codecs_decode_heic_and_video() {
        let Some(root) = crate::util::test_pictures_dir() else {
            eprintln!("BUNNERY_TEST_PICTURES is not set; skipping");
            return;
        };
        let mut checked = 0;
        for entry in walkdir::WalkDir::new(root).into_iter().flatten() {
            if checked >= 12 {
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(ext.as_str(), "heic" | "heif") {
                let image = decode_image(path).expect("HEIC decode");
                let dims = image_dimensions(path);
                if let Some((width, height)) = dims {
                    assert_eq!((image.width(), image.height()), (width, height));
                }
                println!("HEIC {name} decoded {}x{}", image.width(), image.height());
                checked += 1;
            } else if crate::util::is_raw_path(path) {
                let started = std::time::Instant::now();
                let image = decode_image(path).expect("RAW decode");
                let dims = image_dimensions(path);
                if let Some((width, height)) = dims {
                    assert_eq!((image.width(), image.height()), (width, height));
                }
                println!(
                    "RAW {name} decoded {}x{} in {} ms",
                    image.width(),
                    image.height(),
                    started.elapsed().as_millis()
                );
                checked += 1;
            } else if crate::util::is_video_path(path) {
                match video_thumbnail(path, 256) {
                    Ok(image) => {
                        assert!(image.width() > 0 && image.height() > 0);
                        println!("Video {name} frame {}x{}", image.width(), image.height());
                        checked += 1;
                    }
                    Err(e) => println!("Video {name} frame failed: {e}"),
                }
            }
        }
        assert!(
            checked > 0,
            "no HEIC, RAW or video files found in BUNNERY_TEST_PICTURES"
        );
    }
}
