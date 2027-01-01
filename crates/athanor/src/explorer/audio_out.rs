//! Sound out through the Windows wave mapper: one buffer of 16-bit PCM handed to the driver
//! whole, so playing costs no thread of ours. Dropping the player stops it.

use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, waveOutClose,
    waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
};
use windows::core::PSTR;

pub struct Player {
    handle: HWAVEOUT,
    // Both must stay where the driver was told they are until the header is unprepared.
    header: Box<WAVEHDR>,
    _samples: Box<[i16]>,
    started: Instant,
    length: Duration,
}

// The handle is only used from the thread that owns the player.
unsafe impl Send for Player {}

impl Player {
    /// Starts playing interleaved samples.
    pub fn play(samples: Vec<i16>, channels: u16, rate: u32) -> Result<Self, String> {
        if samples.is_empty() || rate == 0 {
            return Err("nothing to play".into());
        }
        let samples = samples.into_boxed_slice();
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * channels as u32 * 2,
            nBlockAlign: channels * 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut handle = HWAVEOUT::default();
        // SAFETY: plain Win32 calls with pointers to live values; the buffer and header are
        // boxed and kept by the player until `Drop` resets and unprepares them.
        unsafe {
            let r = waveOutOpen(Some(&mut handle), WAVE_MAPPER, &fmt, None, None, CALLBACK_NULL);
            if r != 0 {
                return Err(format!("no sound device (error {r})"));
            }
            let mut header = Box::new(WAVEHDR {
                lpData: PSTR(samples.as_ptr() as *mut u8),
                dwBufferLength: (samples.len() * 2) as u32,
                ..Default::default()
            });
            let size = std::mem::size_of::<WAVEHDR>() as u32;
            let r = waveOutPrepareHeader(handle, &mut *header, size);
            if r != 0 {
                waveOutClose(handle);
                return Err(format!("the sound device refused the buffer (error {r})"));
            }
            let r = waveOutWrite(handle, &mut *header, size);
            if r != 0 {
                waveOutUnprepareHeader(handle, &mut *header, size);
                waveOutClose(handle);
                return Err(format!("the sound device would not play (error {r})"));
            }
            let frames = samples.len() as u64 / channels.max(1) as u64;
            Ok(Self {
                handle,
                header,
                _samples: samples,
                started: Instant::now(),
                length: Duration::from_millis(frames * 1000 / rate as u64),
            })
        }
    }

    /// How far through it is, 0 to 1.
    pub fn progress(&self) -> f32 {
        if self.length.is_zero() {
            return 1.0;
        }
        (self.started.elapsed().as_secs_f32() / self.length.as_secs_f32()).min(1.0)
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed().min(self.length)
    }

    pub fn finished(&self) -> bool {
        self.started.elapsed() >= self.length + Duration::from_millis(150)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: the handle and header are the ones opened and prepared in `play`.
        unsafe {
            waveOutReset(self.handle);
            waveOutUnprepareHeader(
                self.handle,
                &mut *self.header,
                std::mem::size_of::<WAVEHDR>() as u32,
            );
            waveOutClose(self.handle);
        }
    }
}
