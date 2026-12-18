//! Native Windows Media Foundation (`IMFSourceReader`) 32-bit Float PCM audio decoder.
//! Used on Windows desktop (`spotlite.exe`) for M4A / AAC / MP4 files to get Microsoft's
//! certified MPEG-4 AAC-LC decoder (full TNS/PNS, studio clarity, zero Symphonia AAC crackles).

use rodio::Source;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{GUID, HSTRING, PROPVARIANT};
use windows::Win32::Media::MediaFoundation::{
    IMFSourceReader, MFAudioFormat_Float, MFCreateMediaType, MFCreateSourceReaderFromURL,
    MFMediaType_Audio, MFShutdown, MFStartup, MFSTARTUP_NOSOCKET, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

pub fn should_use_mf(path: &Path, format_hint: &str) -> bool {
    let ext_match = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            e.eq_ignore_ascii_case("m4a")
                || e.eq_ignore_ascii_case("aac")
                || e.eq_ignore_ascii_case("mp4")
        })
        .unwrap_or(false);
    ext_match
        || format_hint.eq_ignore_ascii_case("m4a")
        || format_hint.eq_ignore_ascii_case("aac")
        || format_hint.eq_ignore_ascii_case("mp4")
}

/// Decodes M4A/AAC/MP4 files via Windows Media Foundation directly to 32-bit IEEE Float PCM.
pub struct MfAudioSource {
    reader: Option<IMFSourceReader>,
    channels: u16,
    sample_rate: u32,
    total_duration: Option<Duration>,
    samples: Vec<f32>,
    pos: usize,
    eof: bool,
    delete_on_drop: Option<PathBuf>,
}

// SAFETY: COM is initialized in MTA (`COINIT_MULTITHREADED`), so `IMFSourceReader` can safely
// move from the audio worker thread to the dedicated PCM decode thread (exclusively owned by 1 thread at a time).
unsafe impl Send for MfAudioSource {}

impl MfAudioSource {
    pub fn open(path: &Path, delete_on_drop: Option<PathBuf>) -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .map_err(|e| format!("MFStartup failed: {}", e))?;

            let url = HSTRING::from(path.as_os_str());
            let reader = match MFCreateSourceReaderFromURL(&url, None) {
                Ok(r) => r,
                Err(e) => {
                    let _ = MFShutdown();
                    return Err(format!("MFCreateSourceReaderFromURL failed: {}", e));
                }
            };

            let stream_idx = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

            // Request pure 32-bit IEEE Float PCM from Windows' certified AAC decoder
            let req_type = match MFCreateMediaType() {
                Ok(mt) => mt,
                Err(e) => {
                    let _ = MFShutdown();
                    return Err(format!("MFCreateMediaType failed: {}", e));
                }
            };
            if let Err(e) = req_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .and_then(|_| req_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float))
                .and_then(|_| reader.SetCurrentMediaType(stream_idx, None, &req_type))
            {
                let _ = MFShutdown();
                return Err(format!("MF SetCurrentMediaType failed: {}", e));
            }

            let out_type = match reader.GetCurrentMediaType(stream_idx) {
                Ok(mt) => mt,
                Err(e) => {
                    let _ = MFShutdown();
                    return Err(format!("MF GetCurrentMediaType failed: {}", e));
                }
            };
            let channels = out_type
                .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                .unwrap_or(2)
                .clamp(1, 8) as u16;
            let sample_rate = out_type
                .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                .unwrap_or(44_100)
                .max(8_000);

            let total_duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|prop| u64::try_from(&prop).ok())
                .filter(|&hns| hns > 0)
                .map(|hns| Duration::from_nanos(hns.saturating_mul(100)));

            Ok(Self {
                reader: Some(reader),
                channels,
                sample_rate,
                total_duration,
                samples: Vec::with_capacity(8192),
                pos: 0,
                eof: false,
                delete_on_drop,
            })
        }
    }

    fn refill(&mut self) -> bool {
        if self.eof {
            return false;
        }
        self.samples.clear();
        self.pos = 0;

        let Some(ref reader) = self.reader else {
            self.eof = true;
            return false;
        };
        let stream_idx = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            loop {
                let mut flags: u32 = 0;
                let mut sample = None;
                if reader
                    .ReadSample(stream_idx, 0, None, Some(&mut flags), None, Some(&mut sample))
                    .is_err()
                {
                    self.eof = true;
                    return false;
                }
                if (flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32)) != 0 {
                    self.eof = true;
                    return !self.samples.is_empty();
                }
                if let Some(s) = sample {
                    if let Ok(buf) = s.ConvertToContiguousBuffer() {
                        let mut ptr: *mut u8 = std::ptr::null_mut();
                        let mut cur_len: u32 = 0;
                        if buf.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
                            if !ptr.is_null() && cur_len >= 4 {
                                let bytes = std::slice::from_raw_parts(ptr, cur_len as usize);
                                for &chunk in bytes.as_chunks::<4>().0 {
                                    self.samples.push(f32::from_le_bytes(chunk));
                                }
                            }
                            let _ = buf.Unlock();
                            if !self.samples.is_empty() {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }
}

impl Drop for MfAudioSource {
    fn drop(&mut self) {
        // Release IMFSourceReader first so Windows closes the file handle immediately
        self.reader = None;
        if let Some(ref path) = self.delete_on_drop {
            let _ = fs::remove_file(path);
        }
        unsafe {
            let _ = MFShutdown();
        }
    }
}

impl Iterator for MfAudioSource {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.samples.len() && !self.refill() {
            return None;
        }
        let s = self.samples[self.pos];
        self.pos += 1;
        Some(s)
    }
}

impl Source for MfAudioSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        let Some(ref reader) = self.reader else {
            return Ok(());
        };
        let hns: i64 = (pos.as_nanos() / 100) as i64;
        let var = PROPVARIANT::from(hns);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            reader
                .SetCurrentPosition(&GUID::zeroed(), &var)
                .map_err(|_| rodio::source::SeekError::NotSupported {
                    underlying_source: "Windows Media Foundation",
                })?;
        }
        self.samples.clear();
        self.pos = 0;
        self.eof = false;
        Ok(())
    }
}
