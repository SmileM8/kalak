//! Minimal CBZ (comic-book ZIP) reader/writer built directly on
//! `flate2` + `crc32fast`.
//!
//! Why not the `zip` crate: chapters are written in ZIP *stored* mode (images
//! are already compressed, so deflating them costs CPU for ~0% gain). That
//! keeps writes memcpy-fast, and only the reader needs inflate support for
//! archives produced by other readers.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;

fn crc32(data: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new();
    h.update(data);
    h.finalize()
}

/// `page2 < page10` ordering, so chapters extracted in the wrong order still read
/// correctly.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let si = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let na: u64 = a.get(si..i).and_then(|s| s.parse().ok()).unwrap_or(0);
            let nb: u64 = b.get(sj..j).and_then(|s| s.parse().ok()).unwrap_or(0);
            if na != nb {
                return na.cmp(&nb);
            }
        } else {
            if ab[i] != bb[j] {
                return ab[i].cmp(&bb[j]);
            }
            i += 1;
            j += 1;
        }
    }
    (ab.len() - i).cmp(&(bb.len() - j))
}

pub fn is_image_name(n: &str) -> bool {
    let lower = n.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".webp", ".gif", ".avif"]
        .iter()
        .any(|e| lower.ends_with(e))
}

struct Entry {
    name: String,
    method: u16,
    crc: u32,
    csize: u64,
    usize: u64,
    offset: u64,
}

/// Streaming writer: one page at a time, so a 300-page chapter never has to be
/// resident in memory.
pub struct CbzWriter {
    file: File,
    entries: Vec<Entry>,
    offset: u64,
}

