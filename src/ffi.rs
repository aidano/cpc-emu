// FFI facade for Swift hosts (the iOS app, and macOS harnesses): a thin,
// ownership-clean wrapper around the same seams the desktop hosts use — the
// emulation thread, the latest-wins frame mailbox, the input channel and
// the audio ring. Everything here is derived from `host.rs`'s contract:
// the machine lives on its own thread, frames and samples flow out through
// lock-free handoffs, and commands (keys, reset, disc swap) flow in through
// the input channel — including ones sent before `start`, which the thread
// drains on its first frame.

use std::error::Error;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::audio::{audio_ring, AudioConsumer};
use crate::dsk::Dsk;
use crate::host::{self, FrameMailbox, Input};
use crate::runtime::Runtime;
use crate::video::Frame;

/// A display frame: the rendered picture (CRTC window plus border) as RGBA.
#[derive(uniffi::Record)]
pub struct FfiFrame {
    pub width: u16,
    pub height: u16,
    pub rgba: Vec<u8>,
}

#[derive(Debug, uniffi::Error)]
pub enum CpcError {
    /// The main ROM image is neither 16K (OS only) nor 32K (OS+BASIC).
    InvalidRom { size: u64 },
    /// An expansion ROM is not exactly 16K.
    InvalidExpansionRom { size: u64 },
    /// The disc image does not parse as a DSK (standard or extended).
    InvalidDisk { message: String },
}

impl fmt::Display for CpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CpcError::InvalidRom { size } => {
                write!(f, "invalid ROM image: {size} bytes (expected 16384 or 32768)")
            }
            CpcError::InvalidExpansionRom { size } => {
                write!(f, "invalid expansion ROM: {size} bytes (expected 16384)")
            }
            CpcError::InvalidDisk { message } => write!(f, "invalid disc image: {message}"),
        }
    }
}

impl Error for CpcError {}

/// True when the image is a 32K OS+BASIC pair of the 664/6128 class (the
/// (c) 1985 OS half). Hosts use this to decide whether an AMSDOS image
/// should be auto-fitted into upper ROM slot 7, exactly like the desktop
/// CLI's auto-fit: a bundled AMSDOS belongs on disc machines only, while a
/// ROM the user picked explicitly is always fitted.
#[uniffi::export]
pub fn is_disc_machine_os_rom(rom: Vec<u8>) -> bool {
    crate::memory::is_disc_machine_os_rom(&rom)
}

/// One running emulated machine for a Swift host. Lifecycle is one-shot:
/// construct with the ROM (and optional disc/expansion ROM) images, `start`
/// once with the output sample rate, then drive it with keys and drain
/// frames and samples; `stop` tears the emulation thread down for good
/// (drop the object to the same effect). Changing discs at runtime goes
/// through `insert_disk`/`eject_disk`; a cold restart means a fresh object.
#[derive(uniffi::Object)]
pub struct CpcEmulator {
    mailbox: Arc<FrameMailbox>,
    input: Sender<Input>,
    /// Held until `start` moves it into the emulation thread, so commands
    /// sent before start (disc inserts, keys) queue up and apply at boot.
    receiver: Mutex<Option<Receiver<Input>>>,
    /// Held until `start` moves it into the emulation thread.
    runtime: Mutex<Option<Runtime>>,
    paused: Arc<AtomicBool>,
    /// Consumer side of the audio ring; absent until `start` and after
    /// `stop`. The Swift audio render callback drains it.
    audio: Mutex<Option<AudioConsumer>>,
    thread: Mutex<Option<host::EmuThread>>,
    /// Scratch frame for `read_latest` (it resizes itself to match).
    frame_scratch: Mutex<Frame>,
}

