//! Safe, bounded reading of JAR (ZIP) files.
//! Archive structure is validated before any metadata is consumed.

use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use zip::ZipArchive;

pub const MAX_JAR_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_ENTRY_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("cannot open file: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid or corrupt jar: {0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("unsafe ZIP structure: {0}")]
    UnsafeStructure(String),

    #[error("JAR exceeds size limit: {size} bytes (limit {limit})")]
    JarTooLarge { size: u64, limit: u64 },

    #[error("entry `{name}` is too large ({size} bytes, limit {limit})")]
    TooLarge { name: String, size: u64, limit: u64 },

    #[error("entry `{0}` is not valid UTF-8")]
    NotUtf8(String),

    #[error("entry `{0}` not found")]
    Missing(String),
}

const ZIP_LOCAL_FILE_HEADER: u32 = 0x04034b50;
const ZIP_CENTRAL_FILE_HEADER: u32 = 0x02014b50;
const ZIP_DATA_DESCRIPTOR: u32 = 0x08074b50;

fn zip_u16(data: &[u8], offset: usize) -> Result<u16, String> {
    let bytes = data
        .get(offset..offset + 2)
        .ok_or_else(|| "truncated ZIP u16 field".to_owned())?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn zip_u32(data: &[u8], offset: usize) -> Result<u32, String> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or_else(|| "truncated ZIP u32 field".to_owned())?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn zip_u64(data: &[u8], offset: usize) -> Result<u64, String> {
    let bytes = data
        .get(offset..offset + 8)
        .ok_or_else(|| "truncated ZIP u64 field".to_owned())?;
    Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
}

fn zip_checked_end(start: u64, length: u64, limit: u64) -> Result<u64, String> {
    let end = start
        .checked_add(length)
        .ok_or_else(|| "ZIP offset overflow".to_owned())?;
    if end > limit {
        return Err("ZIP record exceeds archive boundary".to_owned());
    }
    Ok(end)
}

struct Zip64Values {
    uncompressed_size: Option<u64>,
    compressed_size: Option<u64>,
    local_header_offset: Option<u64>,
    disk_number_start: Option<u32>,
}

fn parse_zip64_extra(
    extra: &[u8],
    need_uncompressed: bool,
    need_compressed: bool,
    need_local_offset: bool,
    need_disk_start: bool,
) -> Result<Zip64Values, String> {
    let mut cursor = 0usize;
    let mut zip64_data: Option<&[u8]> = None;

    while cursor < extra.len() {
        if extra.len() - cursor < 4 {
            return Err("truncated ZIP extra-field header".to_owned());
        }

        let kind = zip_u16(extra, cursor)?;
        let length = zip_u16(extra, cursor + 2)? as usize;
        cursor += 4;

        let end = cursor
            .checked_add(length)
            .ok_or_else(|| "ZIP extra-field length overflow".to_owned())?;

        let data = extra
            .get(cursor..end)
            .ok_or_else(|| "truncated ZIP extra field".to_owned())?;

        if kind == 0x0001 && zip64_data.replace(data).is_some() {
            return Err("duplicate ZIP64 extra field".to_owned());
        }

        cursor = end;
    }

    let required = usize::from(need_uncompressed) * 8
        + usize::from(need_compressed) * 8
        + usize::from(need_local_offset) * 8
        + usize::from(need_disk_start) * 4;

    let data = match zip64_data {
        Some(data) if data.len() == required => data,
        Some(_) => return Err("invalid ZIP64 extra-field length".to_owned()),
        None if required == 0 => &[],
        None => return Err("missing required ZIP64 extra field".to_owned()),
    };

    let mut offset = 0usize;

    let uncompressed_size = if need_uncompressed {
        let value = zip_u64(data, offset)?;
        offset += 8;
        Some(value)
    } else {
        None
    };

    let compressed_size = if need_compressed {
        let value = zip_u64(data, offset)?;
        offset += 8;
        Some(value)
    } else {
        None
    };

    let local_header_offset = if need_local_offset {
        let value = zip_u64(data, offset)?;
        offset += 8;
        Some(value)
    } else {
        None
    };

    let disk_number_start = if need_disk_start {
        let value = zip_u32(data, offset)?;
        offset += 4;
        Some(value)
    } else {
        None
    };

    if offset != data.len() {
        return Err("ZIP64 extra-field parsing length mismatch".to_owned());
    }

    Ok(Zip64Values {
        uncompressed_size,
        compressed_size,
        local_header_offset,
        disk_number_start,
    })
}

#[allow(deprecated)]
fn zip_compression_code(method: zip::CompressionMethod) -> u16 {
    method.to_u16()
}

fn reject_duplicate_raw_zip_names(
    file: &mut File,
    central_start: u64,
    file_len: u64,
) -> Result<(), String> {
    use std::collections::BTreeSet;

    file.seek(SeekFrom::Start(central_start))
        .map_err(|e| format!("cannot seek to ZIP central directory: {e}"))?;

    let mut names = BTreeSet::<Vec<u8>>::new();

    loop {
        let position = file
            .stream_position()
            .map_err(|e| format!("cannot inspect ZIP directory position: {e}"))?;

        zip_checked_end(position, 4, file_len)?;

        let mut signature = [0u8; 4];
        file.read_exact(&mut signature)
            .map_err(|e| format!("cannot read ZIP directory signature: {e}"))?;

        match u32::from_le_bytes(signature) {
            ZIP_CENTRAL_FILE_HEADER => {
                let mut header = [0u8; 42];
                file.read_exact(&mut header)
                    .map_err(|e| format!("truncated ZIP central header: {e}"))?;

                let name_len = zip_u16(&header, 24)? as usize;
                let extra_len = zip_u16(&header, 26)? as usize;
                let comment_len = zip_u16(&header, 28)? as usize;

                let variable_len = name_len
                    .checked_add(extra_len)
                    .and_then(|v| v.checked_add(comment_len))
                    .ok_or_else(|| "ZIP central variable length overflow".to_owned())?;

                let variable_start = file
                    .stream_position()
                    .map_err(|e| format!("cannot inspect ZIP directory: {e}"))?;
                let variable_end = zip_checked_end(variable_start, variable_len as u64, file_len)?;

                let mut name = vec![0u8; name_len];
                file.read_exact(&mut name)
                    .map_err(|e| format!("cannot read ZIP filename: {e}"))?;

                if !names.insert(name.clone()) {
                    if matches!(
                        name.as_slice(),
                        b"fabric.mod.json"
                            | b"META-INF/mods.toml"
                            | b"META-INF/neoforge.mods.toml"
                            | b"mcmod.info"
                    ) {
                        return Err("duplicate Mod metadata ZIP entry".to_owned());
                    }
                    return Err(format!(
                        "duplicate ZIP entry filename: {}",
                        String::from_utf8_lossy(&name)
                    ));
                }

                file.seek(SeekFrom::Start(variable_end))
                    .map_err(|e| format!("cannot seek to next ZIP entry: {e}"))?;
            }
            0x06054b50 | 0x06064b50 => return Ok(()),
            _ => {
                return Err(format!(
                    "invalid ZIP central directory record at offset {position}"
                ));
            }
        }
    }
}

fn validate_zip64_before_parsing(file: &mut File, file_len: u64) -> Result<(), String> {
    const EOCD_SIGNATURE: u32 = 0x06054b50;
    const ZIP64_EOCD_SIGNATURE: u32 = 0x06064b50;
    const ZIP64_LOCATOR_SIGNATURE: u32 = 0x07064b50;
    const MAX_EOCD_SEARCH: u64 = 22 + u16::MAX as u64;

    fn candidate_at(
        file: &mut File,
        position: u64,
        locator_start: u64,
    ) -> Result<Option<[u8; 56]>, String> {
        if position
            .checked_add(56)
            .map_or(true, |end| end > locator_start)
        {
            return Ok(None);
        }

        file.seek(SeekFrom::Start(position))
            .map_err(|e| format!("cannot seek to ZIP64 EOCD: {e}"))?;

        let mut record = [0u8; 56];
        file.read_exact(&mut record)
            .map_err(|e| format!("cannot read ZIP64 EOCD: {e}"))?;

        if zip_u32(&record, 0)? != ZIP64_EOCD_SIGNATURE {
            return Ok(None);
        }

        let record_size = zip_u64(&record, 4)?;
        if record_size < 44 {
            return Ok(None);
        }

        let record_end = position
            .checked_add(12)
            .and_then(|v| v.checked_add(record_size))
            .ok_or_else(|| "ZIP64 EOCD record length overflow".to_owned())?;

        if record_end != locator_start {
            return Ok(None);
        }

        Ok(Some(record))
    }

    if file_len < 22 {
        return Err("truncated ZIP end-of-central-directory record".to_owned());
    }

    let tail_start = file_len.saturating_sub(MAX_EOCD_SEARCH);
    file.seek(SeekFrom::Start(tail_start))
        .map_err(|e| format!("cannot seek to ZIP end record: {e}"))?;

    let mut tail = Vec::new();
    file.read_to_end(&mut tail)
        .map_err(|e| format!("cannot read ZIP end record: {e}"))?;

    let eocd = (0..=tail.len() - 22)
        .rev()
        .find(|&i| {
            zip_u32(&tail, i).ok() == Some(EOCD_SIGNATURE)
                && zip_u16(&tail, i + 20)
                    .ok()
                    .is_some_and(|n| i + 22 + n as usize == tail.len())
        })
        .ok_or_else(|| "missing or malformed ZIP end-of-central-directory record".to_owned())?;

    let eocd_abs = tail_start + eocd as u64;
    let Some(locator_start) = eocd_abs.checked_sub(20) else {
        return Ok(());
    };

    file.seek(SeekFrom::Start(locator_start))
        .map_err(|e| format!("cannot seek to ZIP64 locator: {e}"))?;

    let mut locator = [0u8; 20];
    file.read_exact(&mut locator)
        .map_err(|e| format!("cannot read ZIP64 locator: {e}"))?;

    if zip_u32(&locator, 0)? != ZIP64_LOCATOR_SIGNATURE {
        return Ok(());
    }

    let locator_disk = zip_u32(&locator, 4)?;
    let zip64_relative_offset = zip_u64(&locator, 8)?;
    let disk_count = zip_u32(&locator, 16)?;

    if locator_disk != 0 || disk_count != 1 {
        return Err("multi-disk ZIP64 archives are not supported".to_owned());
    }

    // First try the usual archive-relative offset (no SFX prefix).
    // If it does not identify a complete record, locate the record by its
    // signature and declared variable-length boundary. This supports SFX
    // prefixes and ZIP64 extensible data sectors.
    let mut found = candidate_at(file, zip64_relative_offset, locator_start)?;
    let mut found_position = found.map(|_| zip64_relative_offset);

    if found.is_none() {
        const CHUNK_SIZE: u64 = 64 * 1024;
        const CANDIDATE_SIZE: usize = 56;
        let mut scan_end = locator_start;
        let mut matches = 0usize;

        while scan_end > 0 {
            let scan_start = scan_end.saturating_sub(CHUNK_SIZE);
            // 55-byte overlap ensures every 56-byte candidate is fully visible.
            let read_end = scan_end
                .saturating_add((CANDIDATE_SIZE - 1) as u64)
                .min(locator_start);
            let read_len = usize::try_from(read_end - scan_start)
                .map_err(|_| "ZIP64 scan range is too large".to_owned())?;

            file.seek(SeekFrom::Start(scan_start))
                .map_err(|e| format!("cannot seek while locating ZIP64 EOCD: {e}"))?;
            let mut chunk = vec![0u8; read_len];
            file.read_exact(&mut chunk)
                .map_err(|e| format!("cannot read while locating ZIP64 EOCD: {e}"))?;

            if chunk.len() >= CANDIDATE_SIZE {
                for i in (0..=chunk.len() - CANDIDATE_SIZE).rev() {
                    let position = scan_start + i as u64;
                    if position >= scan_end || zip_u32(&chunk, i).ok() != Some(ZIP64_EOCD_SIGNATURE)
                    {
                        continue;
                    }

                    let record_size = zip_u64(&chunk, i + 4)?;
                    if record_size < 44
                        || position
                            .checked_add(12)
                            .and_then(|v| v.checked_add(record_size))
                            != Some(locator_start)
                    {
                        continue;
                    }

                    // Reject structurally implausible signatures inside extensible data.
                    let disk = zip_u32(&chunk, i + 16)?;
                    let central_disk = zip_u32(&chunk, i + 20)?;
                    let entries_disk = zip_u64(&chunk, i + 24)?;
                    let entries_total = zip_u64(&chunk, i + 32)?;

                    if disk != 0 || central_disk != 0 || entries_disk != entries_total {
                        continue;
                    }

                    matches += 1;
                    if matches > 1 {
                        return Err("ambiguous ZIP64 EOCD record".to_owned());
                    }

                    let mut record = [0u8; CANDIDATE_SIZE];
                    record.copy_from_slice(&chunk[i..i + CANDIDATE_SIZE]);
                    found = Some(record);
                    found_position = Some(position);
                }
            }

            scan_end = scan_start;
        }
    }
    let zip64_abs =
        found_position.ok_or_else(|| "missing or malformed ZIP64 EOCD record".to_owned())?;
    let zip64 = found.unwrap();

    // The locator offset is archive-relative. A physical record before that
    // offset indicates an invalid locator (or an impossible archive prefix).
    let _archive_offset = zip64_abs
        .checked_sub(zip64_relative_offset)
        .ok_or_else(|| "ZIP64 EOCD does not immediately follow central directory".to_owned())?;

    let zip64_disk = zip_u32(&zip64, 16)?;
    let zip64_central_disk = zip_u32(&zip64, 20)?;
    let zip64_entries_on_disk = zip_u64(&zip64, 24)?;
    let zip64_total_entries = zip_u64(&zip64, 32)?;
    let zip64_central_size = zip_u64(&zip64, 40)?;
    let zip64_central_offset = zip_u64(&zip64, 48)?;

    if zip64_disk != 0 || zip64_central_disk != 0 {
        return Err("invalid or multi-disk ZIP64 directory".to_owned());
    }

    if zip64_entries_on_disk != zip64_total_entries {
        return Err("ZIP64 EOCD entry count mismatch".to_owned());
    }

    let declared_central_end = zip64_central_offset
        .checked_add(zip64_central_size)
        .ok_or_else(|| "ZIP64 central directory declaration overflow".to_owned())?;

    if declared_central_end != zip64_relative_offset {
        return Err("ZIP64 central directory declaration mismatch".to_owned());
    }

    let entries_on_disk = zip_u16(&tail, eocd + 8)?;
    let total_entries = zip_u16(&tail, eocd + 10)?;
    let central_size = zip_u32(&tail, eocd + 12)?;
    let central_offset = zip_u32(&tail, eocd + 16)?;

    if entries_on_disk != u16::MAX && u64::from(entries_on_disk) != zip64_entries_on_disk {
        return Err("ZIP32/ZIP64 entry count mismatch".to_owned());
    }
    if total_entries != u16::MAX && u64::from(total_entries) != zip64_total_entries {
        return Err("ZIP32/ZIP64 total entry count mismatch".to_owned());
    }
    if central_size != u32::MAX && u64::from(central_size) != zip64_central_size {
        return Err("ZIP32/ZIP64 central size mismatch".to_owned());
    }
    if central_offset != u32::MAX && u64::from(central_offset) != zip64_central_offset {
        return Err("ZIP32/ZIP64 central offset mismatch".to_owned());
    }

    Ok(())
}

fn validate_zip_end_records(
    file: &mut File,
    file_len: u64,
    central_start: u64,
    central_end: u64,
    archive_offset: u64,
    raw_entries: usize,
) -> Result<(), String> {
    const EOCD_SIGNATURE: u32 = 0x06054b50;
    const ZIP64_EOCD_SIGNATURE: u32 = 0x06064b50;
    const ZIP64_LOCATOR_SIGNATURE: u32 = 0x07064b50;
    const MAX_EOCD_SEARCH: u64 = 22 + u16::MAX as u64;

    if file_len < 22 {
        return Err("truncated ZIP end-of-central-directory record".to_owned());
    }

    let tail_start = file_len.saturating_sub(MAX_EOCD_SEARCH);
    file.seek(SeekFrom::Start(tail_start))
        .map_err(|e| format!("cannot seek to ZIP end record: {e}"))?;

    let mut tail = Vec::new();
    file.read_to_end(&mut tail)
        .map_err(|e| format!("cannot read ZIP end record: {e}"))?;

    let eocd = (0..=tail.len() - 22)
        .rev()
        .find(|&i| {
            zip_u32(&tail, i).ok() == Some(EOCD_SIGNATURE)
                && zip_u16(&tail, i + 20)
                    .ok()
                    .is_some_and(|n| i + 22 + n as usize == tail.len())
        })
        .ok_or_else(|| "missing or malformed ZIP end-of-central-directory record".to_owned())?;

    let eocd_abs = tail_start + eocd as u64;

    let disk_number = zip_u16(&tail, eocd + 4)?;
    let central_disk = zip_u16(&tail, eocd + 6)?;
    let entries_on_disk = zip_u16(&tail, eocd + 8)?;
    let total_entries = zip_u16(&tail, eocd + 10)?;
    let central_size = zip_u32(&tail, eocd + 12)?;
    let central_offset = zip_u32(&tail, eocd + 16)?;

    if disk_number != 0 || central_disk != 0 {
        return Err("multi-disk ZIP archives are not supported".to_owned());
    }

    let locator_start = eocd_abs.checked_sub(20);
    let mut locator = [0u8; 20];
    let has_zip64_locator = if let Some(position) = locator_start {
        file.seek(SeekFrom::Start(position))
            .map_err(|e| format!("cannot seek to ZIP64 locator: {e}"))?;
        file.read_exact(&mut locator)
            .map_err(|e| format!("cannot read ZIP64 locator: {e}"))?;
        zip_u32(&locator, 0)? == ZIP64_LOCATOR_SIGNATURE
    } else {
        false
    };

    let has_zip32_sentinel = entries_on_disk == u16::MAX
        || total_entries == u16::MAX
        || central_size == u32::MAX
        || central_offset == u32::MAX;

    if has_zip64_locator {
        let locator_start = locator_start.unwrap();

        let locator_disk = zip_u32(&locator, 4)?;
        let zip64_relative_offset = zip_u64(&locator, 8)?;
        let disk_count = zip_u32(&locator, 16)?;

        if locator_disk != 0 || disk_count != 1 {
            return Err("multi-disk ZIP64 archives are not supported".to_owned());
        }

        let zip64_abs = zip64_relative_offset
            .checked_add(archive_offset)
            .ok_or_else(|| "ZIP64 EOCD offset overflow".to_owned())?;

        if zip64_abs != central_end {
            return Err("ZIP64 EOCD does not immediately follow central directory".to_owned());
        }

        zip_checked_end(zip64_abs, 56, locator_start)?;

        file.seek(SeekFrom::Start(zip64_abs))
            .map_err(|e| format!("cannot seek to ZIP64 EOCD: {e}"))?;

        let mut zip64 = [0u8; 56];
        file.read_exact(&mut zip64)
            .map_err(|e| format!("truncated ZIP64 EOCD: {e}"))?;

        if zip_u32(&zip64, 0)? != ZIP64_EOCD_SIGNATURE {
            return Err("invalid ZIP64 EOCD signature".to_owned());
        }

        let record_size = zip_u64(&zip64, 4)?;
        if record_size < 44 {
            return Err("invalid ZIP64 EOCD record size".to_owned());
        }

        let record_end = zip64_abs
            .checked_add(12)
            .and_then(|v| v.checked_add(record_size))
            .ok_or_else(|| "ZIP64 EOCD record length overflow".to_owned())?;

        if record_end != locator_start {
            return Err("ZIP64 EOCD record boundary mismatch".to_owned());
        }

        let zip64_disk = zip_u32(&zip64, 16)?;
        let zip64_central_disk = zip_u32(&zip64, 20)?;
        let zip64_entries_on_disk = zip_u64(&zip64, 24)?;
        let zip64_total_entries = zip_u64(&zip64, 32)?;
        let zip64_central_size = zip_u64(&zip64, 40)?;
        let zip64_central_offset = zip_u64(&zip64, 48)?;

        if zip64_disk != 0
            || zip64_central_disk != 0
            || zip64_entries_on_disk != zip64_total_entries
        {
            return Err("invalid or multi-disk ZIP64 directory".to_owned());
        }

        if zip64_total_entries != raw_entries as u64 {
            return Err("ZIP64 EOCD entry count mismatch".to_owned());
        }

        let declared_start = zip64_central_offset
            .checked_add(archive_offset)
            .ok_or_else(|| "ZIP64 central directory offset overflow".to_owned())?;

        let declared_end = central_start
            .checked_add(zip64_central_size)
            .ok_or_else(|| "ZIP64 central directory size overflow".to_owned())?;

        if declared_start != central_start || declared_end != zip64_abs {
            return Err("ZIP64 central directory declaration mismatch".to_owned());
        }

        if entries_on_disk != u16::MAX && u64::from(entries_on_disk) != zip64_entries_on_disk {
            return Err("ZIP32/ZIP64 entry count mismatch".to_owned());
        }

        if total_entries != u16::MAX && u64::from(total_entries) != zip64_total_entries {
            return Err("ZIP32/ZIP64 total entry count mismatch".to_owned());
        }

        if central_size != u32::MAX && u64::from(central_size) != zip64_central_size {
            return Err("ZIP32/ZIP64 central size mismatch".to_owned());
        }

        if central_offset != u32::MAX && u64::from(central_offset) != zip64_central_offset {
            return Err("ZIP32/ZIP64 central offset mismatch".to_owned());
        }

        return Ok(());
    }

    if has_zip32_sentinel {
        return Err("ZIP64 sentinel fields without ZIP64 locator".to_owned());
    }

    if eocd_abs != central_end {
        return Err("ZIP central directory does not end at EOCD".to_owned());
    }

    if entries_on_disk != total_entries {
        return Err("ZIP entry counts differ across disks".to_owned());
    }

    let declared_start = u64::from(central_offset)
        .checked_add(archive_offset)
        .ok_or_else(|| "ZIP central directory offset overflow".to_owned())?;

    let declared_end = central_start
        .checked_add(u64::from(central_size))
        .ok_or_else(|| "ZIP central directory size overflow".to_owned())?;

    if declared_start != central_start
        || declared_end != central_end
        || u64::from(total_entries) != raw_entries as u64
    {
        return Err("ZIP EOCD central directory declaration mismatch".to_owned());
    }

    Ok(())
}

fn validate_zip_structure(
    mut file: &mut File,
    archive: &mut ZipArchive<File>,
) -> Result<(), String> {
    use std::collections::BTreeSet;

    let file_len = file
        .metadata()
        .map_err(|error| format!("cannot inspect JAR length: {error}"))?
        .len();

    let central_start = archive.central_directory_start();
    let archive_offset = archive.offset();

    if central_start >= file_len {
        return Err("invalid ZIP central directory offset".to_owned());
    }

    reject_duplicate_raw_zip_names(&mut file, central_start, file_len)?;

    file.seek(SeekFrom::Start(central_start))
        .map_err(|error| format!("cannot seek to ZIP central directory: {error}"))?;

    let mut names = BTreeSet::<Vec<u8>>::new();
    let mut entry_ranges = Vec::<(u64, u64)>::new();
    let mut index = 0usize;
    let central_end;

    loop {
        let record_start = file
            .stream_position()
            .map_err(|error| format!("cannot inspect ZIP directory position: {error}"))?;

        if zip_checked_end(record_start, 4, file_len).is_err() {
            return Err("truncated ZIP central directory".to_owned());
        }

        let mut signature = [0u8; 4];
        file.read_exact(&mut signature)
            .map_err(|error| format!("cannot read ZIP directory signature: {error}"))?;

        match u32::from_le_bytes(signature) {
            ZIP_CENTRAL_FILE_HEADER => {
                let mut header = [0u8; 42];
                file.read_exact(&mut header)
                    .map_err(|error| format!("truncated ZIP central header: {error}"))?;

                let flags = zip_u16(&header, 4)?;
                let method = zip_u16(&header, 6)?;
                let crc = zip_u32(&header, 12)?;
                let compressed_32 = zip_u32(&header, 16)?;
                let uncompressed_32 = zip_u32(&header, 20)?;
                let name_len = zip_u16(&header, 24)? as usize;
                let extra_len = zip_u16(&header, 26)? as usize;
                let comment_len = zip_u16(&header, 28)? as usize;
                let local_offset_32 = zip_u32(&header, 38)?;

                let disk_start_16 = zip_u16(&header, 30)?;
                if disk_start_16 != 0 && disk_start_16 != u16::MAX {
                    return Err("multi-disk ZIP entries are not supported".to_owned());
                }

                let variable_len = name_len
                    .checked_add(extra_len)
                    .and_then(|v| v.checked_add(comment_len))
                    .ok_or_else(|| "ZIP central variable length overflow".to_owned())?;

                let variable_start = file
                    .stream_position()
                    .map_err(|e| format!("cannot inspect central directory: {e}"))?;
                let variable_end = zip_checked_end(variable_start, variable_len as u64, file_len)?;

                let mut raw_name = vec![0u8; name_len];
                file.read_exact(&mut raw_name)
                    .map_err(|e| format!("cannot read ZIP filename: {e}"))?;

                if !names.insert(raw_name.clone()) {
                    if matches!(
                        raw_name.as_slice(),
                        b"fabric.mod.json"
                            | b"META-INF/mods.toml"
                            | b"META-INF/neoforge.mods.toml"
                            | b"mcmod.info"
                    ) {
                        return Err("duplicate Mod metadata ZIP entry".to_owned());
                    }
                    return Err(format!(
                        "duplicate ZIP entry filename: {}",
                        String::from_utf8_lossy(&raw_name)
                    ));
                }

                let mut extra = vec![0u8; extra_len];
                file.read_exact(&mut extra)
                    .map_err(|e| format!("cannot read central ZIP extra field: {e}"))?;

                let zip64 = parse_zip64_extra(
                    &extra,
                    uncompressed_32 == u32::MAX,
                    compressed_32 == u32::MAX,
                    local_offset_32 == u32::MAX,
                    disk_start_16 == u16::MAX,
                )?;

                if zip64.disk_number_start.unwrap_or(0) != 0 {
                    return Err("multi-disk ZIP64 entries are not supported".to_owned());
                }

                let compressed_size = zip64.compressed_size.unwrap_or(u64::from(compressed_32));
                let uncompressed_size = zip64
                    .uncompressed_size
                    .unwrap_or(u64::from(uncompressed_32));
                let local_offset = zip64
                    .local_header_offset
                    .unwrap_or(u64::from(local_offset_32));

                let entry = archive
                    .by_index_raw(index)
                    .map_err(|e| format!("cannot inspect ZIP entry {index}: {e}"))?;

                if entry.central_header_start() != record_start
                    || entry.name_raw() != raw_name.as_slice()
                    || entry.compressed_size() != compressed_size
                    || entry.size() != uncompressed_size
                    || entry.crc32() != crc
                    || zip_compression_code(entry.compression()) != method
                {
                    return Err(format!("ZIP central index mismatch at entry {index}"));
                }

                let local_start = local_offset
                    .checked_add(archive_offset)
                    .ok_or_else(|| "ZIP local header offset overflow".to_owned())?;

                if entry.header_start() != local_start {
                    return Err(format!("ZIP local header offset mismatch at entry {index}"));
                }

                file.seek(SeekFrom::Start(local_start))
                    .map_err(|e| format!("cannot seek to ZIP local header: {e}"))?;

                let mut local = [0u8; 30];
                file.read_exact(&mut local)
                    .map_err(|e| format!("truncated ZIP local header: {e}"))?;

                if zip_u32(&local, 0)? != ZIP_LOCAL_FILE_HEADER {
                    return Err(format!("invalid ZIP local header at entry {index}"));
                }

                let local_flags = zip_u16(&local, 6)?;
                let local_method = zip_u16(&local, 8)?;
                let local_crc = zip_u32(&local, 14)?;
                let local_compressed_32 = zip_u32(&local, 18)?;
                let local_uncompressed_32 = zip_u32(&local, 22)?;
                let local_name_len = zip_u16(&local, 26)? as usize;
                let local_extra_len = zip_u16(&local, 28)? as usize;

                if local_flags != flags || local_method != method {
                    return Err(format!(
                        "ZIP local/central flags or method mismatch at entry {index}"
                    ));
                }
                if local_name_len != name_len {
                    return Err(format!(
                        "ZIP local/central filename length mismatch at entry {index}"
                    ));
                }

                let mut local_name = vec![0u8; local_name_len];
                file.read_exact(&mut local_name)
                    .map_err(|e| format!("truncated ZIP local filename: {e}"))?;
                if local_name != raw_name {
                    return Err(format!(
                        "ZIP local/central filename mismatch at entry {index}"
                    ));
                }

                let mut local_extra = vec![0u8; local_extra_len];
                file.read_exact(&mut local_extra)
                    .map_err(|e| format!("truncated ZIP local extra field: {e}"))?;

                let data_start = zip_checked_end(
                    local_start,
                    30u64 + local_name_len as u64 + local_extra_len as u64,
                    file_len,
                )?;

                if entry.data_start() != Some(data_start) {
                    return Err(format!("ZIP data offset mismatch at entry {index}"));
                }

                let descriptor = flags & (1 << 3) != 0;
                if !descriptor {
                    if local_crc != crc {
                        return Err(format!("ZIP local CRC mismatch at entry {index}"));
                    }

                    let local_zip64 = parse_zip64_extra(
                        &local_extra,
                        local_uncompressed_32 == u32::MAX,
                        local_compressed_32 == u32::MAX,
                        false,
                        false,
                    )?;

                    let local_compressed = local_zip64
                        .compressed_size
                        .unwrap_or(u64::from(local_compressed_32));
                    let local_uncompressed = local_zip64
                        .uncompressed_size
                        .unwrap_or(u64::from(local_uncompressed_32));

                    if local_compressed != compressed_size
                        || local_uncompressed != uncompressed_size
                    {
                        return Err(format!("ZIP local size mismatch at entry {index}"));
                    }
                }

                let data_end = zip_checked_end(data_start, compressed_size, central_start)?;

                let range_end = if descriptor {
                    let descriptor_start = data_end;
                    file.seek(SeekFrom::Start(descriptor_start))
                        .map_err(|e| format!("cannot seek to ZIP data descriptor: {e}"))?;

                    let mut descriptor_bytes = [0u8; 24];
                    let available = central_start.saturating_sub(descriptor_start).min(24) as usize;
                    if available < 12 {
                        return Err(format!("truncated ZIP data descriptor at entry {index}"));
                    }
                    file.read_exact(&mut descriptor_bytes[..available])
                        .map_err(|e| format!("cannot read ZIP data descriptor: {e}"))?;

                    let zip64_descriptor = compressed_size > u32::MAX as u64
                        || uncompressed_size > u32::MAX as u64
                        || compressed_32 == u32::MAX
                        || uncompressed_32 == u32::MAX;

                    let mut matched = None;
                    for signed in [true, false] {
                        let prefix = if signed { 4 } else { 0 };
                        let required = prefix + if zip64_descriptor { 20 } else { 12 };
                        if available < required {
                            continue;
                        }

                        if signed && zip_u32(&descriptor_bytes, 0)? != ZIP_DATA_DESCRIPTOR {
                            continue;
                        }

                        let candidate_crc = zip_u32(&descriptor_bytes, prefix)?;
                        let (candidate_compressed, candidate_uncompressed) = if zip64_descriptor {
                            (
                                zip_u64(&descriptor_bytes, prefix + 4)?,
                                zip_u64(&descriptor_bytes, prefix + 12)?,
                            )
                        } else {
                            (
                                u64::from(zip_u32(&descriptor_bytes, prefix + 4)?),
                                u64::from(zip_u32(&descriptor_bytes, prefix + 8)?),
                            )
                        };

                        if candidate_crc == crc
                            && candidate_compressed == compressed_size
                            && candidate_uncompressed == uncompressed_size
                        {
                            let descriptor_end =
                                zip_checked_end(descriptor_start, required as u64, central_start)?;
                            matched = Some(descriptor_end);
                            break;
                        }
                    }

                    matched
                        .ok_or_else(|| format!("invalid ZIP data descriptor at entry {index}"))?
                } else {
                    data_end
                };

                entry_ranges.push((local_start, range_end));
                index = index
                    .checked_add(1)
                    .ok_or_else(|| "ZIP entry count overflow".to_owned())?;

                file.seek(SeekFrom::Start(variable_end))
                    .map_err(|e| format!("cannot seek to next ZIP central entry: {e}"))?;
            }

            0x06054b50 | 0x06064b50 => {
                central_end = Some(record_start);
                break;
            }

            _ => {
                return Err(format!(
                    "invalid ZIP central directory record at offset {record_start}"
                ));
            }
        }
    }

    let central_end =
        central_end.ok_or_else(|| "missing ZIP end-of-central-directory record".to_owned())?;
    validate_zip_end_records(
        &mut file,
        file_len,
        central_start,
        central_end,
        archive_offset,
        index,
    )?;

    if index != archive.len() {
        return Err(format!(
            "ZIP central directory count mismatch: raw={index}, parsed={}",
            archive.len()
        ));
    }

    entry_ranges.sort_unstable_by_key(|range| range.0);
    for pair in entry_ranges.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err("overlapping ZIP local entry ranges".to_owned());
        }
    }

    Ok(())
}

