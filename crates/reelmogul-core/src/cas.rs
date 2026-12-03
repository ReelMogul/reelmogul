// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Crash-safe SHA-256 content-addressable blob store (CAS) and HTTP byte-range parsing.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::error::CoreError;

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// Result of publishing an immutable blob into the content-addressable store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBlob {
    /// Lowercase 64-character hex SHA-256 digest.
    pub sha256: String,
    /// Total byte size of the stored object.
    pub byte_size: u64,
    /// True if an identical blob already existed and was deduplicated.
    pub deduplicated: bool,
}

/// Content-addressable blob storage rooted at `<studio_dir>/objects/sha256/`.
#[derive(Debug, Clone)]
pub struct CasStore {
    objects_dir: PathBuf,
    staging_dir: PathBuf,
}

impl CasStore {
    /// Creates or opens the CAS directory structure beneath `root`.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, CoreError> {
        let root = root.as_ref();
        let objects_dir = root.join("objects").join("sha256");
        let staging_dir = root.join("staging");
        fs::create_dir_all(&objects_dir)?;
        fs::create_dir_all(&staging_dir)?;
        Ok(Self {
            objects_dir,
            staging_dir,
        })
    }

    /// Validates a SHA-256 digest string and returns its sharded on-disk path.
    pub fn blob_path(&self, sha256: &str) -> Result<PathBuf, CoreError> {
        validate_sha256(sha256)?;
        Ok(self.objects_dir.join(&sha256[0..2]).join(sha256))
    }

    /// Returns whether a blob with the given validated SHA-256 digest exists on disk.
    pub fn exists(&self, sha256: &str) -> Result<bool, CoreError> {
        Ok(self.blob_path(sha256)?.is_file())
    }

    /// Streams bytes from `reader` into a staging file, flushes & fsyncs, and
    /// atomically publishes the immutable blob under its SHA-256 digest.
    pub fn ingest_reader<R: Read>(&self, mut reader: R) -> Result<StoredBlob, CoreError> {
        let nonce = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp_path = self
            .staging_dir
            .join(format!("ingest-{}-{now}-{nonce}.tmp", std::process::id()));

        let write_result = (|| -> Result<(String, u64), CoreError> {
            let mut tmp_file = File::create(&tmp_path)?;
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            let mut total: u64 = 0;

            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                tmp_file.write_all(&buf[..n])?;
                total += n as u64;
            }

            tmp_file.flush()?;
            tmp_file.sync_all()?;
            let digest = hex::encode(hasher.finalize());
            Ok((digest, total))
        })();

        let (sha256, byte_size) = match write_result {
            Ok(v) => v,
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        };

        let dest_path = self.blob_path(&sha256)?;
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Deduplicate without mutating an already-published immutable object.
        if dest_path.is_file() {
            let _ = fs::remove_file(&tmp_path);
            return Ok(StoredBlob {
                sha256,
                byte_size,
                deduplicated: true,
            });
        }

        if let Err(err) = fs::rename(&tmp_path, &dest_path) {
            let _ = fs::remove_file(&tmp_path);
            if dest_path.is_file() {
                return Ok(StoredBlob {
                    sha256,
                    byte_size,
                    deduplicated: true,
                });
            }
            return Err(CoreError::Io(err));
        }

        // Sync parent shard directory metadata on Unix where supported.
        #[cfg(unix)]
        if let Some(parent) = dest_path.parent()
            && let Ok(dir) = File::open(parent)
        {
            let _ = dir.sync_all();
        }

        Ok(StoredBlob {
            sha256,
            byte_size,
            deduplicated: false,
        })
    }

    /// Ingests an in-memory byte slice into the CAS.
    pub fn ingest_bytes(&self, bytes: &[u8]) -> Result<StoredBlob, CoreError> {
        self.ingest_reader(io::Cursor::new(bytes))
    }

    /// Streams a file from disk into the CAS.
    pub fn ingest_file(&self, path: impl AsRef<Path>) -> Result<StoredBlob, CoreError> {
        let file = File::open(path.as_ref())?;
        self.ingest_reader(file)
    }

    /// Re-hashes the stored blob on disk and returns true iff it matches `sha256`.
    pub fn verify_blob(&self, sha256: &str) -> Result<bool, CoreError> {
        let path = self.blob_path(sha256)?;
        if !path.is_file() {
            return Ok(false);
        }
        let mut file = File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(hex::encode(hasher.finalize()) == sha256)
    }

    /// Removes stale temporary files left in `staging/` after a crash.
    pub fn clean_staging(&self) -> Result<usize, CoreError> {
        let mut removed = 0;
        for entry in fs::read_dir(&self.staging_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                fs::remove_file(path)?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Validates that `digest` is a lowercase 64-character hexadecimal SHA-256 string.
pub fn validate_sha256(digest: &str) -> Result<(), CoreError> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CoreError::InvalidInput(format!(
            "invalid sha256 digest: {digest}"
        )));
    }
    Ok(())
}

