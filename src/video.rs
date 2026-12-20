//! In-app video playback with the Windows Media Foundation Source Reader.
//!
//! The player decodes video frames into egui textures and plays sound with the
//! Windows waveOut device. Playback runs on a worker thread; the UI only reads
//! the latest frame and playback state.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use egui::ColorImage;

#[derive(Clone, Debug, Default)]
pub struct VideoStatus {
    pub duration_ms: u64,
    pub position_ms: u64,
    pub playing: bool,
    pub ended: bool,
    pub volume: f32,
    pub muted: bool,
    pub error: Option<String>,
}

struct State {
    duration_ms: u64,
    position_ms: u64,
    playing: bool,
    ended: bool,
    volume: f32,
    muted: bool,
    error: Option<String>,
    frame: Option<ColorImage>,
    seek_ms: Option<u64>,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    cond: Condvar,
}

fn lock_state(shared: &Shared) -> std::sync::MutexGuard<'_, State> {
    shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct VideoPlayer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl VideoPlayer {
    pub fn open(path: PathBuf, ctx: egui::Context) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                duration_ms: 0,
                position_ms: 0,
                playing: true,
                ended: false,
                volume: 1.0,
                muted: false,
                error: None,
                frame: None,
                seek_ms: None,
                shutdown: false,
            }),
            cond: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker_ctx = ctx.clone();
        let thread = match std::thread::Builder::new()
            .name("bunnery-video".to_string())
            .spawn(move || {
                if let Err(error) = run(path, worker_ctx.clone(), Arc::clone(&worker_shared)) {
                    let mut state = lock_state(&worker_shared);
                    if !state.shutdown {
                        state.playing = false;
                        state.ended = false;
                        state.error = Some(error);
                    }
                    drop(state);
                    worker_ctx.request_repaint();
                }
            }) {
            Ok(thread) => Some(thread),
            Err(e) => {
                let mut state = lock_state(&shared);
                state.playing = false;
                state.error = Some(format!("could not start video playback: {e}"));
                None
            }
        };
        Self { shared, thread }
    }

    pub fn status(&self) -> VideoStatus {
        let state = lock_state(&self.shared);
        VideoStatus {
            duration_ms: state.duration_ms,
            position_ms: state.position_ms,
            playing: state.playing,
            ended: state.ended,
            volume: state.volume,
            muted: state.muted,
            error: state.error.clone(),
        }
    }

    /// Take the newest decoded frame, if the worker produced one since the
    /// last call. The UI turns it into a texture and keeps that texture.
    pub fn take_frame(&self) -> Option<ColorImage> {
        lock_state(&self.shared).frame.take()
    }

    pub fn toggle_play(&self) {
        let mut state = lock_state(&self.shared);
        if state.error.is_some() {
            return;
        }
        if state.ended {
            state.ended = false;
            state.playing = true;
            state.position_ms = 0;
            state.seek_ms = Some(0);
        } else {
            state.playing = !state.playing;
        }
        drop(state);
        self.shared.cond.notify_all();
    }

    pub fn seek(&self, ms: u64) {
        let mut state = lock_state(&self.shared);
        if state.error.is_some() || state.duration_ms == 0 && ms > 0 {
            // A duration of zero means the file is still opening; allow a seek
            // to zero (restart) only.
            if ms != 0 {
                return;
            }
        }
        let target = if state.duration_ms > 0 {
            ms.min(state.duration_ms)
        } else {
            0
        };
        state.seek_ms = Some(target);
        state.position_ms = target;
        state.ended = false;
        drop(state);
        self.shared.cond.notify_all();
    }

    pub fn set_volume(&self, volume: f32) {
        lock_state(&self.shared).volume = volume.clamp(0.0, 1.0);
        self.shared.cond.notify_all();
    }

    pub fn set_muted(&self, muted: bool) {
        lock_state(&self.shared).muted = muted;
        self.shared.cond.notify_all();
    }

    pub fn toggle_muted(&self) {
        let mut state = lock_state(&self.shared);
        state.muted = !state.muted;
        drop(state);
        self.shared.cond.notify_all();
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        {
            let mut state = lock_state(&self.shared);
            state.shutdown = true;
            state.playing = false;
            drop(state);
            self.shared.cond.notify_all();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
fn run(path: PathBuf, ctx: egui::Context, shared: Arc<Shared>) -> Result<(), String> {
    imp::run(path, ctx, shared)
}

#[cfg(not(windows))]
fn run(_path: PathBuf, _ctx: egui::Context, _shared: Arc<Shared>) -> Result<(), String> {
    Err("Video playback needs Windows.".to_string())
}

#[cfg(windows)]
mod imp {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    use egui::{Color32, ColorImage};
    use windows::Win32::Media::Audio::{
        CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WHDR_DONE,
        waveOutClose, waveOutOpen, waveOutPause, waveOutPrepareHeader, waveOutReset,
        waveOutRestart, waveOutUnprepareHeader, waveOutWrite,
    };
    use windows::Win32::Media::MediaFoundation::{
        IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSourceReader,
        MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
        MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE,
        MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE, MF_MT_MAJOR_TYPE,
        MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_PD_DURATION,
        MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ANY_STREAM,
        MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_MEDIASOURCE,
        MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
        MF_SOURCE_READERF_ERROR, MF_VERSION, MFAudioFormat_PCM, MFCreateAttributes,
        MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video,
        MFSTARTUP_FULL, MFStartup, MFVideoFormat_RGB32,
    };
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows::Win32::System::Variant::VT_I8;
    use windows::core::{GUID, PCWSTR, PSTR};

    use super::{Shared, lock_state};

    const MAX_PLAYBACK_SIDE: u32 = 1920;
    const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;
    const AUDIO_RATE: u32 = 48_000;
    const AUDIO_CHANNELS: u16 = 2;
    const AUDIO_BITS: u16 = 16;

    fn ensure_com() {
        use std::cell::Cell;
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

    fn mf_ready() -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        *READY.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() })
    }

    struct AudioBuffer {
        _data: Vec<u8>,
        header: WAVEHDR,
    }

    struct AudioOut {
        handle: HWAVEOUT,
        queue: VecDeque<Box<AudioBuffer>>,
        paused: bool,
        failed: bool,
        gain: f32,
        silent: bool,
    }

    impl AudioOut {
        fn new() -> Option<Self> {
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: AUDIO_CHANNELS,
                nSamplesPerSec: AUDIO_RATE,
                nAvgBytesPerSec: AUDIO_RATE * AUDIO_CHANNELS as u32 * AUDIO_BITS as u32 / 8,
                nBlockAlign: AUDIO_CHANNELS * AUDIO_BITS / 8,
                wBitsPerSample: AUDIO_BITS,
                cbSize: 0,
            };
            let mut handle = HWAVEOUT(std::ptr::null_mut());
            let result = unsafe {
                waveOutOpen(
                    Some(&mut handle),
                    WAVE_MAPPER,
                    &format,
                    None,
                    None,
                    CALLBACK_NULL,
                )
            };
            if result != 0 {
                return None;
            }
            Some(Self {
                handle,
                queue: VecDeque::new(),
                paused: false,
                failed: false,
                gain: 1.0,
                silent: false,
            })
        }

        fn header_size() -> u32 {
            std::mem::size_of::<WAVEHDR>() as u32
        }

        fn poll(&mut self) {
            while let Some(front) = self.queue.front() {
                let done = unsafe { (*std::ptr::addr_of!(front.header)).dwFlags } & WHDR_DONE != 0;
                if !done {
                    break;
                }
                if let Some(mut buffer) = self.queue.pop_front() {
                    unsafe {
                        let _ = waveOutUnprepareHeader(
                            self.handle,
                            &mut buffer.header,
                            Self::header_size(),
                        );
                    }
                    drop(buffer);
                }
            }
        }

        fn push(&mut self, bytes: &[u8]) {
            if self.failed || self.silent || bytes.is_empty() {
                return;
            }
            self.poll();
            let mut tries = 0;
            while self.queue.len() >= 24 && tries < 20 {
                std::thread::sleep(Duration::from_millis(5));
                self.poll();
                tries += 1;
            }
            if self.queue.len() >= 32 {
                return;
            }
            let mut data = bytes.to_vec();
            if self.gain < 0.999 {
                for chunk in data.as_chunks_mut::<2>().0 {
                    let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 * self.gain;
                    let scaled = sample.round().clamp(-32768.0, 32767.0) as i16;
                    chunk.copy_from_slice(&scaled.to_le_bytes());
                }
            }
            let Ok(length) = u32::try_from(data.len()) else {
                return;
            };
            let header = WAVEHDR {
                lpData: PSTR(data.as_mut_ptr()),
                dwBufferLength: length,
                dwBytesRecorded: 0,
                dwUser: 0,
                dwFlags: 0,
                dwLoops: 0,
                lpNext: std::ptr::null_mut(),
                reserved: 0,
            };
            let mut buffer = Box::new(AudioBuffer {
                _data: data,
                header,
            });
            let size = Self::header_size();
            unsafe {
                if waveOutPrepareHeader(self.handle, &mut buffer.header, size) != 0 {
                    self.failed = true;
                    return;
                }
                if waveOutWrite(self.handle, &mut buffer.header, size) != 0 {
                    let _ = waveOutUnprepareHeader(self.handle, &mut buffer.header, size);
                    return;
                }
            }
            self.queue.push_back(buffer);
        }

        fn set_volume(&mut self, gain: f32, muted: bool) {
            let silent = muted || gain <= 0.0;
            if silent && !self.silent {
                self.reset();
            }
            self.gain = gain.clamp(0.0, 1.0);
            self.silent = silent;
        }

        fn set_paused(&mut self, paused: bool) {
            if paused == self.paused {
                return;
            }
            unsafe {
                if paused {
                    let _ = waveOutPause(self.handle);
                } else {
                    let _ = waveOutRestart(self.handle);
                }
            }
            self.paused = paused;
        }

        fn reset(&mut self) {
            unsafe {
                let _ = waveOutReset(self.handle);
            }
            self.poll();
            let mut tries = 0;
            while !self.queue.is_empty() && tries < 40 {
                std::thread::sleep(Duration::from_millis(2));
                self.poll();
                tries += 1;
            }
            unsafe {
                if self.paused {
                    let _ = waveOutPause(self.handle);
                } else {
                    let _ = waveOutRestart(self.handle);
                }
            }
        }
    }

    impl Drop for AudioOut {
        fn drop(&mut self) {
            unsafe {
                let _ = waveOutReset(self.handle);
                for mut buffer in self.queue.drain(..) {
                    let _ = waveOutUnprepareHeader(
                        self.handle,
                        &mut buffer.header,
                        Self::header_size(),
                    );
                }
                let _ = waveOutClose(self.handle);
            }
        }
    }

    struct Streams {
        video: u32,
        audio_stream: Option<u32>,
        audio: Option<AudioOut>,
        duration_ms: u64,
    }

    fn open_reader(path: &Path) -> Result<(IMFSourceReader, Streams), String> {
        let wide_path = crate::util::wide(&path.to_string_lossy());
        unsafe {
            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 2)
                .map_err(|e| format!("could not create reader attributes: {e}"))?;
            let attributes =
                attributes.ok_or_else(|| "could not create reader attributes".to_string())?;
            attributes
                .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
                .map_err(|e| format!("could not set reader options: {e}"))?;
            let reader = MFCreateSourceReaderFromURL(PCWSTR(wide_path.as_ptr()), &attributes)
                .map_err(|e| format!("could not open the video: {e}"))?;

            reader
                .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .map_err(|e| format!("could not prepare the video streams: {e}"))?;
            let mut video_stream = None;
            let mut audio_stream = None;
            for index in 0..32u32 {
                let Ok(native) = reader.GetNativeMediaType(index, 0) else {
                    break;
                };
                let Ok(major) = native.GetGUID(&MF_MT_MAJOR_TYPE) else {
                    continue;
                };
                if major == MFMediaType_Video && video_stream.is_none() {
                    video_stream = Some(index);
                } else if major == MFMediaType_Audio && audio_stream.is_none() {
                    audio_stream = Some(index);
                }
            }
            let video_stream =
                video_stream.ok_or_else(|| "This file has no video stream.".to_string())?;

            reader
                .SetStreamSelection(video_stream, true)
                .map_err(|e| format!("could not select the video stream: {e}"))?;
            let video_type =
                MFCreateMediaType().map_err(|e| format!("could not create a video format: {e}"))?;
            video_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("could not set the video format: {e}"))?;
            video_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
                .map_err(|e| format!("could not set the video format: {e}"))?;
            reader
                .SetCurrentMediaType(video_stream, None, &video_type)
                .map_err(|e| format!("could not set the video output format: {e}"))?;

            let mut audio_out = None;
            let mut audio_index = None;
            if let Some(index) = audio_stream {
                match configure_audio(&reader, index) {
                    Ok(()) => match AudioOut::new() {
                        Some(out) => {
                            crate::logging::info("video: audio enabled");
                            audio_index = Some(index);
                            audio_out = Some(out);
                        }
                        None => {
                            crate::logging::info(
                                "video: no audio output device, playing without sound",
                            );
                            let _ = reader.SetStreamSelection(index, false);
                        }
                    },
                    Err(error) => {
                        crate::logging::info(format!("video: playing without sound: {error}"));
                        let _ = reader.SetStreamSelection(index, false);
                    }
                }
            }

            let duration_ms = reader_duration_ms(&reader);
            Ok((
                reader,
                Streams {
                    video: video_stream,
                    audio_stream: audio_index,
                    audio: audio_out,
                    duration_ms,
                },
            ))
        }
    }

    fn configure_audio(reader: &IMFSourceReader, index: u32) -> Result<(), String> {
        unsafe {
            reader
                .SetStreamSelection(index, true)
                .map_err(|e| e.to_string())?;
            let audio_type = MFCreateMediaType()
                .map_err(|e| format!("could not create an audio format: {e}"))?;
            audio_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|e| e.to_string())?;
            audio_type
                .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
                .map_err(|e| e.to_string())?;
            audio_type
                .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)
                .map_err(|e| e.to_string())?;
            audio_type
                .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE)
                .map_err(|e| e.to_string())?;
            audio_type
                .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, AUDIO_BITS as u32)
                .map_err(|e| e.to_string())?;
            audio_type
                .SetUINT32(
                    &MF_MT_AUDIO_BLOCK_ALIGNMENT,
                    (AUDIO_CHANNELS * AUDIO_BITS / 8) as u32,
                )
                .map_err(|e| e.to_string())?;
            audio_type
                .SetUINT32(
                    &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                    AUDIO_RATE * AUDIO_CHANNELS as u32 * AUDIO_BITS as u32 / 8,
                )
                .map_err(|e| e.to_string())?;
            reader
                .SetCurrentMediaType(index, None, &audio_type)
                .map_err(|e| format!("could not set the audio output format: {e}"))?;
            Ok(())
        }
    }

    fn reader_duration_ms(reader: &IMFSourceReader) -> u64 {
        unsafe {
            let Ok(mut value) = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            else {
                return 0;
            };
            let inner = &*value.Anonymous.Anonymous;
            let ticks = match inner.vt.0 {
                21 => inner.Anonymous.uhVal,
                20 => inner.Anonymous.hVal.max(0) as u64,
                19 => inner.Anonymous.ulVal as u64,
                _ => 0,
            };
            let _ = PropVariantClear(&mut value);
            ticks / 10_000
        }
    }

    fn seek_reader(reader: &IMFSourceReader, ms: u64) -> Result<(), String> {
        unsafe {
            let mut position = PROPVARIANT::default();
            {
                let ticks = i64::try_from(ms)
                    .ok()
                    .and_then(|value| value.checked_mul(10_000))
                    .ok_or_else(|| "the seek position is out of range".to_string())?;
                let inner = &mut *position.Anonymous.Anonymous;
                inner.vt = VT_I8;
                inner.Anonymous.hVal = ticks;
            }
            let format = GUID::from_u128(0);
            let result = reader.SetCurrentPosition(&format, &position);
            let _ = PropVariantClear(&mut position);
            result.map_err(|e| format!("could not seek in the video: {e}"))?;
            reader
                .Flush(MF_SOURCE_READER_ALL_STREAMS.0 as u32)
                .map_err(|e| format!("could not seek in the video: {e}"))?;
            Ok(())
        }
    }

    /// Visible picture area inside the aligned decoder frame. H.264 frames
    /// are padded to a multiple of 16 pixels; without cropping the padding
    /// shows as a green strip on the right.
    fn visible_area(
        output_type: &IMFMediaType,
        width: u32,
        height: u32,
    ) -> (usize, usize, usize, usize) {
        unsafe {
            for guid in [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE] {
                let mut blob = [0u8; 16];
                if output_type.GetBlob(&guid, &mut blob, None).is_ok() {
                    let offset_x = i16::from_le_bytes([blob[2], blob[3]]) as i32;
                    let offset_y = i16::from_le_bytes([blob[6], blob[7]]) as i32;
                    let area_w = i32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]);
                    let area_h = i32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]);
                    if offset_x >= 0
                        && offset_y >= 0
                        && area_w > 0
                        && area_h > 0
                        && (offset_x as usize) + (area_w as usize) <= width as usize
                        && (offset_y as usize) + (area_h as usize) <= height as usize
                    {
                        return (
                            offset_x as usize,
                            offset_y as usize,
                            area_w as usize,
                            area_h as usize,
                        );
                    }
                }
            }
            (0, 0, width as usize, height as usize)
        }
    }

    fn video_frame(
        reader: &IMFSourceReader,
        stream: u32,
        sample: &IMFSample,
    ) -> Result<ColorImage, String> {
        unsafe {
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
            if width > 16384 || height > 16384 {
                return Err("the video frame is too large".to_string());
            }
            let row_bytes = (width as usize)
                .checked_mul(4)
                .ok_or_else(|| "the video frame is too large".to_string())?;
            let default_stride =
                i32::try_from(row_bytes).map_err(|_| "the video frame is too large".to_string())?;
            let stride = output_type
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|value| value as i32)
                .unwrap_or(default_stride);
            let stride = if stride == 0 { default_stride } else { stride };
            let (left, top, visible_w, visible_h) = visible_area(&output_type, width, height);
            let buffer = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| format!("could not read the frame buffer: {e}"))?;
            let mut pointer: *mut u8 = std::ptr::null_mut();
            let mut length = 0u32;
            buffer
                .Lock(&mut pointer, None, Some(&mut length))
                .map_err(|e| format!("could not lock the frame buffer: {e}"))?;
            let result = (|| {
                let abs_stride = stride.unsigned_abs() as usize;
                if abs_stride < row_bytes {
                    return Err("the video frame stride is too small".to_string());
                }
                let needed = abs_stride
                    .checked_mul(height as usize)
                    .ok_or_else(|| "the video frame is too large".to_string())?;
                if needed > MAX_FRAME_BYTES || pointer.is_null() || (length as usize) < needed {
                    return Err("the video frame is incomplete".to_string());
                }
                let source = std::slice::from_raw_parts(pointer, needed);
                let src_row = |y: usize| {
                    if stride < 0 {
                        height as usize - 1 - y
                    } else {
                        y
                    }
                };
                let visible_row_bytes = visible_w * 4;
                let visible_left = left * 4;
                if visible_w <= MAX_PLAYBACK_SIDE as usize
                    && visible_h <= MAX_PLAYBACK_SIDE as usize
                {
                    let mut pixels = Vec::with_capacity(visible_w * visible_h);
                    for y in top..top + visible_h {
                        let start = src_row(y) * abs_stride + visible_left;
                        let row = &source[start..start + visible_row_bytes];
                        for pixel in row.as_chunks::<4>().0 {
                            pixels.push(Color32::from_rgb(pixel[2], pixel[1], pixel[0]));
                        }
                    }
                    Ok(ColorImage::new([visible_w, visible_h], pixels))
                } else {
                    let mut rgba = vec![0u8; visible_row_bytes * visible_h];
                    for y in 0..visible_h {
                        let start = src_row(top + y) * abs_stride + visible_left;
                        let row = &source[start..start + visible_row_bytes];
                        let dst = &mut rgba[y * visible_row_bytes..(y + 1) * visible_row_bytes];
                        for (out, pixel) in dst
                            .as_chunks_mut::<4>()
                            .0
                            .iter_mut()
                            .zip(row.as_chunks::<4>().0)
                        {
                            out[0] = pixel[2];
                            out[1] = pixel[1];
                            out[2] = pixel[0];
                            out[3] = 255;
                        }
                    }
                    let rgba_image =
                        image::RgbaImage::from_raw(visible_w as u32, visible_h as u32, rgba)
                            .ok_or_else(|| "the video frame data is invalid".to_string())?;
                    let scale = MAX_PLAYBACK_SIDE as f32 / visible_w.max(visible_h) as f32;
                    let new_width = ((visible_w as f32 * scale).round() as u32).max(1);
                    let new_height = ((visible_h as f32 * scale).round() as u32).max(1);
                    let small = image::imageops::thumbnail(&rgba_image, new_width, new_height);
                    Ok(ColorImage::from_rgba_unmultiplied(
                        [new_width as usize, new_height as usize],
                        small.as_raw(),
                    ))
                }
            })();
            let _ = buffer.Unlock();
            result
        }
    }

    fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, String> {
        unsafe {
            let buffer: IMFMediaBuffer = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| format!("could not read the audio buffer: {e}"))?;
            let mut pointer: *mut u8 = std::ptr::null_mut();
            let mut length = 0u32;
            buffer
                .Lock(&mut pointer, None, Some(&mut length))
                .map_err(|e| format!("could not lock the audio buffer: {e}"))?;
            const MAX_AUDIO_SAMPLE_BYTES: usize = 8 * 1024 * 1024;
            let bytes = if pointer.is_null() || length == 0 {
                Vec::new()
            } else if length as usize > MAX_AUDIO_SAMPLE_BYTES {
                let _ = buffer.Unlock();
                return Err("the audio sample is too large".to_string());
            } else {
                std::slice::from_raw_parts(pointer, length as usize).to_vec()
            };
            let _ = buffer.Unlock();
            Ok(bytes)
        }
    }

    fn mark_ended(shared: &Shared) {
        let mut state = lock_state(shared);
        state.playing = false;
        state.ended = true;
        if state.duration_ms > 0 {
            state.position_ms = state.duration_ms;
        }
    }

    pub fn run(
        path: std::path::PathBuf,
        ctx: egui::Context,
        shared: Arc<Shared>,
    ) -> Result<(), String> {
        ensure_com();
        if !mf_ready() {
            return Err("Media Foundation is not available.".to_string());
        }
        let (reader, mut streams) = open_reader(&path)?;
        {
            let mut state = lock_state(&shared);
            if state.shutdown {
                return Ok(());
            }
            state.duration_ms = streams.duration_ms;
            state.playing = true;
        }
        ctx.request_repaint();

        let mut first_after_seek = true;
        let mut need_frame = false;
        let mut stream_ended = false;
        let mut last_media: i64 = 0;
        let mut media_anchor: i64 = 0;
        let mut wall_anchor = Instant::now();
        let mut audio_finished = false;
        let mut was_playing = true;

        loop {
            let mut seek_to = None;
            let playing;
            let ended;
            let volume;
            let muted;
            {
                let mut state = lock_state(&shared);
                if state.shutdown {
                    drop(state);
                    drop(streams.audio.take());
                    return Ok(());
                }
                if let Some(ms) = state.seek_ms.take() {
                    seek_to = Some(ms);
                }
                playing = state.playing;
                ended = state.ended;
                volume = state.volume;
                muted = state.muted;
                if ended && playing && seek_to.is_none() {
                    // Playing an ended video always restarts from the start.
                    state.playing = true;
                    state.ended = false;
                    state.seek_ms = Some(0);
                    seek_to = Some(0);
                }
            }

            if let Some(ms) = seek_to {
                if let Some(audio) = streams.audio.as_mut() {
                    audio.reset();
                }
                if let Some(index) = streams.audio_stream
                    && audio_finished
                {
                    let _ = unsafe { reader.SetStreamSelection(index, true) };
                    audio_finished = false;
                }
                seek_reader(&reader, ms)?;
                first_after_seek = true;
                need_frame = true;
                stream_ended = false;
                last_media = i64::try_from(ms)
                    .ok()
                    .and_then(|value| value.checked_mul(10_000))
                    .unwrap_or(i64::MAX);
                media_anchor = last_media;
                wall_anchor = Instant::now();
                let mut state = lock_state(&shared);
                state.position_ms = ms;
                state.ended = false;
                drop(state);
                ctx.request_repaint();
                continue;
            }

            if playing && !was_playing {
                // Continue the media clock from the frame that was on screen
                // when playback paused.
                wall_anchor = Instant::now();
                media_anchor = last_media;
            }
            was_playing = playing;

            if let Some(audio) = streams.audio.as_mut() {
                audio.set_volume(volume, muted);
                audio.set_paused(!playing && !ended);
            }

            if !playing && !need_frame {
                let state = lock_state(&shared);
                if state.shutdown
                    || state.playing
                    || state.seek_ms.is_some()
                    || state.ended != ended
                {
                    continue;
                }
                let _ = shared.cond.wait_timeout(state, Duration::from_millis(50));
                continue;
            }
            if stream_ended && !need_frame {
                let state = lock_state(&shared);
                if state.shutdown || state.playing || state.seek_ms.is_some() {
                    continue;
                }
                let _ = shared.cond.wait_timeout(state, Duration::from_millis(50));
                continue;
            }

            let mut flags = 0u32;
            let mut actual_stream = 0u32;
            let mut sample: Option<IMFSample> = None;
            if let Err(error) = unsafe {
                reader.ReadSample(
                    MF_SOURCE_READER_ANY_STREAM.0 as u32,
                    0,
                    Some(&mut actual_stream),
                    Some(&mut flags),
                    None,
                    Some(&mut sample),
                )
            } {
                return Err(format!("could not read the video: {error}"));
            }
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err("the video decoder reported an error.".to_string());
            }
            let _ = MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED;

            if actual_stream == streams.video {
                if let Some(sample) = &sample {
                    let timestamp = unsafe { sample.GetSampleTime().unwrap_or(last_media) };
                    if first_after_seek {
                        wall_anchor = Instant::now();
                        media_anchor = timestamp;
                        last_media = timestamp;
                        first_after_seek = false;
                        need_frame = false;
                    } else if !need_frame && playing {
                        let delta = timestamp.saturating_sub(media_anchor).max(0) as u64;
                        let nanos = delta.saturating_mul(100).min(3_600_000_000_000);
                        let target = wall_anchor + Duration::from_nanos(nanos);
                        let mut interrupted = false;
                        loop {
                            let now = Instant::now();
                            if now >= target {
                                break;
                            }
                            {
                                let state = lock_state(&shared);
                                if state.shutdown {
                                    drop(state);
                                    drop(streams.audio.take());
                                    return Ok(());
                                }
                                if state.seek_ms.is_some() {
                                    interrupted = true;
                                    break;
                                }
                                if !state.playing {
                                    break;
                                }
                            }
                            let remaining = target - now;
                            let sleep = remaining.min(Duration::from_millis(15));
                            let state = lock_state(&shared);
                            let _ = shared.cond.wait_timeout(state, sleep);
                        }
                        if interrupted {
                            continue;
                        }
                        last_media = timestamp;
                        need_frame = false;
                    } else {
                        wall_anchor = Instant::now();
                        media_anchor = timestamp;
                        last_media = timestamp;
                        need_frame = false;
                    }
                    let frame = video_frame(&reader, streams.video, sample)?;
                    {
                        let mut state = lock_state(&shared);
                        state.frame = Some(frame);
                        state.position_ms = (timestamp.max(0) as u64) / 10_000;
                    }
                    ctx.request_repaint();
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    stream_ended = true;
                    mark_ended(&shared);
                    ctx.request_repaint();
                }
            } else if Some(actual_stream) == streams.audio_stream {
                if let Some(sample) = &sample
                    && let Some(audio) = streams.audio.as_mut()
                    && !need_frame
                    && (playing || ended)
                    && let Ok(bytes) = sample_bytes(sample)
                {
                    audio.push(&bytes);
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    // Audio ended before the video: keep the rest of the video
                    // silent without ending the whole playback.
                    audio_finished = true;
                    if let Some(index) = streams.audio_stream {
                        let _ = unsafe { reader.SetStreamSelection(index, false) };
                    }
                }
            }
        }
    }
}