pub struct JarArchive {
    inner: ZipArchive<File>,
    names: HashSet<String>,
}

impl JarArchive {
    pub fn open(path: &Path) -> Result<Self, ArchiveError> {
        // Check the opened file, not a separate path metadata lookup.
        let mut file = File::open(path)?;
        let file_size = file.metadata()?.len();

        if file_size > MAX_JAR_BYTES {
            return Err(ArchiveError::JarTooLarge {
                size: file_size,
                limit: MAX_JAR_BYTES,
            });
        }

        // Clone the already-open file handle: validation and ZIP parsing
        // operate on the same underlying file, avoiding a second path lookup.
        validate_zip64_before_parsing(&mut file, file_size)
            .map_err(ArchiveError::UnsafeStructure)?;
        let mut inner = ZipArchive::new(file.try_clone()?)?;

        // Inspect raw central-directory records and local headers before
        // trusting the ZIP library's parsed filename index.
        validate_zip_structure(&mut file, &mut inner).map_err(ArchiveError::UnsafeStructure)?;

        // Retain the ZIP library's independent consistency checks.
        inner.validate_header_consistency()?;

        let names = inner
            .file_names()
            .map(|name| name.map(|name| name.into_owned()))
            .collect::<Result<HashSet<_>, zip::result::ZipError>>()?;

        Ok(Self { inner, names })
    }

