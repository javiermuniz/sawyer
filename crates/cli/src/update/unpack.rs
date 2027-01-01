//! Safe single-file extraction for `.tar.gz` and `.zip` release archives.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use flate2::read::GzDecoder;

use super::receipt::MAX_BINARY_SIZE;

const TAR_BLOCK: usize = 512;

/// Extract a `.tar.gz` archive that must contain exactly one regular file named `expected_name`.
pub(crate) fn extract_tar_gz(
    archive: &Path,
    dest: &Path,
    expected_name: &str,
) -> Result<(), String> {
    let file = File::open(archive).map_err(|err| format!("Could not open archive: {err}"))?;
    let mut gz = GzDecoder::new(file);
    let mut header = read_tar_header(&mut gz)?;
    // The release packager (Python `tarfile`, pax format) writes one extended header
    // with the modification time before the executable. Accept only that form.
    if header[156] == b'x' {
        skip_time_only_pax_header(&mut gz, &header)?;
        header = read_tar_header(&mut gz)?;
    }
    let name = tar_cstr(&header[0..100])?;
    let prefix = tar_cstr(&header[345..500])?;
    if !prefix.is_empty() || name != expected_name {
        return Err(format!("Unexpected archive entry: {name}"));
    }
    let typeflag = header[156];
    if typeflag != b'0' && typeflag != 0 {
        return Err("Archive entry is not a regular file.".into());
    }
    let size = parse_tar_size(&header[124..136])?;
    if size == 0 || size > MAX_BINARY_SIZE {
        return Err("Invalid binary size in archive.".into());
    }
    {
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)
            .map_err(|err| format!("Could not create staged binary: {err}"))?;
        let mut limited = (&mut gz).take(size);
        let copied = io::copy(&mut limited, &mut out)
            .map_err(|err| format!("Could not extract binary: {err}"))?;
        if copied != size {
            return Err("Truncated binary in archive.".into());
        }
        out.flush()
            .map_err(|err| format!("Could not flush staged binary: {err}"))?;
    }
    // Skip padding to the next 512-byte boundary and reject any second member.
    let pad = (TAR_BLOCK - (size as usize % TAR_BLOCK)) % TAR_BLOCK;
    if pad > 0 {
        let mut pad_buf = [0u8; TAR_BLOCK];
        read_exact_or_err(&mut gz, &mut pad_buf[..pad], "Truncated tar padding")?;
    }
    let mut tail = [0u8; TAR_BLOCK];
    loop {
        let n = gz
            .read(&mut tail)
            .map_err(|err| format!("Corrupt tar trailer: {err}"))?;
        if n == 0 {
            break;
        }
        if tail[..n].iter().any(|&b| b != 0) {
            return Err("Archive contains an extra member.".into());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dest, fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("Could not set executable permissions: {err}"))?;
    }
    Ok(())
}

fn read_tar_header(reader: &mut impl Read) -> Result<[u8; TAR_BLOCK], String> {
    let mut header = [0u8; TAR_BLOCK];
    read_exact_or_err(reader, &mut header, "Truncated tar archive")?;
    if header.iter().all(|&b| b == 0) {
        return Err("Empty tar archive.".into());
    }
    check_tar_checksum(&header)?;
    Ok(header)
}

/// Consume one pax extended header whose records only set file times.
/// A record such as `path`, `linkpath` or `size` changes the next entry, so reject it.
fn skip_time_only_pax_header(
    reader: &mut impl Read,
    header: &[u8; TAR_BLOCK],
) -> Result<(), String> {
    let size = parse_tar_size(&header[124..136])? as usize;
    if size == 0 || size > TAR_BLOCK {
        return Err("Unsupported pax header size.".into());
    }
    let mut block = [0u8; TAR_BLOCK];
    read_exact_or_err(reader, &mut block, "Truncated pax header")?;
    let mut rest =
        std::str::from_utf8(&block[..size]).map_err(|_| "Non-UTF-8 pax header.".to_owned())?;
    if block[size..].iter().any(|&b| b != 0) {
        return Err("Invalid pax header padding.".into());
    }
    while !rest.is_empty() {
        // Each record is "<length> <key>=<value>\n". The length counts the whole record.
        let (length, _) = rest
            .split_once(' ')
            .ok_or_else(|| "Invalid pax record.".to_owned())?;
        let total: usize = length
            .parse()
            .map_err(|_| "Invalid pax record length.".to_owned())?;
        let record = rest
            .get(length.len() + 1..total)
            .and_then(|record| record.strip_suffix('\n'))
            .ok_or_else(|| "Invalid pax record length.".to_owned())?;
        let (key, _) = record
            .split_once('=')
            .ok_or_else(|| "Invalid pax record.".to_owned())?;
        if !matches!(key, "mtime" | "atime" | "ctime") {
            return Err(format!("Unsupported pax record: {key}"));
        }
        rest = &rest[total..];
    }
    Ok(())
}

