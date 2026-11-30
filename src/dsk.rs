/*
 The "Disc Information block" is always at offset 0 in the disk image file. 
 If track data exists, then this will immediatly follow the Disc Information Block and 
 will start at offset &100 in the disc image file.
*/

use std::fmt;
use std::path::Path;
use log::{debug};

#[derive(Debug, Copy, Clone)]
enum DskType {
    NORMAL,
    EXTENDED
}

#[derive(Debug)]
pub struct Dsk {
    dsk_type: DskType,
    dsk_info: DiscInformationBlock,
    tracks: Vec<Track>
}

#[derive(Debug)]
struct DiscInformationBlock {
    dsk_type: DskType,
    creator: String, // 22-2f	name of creator	14
    track_count: u8, // 30	number of tracks	1
    side_count: u8, // 31	number of sides	1
    track_size: u32 // 32-33	size of a track (little endian; low byte followed by high byte)	2. Includes the &100 byte Track Information Block.
}

//#[derive(Debug)]
struct Track {
    track_info: TrackInformationBlock,
    sector_infos: Vec<SectorInfo>,
    sector_data: Vec<u8>
}

#[derive(Debug)]
struct TrackInformationBlock {
    track_number: u8, // 10	track number	1
    side_number: u8, // 11	side number	1
    sector_size: u8, // 14	sector size	1 (note: this is not the value in bytes..has to be looked up). 
    sector_count: u8, // 15	number of sectors	1
    gap_3_length: u8,  // 16	GAP#3 length	1
}

#[derive(Debug)]
struct SectorInfo {
    track_number: u8, // 00	track (equivalent to C parameter in NEC765 commands)	1
    side_number: u8, // 01	side (equivalent to H parameter in NEC765 commands)	1
    sector_id: u8, // 02	sector ID (equivalent to R parameter in NEC765 commands)	1
    sector_size: u8, // 03	sector size (equivalent to N parameter in NEC765 commands)	1. Same value for all sectors in a given track.
    fdc_status_register_1: u8, // 04	FDC status register 1 (equivalent to NEC765 ST1 status register)	1
    fdc_status_register_2: u8, // 05	FDC status register 2 (equivalent to NEC765 ST2 status register)	1
}

impl Dsk {
    pub fn init_from_bytes(bytes: &[u8]) -> Result<Dsk, &str> {
        let res = match DiscInformationBlock::from_bytes(bytes)  {
            Ok(dib) => {
                let mut dsk = Dsk { dsk_type: dib.dsk_type, dsk_info: dib, tracks: Vec::new() };
                // The first Track Block is located at offset &100 in the disk image file.
                dsk.tracks = dsk.dsk_info.load_tracks(&bytes[0x100..]);
                Ok(dsk)
            },
            Err(msg) => Err(msg)
        };
        res
    }

    /// Reads and parses a dsk file from disk. Shared by the CLI's --dsk
    /// startup option and the GUI's Ctrl+D disc picker.
    pub fn load(path: &Path) -> Result<Dsk, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {}", path.display(), e))?;
        Self::init_from_bytes(&bytes).map_err(|msg| format!("{}: {}", path.display(), msg))
    }

    /// Looks up a sector by its C/H/R id (the NEC765 command parameters),
    /// returning the data plus the recorded FDC status bytes.
    pub fn read_sector(&self, track: u8, side: u8, sector_id: u8) -> Option<SectorView<'_>> {
        let tr = self.tracks.iter().find(|t| {
            t.track_info.track_number == track && t.track_info.side_number == side
        })?;
        tr.sector_view(sector_id)
    }

    /// The first sector of a track, for the Read ID command.
    pub fn first_sector(&self, track: u8, side: u8) -> Option<SectorView<'_>> {
        let tr = self.tracks.iter().find(|t| {
            t.track_info.track_number == track && t.track_info.side_number == side
        })?;
        let si = tr.sector_infos.first()?;
        Some(tr.view_of(si))
    }
}

/// A sector located in the disc image: data plus its recorded identity and
/// FDC status.
pub struct SectorView<'a> {
    pub data: &'a [u8],
    pub c: u8,
    pub h: u8,
    pub r: u8,
    pub n: u8,
    pub st1: u8,
    pub st2: u8,
}