    pub fn has_entry(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    pub fn read_text(&mut self, name: &str) -> Result<String, ArchiveError> {
        if !self.has_entry(name) {
            return Err(ArchiveError::Missing(name.to_owned()));
        }

        let entry = self.inner.by_name(name)?;
        let declared = entry.size();

        if declared > MAX_ENTRY_BYTES {
            return Err(ArchiveError::TooLarge {
                name: name.to_owned(),
                size: declared,
                limit: MAX_ENTRY_BYTES,
            });
        }

        // Declared sizes are untrusted; cap the actual decompressed read too.
        let mut buf = Vec::with_capacity(declared as usize);
        entry.take(MAX_ENTRY_BYTES + 1).read_to_end(&mut buf)?;

        if buf.len() as u64 > MAX_ENTRY_BYTES {
            return Err(ArchiveError::TooLarge {
                name: name.to_owned(),
                size: buf.len() as u64,
                limit: MAX_ENTRY_BYTES,
            });
        }

        let text = String::from_utf8(buf).map_err(|_| ArchiveError::NotUtf8(name.to_owned()))?;

        Ok(text)
    }

    /// `Implementation-Version` from the manifest; used to resolve `${file.jarVersion}`.
    pub fn jar_version(&mut self) -> Option<String> {
        let manifest = self.read_text("META-INF/MANIFEST.MF").ok()?;

        manifest
            .lines()
            .find_map(|line| line.strip_prefix("Implementation-Version:"))
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    fn test_path(label: &str) -> PathBuf {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "mod-engine-archive-{}-{id}-{label}.jar",
            std::process::id()
        ))
    }