/// RFC 9110 classification of an HTTP `Range` header against a blob's length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedRange {
    /// Unrecognized unit, malformed syntax, or unsupported multi-range header:
    /// per RFC 9110 §14.1.1 / §14.2, callers MUST ignore the header and return `200 OK`.
    Ignore,
    /// Syntactically valid byte range that cannot be satisfied (`416 Range Not Satisfiable`).
    Unsatisfiable,
    /// Satisfiable inclusive byte range (`206 Partial Content`).
    Satisfiable { start: u64, end: u64 },
}

fn parse_ascii_u64(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Parses an RFC 9110 HTTP `Range: bytes=...` header against `total_size`,
/// distinguishing ignored/malformed/multi-range headers (`200 OK`) from
/// unsatisfiable byte ranges (`416 Range Not Satisfiable`).
pub fn parse_byte_range_rfc9110(header_val: &str, total_size: u64) -> ParsedRange {
    let trimmed = header_val.trim();
    let Some((unit, spec)) = trimmed.split_once('=') else {
        return ParsedRange::Ignore;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return ParsedRange::Ignore;
    }
    // Multi-range requests are not served as multipart/byteranges; ignore per RFC 9110.
    if spec.contains(',') {
        return ParsedRange::Ignore;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return ParsedRange::Ignore;
    };
    let start_s = start_s.trim();
    let end_s = end_s.trim();

    if start_s.is_empty() {
        // Suffix byte range: bytes=-N
        let Some(suffix_len) = parse_ascii_u64(end_s) else {
            return ParsedRange::Ignore;
        };
        if total_size == 0 || suffix_len == 0 {
            return ParsedRange::Unsatisfiable;
        }
        let start = total_size.saturating_sub(suffix_len);
        return ParsedRange::Satisfiable {
            start,
            end: total_size - 1,
        };
    }

    let Some(start) = parse_ascii_u64(start_s) else {
        return ParsedRange::Ignore;
    };
    let end_opt = if end_s.is_empty() {
        None
    } else {
        let Some(parsed_end) = parse_ascii_u64(end_s) else {
            return ParsedRange::Ignore;
        };
        if start > parsed_end {
            return ParsedRange::Ignore;
        }
        Some(parsed_end)
    };

    if total_size == 0 || start >= total_size {
        return ParsedRange::Unsatisfiable;
    }
    let end = end_opt.map_or(total_size - 1, |e| e.min(total_size - 1));
    ParsedRange::Satisfiable { start, end }
}

/// Parses an RFC 9110 single HTTP `Range: bytes=...` header against `total_size`.
///
/// Returns `Some((start, end))` inclusive bounds when satisfiable, or `None` if
/// ignored or unsatisfiable.
pub fn parse_byte_range(header_val: &str, total_size: u64) -> Option<(u64, u64)> {
    match parse_byte_range_rfc9110(header_val, total_size) {
        ParsedRange::Satisfiable { start, end } => Some((start, end)),
        ParsedRange::Ignore | ParsedRange::Unsatisfiable => None,
    }
}

/// Maximum bytes served in a single `206 Partial Content` chunk (4 MiB) so
/// streaming large multi-GB videos stays bounded in memory.
pub const MAX_RANGE_CHUNK_BYTES: u64 = 4 * 1024 * 1024;

/// Byte slice returned for an HTTP/custom-protocol media request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobSlice {
    /// Complete blob response (`200 OK`).
    Full { bytes: Vec<u8>, total_size: u64 },
    /// Partial range response (`206 Partial Content`, inclusive `start..=end`).
    Partial {
        bytes: Vec<u8>,
        start: u64,
        end: u64,
        total_size: u64,
    },
    /// Unsatisfiable range (`416 Range Not Satisfiable`).
    RangeNotSatisfiable { total_size: u64 },
}