impl Track {
    fn sector_view(&self, sector_id: u8) -> Option<SectorView<'_>> {
        let si = self.sector_infos.iter().find(|si| si.sector_id == sector_id)?;
        Some(self.view_of(si))
    }

    fn view_of<'a>(&'a self, si: &'a SectorInfo) -> SectorView<'a> {
        // Sector data follows the Track Information Block sequentially in
        // sector_infos order; each sector occupies 128 << n bytes.
        let mut offset = 0usize;
        for earlier in &self.sector_infos {
            if std::ptr::eq(earlier, si) {
                break;
            }
            offset += 128usize << earlier.sector_size;
        }
        let len = 128usize << si.sector_size;
        let end = (offset + len).min(self.sector_data.len());
        SectorView {
            data: &self.sector_data[offset..end],
            c: si.track_number,
            h: si.side_number,
            r: si.sector_id,
            n: si.sector_size,
            st1: si.fdc_status_register_1,
            st2: si.fdc_status_register_2,
        }
    }
}


const TYPE_NORMAL_PREAMBLE: &str =   &"MV - CPCEMU"; // 00-21	"MV - CPCEMU Disk-File\r\nDisk-Info\r\n"	34
const TYPE_EXTENDED_PREAMBLE: &str = &"EXTENDED CP"; //  00-21 "EXTENDED CPC DSK File\r\nDisk-Info\r\n"   34

impl DiscInformationBlock {
    fn from_bytes(bytes: &[u8]) -> Result<DiscInformationBlock, &str> {

        // The header block is 0x100 bytes: track data begins at that
        // offset, so anything shorter can never be a valid image. Checking
        // up front also keeps every fixed-offset read below in bounds and
        // keeps a garbage file from panicking the host (an FFI caller like
        // the iOS app hands over whatever the user picked).
        if bytes.len() < 0x100 {
            return Err("truncated DSK: the 256-byte header block is missing");
        }

        // Check the header preamble and ensure it matches one of the two expected headers
        //   "MV - CPCEMU Disk-File\r\nDisk-Info\r\n"
        //   "EXTENDED CPC DSK File\r\nDisk-Info\r\n"
        let dsk_type: Option<DskType> = match std::str::from_utf8(&bytes[0..0xB]) {
            Ok(TYPE_NORMAL_PREAMBLE) => Some(DskType::NORMAL),
            Ok(TYPE_EXTENDED_PREAMBLE) => Some(DskType::EXTENDED),
            _ => None
        };

        let creator = std::str::from_utf8(&bytes[0x22..0x2f]).unwrap_or("");
        let track_count = bytes[0x30];
        let side_count = bytes[0x31];
        let track_size = match u32::from_le_bytes([bytes[0x32], bytes[0x33], 0, 0]) {
            0 => 4864, // Sometimes DSKs have this set to 0, so let's try defaulting in that case.
            anything_but_zero => anything_but_zero
        };

        match dsk_type {
            Some(dsk_type) => Ok(DiscInformationBlock { dsk_type: dsk_type, creator: creator.to_string(), track_count: track_count, side_count: side_count, track_size: track_size }),
            None => Err("Invalid Dsk format")
        }
    }

    fn load_tracks(&mut self, bytes: &[u8]) -> Vec<Track> {
        let mut tracks: Vec<Track> = Vec::new();
        for x in 0..self.track_count {
            let track_start: usize = x as usize * self.track_size as usize;
            let track_end = track_start + self.track_size as usize;
            if track_end > bytes.len() {
                break;
            }
            match Track::init_from_bytes(&bytes[track_start..track_end]) {
                Ok(track) => tracks.push(track),
                Err(msg) => { dbg!(msg);() }
            }
        }
        tracks
    }

}



impl Track {
    fn init_from_bytes(bytes: &[u8]) -> Result<Track, &str> {
        
        let track_info = TrackInformationBlock::init_from_bytes(bytes);
        let mut sector_infos: Vec<SectorInfo> = Vec::new();
        for x in 0..track_info.sector_count {
            let sector_info_size = 8;
            let start_index = 0x18 + (x * sector_info_size) as usize;
            let end_index = start_index + sector_info_size as usize;
            sector_infos.push(SectorInfo::init_from_bytes(&track_info, &bytes[start_index..end_index]));
        } 
        let sector_data = bytes[0x100..].to_vec(); 
        
        Ok(
            Track {
                track_info: track_info, 
                sector_infos: sector_infos,
                sector_data
            }
        )
    }
}

impl fmt::Debug for Track {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Track {} sector data {} bytes", self.track_info.track_number, self.sector_data.len() )
    }
}