    fn put_u16(out: &mut Vec<u8>, value: u16) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn put_u32(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB88320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    // Construct ordinary stored ZIP32 entries without relying on a ZIP writer.
    // This also lets tests construct duplicate filenames deliberately.
    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();

        for (name, payload) in entries {
            let name = name.as_bytes();
            let name_len = u16::try_from(name.len()).unwrap();
            let size = u32::try_from(payload.len()).unwrap();
            let checksum = crc32(payload);
            let local_offset = u32::try_from(out.len()).unwrap();

            put_u32(&mut out, 0x04034b50);
            put_u16(&mut out, 20);
            put_u16(&mut out, 0);
            put_u16(&mut out, 0);
            put_u16(&mut out, 0);
            put_u16(&mut out, 0);
            put_u32(&mut out, checksum);
            put_u32(&mut out, size);
            put_u32(&mut out, size);
            put_u16(&mut out, name_len);
            put_u16(&mut out, 0);
            out.extend_from_slice(name);
            out.extend_from_slice(payload);

            put_u32(&mut central, 0x02014b50);
            put_u16(&mut central, 20);
            put_u16(&mut central, 20);
            put_u16(&mut central, 0);
            put_u16(&mut central, 0);
            put_u16(&mut central, 0);
            put_u16(&mut central, 0);
            put_u32(&mut central, checksum);
            put_u32(&mut central, size);
            put_u32(&mut central, size);
            put_u16(&mut central, name_len);
            put_u16(&mut central, 0);
            put_u16(&mut central, 0);
            put_u16(&mut central, 0);
            put_u16(&mut central, 0);
            put_u32(&mut central, 0);
            put_u32(&mut central, local_offset);
            central.extend_from_slice(name);
        }

        let central_offset = u32::try_from(out.len()).unwrap();
        let central_size = u32::try_from(central.len()).unwrap();
        out.extend_from_slice(&central);

        let count = u16::try_from(entries.len()).unwrap();
        put_u32(&mut out, 0x06054b50);
        put_u16(&mut out, 0);
        put_u16(&mut out, 0);
        put_u16(&mut out, count);
        put_u16(&mut out, count);
        put_u32(&mut out, central_size);
        put_u32(&mut out, central_offset);
        put_u16(&mut out, 0);

        out
    }