/// Reads either the full blob or a bounded RFC 9110 byte range from `path`.
pub fn read_blob_range(path: &Path, range_header: Option<&str>) -> Result<BlobSlice, CoreError> {
    let mut file = File::open(path)?;
    let total_size = file.metadata()?.len();

    if let Some(hdr) = range_header {
        match parse_byte_range_rfc9110(hdr, total_size) {
            ParsedRange::Satisfiable {
                start,
                end: requested_end,
            } => {
                let end = requested_end.min(start.saturating_add(MAX_RANGE_CHUNK_BYTES - 1));
                let len = (end - start + 1) as usize;
                file.seek(SeekFrom::Start(start))?;
                let mut bytes = vec![0u8; len];
                file.read_exact(&mut bytes)?;
                return Ok(BlobSlice::Partial {
                    bytes,
                    start,
                    end,
                    total_size,
                });
            }
            ParsedRange::Unsatisfiable => {
                return Ok(BlobSlice::RangeNotSatisfiable { total_size });
            }
            ParsedRange::Ignore => {}
        }
    }

    let mut bytes = Vec::with_capacity(usize::try_from(total_size).unwrap_or(0));
    file.read_to_end(&mut bytes)?;
    Ok(BlobSlice::Full { bytes, total_size })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn ingest_deduplicates_and_verifies_integrity() {
        let dir = TempDir::new().expect("temp dir");
        let cas = CasStore::open(dir.path()).expect("open cas");

        let first = cas.ingest_bytes(b"hello reelmogul").expect("ingest 1");
        assert!(!first.deduplicated);
        assert_eq!(first.byte_size, 15);
        assert!(cas.verify_blob(&first.sha256).expect("verify"));

        let second = cas.ingest_bytes(b"hello reelmogul").expect("ingest 2");
        assert!(second.deduplicated);
        assert_eq!(second.sha256, first.sha256);

        // Tamper detection
        let path = cas.blob_path(&first.sha256).expect("path");
        fs::write(&path, b"corrupted bytes").expect("tamper");
        assert!(!cas.verify_blob(&first.sha256).expect("verify after tamper"));
    }

    #[test]
    fn rejects_invalid_or_traversal_digests() {
        let dir = TempDir::new().expect("temp dir");
        let cas = CasStore::open(dir.path()).expect("open cas");

        assert!(cas.blob_path("../etc/passwd").is_err());
        assert!(cas.blob_path("abc123").is_err());
        assert!(cas.blob_path(&"A".repeat(64)).is_err());
    }

    #[test]
    fn parses_http_byte_ranges() {
        assert_eq!(parse_byte_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_byte_range("BYTES=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_byte_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_byte_range("bytes=0-99999", 1000), Some((0, 999)));
        assert_eq!(parse_byte_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_byte_range("bytes=-5000", 1000), Some((0, 999)));

        // Unsatisfiable -> 416
        assert_eq!(
            parse_byte_range_rfc9110("bytes=1000-", 1000),
            ParsedRange::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range_rfc9110("bytes=-0", 1000),
            ParsedRange::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range_rfc9110("bytes=0-0", 0),
            ParsedRange::Unsatisfiable
        );

        // Malformed, unknown unit, leading '+', or multi-range -> Ignore (200 OK)
        assert_eq!(
            parse_byte_range_rfc9110("bytes=500-400", 1000),
            ParsedRange::Ignore
        );
        assert_eq!(
            parse_byte_range_rfc9110("bytes=0-10, 20-30", 1000),
            ParsedRange::Ignore
        );
        assert_eq!(
            parse_byte_range_rfc9110("items=0-5", 1000),
            ParsedRange::Ignore
        );
        assert_eq!(
            parse_byte_range_rfc9110("bytes=+0-+5", 1000),
            ParsedRange::Ignore
        );
    }
}