impl TrackInformationBlock {
    fn init_from_bytes(bytes: &[u8]) -> TrackInformationBlock {
        //debugPrintBytes(bytes, 0x200);        
        TrackInformationBlock {
            track_number: bytes[0x10],
            side_number: bytes[0x11],
            sector_size: bytes[0x14],
            sector_count: bytes[0x15],
            gap_3_length: bytes[0x16]
        }
    }
}

fn debug_print_bytes(bytes: &[u8], max: u32 ) {
    let mut idx: u32 = 0;
    for b in bytes {
        debug!("{:02X?} {} {:?}", idx, b, char::from_u32(*b as u32).unwrap().to_string());
        idx += 1;
        if idx > max { break; }
    }
}


impl SectorInfo {
    fn init_from_bytes(track_info_block: &TrackInformationBlock, bytes: &[u8]) -> SectorInfo {
        SectorInfo {
            track_number: bytes[0x0],
            side_number: bytes[0x1],
            sector_id: bytes[0x2],
            sector_size: bytes[0x3],
            fdc_status_register_1: bytes[0x4],
            fdc_status_register_2: bytes[0x5]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Dsk;

    /// Garbage and truncated files (what an FFI host hands over from a
    /// user's disc picker) must produce errors, never panics.
    #[test]
    fn test_garbage_and_truncated_images_error_out() {
        for len in [0usize, 3, 0x20, 0x50, 0xFF] {
            let bytes = vec![0x41u8; len];
            assert!(Dsk::init_from_bytes(&bytes).is_err(), "{len} bytes must be rejected");
        }
        // A full-length header with no valid preamble is rejected too.
        assert!(Dsk::init_from_bytes(&[0u8; 0x100]).is_err());
    }

    #[test]
    fn test_minimal_image_parses() {
        let dsk = Dsk::init_from_bytes(&minimal_image_bytes())
            .expect("a well-formed minimal image parses");
        let sector = dsk.read_sector(0, 0, 0xC1).expect("the sector must be present");
        assert_eq!(sector.data.len(), 512);
    }

    /// The smallest valid image: a 0x100 header plus one track with one
    /// 512-byte sector at C/H/R 0/0/0xC1.
    fn minimal_image_bytes() -> Vec<u8> {
        let mut dsk = vec![0u8; 0x400];
        dsk[..11].copy_from_slice(b"MV - CPCEMU");
        dsk[0x30] = 1; // track count
        dsk[0x31] = 1; // side count
        dsk[0x32] = 0x00; // track size low
        dsk[0x33] = 0x03; // track size high: 0x0300
        let tib = 0x100;
        dsk[tib + 0x15] = 1; // one sector
        dsk[tib + 0x1A] = 0xC1; // sector R
        dsk[tib + 0x1B] = 2; // sector N: 128 << 2 = 512 bytes
        dsk
    }

    /// `Dsk::load` — the shared file-loading entry point behind the CLI's
    /// --dsk option and the GUI's Ctrl+D disc picker — runs the same parser
    /// over the file's bytes.
    #[test]
    fn test_load_reads_a_file_from_disk() {
        let path =
            std::env::temp_dir().join(format!("cpc-emu-dsk-load-{}.dsk", std::process::id()));
        std::fs::write(&path, minimal_image_bytes()).expect("fixture write");
        let loaded = Dsk::load(&path);
        let _ = std::fs::remove_file(&path);
        let dsk = loaded.expect("a well-formed image file loads");
        let sector = dsk.read_sector(0, 0, 0xC1).expect("the sector must be present");
        assert_eq!(sector.data.len(), 512);
    }

    /// Load failures — a missing file and unparsable content — are
    /// `Err`s carrying the path and the parse message, never panics.
    #[test]
    fn test_load_reports_missing_and_bad_files() {
        let missing = std::env::temp_dir().join("cpc-emu-dsk-no-such-file.dsk");
        let _ = std::fs::remove_file(&missing);
        let err = Dsk::load(&missing).expect_err("missing files must be rejected");
        assert!(err.contains(&missing.display().to_string()), "{err}");

        let bad = std::env::temp_dir().join(format!("cpc-emu-dsk-bad-{}.dsk", std::process::id()));
        // Full-length header with no valid preamble: the parse-error branch.
        std::fs::write(&bad, [0u8; 0x100]).expect("fixture write");
        let err = Dsk::load(&bad);
        let _ = std::fs::remove_file(&bad);
        let err = err.expect_err("garbage content must be rejected");
        assert!(err.contains("Invalid Dsk format"), "{err}");
    }
}