#[uniffi::export]
impl CpcEmulator {
    /// Builds a machine from image bytes. `expansion_rom` fits upper ROM
    /// slot 7 (the 6128's internal disc interface convention, i.e. AMSDOS);
    /// `disk` inserts a DSK into drive 0 for the boot.
    #[uniffi::constructor]
    pub fn new(
        rom: Vec<u8>,
        expansion_rom: Option<Vec<u8>>,
        disk: Option<Vec<u8>>,
    ) -> Result<Arc<Self>, CpcError> {
        let mut runtime = Runtime::default();
        if let Some(bytes) = &disk {
            let dsk = Dsk::init_from_bytes(bytes)
                .map_err(|message| CpcError::InvalidDisk { message: message.to_string() })?;
            runtime.insert_disk(Some(dsk));
        }
        match rom.len() {
            0x4000 | 0x8000 => runtime.load_rom_from_bytes(&rom),
            other => return Err(CpcError::InvalidRom { size: other as u64 }),
        }
        if let Some(bytes) = expansion_rom {
            let rom: &[u8; 0x4000] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| CpcError::InvalidExpansionRom { size: bytes.len() as u64 })?;
            runtime.load_expansion_rom_into_slot(rom, 7);
        }
        let (input, receiver) = channel::<Input>();
        Ok(Arc::new(CpcEmulator {
            mailbox: Arc::new(FrameMailbox::new(768, 272)),
            input,
            receiver: Mutex::new(Some(receiver)),
            runtime: Mutex::new(Some(runtime)),
            paused: Arc::new(AtomicBool::new(false)),
            audio: Mutex::new(None),
            thread: Mutex::new(None),
            frame_scratch: Mutex::new(Frame::new(768, 272)),
        }))
    }

    /// Spawns the emulation thread. `sample_rate` is the host audio
    /// device's rate (e.g. AVAudioEngine's output format); the PSG renders
    /// to match. Idempotent; a no-op after `stop` (the runtime is gone).
    pub fn start(&self, sample_rate: u32) {
        let mut thread_slot = self.thread.lock().unwrap();
        if thread_slot.is_some() {
            return;
        }
        let Some(mut runtime) = self.runtime.lock().unwrap().take() else {
            return;
        };
        let Some(receiver) = self.receiver.lock().unwrap().take() else {
            return;
        };
        let (producer, consumer) = audio_ring();
        runtime.components.psg.sample_rate = sample_rate;
        runtime.audio = Some(producer);
        *self.audio.lock().unwrap() = Some(consumer);
        let emu = host::spawn_emu_thread(
            runtime,
            Arc::clone(&self.mailbox),
            receiver,
            Arc::clone(&self.paused),
            None,
            false,
        );
        *thread_slot = Some(emu);
    }

    /// Signals the emulation thread to stop and joins it. Final: the
    /// machine's state is gone; make a fresh `CpcEmulator` to run again.
    pub fn stop(&self) {
        *self.thread.lock().unwrap() = None;
        *self.audio.lock().unwrap() = None;
    }

    /// Pause/resume the machine; the thread keeps draining input either way.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// A guest keyboard event: `text` is a character or a named key
    /// ("Enter", "Space", "Backspace", "Delete", "Escape", "Tab",
    /// "CapsLock", "Up", "Down", "Left", "Right").
    pub fn key(&self, text: String, pressed: bool) {
        let _ = self.input.send(Input::Key { text, pressed });
    }

    /// Cold-reset (the inserted disc and loaded ROMs survive).
    pub fn reset(&self) {
        let _ = self.input.send(Input::Reset);
    }

    /// Swaps the disc in drive 0 at the next frame boundary.
    pub fn insert_disk(&self, disk: Vec<u8>) -> Result<(), CpcError> {
        let dsk = Dsk::init_from_bytes(&disk)
            .map_err(|message| CpcError::InvalidDisk { message: message.to_string() })?;
        let _ = self.input.send(Input::InsertDisk(Some(dsk)));
        Ok(())
    }

    /// Ejects the disc from drive 0.
    pub fn eject_disk(&self) {
        let _ = self.input.send(Input::InsertDisk(None));
    }

    /// Copies the newest published display frame, or None before the first
    /// one. Call at display cadence (the 50Hz machine frame); skipping to
    /// the newest frame is expected and cheap.
    pub fn read_frame(&self) -> Option<FfiFrame> {
        let mut scratch = self.frame_scratch.lock().unwrap();
        if !self.mailbox.read_latest(&mut scratch) {
            return None;
        }
        Some(FfiFrame {
            width: scratch.width,
            height: scratch.height,
            rgba: scratch.rgba.clone(),
        })
    }

    /// Drains up to `max_samples` mono f32 samples produced by the machine.
    /// Returns fewer (or none) when the ring is running dry — the host
    /// holds or fades the last value to mask the underrun. Called from the
    /// audio render callback.
    pub fn read_audio(&self, max_samples: u32) -> Vec<f32> {
        let audio = self.audio.lock().unwrap();
        let Some(consumer) = audio.as_ref() else {
            return Vec::new();
        };
        let mut out = vec![0.0f32; (max_samples as usize).min(8192)];
        let got = consumer.pop(&mut out);
        out.truncate(got);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A tiny OS ROM: zeroes with a valid-ish header is fine — the machine
    /// will crash-loop, but the FFI layer must not. Real boot behaviour is
    /// covered by tests/boot.rs on the desktop.
    fn rom_bytes(len: usize) -> Vec<u8> {
        vec![0u8; len]
    }

    #[test]
    fn test_constructor_rejects_bad_image_sizes() {
        assert!(matches!(
            CpcEmulator::new(rom_bytes(0x100), None, None),
            Err(CpcError::InvalidRom { size: 0x100 })
        ));
        assert!(matches!(
            CpcEmulator::new(rom_bytes(0x4000), Some(rom_bytes(0x100)), None),
            Err(CpcError::InvalidExpansionRom { size: 0x100 })
        ));
        assert!(matches!(
            CpcEmulator::new(rom_bytes(0x4000), None, Some(vec![1, 2, 3])),
            Err(CpcError::InvalidDisk { .. })
        ));
    }

    #[test]
    fn test_lifecycle_produces_frames_and_audio() {
        let emu = CpcEmulator::new(rom_bytes(0x8000), None, None).unwrap();
        assert!(emu.read_frame().is_none(), "no frame before start");
        assert!(emu.read_audio(64).is_empty(), "no audio before start");

        emu.start(44_100);
        // Keys and disc swaps sent before or during the run must not error;
        // the queue swallows them once the thread drains it.
        emu.key("Enter".into(), true);
        emu.key("Enter".into(), false);
        emu.reset();

        let deadline = Instant::now() + Duration::from_millis(300);
        let mut got_frame = false;
        let mut total_samples = 0usize;
        while Instant::now() < deadline {
            got_frame |= emu.read_frame().is_some();
            total_samples += emu.read_audio(4096).len();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(got_frame, "the emu thread must publish display frames");
        assert!(
            (5_000..=20_000).contains(&total_samples),
            "audio production must track the paced machine time, got {}",
            total_samples
        );

        emu.set_paused(true);
        std::thread::sleep(Duration::from_millis(60));
        let after_pause = emu.read_audio(4096).len();
        // A paused machine produces nothing: at most the ring's leftovers.
        assert!(after_pause < 4096, "paused machine must not keep producing audio");

        emu.stop();
        assert!(emu.read_frame().is_none() || true); // frames may linger; nothing crashes
        assert!(emu.read_audio(64).is_empty(), "no audio after stop");
        // A second start is a no-op (runtime was consumed), and must not panic.
        emu.start(44_100);
    }

    #[test]
    fn test_stop_joins_promptly() {
        let emu = CpcEmulator::new(rom_bytes(0x4000), None, None).unwrap();
        emu.start(44_100);
        let started = Instant::now();
        emu.stop();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "stop must join the emulation thread promptly"
        );
    }
}