impl CbzWriter {
    pub fn create(path: &Path) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Ok(Self {
            file: File::create(path)?,
            entries: Vec::new(),
            offset: 0,
        })
    }

    /// Append one already-encoded image file from disk.
    pub fn add_file(&mut self, name: &str, src: &Path) -> std::io::Result<()> {
        let mut f = File::open(src)?;
        let mut data = Vec::with_capacity(256 * 1024);
        f.read_to_end(&mut data)?;
        self.add_bytes(name, &data)
    }

    pub fn add_bytes(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        let crc = crc32(data);
        let len = data.len() as u64;
        let name_bytes = name.as_bytes();

        let mut hdr = Vec::with_capacity(30 + name_bytes.len());
        hdr.extend_from_slice(&LOCAL_SIG.to_le_bytes());
        hdr.extend_from_slice(&20u16.to_le_bytes()); // version needed
        hdr.extend_from_slice(&0u16.to_le_bytes()); // flags
        hdr.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        hdr.extend_from_slice(&0u16.to_le_bytes()); // mod time
        hdr.extend_from_slice(&0x21u16.to_le_bytes()); // mod date 1980-01-01
        hdr.extend_from_slice(&crc.to_le_bytes());
        hdr.extend_from_slice(&(len as u32).to_le_bytes());
        hdr.extend_from_slice(&(len as u32).to_le_bytes());
        hdr.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        hdr.extend_from_slice(&0u16.to_le_bytes()); // extra len
        hdr.extend_from_slice(name_bytes);

        let local_offset = self.offset;
        self.file.write_all(&hdr)?;
        self.file.write_all(data)?;
        self.offset += hdr.len() as u64 + len;

        self.entries.push(Entry {
            name: name.to_string(),
            method: 0,
            crc,
            csize: len,
            usize: len,
            offset: local_offset,
        });
        Ok(())
    }

    /// Number of pages written so far.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn finish(mut self) -> std::io::Result<()> {
        let cd_start = self.offset;
        let mut cd = Vec::with_capacity(self.entries.len() * 64);
        for e in &self.entries {
            let n = e.name.as_bytes();
            cd.extend_from_slice(&CENTRAL_SIG.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
            cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
            cd.extend_from_slice(&0u16.to_le_bytes()); // flags
            cd.extend_from_slice(&e.method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // time
            cd.extend_from_slice(&0x21u16.to_le_bytes()); // date
            cd.extend_from_slice(&e.crc.to_le_bytes());
            cd.extend_from_slice(&(e.csize as u32).to_le_bytes());
            cd.extend_from_slice(&(e.usize as u32).to_le_bytes());
            cd.extend_from_slice(&(n.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            cd.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            cd.extend_from_slice(&(e.offset as u32).to_le_bytes());
            cd.extend_from_slice(n);
        }
        self.file.write_all(&cd)?;
        let cd_size = cd.len() as u64;

        let mut eocd = Vec::with_capacity(22);
        eocd.extend_from_slice(&EOCD_SIG.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes()); // disk
        eocd.extend_from_slice(&0u16.to_le_bytes()); // cd disk
        eocd.extend_from_slice(&(self.entries.len() as u16).to_le_bytes());
        eocd.extend_from_slice(&(self.entries.len() as u16).to_le_bytes());
        eocd.extend_from_slice(&(cd_size as u32).to_le_bytes());
        eocd.extend_from_slice(&(cd_start as u32).to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        self.file.write_all(&eocd)?;
        self.file.flush()?;
        let _ = self.file.sync_all();
        Ok(())
    }
}

/// Parsed central directory: shared by the CBZ reader and the generic
/// zip extractor used to install the bundled JRE.
fn read_central(path: &Path) -> std::io::Result<Vec<Entry>> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    if len < 22 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not a zip archive",
        ));
    }

    let tail_len = len.min(22 + 0xffff);
    f.seek(SeekFrom::Start(len - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail)?;

    let eocd = (0..tail.len().saturating_sub(3))
        .rev()
        .find(|&i| {
            u32::from_le_bytes([tail[i], tail[i + 1], tail[i + 2], tail[i + 3]]) == EOCD_SIG
        })
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "no EOCD"))?;

    let rd32 =
        |p: usize| u32::from_le_bytes([tail[p], tail[p + 1], tail[p + 2], tail[p + 3]]) as usize;
    let cd_size = rd32(eocd + 12);
    let cd_off = rd32(eocd + 16);

    // ZIP64 sentinel: fall back to scanning the whole file.
    let (cd_off, cd_size) = if cd_off == 0xffff_ffff || cd_size == 0xffff_ffff {
        (0usize, len as usize)
    } else {
        (cd_off, cd_size)
    };

    let cd_off = cd_off.min(len as usize);
    f.seek(SeekFrom::Start(cd_off as u64))?;
    let read_len = cd_size.min(len as usize - cd_off);
    let mut cd = vec![0u8; read_len];
    f.read_exact(&mut cd)?;

    let cd16 = |i: usize| u16::from_le_bytes([cd[i], cd[i + 1]]) as usize;
    let cd32 = |i: usize| u32::from_le_bytes([cd[i], cd[i + 1], cd[i + 2], cd[i + 3]]) as usize;

    let mut all = Vec::new();
    let mut p = 0usize;
    while p + 46 <= cd.len() {
        if u32::from_le_bytes([cd[p], cd[p + 1], cd[p + 2], cd[p + 3]]) != CENTRAL_SIG {
            p += 1;
            continue;
        }
        let method = u16::from_le_bytes([cd[p + 10], cd[p + 11]]);
        let crc = u32::from_le_bytes([cd[p + 16], cd[p + 17], cd[p + 18], cd[p + 19]]);
        let csize = cd32(p + 20) as u64;
        let usize_ = cd32(p + 24) as u64;
        let name_len = cd16(p + 28);
        let extra_len = cd16(p + 30);
        let comment_len = cd16(p + 32);
        let offset = cd32(p + 42) as u64;
        let name_start = p + 46;
        if name_start + name_len > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[name_start..name_start + name_len]).to_string();
        all.push(Entry {
            name,
            method,
            crc,
            csize,
            usize: usize_,
            offset,
        });
        p = name_start + name_len + extra_len + comment_len;
    }
    if all.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "empty central directory",
        ));
    }
    Ok(all)
}

fn read_entry(path: &Path, e: &Entry) -> std::io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(e.offset))?;
    let mut hdr = [0u8; 30];
    f.read_exact(&mut hdr)?;
    if u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) != LOCAL_SIG {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "bad local header",
        ));
    }
    let name_len = u16::from_le_bytes([hdr[26], hdr[27]]) as u64;
    let extra_len = u16::from_le_bytes([hdr[28], hdr[29]]) as u64;
    f.seek(SeekFrom::Start(e.offset + 30 + name_len + extra_len))?;

    let mut raw = vec![0u8; e.csize as usize];
    f.read_exact(&mut raw)?;

    let data = match e.method {
        0 => raw,
        8 => {
            let mut out = Vec::with_capacity(e.usize as usize);
            flate2::read::DeflateDecoder::new(&raw[..]).read_to_end(&mut out)?;
            out
        }
        m => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unsupported compression method {m}"),
            ))
        }
    };
    if e.usize != 0 && data.len() as u64 != e.usize {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "short entry",
        ));
    }
    if crc32(&data) != e.crc {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "crc mismatch",
        ));
    }
    Ok(data)
}