    fn make_zip32_descriptor(
        name: &str,
        payload: &[u8],
        signed: bool,
        corrupt_crc: bool,
    ) -> Vec<u8> {
        let name = name.as_bytes();
        let name_len = u16::try_from(name.len()).unwrap();
        let size = u32::try_from(payload.len()).unwrap();
        let checksum = crc32(payload);
        let mut out = Vec::new();
        let mut central = Vec::new();

        put_u32(&mut out, 0x04034b50);
        put_u16(&mut out, 20);
        put_u16(&mut out, 1 << 3);
        put_u16(&mut out, 0);
        put_u16(&mut out, 0);
        put_u16(&mut out, 0);
        put_u32(&mut out, 0);
        put_u32(&mut out, 0);
        put_u32(&mut out, 0);
        put_u16(&mut out, name_len);
        put_u16(&mut out, 0);
        out.extend_from_slice(name);
        out.extend_from_slice(payload);

        if signed {
            put_u32(&mut out, 0x08074b50);
        }
        put_u32(&mut out, if corrupt_crc { checksum ^ 1 } else { checksum });
        put_u32(&mut out, size);
        put_u32(&mut out, size);

        let central_offset = u32::try_from(out.len()).unwrap();

        put_u32(&mut central, 0x02014b50);
        put_u16(&mut central, 20);
        put_u16(&mut central, 20);
        put_u16(&mut central, 1 << 3);
        put_u16(&mut central, 0);
        put_u16(&mut central, 0);
        put_u16(&mut central, 0);
        put_u32(&mut central, checksum);
        put_u32(&mut central, size);
        put_u32(&mut central, size);
        put_u16(&mut central, name_len);
        put_u16(&mut central, 0);
        put_u16(&mut central, 0);
        put_u16(&mut central, 0);
        put_u16(&mut central, 0);
        put_u32(&mut central, 0);
        put_u32(&mut central, 0);
        central.extend_from_slice(name);

        let central_size = u32::try_from(central.len()).unwrap();
        out.extend_from_slice(&central);

        put_u32(&mut out, 0x06054b50);
        put_u16(&mut out, 0);
        put_u16(&mut out, 0);
        put_u16(&mut out, 1);
        put_u16(&mut out, 1);
        put_u32(&mut out, central_size);
        put_u32(&mut out, central_offset);
        put_u16(&mut out, 0);

        out
    }

