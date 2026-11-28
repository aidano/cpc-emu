// Screenshots: the GUI's Ctrl+S turns the newest display frame into a
// timestamped PNG on disk. The logic here is plain Rust (no Slint types) so
// it is unit-testable headlessly; the window backend only wires it to the
// hotkey and flashes the title.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::host::FrameMailbox;
use crate::video::Frame;

/// Where screenshots go unless `--screenshot-dir` says otherwise: `/tmp`,
/// or the host's temp directory when that doesn't exist (e.g. Windows).
pub fn default_dir() -> PathBuf {
    if Path::new("/tmp").is_dir() {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

/// `cpc-emu-YYYYMMDD-HHMMSS.png` in `dir` for the given Unix time (UTC).
/// One file per second; two presses inside the same second overwrite —
/// nobody screenshots twice a second on purpose.
pub fn screenshot_path(dir: &Path, unix_now: u64) -> PathBuf {
    let days = (unix_now / 86_400) as i64;
    let secs_of_day = unix_now % 86_400;
    let (year, month, day) = civil_from_days(days);
    let (hour, minute, second) = (secs_of_day / 3600, (secs_of_day / 60) % 60, secs_of_day % 60);
    dir.join(format!(
        "cpc-emu-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}.png"
    ))
}

/// The civil (UTC) date for days since 1970-01-01: Howard Hinnant's
/// civil-from-days algorithm, so no date library is pulled in.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = (z - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (year + i64::from(month <= 2), month, day)
}

/// Encodes the frame as a PNG named after the current UTC time, creating
/// `dir` when missing (a user-supplied `--screenshot-dir` may not exist yet).
pub fn save_frame_png(frame: &Frame, dir: &Path) -> io::Result<PathBuf> {
    let unix_now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let path = screenshot_path(dir, unix_now);
    std::fs::create_dir_all(dir)?;
    let image = image::RgbaImage::from_raw(
        u32::from(frame.width),
        u32::from(frame.height),
        frame.rgba.clone(),
    )
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "frame buffer is {} bytes, expected {}",
                frame.rgba.len(),
                frame.width as usize * frame.height as usize * 4
            ),
        )
    })?;
    image
        .save(&path)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
    Ok(path)
}

/// Grabs the newest display frame from the mailbox and saves it. Returns
/// the file path for the caller's feedback, or a human-readable message
/// when there was nothing to save or the write failed.
pub fn take_screenshot(
    mailbox: &FrameMailbox,
    scratch: &mut Frame,
    dir: &Path,
) -> Result<PathBuf, String> {
    if !mailbox.read_latest(scratch) {
        return Err("no display frame has been presented yet".to_string());
    }
    save_frame_png(scratch, dir).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::{default_dir, save_frame_png, screenshot_path, take_screenshot};
    use crate::host::FrameMailbox;
    use crate::video::Frame;
    use std::path::Path;

    #[test]
    fn test_screenshot_path_known_instants() {
        // Anchors with independently known UTC times.
        assert_eq!(
            screenshot_path(Path::new("/x"), 0),
            Path::new("/x").join("cpc-emu-19700101-000000.png")
        );
        assert_eq!(
            screenshot_path(Path::new("/x"), 1_000_000_000),
            Path::new("/x").join("cpc-emu-20010909-014640.png")
        );
        assert_eq!(
            screenshot_path(Path::new("/x"), 2_000_000_000),
            Path::new("/x").join("cpc-emu-20330518-033320.png")
        );
    }

    #[test]
    fn test_screenshot_path_leap_day() {
        // 2024-02-29 12:00:00 UTC: the leap day must not drift.
        let unix = 1_709_208_000;
        assert_eq!(
            screenshot_path(Path::new("/x"), unix),
            Path::new("/x").join("cpc-emu-20240229-120000.png")
        );
    }

    #[test]
    fn test_default_dir_exists() {
        assert!(default_dir().is_dir());
    }

    #[test]
    fn test_save_frame_png_round_trip() {
        // A directory of this test's own: tests running in parallel share
        // the same-second filename, so one test's overwrite must never
        // race another test's decode.
        let dir = std::env::temp_dir().join("cpc-emu-test-roundtrip");
        let mut frame = Frame::new(8, 4);
        frame.set_pixel(0, 0, (255, 0, 0));
        frame.set_pixel(7, 3, (0, 255, 0));

        let path = save_frame_png(&frame, &dir).expect("the PNG must write");

        assert!(path.is_file());
        assert!(path.to_string_lossy().ends_with(".png"));
        let decoded = image::open(&path).expect("the PNG must decode");
        assert_eq!((decoded.width(), decoded.height()), (8, 4));
        let rgba = decoded.to_rgba8();
        assert_eq!(rgba.get_pixel(0, 0).0[0], 255, "red channel survives");
        assert_eq!(rgba.get_pixel(7, 3).0[1], 255, "green channel survives");
    }

    #[test]
    fn test_take_screenshot_from_mailbox() {
        let dir = std::env::temp_dir().join("cpc-emu-test-mailbox");
        let mailbox = FrameMailbox::new(640, 400);
        let mut scratch = Frame::new(640, 400);

        assert!(
            take_screenshot(&mailbox, &mut scratch, &dir).is_err(),
            "an empty mailbox has nothing to save"
        );

        let mut frame = Frame::new(640, 400);
        frame.set_pixel(10, 10, (0, 0, 255));
        mailbox.publish(&frame);
        let path = take_screenshot(&mailbox, &mut scratch, &dir).expect("the screenshot saves");
        assert!(path.is_file());
        let decoded = image::open(&path).expect("the screenshot decodes");
        assert_eq!((decoded.width(), decoded.height()), (640, 400));
        assert_eq!(decoded.to_rgba8().get_pixel(10, 10).0[2], 255, "blue survives");
    }
}