/// Extract a whole archive (used for the auto-installed JRE and any .cbz the
/// user drops in). Rejects entries that would escape `dest`.
pub fn extract_zip(zip: &Path, dest: &Path) -> std::io::Result<usize> {
    let entries = read_central(zip)?;
    let mut written = 0usize;
    for e in entries.iter().filter(|e| !e.name.ends_with('/')) {
        let normalized: String = e
            .name
            .chars()
            .map(|c| if c as u32 == 92 { '/' } else { c })
            .collect();
        let rel = normalized.trim_start_matches('/').to_string();
        if rel.split('/').any(|c| c == "..") {
            continue;
        }
        let out = dest.join(&rel);
        let Some(parent) = out.parent() else {
            continue;
        };
        std::fs::create_dir_all(parent)?;
        let data = read_entry(zip, e)?;
        std::fs::write(&out, data)?;
        written += 1;
    }
    Ok(written)
}

/// Read-only archive handle. The central directory is parsed once and image
/// entries are sorted at open time; page bytes are pulled on demand, so memory
/// stays flat regardless of chapter size.
pub struct CbzArchive {
    path: PathBuf,
    pages: Vec<Entry>,
}

impl CbzArchive {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let mut pages: Vec<Entry> = read_central(path)?
            .into_iter()
            .filter(|e| !e.name.ends_with('/') && is_image_name(&e.name))
            .collect();
        if pages.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "no image entries",
            ));
        }
        pages.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        Ok(Self {
            path: path.to_path_buf(),
            pages,
        })
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn read_page(&self, index: usize) -> std::io::Result<Vec<u8>> {
        let e = self
            .pages
            .get(index)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "page missing"))?;
        read_entry(&self.path, e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("kalak-cbz-test");
        std::fs::create_dir_all(&dir).ok();
        dir.join(name)
    }

    #[test]
    fn write_then_read_roundtrip() {
        let path = tmp("roundtrip.cbz");
        let pages: Vec<Vec<u8>> = (0..3)
            .map(|i| vec![i as u8; 1024 + i as usize])
            .collect();
        {
            let mut w = CbzWriter::create(&path).expect("create");
            for (i, p) in pages.iter().enumerate() {
                w.add_bytes(&format!("{:04}.jpg", i + 1), p).expect("add");
            }
            assert_eq!(w.len(), 3);
            w.finish().expect("finish");
        }
        let arch = CbzArchive::open(&path).expect("open");
        assert_eq!(arch.page_count(), 3);
        for (i, expected) in pages.iter().enumerate() {
            assert_eq!(&arch.read_page(i).expect("read"), expected, "page {i}");
        }
    }

    #[test]
    fn natural_sort_orders_pages() {
        assert_eq!(natural_cmp("2.jpg", "10.jpg"), std::cmp::Ordering::Less);
        assert_eq!(natural_cmp("page9.png", "page10.png"), std::cmp::Ordering::Less);
        assert_eq!(natural_cmp("a.jpg", "a.jpg"), std::cmp::Ordering::Equal);
    }

    /// Reads a CBZ produced by the running app, if one is present.
    #[test]
    fn reads_real_download() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("_e2e/library");
        let mut found = Vec::new();
        if base.is_dir() {
            for e in walk(&base) {
                if e.extension().and_then(|s| s.to_str()) == Some("cbz") {
                    found.push(e);
                }
            }
        }
        for f in found {
            let arch = CbzArchive::open(&f).expect("open real cbz");
            assert!(arch.page_count() > 0, "no pages in {}", f.display());
            let first = arch.read_page(0).expect("read page");
            assert!(!first.is_empty());
        }
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    out.extend(walk(&p));
                } else {
                    out.push(p);
                }
            }
        }
        out
    }
}
