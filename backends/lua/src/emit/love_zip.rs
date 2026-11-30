//! Deterministic PKZIP (Stored) archive builder for `.love` game packages.
//!
//! Guarantees:
//! - Root `main.lua` (never nested under a wrapper directory).
//! - Lexicographically sorted UTF-8 entries with exact case-preserved paths.
//! - Fixed MS-DOS timestamp (`1980-01-01 00:00:00`) and Unix permissions
//!   (`0644`), producing byte-identical `.love` archives across repeated builds.
//! - Explicit rejection of duplicate or case-colliding entry paths.

use std::collections::BTreeMap;

/// Fixed MS-DOS modification time: 00:00:00.
const DOS_TIME: u16 = 0x0000;
/// Fixed MS-DOS modification date: 1980-01-01 (`((1980-1980) << 9) | (1 << 5) | 1`).
const DOS_DATE: u16 = 0x0021;
/// ZIP version made by: Unix (3) + PKZIP 2.0 (20 = 0x14).
const VERSION_MADE_BY: u16 = (3 << 8) | 0x0014;
/// ZIP version needed to extract: PKZIP 2.0.
const VERSION_NEEDED: u16 = 20;
/// General purpose bit flag: UTF-8 filename encoding (bit 11).
const FLAG_UTF8: u16 = 0x0800;
/// Compression method 0 (Stored — universally supported by LÖVE/PhysFS).
const METHOD_STORED: u16 = 0;
/// Unix regular file permissions `0100644` stored in the upper 16 bits.
const UNIX_FILE_ATTR: u32 = 0o100_644_u32 << 16;

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const END_OF_CENTRAL_DIR_SIG: u32 = 0x0605_4b50;

/// Computes the standard IEEE 802.3 CRC-32 checksum used by PKZIP.
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Validates that `path` is a portable, normalized, case-preserving archive entry path.
pub(crate) fn validate_entry_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.starts_with('/') || path.ends_with('/') || path.contains('\\') {
        return Err(format!("invalid `.love` archive path `{path}`"));
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("invalid `.love` archive path `{path}`"));
        }
    }
    Ok(())
}

struct CentralEntry<'a> {
    name: &'a [u8],
    crc: u32,
    size: u32,
    offset: u32,
}

/// Builds a deterministic `.love` ZIP archive from `(path, bytes)` entries.
///
/// Entries are validated, checked for exact and case-insensitive path
/// collisions, verified to include root `main.lua`, and written in sorted
/// UTF-8 order with fixed timestamps.
pub(crate) fn build_archive<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> Result<Vec<u8>, String> {
    let mut sorted: BTreeMap<&str, &[u8]> = BTreeMap::new();
    let mut lower_seen: BTreeMap<String, &str> = BTreeMap::new();

    for (path, bytes) in entries {
        validate_entry_path(path)?;
        let lower = path.to_ascii_lowercase();
        if let Some(prev) = lower_seen.insert(lower, path) {
            if prev == path {
                return Err(format!("duplicate `.love` archive entry `{path}`"));
            }
            return Err(format!(
                "case-colliding `.love` archive entries `{prev}` and `{path}`"
            ));
        }
        sorted.insert(path, bytes);
    }

    if !sorted.contains_key("main.lua") {
        return Err("a `.love` archive must contain `main.lua` at its root".to_owned());
    }
    if sorted.len() > usize::from(u16::MAX) {
        return Err(format!(
            "`.love` archive has {} entries, exceeding ZIP16 limit {}",
            sorted.len(),
            u16::MAX
        ));
    }

    let mut out = Vec::new();
    let mut central = Vec::with_capacity(sorted.len());

    for (path, data) in sorted {
        let name = path.as_bytes();
        let name_len = u16::try_from(name.len())
            .map_err(|_| format!("`.love` entry name `{path}` exceeds 65535 bytes"))?;
        let size = u32::try_from(data.len())
            .map_err(|_| format!("`.love` entry `{path}` exceeds 4 GiB ZIP32 limit"))?;
        let offset = u32::try_from(out.len())
            .map_err(|_| "`.love` archive exceeds 4 GiB ZIP32 limit".to_owned())?;
        let crc = crc32(data);

        // Local file header (30 bytes + filename).
        push_u32(&mut out, LOCAL_FILE_HEADER_SIG);
        push_u16(&mut out, VERSION_NEEDED);
        push_u16(&mut out, FLAG_UTF8);
        push_u16(&mut out, METHOD_STORED);
        push_u16(&mut out, DOS_TIME);
        push_u16(&mut out, DOS_DATE);
        push_u32(&mut out, crc);
        push_u32(&mut out, size);
        push_u32(&mut out, size);
        push_u16(&mut out, name_len);
        push_u16(&mut out, 0); // extra length
        out.extend_from_slice(name);
        out.extend_from_slice(data);

        central.push(CentralEntry {
            name,
            crc,
            size,
            offset,
        });
    }

    let central_offset = u32::try_from(out.len())
        .map_err(|_| "`.love` archive exceeds 4 GiB ZIP32 limit".to_owned())?;

    for entry in &central {
        let name_len = u16::try_from(entry.name.len()).expect("checked above");
        push_u32(&mut out, CENTRAL_DIR_HEADER_SIG);
        push_u16(&mut out, VERSION_MADE_BY);
        push_u16(&mut out, VERSION_NEEDED);
        push_u16(&mut out, FLAG_UTF8);
        push_u16(&mut out, METHOD_STORED);
        push_u16(&mut out, DOS_TIME);
        push_u16(&mut out, DOS_DATE);
        push_u32(&mut out, entry.crc);
        push_u32(&mut out, entry.size);
        push_u32(&mut out, entry.size);
        push_u16(&mut out, name_len);
        push_u16(&mut out, 0); // extra length
        push_u16(&mut out, 0); // comment length
        push_u16(&mut out, 0); // disk number start
        push_u16(&mut out, 0); // internal file attributes
        push_u32(&mut out, UNIX_FILE_ATTR);
        push_u32(&mut out, entry.offset);
        out.extend_from_slice(entry.name);
    }

    let central_size = u32::try_from(out.len())
        .map_err(|_| "`.love` archive exceeds 4 GiB ZIP32 limit".to_owned())?
        - central_offset;
    let count = u16::try_from(central.len()).expect("checked above");

    // End of central directory record (22 bytes).
    push_u32(&mut out, END_OF_CENTRAL_DIR_SIG);
    push_u16(&mut out, 0); // disk number
    push_u16(&mut out, 0); // disk with central dir
    push_u16(&mut out, count);
    push_u16(&mut out, count);
    push_u32(&mut out, central_size);
    push_u32(&mut out, central_offset);
    push_u16(&mut out, 0); // comment length

    Ok(out)
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