    #[test]
    fn opens_valid_zip_and_reads_entry() {
        let path = test_path("valid");
        fs::write(
            &path,
            make_zip(&[("fabric.mod.json", br#"{"id":"valid","version":"1"}"#)]),
        )
        .unwrap();

        let mut archive = JarArchive::open(&path).unwrap();
        assert!(archive.has_entry("fabric.mod.json"));
        assert_eq!(
            archive.read_text("fabric.mod.json").unwrap(),
            r#"{"id":"valid","version":"1"}"#
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn preserves_utf8_bom_when_reading_entry() {
        let path = test_path("metadata-bom");
        let payload = b"\xef\xbb\xbf{\"id\":\"bom\",\"version\":\"1\"}";
        fs::write(&path, make_zip(&[("fabric.mod.json", payload)])).unwrap();

        let mut archive = JarArchive::open(&path).unwrap();
        assert_eq!(
            archive.read_text("fabric.mod.json").unwrap(),
            "\u{feff}{\"id\":\"bom\",\"version\":\"1\"}"
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_duplicate_raw_metadata_entries() {
        let path = test_path("duplicate");
        let payload = br#"{"id":"duplicate","version":"1"}"#;
        fs::write(
            &path,
            make_zip(&[("fabric.mod.json", payload), ("fabric.mod.json", payload)]),
        )
        .unwrap();

        let error = match JarArchive::open(&path) {
            Err(error) => error,
            Ok(_) => panic!("duplicate metadata ZIP entries were accepted"),
        };
        assert!(
            error.to_string().contains("duplicate Mod metadata"),
            "unexpected error: {error}"
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_duplicate_legacy_forge_metadata_entries() {
        let path = test_path("duplicate-mcmod-info");
        let payload = br#"[{"modid":"legacy","name":"Legacy","version":"1.0"}]"#;
        fs::write(
            &path,
            make_zip(&[("mcmod.info", payload), ("mcmod.info", payload)]),
        )
        .unwrap();

        let error = match JarArchive::open(&path) {
            Err(error) => error,
            Ok(_) => panic!("duplicate mcmod.info ZIP entries were accepted"),
        };
        assert!(
            error.to_string().contains("duplicate Mod metadata"),
            "unexpected error: {error}"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_corrupt_zip() {
        let path = test_path("corrupt");
        fs::write(&path, b"this is not a ZIP archive").unwrap();

        assert!(JarArchive::open(&path).is_err());

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn enforces_decompressed_entry_size_limit() {
        let path = test_path("oversized-entry");
        let payload = vec![b'x'; MAX_ENTRY_BYTES as usize + 1];
        fs::write(&path, make_zip(&[("fabric.mod.json", payload.as_slice())])).unwrap();

        let mut archive = JarArchive::open(&path).unwrap();
        assert!(matches!(
            archive.read_text("fabric.mod.json"),
            Err(ArchiveError::TooLarge { .. })
        ));

        fs::remove_file(path).unwrap();
    }

    fn make_zip64_descriptor(
        name: &str,
        payload: &[u8],
        signed: bool,
        corrupt_crc: bool,
    ) -> Vec<u8> {
        let name = name.as_bytes();
        let name_len = u16::try_from(name.len()).unwrap();
        let size = u64::try_from(payload.len()).unwrap();
        let checksum = crc32(payload);
        let mut out = Vec::new();
        let mut central = Vec::new();

        // ZIP64 local file header. Bit 3 indicates a trailing data descriptor.
        put_u32(&mut out, 0x04034b50);
        put_u16(&mut out, 45);
        put_u16(&mut out, 1 << 3);
        put_u16(&mut out, 0);
        put_u16(&mut out, 0);
        put_u16(&mut out, 0);
        put_u32(&mut out, 0);
        put_u32(&mut out, u32::MAX);
        put_u32(&mut out, u32::MAX);
        put_u16(&mut out, name_len);
        put_u16(&mut out, 20);
        out.extend_from_slice(name);
        // Local ZIP64 extra field: uncompressed and compressed size placeholders.
        put_u16(&mut out, 0x0001);
        put_u16(&mut out, 16);
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(payload);

        if signed {
            put_u32(&mut out, 0x08074b50);
        }
        put_u32(&mut out, if corrupt_crc { checksum ^ 1 } else { checksum });
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());

        let central_offset = u64::try_from(out.len()).unwrap();

        // ZIP64 central directory entry with ZIP64 extra sizes.
        put_u32(&mut central, 0x02014b50);
        put_u16(&mut central, 45);
        put_u16(&mut central, 45);
        put_u16(&mut central, 1 << 3);
        put_u16(&mut central, 0);
        put_u16(&mut central, 0);
        put_u16(&mut central, 0);
        put_u32(&mut central, checksum);
        put_u32(&mut central, u32::MAX);
        put_u32(&mut central, u32::MAX);
        put_u16(&mut central, name_len);
        put_u16(&mut central, 20);
        put_u16(&mut central, 0);
        put_u16(&mut central, 0);
        put_u16(&mut central, 0);
        put_u32(&mut central, 0);
        put_u32(&mut central, 0);
        central.extend_from_slice(name);

        put_u16(&mut central, 0x0001);
        put_u16(&mut central, 16);
        central.extend_from_slice(&size.to_le_bytes()); // uncompressed
        central.extend_from_slice(&size.to_le_bytes()); // compressed

        let central_size = u64::try_from(central.len()).unwrap();
        out.extend_from_slice(&central);

        // ZIP64 EOCD record.
        let zip64_eocd_offset = u64::try_from(out.len()).unwrap();
        put_u32(&mut out, 0x06064b50);
        out.extend_from_slice(&44u64.to_le_bytes());
        put_u16(&mut out, 45);
        put_u16(&mut out, 45);
        put_u32(&mut out, 0);
        put_u32(&mut out, 0);
        out.extend_from_slice(&1u64.to_le_bytes());
        out.extend_from_slice(&1u64.to_le_bytes());
        out.extend_from_slice(&central_size.to_le_bytes());
        out.extend_from_slice(&central_offset.to_le_bytes());

        // ZIP64 locator.
        put_u32(&mut out, 0x07064b50);
        put_u32(&mut out, 0);
        out.extend_from_slice(&zip64_eocd_offset.to_le_bytes());
        put_u32(&mut out, 1);

        // ZIP32 EOCD sentinel values indicate that ZIP64 records are authoritative.
        put_u32(&mut out, 0x06054b50);
        put_u16(&mut out, 0);
        put_u16(&mut out, 0);
        put_u16(&mut out, u16::MAX);
        put_u16(&mut out, u16::MAX);
        put_u32(&mut out, u32::MAX);
        put_u32(&mut out, u32::MAX);
        put_u16(&mut out, 0);

        out
    }

    #[test]
    fn accepts_signed_zip32_data_descriptor() {
        let path = test_path("signed-descriptor");
        let payload = br#"{"id":"signed","version":"1"}"#;
        fs::write(
            &path,
            make_zip32_descriptor("fabric.mod.json", payload, true, false),
        )
        .unwrap();

        let mut archive = JarArchive::open(&path).unwrap();
        assert_eq!(
            archive.read_text("fabric.mod.json").unwrap(),
            r#"{"id":"signed","version":"1"}"#
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn accepts_unsigned_zip32_data_descriptor() {
        let path = test_path("unsigned-descriptor");
        let payload = br#"{"id":"unsigned","version":"1"}"#;
        fs::write(
            &path,
            make_zip32_descriptor("fabric.mod.json", payload, false, false),
        )
        .unwrap();

        let mut archive = JarArchive::open(&path).unwrap();
        assert_eq!(
            archive.read_text("fabric.mod.json").unwrap(),
            r#"{"id":"unsigned","version":"1"}"#
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_data_descriptor_with_wrong_crc() {
        let path = test_path("bad-descriptor-crc");
        let payload = br#"{"id":"bad","version":"1"}"#;
        fs::write(
            &path,
            make_zip32_descriptor("fabric.mod.json", payload, true, true),
        )
        .unwrap();

        let result = JarArchive::open(&path);
        assert!(
            result.is_err(),
            "archive with mismatched data descriptor CRC was accepted"
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn accepts_signed_zip64_data_descriptor() {
        let path = test_path("signed-zip64-descriptor");
        let payload = br#"{"id":"zip64_signed","version":"1"}"#;
        fs::write(
            &path,
            make_zip64_descriptor("fabric.mod.json", payload, true, false),
        )
        .unwrap();

        let mut archive = JarArchive::open(&path).unwrap();
        assert_eq!(
            archive.read_text("fabric.mod.json").unwrap(),
            r#"{"id":"zip64_signed","version":"1"}"#
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn accepts_unsigned_zip64_data_descriptor() {
        let path = test_path("unsigned-zip64-descriptor");
        let payload = br#"{"id":"zip64_unsigned","version":"1"}"#;
        fs::write(
            &path,
            make_zip64_descriptor("fabric.mod.json", payload, false, false),
        )
        .unwrap();

        let mut archive = JarArchive::open(&path).unwrap();
        assert_eq!(
            archive.read_text("fabric.mod.json").unwrap(),
            r#"{"id":"zip64_unsigned","version":"1"}"#
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_zip64_data_descriptor_with_wrong_crc() {
        let path = test_path("bad-zip64-descriptor-crc");
        let payload = br#"{"id":"zip64_bad","version":"1"}"#;
        fs::write(
            &path,
            make_zip64_descriptor("fabric.mod.json", payload, true, true),
        )
        .unwrap();

        assert!(
            JarArchive::open(&path).is_err(),
            "ZIP64 descriptor with mismatched CRC was accepted"
        );

        fs::remove_file(path).unwrap();
    }

    fn zip64_record_offsets(bytes: &[u8]) -> (usize, usize, usize) {
        let eocd = bytes.len() - 22;
        let locator = eocd - 20;
        let zip64_eocd =
            u64::from_le_bytes(bytes[locator + 8..locator + 16].try_into().unwrap()) as usize;
        (eocd, locator, zip64_eocd)
    }

    fn assert_unsafe_structure(path: &PathBuf, expected: &str) {
        match JarArchive::open(path) {
            Err(ArchiveError::UnsafeStructure(message)) => {
                assert!(
                    message.contains(expected),
                    "expected `{expected}`, got `{message}`"
                );
            }
            Err(error) => panic!("expected UnsafeStructure containing `{expected}`, got {error:?}"),
            Ok(_) => panic!("malformed ZIP64 archive accepted; expected `{expected}`"),
        }
    }

    fn write_zip64_fixture(label: &str) -> (PathBuf, Vec<u8>) {
        let path = test_path(label);
        let payload = br#"{"id":"zip64_test","version":"1"}"#;
        let bytes = make_zip64_descriptor("fabric.mod.json", payload, true, false);
        (path, bytes)
    }

    #[test]
    fn rejects_zip64_locator_with_nonzero_disk() {
        let (path, mut bytes) = write_zip64_fixture("locator-disk");
        let (_, locator, _) = zip64_record_offsets(&bytes);
        bytes[locator + 4..locator + 8].copy_from_slice(&1u32.to_le_bytes());
        fs::write(&path, bytes).unwrap();

        assert_unsafe_structure(&path, "multi-disk ZIP64 archives");

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_zip64_locator_with_wrong_eocd_offset() {
        let (path, mut bytes) = write_zip64_fixture("locator-offset");
        let (_, locator, _) = zip64_record_offsets(&bytes);
        let offset = u64::from_le_bytes(bytes[locator + 8..locator + 16].try_into().unwrap());
        bytes[locator + 8..locator + 16].copy_from_slice(&(offset + 1).to_le_bytes());
        fs::write(&path, bytes).unwrap();

        assert_unsafe_structure(
            &path,
            "ZIP64 EOCD does not immediately follow central directory",
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_zip64_eocd_entry_count_mismatch() {
        let (path, mut bytes) = write_zip64_fixture("entry-count");
        let (_, _, zip64_eocd) = zip64_record_offsets(&bytes);
        bytes[zip64_eocd + 32..zip64_eocd + 40].copy_from_slice(&2u64.to_le_bytes());
        fs::write(&path, bytes).unwrap();

        assert_unsafe_structure(&path, "ZIP64 EOCD entry count mismatch");

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_zip64_eocd_central_offset_mismatch() {
        let (path, mut bytes) = write_zip64_fixture("central-offset");
        let (_, _, zip64_eocd) = zip64_record_offsets(&bytes);
        let offset =
            u64::from_le_bytes(bytes[zip64_eocd + 48..zip64_eocd + 56].try_into().unwrap());
        bytes[zip64_eocd + 48..zip64_eocd + 56].copy_from_slice(&(offset + 1).to_le_bytes());
        fs::write(&path, bytes).unwrap();

        assert_unsafe_structure(&path, "ZIP64 central directory declaration mismatch");

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_zip64_eocd_with_nonzero_disk() {
        let (path, mut bytes) = write_zip64_fixture("zip64-eocd-disk");
        let (_, _, zip64_eocd) = zip64_record_offsets(&bytes);
        bytes[zip64_eocd + 16..zip64_eocd + 20].copy_from_slice(&1u32.to_le_bytes());
        fs::write(&path, bytes).unwrap();

        assert_unsafe_structure(&path, "invalid or multi-disk ZIP64 directory");

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_zip32_eocd_with_nonzero_disk() {
        let (path, mut bytes) = write_zip64_fixture("zip32-eocd-disk");
        let (eocd, _, _) = zip64_record_offsets(&bytes);
        bytes[eocd + 4..eocd + 6].copy_from_slice(&1u16.to_le_bytes());
        fs::write(&path, bytes).unwrap();

        assert_unsafe_structure(&path, "multi-disk ZIP archives");

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn accepts_zip64_eocd_extensible_data_sector() {
        let (path, mut bytes) = write_zip64_fixture("zip64-extensible-sector");
        let (_, locator, zip64_eocd) = zip64_record_offsets(&bytes);

        let extension = [0xA5, 0x5A, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
        let record_size =
            u64::from_le_bytes(bytes[zip64_eocd + 4..zip64_eocd + 12].try_into().unwrap());

        bytes[zip64_eocd + 4..zip64_eocd + 12]
            .copy_from_slice(&(record_size + extension.len() as u64).to_le_bytes());
        bytes.splice(locator..locator, extension);

        fs::write(&path, bytes).unwrap();

        let mut archive = JarArchive::open(&path).unwrap();
        assert_eq!(
            archive.read_text("fabric.mod.json").unwrap(),
            r#"{"id":"zip64_test","version":"1"}"#
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn accepts_sfx_zip64_with_eocd_crossing_scan_chunk_boundary() {
        let (path, mut bytes) = write_zip64_fixture("sfx-zip64-boundary");
        let (_, locator, zip64_eocd) = zip64_record_offsets(&bytes);

        // Force the ZIP64 EOCD to straddle a 64 KiB backward-scan boundary.
        let extension = vec![0xA5; 65_500];
        let record_size =
            u64::from_le_bytes(bytes[zip64_eocd + 4..zip64_eocd + 12].try_into().unwrap());
        bytes[zip64_eocd + 4..zip64_eocd + 12]
            .copy_from_slice(&(record_size + extension.len() as u64).to_le_bytes());
        bytes.splice(locator..locator, extension);

        // Add an executable SFX prefix; locator offset remains archive-relative.
        let prefix = vec![0xCC; 128];
        bytes.splice(0..0, prefix);

        fs::write(&path, bytes).unwrap();
        let mut archive = JarArchive::open(&path).unwrap();
        assert_eq!(
            archive.read_text("fabric.mod.json").unwrap(),
            r#"{"id":"zip64_test","version":"1"}"#
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn ignores_fake_zip64_signature_inside_extensible_sector() {
        let (path, mut bytes) = write_zip64_fixture("zip64-fake-extension-signature");
        let (_, locator, zip64_eocd) = zip64_record_offsets(&bytes);
        let fake = zip64_eocd + 56;
        let extension_len = 128usize;
        let record_size = 44u64 + extension_len as u64;
        bytes[zip64_eocd + 4..zip64_eocd + 12].copy_from_slice(&record_size.to_le_bytes());
        bytes.splice(locator..locator, vec![0xA5; extension_len]);

        let fake_locator = locator + extension_len;
        let fake_size = (fake_locator - fake - 12) as u64;
        bytes[fake..fake + 4].copy_from_slice(&0x06064b50u32.to_le_bytes());
        bytes[fake + 4..fake + 12].copy_from_slice(&fake_size.to_le_bytes());
        bytes[fake + 16..fake + 20].copy_from_slice(&0u32.to_le_bytes());
        bytes[fake + 20..fake + 24].copy_from_slice(&0u32.to_le_bytes());
        bytes[fake + 24..fake + 32].copy_from_slice(&1u64.to_le_bytes());
        bytes[fake + 32..fake + 40].copy_from_slice(&1u64.to_le_bytes());

        fs::write(&path, bytes).unwrap();
        let result = JarArchive::open(&path);
        fs::remove_file(path).unwrap();
        assert!(
            result.is_ok(),
            "valid extensible sector rejected: {:?}",
            result.err()
        );
    }

    #[test]
    fn rejects_oversized_jar_before_zip_parsing() {
        let path = test_path("oversized-jar");
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_JAR_BYTES + 1).unwrap();
        drop(file);

        assert!(matches!(
            JarArchive::open(&path),
            Err(ArchiveError::JarTooLarge { .. })
        ));

        fs::remove_file(path).unwrap();
    }
}