fn read_exact_or_err(reader: &mut impl Read, buf: &mut [u8], msg: &str) -> Result<(), String> {
    reader.read_exact(buf).map_err(|_| msg.to_owned())
}

fn tar_cstr(field: &[u8]) -> Result<&str, String> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    std::str::from_utf8(&field[..end]).map_err(|_| "Non-UTF-8 tar header field.".to_owned())
}

fn check_tar_checksum(header: &[u8; TAR_BLOCK]) -> Result<(), String> {
    let raw = tar_cstr(&header[148..156])?.trim();
    let expected =
        u32::from_str_radix(raw, 8).map_err(|_| "Invalid tar header checksum.".to_owned())?;
    let mut sum: u32 = 0;
    for (idx, &byte) in header.iter().enumerate() {
        sum += if (148..156).contains(&idx) {
            u32::from(b' ')
        } else {
            u32::from(byte)
        };
    }
    if sum != expected {
        return Err("Tar header checksum mismatch.".into());
    }
    Ok(())
}

fn parse_tar_size(field: &[u8]) -> Result<u64, String> {
    if field[0] & 0x80 != 0 {
        // GNU/POSIX base-256 size encoding (unsigned).
        let mut size: u64 = u64::from(field[0] & 0x7f);
        for &b in &field[1..] {
            size = size
                .checked_shl(8)
                .ok_or_else(|| "Tar size overflow.".to_owned())?
                | u64::from(b);
        }
        return Ok(size);
    }
    let s = tar_cstr(field)?.trim_matches(|c: char| c == ' ' || c == '\0');
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| "Invalid tar entry size.".to_owned())
}

/// Extract a `.zip` archive that must contain exactly one regular file named `expected_name`.
pub(crate) fn extract_zip(archive: &Path, dest: &Path, expected_name: &str) -> Result<(), String> {
    let meta =
        fs::metadata(archive).map_err(|err| format!("Could not inspect ZIP archive: {err}"))?;
    if meta.len() == 0 || meta.len() > MAX_BINARY_SIZE {
        return Err("Invalid ZIP archive size.".into());
    }
    let data = fs::read(archive).map_err(|err| format!("Could not read ZIP archive: {err}"))?;
    let eocd = find_eocd(&data)?;
    let disk_entries = read_u16(&data, eocd + 8)?;
    let total_entries = read_u16(&data, eocd + 10)?;
    if disk_entries != 1 || total_entries != 1 {
        return Err("Unexpected ZIP entry count.".into());
    }
    let cd_offset = read_u32(&data, eocd + 16)? as usize;
    if read_u32(&data, cd_offset)? != 0x0201_4b50 {
        return Err("Invalid ZIP central directory header.".into());
    }
    let method = read_u16(&data, cd_offset + 10)?;
    let comp_size = read_u32(&data, cd_offset + 20)? as usize;
    let uncomp_size = read_u32(&data, cd_offset + 24)? as usize;
    let name_len = read_u16(&data, cd_offset + 28)? as usize;
    let ext_attr = read_u32(&data, cd_offset + 38)?;
    let local_offset = read_u32(&data, cd_offset + 42)? as usize;

    let name_bytes = slice(&data, cd_offset + 46, name_len)?;
    let name = std::str::from_utf8(name_bytes).map_err(|_| "Invalid ZIP filename.".to_owned())?;
    if name != expected_name {
        return Err(format!("Unexpected ZIP entry: {name}"));
    }
    let unix_mode = (ext_attr >> 16) & 0o170000;
    if (unix_mode != 0 && unix_mode != 0o100000) || (ext_attr & 0x400) != 0 {
        return Err("Unsafe ZIP member attributes.".into());
    }
    if uncomp_size == 0 || (uncomp_size as u64) > MAX_BINARY_SIZE {
        return Err("Invalid binary size in ZIP archive.".into());
    }

    if read_u32(&data, local_offset)? != 0x0403_4b50 {
        return Err("Invalid ZIP local file header.".into());
    }
    let local_name_len = read_u16(&data, local_offset + 26)? as usize;
    let local_extra_len = read_u16(&data, local_offset + 28)? as usize;
    let local_name = slice(&data, local_offset + 30, local_name_len)?;
    if local_name != expected_name.as_bytes() {
        return Err("ZIP local header name mismatch.".into());
    }
    let payload_offset = local_offset
        .checked_add(30)
        .and_then(|v| v.checked_add(local_name_len))
        .and_then(|v| v.checked_add(local_extra_len))
        .ok_or_else(|| "ZIP offset overflow.".to_owned())?;
    let compressed = slice(&data, payload_offset, comp_size)?;
    let output = match method {
        0 => {
            if compressed.len() != uncomp_size {
                return Err("Stored ZIP size mismatch.".into());
            }
            compressed.to_vec()
        }
        8 => {
            let decoded =
                miniz_oxide::inflate::decompress_to_vec_with_limit(compressed, uncomp_size)
                    .map_err(|_| "Corrupt deflated ZIP payload.".to_owned())?;
            if decoded.len() != uncomp_size {
                return Err("Deflated ZIP size mismatch.".into());
            }
            decoded
        }
        other => return Err(format!("Unsupported ZIP compression method: {other}")),
    };
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|err| format!("Could not create staged binary: {err}"))?;
    out.write_all(&output)
        .map_err(|err| format!("Could not write staged binary: {err}"))?;
    out.flush()
        .map_err(|err| format!("Could not flush staged binary: {err}"))?;
    Ok(())
}

fn find_eocd(data: &[u8]) -> Result<usize, String> {
    if data.len() < 22 {
        return Err("Truncated ZIP archive.".into());
    }
    let min_pos = data.len().saturating_sub(22 + 65535);
    let mut pos = data.len() - 22;
    loop {
        if &data[pos..pos + 4] == b"PK\x05\x06" {
            let comment_len = read_u16(data, pos + 20)? as usize;
            if pos + 22 + comment_len == data.len() {
                return Ok(pos);
            }
        }
        if pos == min_pos {
            return Err("Missing ZIP end-of-central-directory record.".into());
        }
        pos -= 1;
    }
}

fn slice(data: &[u8], start: usize, len: usize) -> Result<&[u8], String> {
    let end = start
        .checked_add(len)
        .ok_or_else(|| "ZIP bounds overflow.".to_owned())?;
    data.get(start..end)
        .ok_or_else(|| "Truncated ZIP archive.".to_owned())
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16, String> {
    let bytes = slice(data, offset, 2)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32, String> {
    let bytes = slice(data, offset, 4)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;

    /// Build a minimal valid `.tar.gz` containing `(name, typeflag, payload)` entries.
    pub(crate) fn build_tar_gz(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for &(name, typeflag, payload) in entries {
            let mut header = [0u8; TAR_BLOCK];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[100..108].copy_from_slice(b"0000755\0");
            header[108..116].copy_from_slice(b"0000000\0");
            header[116..124].copy_from_slice(b"0000000\0");
            let size_oct = format!("{:011o}\0", payload.len());
            header[124..136].copy_from_slice(size_oct.as_bytes());
            header[136..148].copy_from_slice(b"00000000000\0");
            header[148..156].copy_from_slice(b"        ");
            header[156] = typeflag;
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");
            let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
            let cksum = format!("{sum:06o}\0 ");
            header[148..156].copy_from_slice(cksum.as_bytes());
            tar.extend_from_slice(&header);
            tar.extend_from_slice(payload);
            let pad = (TAR_BLOCK - (payload.len() % TAR_BLOCK)) % TAR_BLOCK;
            tar.extend(std::iter::repeat_n(0u8, pad));
        }
        tar.extend(std::iter::repeat_n(0u8, TAR_BLOCK * 2));
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&tar).unwrap();
        enc.finish().unwrap()
    }

    /// Build a minimal valid `.zip` containing `(name, deflate, ext_attr, payload)` entries.
    pub(crate) fn build_zip(entries: &[(&str, bool, u32, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, deflate, ext_attr, payload) in entries {
            let local_offset = out.len() as u32;
            let (method, body) = if deflate {
                (8u16, miniz_oxide::deflate::compress_to_vec(payload, 6))
            } else {
                (0u16, payload.to_vec())
            };
            // Local file header.
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // time/date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&body);

            // Central directory header.
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(body.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&ext_attr.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&cd);
        // EOCD.
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::*;
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn extracts_valid_tar_gz_and_rejects_extra_or_bad_entries() {
        let dir = TempDir::new().unwrap();
        let ok = dir.path().join("ok.tar.gz");
        fs::write(&ok, build_tar_gz(&[("sawyer", b'0', b"binary bytes")])).unwrap();
        let dest = dir.path().join("sawyer");
        extract_tar_gz(&ok, &dest, "sawyer").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"binary bytes");

        // The layout that `.github/scripts/binaries.py` produces with Python `tarfile`.
        let pax = dir.path().join("pax.tar.gz");
        let times: &[u8] = b"28 mtime=1798774704.2145438\n";
        fs::write(
            &pax,
            build_tar_gz(&[
                ("././@PaxHeader", b'x', times),
                ("sawyer", b'0', b"binary bytes"),
            ]),
        )
        .unwrap();
        let dest = dir.path().join("from-pax");
        extract_tar_gz(&pax, &dest, "sawyer").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"binary bytes");

        // A pax record can rename or resize the next entry. Reject all but file times.
        for (index, records) in [
            &b"20 path=other/name\n"[..],
            b"28 mtime=1798774704.2145438\n12 size=99\n",
            b"99 mtime=1\n",
            b"mtime=1\n",
        ]
        .into_iter()
        .enumerate()
        {
            let bad = dir.path().join(format!("bad-pax-{index}.tar.gz"));
            fs::write(
                &bad,
                build_tar_gz(&[("././@PaxHeader", b'x', records), ("sawyer", b'0', b"x")]),
            )
            .unwrap();
            let out = dir.path().join(format!("bad-pax-{index}"));
            assert!(extract_tar_gz(&bad, &out, "sawyer").is_err());
            assert!(!out.exists());
        }
        let double = dir.path().join("double-pax.tar.gz");
        fs::write(
            &double,
            build_tar_gz(&[
                ("././@PaxHeader", b'x', times),
                ("././@PaxHeader", b'x', times),
                ("sawyer", b'0', b"x"),
            ]),
        )
        .unwrap();
        assert!(extract_tar_gz(&double, &dir.path().join("d"), "sawyer").is_err());

        let extra = dir.path().join("extra.tar.gz");
        fs::write(
            &extra,
            build_tar_gz(&[("sawyer", b'0', b"a"), ("other", b'0', b"b")]),
        )
        .unwrap();
        assert!(extract_tar_gz(&extra, &dir.path().join("e"), "sawyer").is_err());

        let symlink = dir.path().join("symlink.tar.gz");
        fs::write(&symlink, build_tar_gz(&[("sawyer", b'2', b"")])).unwrap();
        assert!(extract_tar_gz(&symlink, &dir.path().join("s"), "sawyer").is_err());

        let traversal = dir.path().join("trav.tar.gz");
        fs::write(&traversal, build_tar_gz(&[("../sawyer", b'0', b"x")])).unwrap();
        assert!(extract_tar_gz(&traversal, &dir.path().join("t"), "sawyer").is_err());
    }

    #[test]
    fn extracts_valid_zip_and_rejects_extra_or_unsafe_entries() {
        let dir = TempDir::new().unwrap();
        for deflate in [false, true] {
            let ok = dir.path().join(format!("ok-{deflate}.zip"));
            fs::write(
                &ok,
                build_zip(&[("sawyer.exe", deflate, 0o100755 << 16, b"PE binary bytes")]),
            )
            .unwrap();
            let dest = dir.path().join(format!("sawyer-{deflate}.exe"));
            extract_zip(&ok, &dest, "sawyer.exe").unwrap();
            assert_eq!(fs::read(&dest).unwrap(), b"PE binary bytes");
        }

        let extra = dir.path().join("extra.zip");
        fs::write(
            &extra,
            build_zip(&[
                ("sawyer.exe", false, 0, b"a"),
                ("other.txt", false, 0, b"b"),
            ]),
        )
        .unwrap();
        assert!(extract_zip(&extra, &dir.path().join("e.exe"), "sawyer.exe").is_err());

        let symlink = dir.path().join("sym.zip");
        fs::write(
            &symlink,
            build_zip(&[("sawyer.exe", false, 0o120777 << 16, b"a")]),
        )
        .unwrap();
        assert!(extract_zip(&symlink, &dir.path().join("s.exe"), "sawyer.exe").is_err());
    }
}
