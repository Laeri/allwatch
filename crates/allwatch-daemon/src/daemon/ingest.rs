//! CPU-side ingestion: read a file, hash, and compress it.

use std::path::PathBuf;

use tracing::{debug, warn};

use allwatch_core::store::blobs;

/// A unit of work for an ingest worker.
#[derive(Debug, Clone)]
pub enum WorkItem {
    /// A path to (re)snapshot, tagged with its owning source.
    Path {
        source_id: i64,
        abs_path: PathBuf,
        rel_path: String,
        /// True if produced by the startup scan rather than a live event.
        initial: bool,
    },
    /// A rename within a single source — its identity (and history) is preserved.
    Rename {
        source_id: i64,
        from_rel: String,
        from_abs: PathBuf,
        to_rel: String,
        to_abs: PathBuf,
    },
}

/// The result of ingesting a [`WorkItem`].
#[derive(Debug, Clone)]
pub enum Ingested {
    Content {
        source_id: i64,
        abs_path: PathBuf,
        rel_path: String,
        hash: blake3::Hash,
        compressed: Vec<u8>,
        size_orig: u64,
        mode_bits: Option<u32>,
        is_binary: bool,
        initial: bool,
    },
    Delete {
        source_id: i64,
        abs_path: PathBuf,
        rel_path: String,
    },
    Rename {
        source_id: i64,
        from_rel: String,
        to_rel: String,
        to_abs: PathBuf,
        hash: blake3::Hash,
        compressed: Vec<u8>,
        size_orig: u64,
        mode_bits: Option<u32>,
        is_binary: bool,
    },
}

impl Ingested {
    /// Whether this came from the startup scan (groups into the initial-scan set).
    pub fn is_initial(&self) -> bool {
        matches!(self, Ingested::Content { initial: true, .. })
    }
}

/// Bytes inspected when sniffing whether content is binary.
const BINARY_SNIFF_BYTES: usize = 8192;

/// A NUL byte in the leading bytes flags content as binary (matches git's heuristic).
fn sniff_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF_BYTES).any(|&b| b == 0)
}

#[cfg(unix)]
fn mode_bits(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn mode_bits(_meta: &std::fs::Metadata) -> Option<u32> {
    None
}

/// Read, hash and compress a work item. A path that cannot be read is treated as
/// a deletion. Returns `None` if the item should be dropped (oversized or a
/// compression failure). `max_file_size` is re-checked here to guard against the
/// file growing between the filter's stat and this read.
pub fn ingest(item: WorkItem, zstd_level: i32, max_file_size: u64) -> Option<Ingested> {
    match item {
        WorkItem::Path {
            source_id,
            abs_path,
            rel_path,
            initial,
        } => match read_content(&abs_path, zstd_level, max_file_size) {
            ReadResult::Content {
                hash,
                compressed,
                size_orig,
                mode_bits,
                is_binary,
            } => Some(Ingested::Content {
                source_id,
                abs_path,
                rel_path,
                hash,
                compressed,
                size_orig,
                mode_bits,
                is_binary,
                initial,
            }),
            ReadResult::Gone => Some(Ingested::Delete {
                source_id,
                abs_path,
                rel_path,
            }),
            ReadResult::Drop => None,
        },
        WorkItem::Rename {
            source_id,
            from_rel,
            from_abs,
            to_rel,
            to_abs,
        } => match read_content(&to_abs, zstd_level, max_file_size) {
            ReadResult::Content {
                hash,
                compressed,
                size_orig,
                mode_bits,
                is_binary,
            } => Some(Ingested::Rename {
                source_id,
                from_rel,
                to_rel,
                to_abs,
                hash,
                compressed,
                size_orig,
                mode_bits,
                is_binary,
            }),
            // The destination is gone or untrackable: the source effectively
            // disappeared, so record its deletion.
            ReadResult::Gone | ReadResult::Drop => Some(Ingested::Delete {
                source_id,
                abs_path: from_abs,
                rel_path: from_rel,
            }),
        },
    }
}

enum ReadResult {
    Content {
        hash: blake3::Hash,
        compressed: Vec<u8>,
        size_orig: u64,
        mode_bits: Option<u32>,
        is_binary: bool,
    },
    /// Not a readable regular file (vanished, dir, etc.) → treat as a deletion.
    Gone,
    /// Readable but should be dropped (oversized / compression failed).
    Drop,
}

fn read_content(abs_path: &PathBuf, zstd_level: i32, max_file_size: u64) -> ReadResult {
    use std::io::Read;

    let meta = std::fs::symlink_metadata(abs_path).ok();
    let is_regular_file = meta.as_ref().map(|m| m.is_file()).unwrap_or(false);
    if !is_regular_file {
        return ReadResult::Gone;
    }
    // Reject oversized files before reading, and cap the read itself at one
    // byte past the limit — a file growing between the stat and the read (a
    // log or dump mid-write) must never balloon worker memory.
    if meta.as_ref().map(|m| m.len()).unwrap_or(0) > max_file_size {
        debug!("skipping {} (exceeds max_file_size)", abs_path.display());
        return ReadResult::Drop;
    }
    let mut bytes = Vec::new();
    let read_ok = std::fs::File::open(abs_path)
        .and_then(|f| {
            f.take(max_file_size.saturating_add(1))
                .read_to_end(&mut bytes)
        })
        .is_ok();
    if !read_ok {
        return ReadResult::Gone;
    }
    if bytes.len() as u64 > max_file_size {
        debug!(
            "skipping {} ({} bytes exceeds max_file_size)",
            abs_path.display(),
            bytes.len()
        );
        return ReadResult::Drop;
    }
    let hash = blobs::hash(&bytes);
    let is_binary = sniff_binary(&bytes);
    let compressed = match blobs::compress(&bytes, zstd_level) {
        Ok(c) => c,
        Err(e) => {
            warn!("compression failed for {}: {e}", abs_path.display());
            return ReadResult::Drop;
        }
    };
    ReadResult::Content {
        hash,
        compressed,
        size_orig: bytes.len() as u64,
        mode_bits: meta.as_ref().and_then(mode_bits),
        is_binary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(dir: &Path, name: &str, body: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn ingests_a_regular_file_into_content() {
        let dir = tempfile::tempdir().unwrap();
        let abs = write(dir.path(), "a.txt", b"hello world");
        let item = WorkItem::Path {
            source_id: 1,
            abs_path: abs,
            rel_path: "a.txt".into(),
            initial: false,
        };
        match ingest(item, 9, 1 << 20).unwrap() {
            Ingested::Content {
                source_id,
                rel_path,
                hash,
                compressed,
                size_orig,
                is_binary,
                initial,
                ..
            } => {
                assert_eq!(source_id, 1);
                assert_eq!(rel_path, "a.txt");
                assert!(!initial);
                assert!(!is_binary);
                assert_eq!(size_orig, 11);
                assert_eq!(hash, blobs::hash(b"hello world"));
                assert_eq!(blobs::decompress(&compressed).unwrap(), b"hello world");
            }
            other => panic!("expected Content, got {other:?}"),
        }
    }

    #[test]
    fn a_missing_path_becomes_a_delete() {
        let dir = tempfile::tempdir().unwrap();
        let item = WorkItem::Path {
            source_id: 2,
            abs_path: dir.path().join("gone.txt"),
            rel_path: "gone.txt".into(),
            initial: false,
        };
        assert!(matches!(
            ingest(item, 9, 1 << 20),
            Some(Ingested::Delete { source_id: 2, .. })
        ));
    }

    #[test]
    fn an_oversized_file_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let abs = write(dir.path(), "big.txt", b"way too long");
        let item = WorkItem::Path {
            source_id: 1,
            abs_path: abs,
            rel_path: "big.txt".into(),
            initial: false,
        };
        assert!(ingest(item, 9, 4).is_none(), "exceeds max_file_size");
    }

    #[test]
    fn binary_content_is_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let abs = write(dir.path(), "bin", &[b'a', 0, b'b']);
        let item = WorkItem::Path {
            source_id: 1,
            abs_path: abs,
            rel_path: "bin".into(),
            initial: false,
        };
        assert!(matches!(
            ingest(item, 9, 1 << 20),
            Some(Ingested::Content {
                is_binary: true,
                ..
            })
        ));
    }

    #[test]
    fn the_initial_flag_is_propagated() {
        let dir = tempfile::tempdir().unwrap();
        let abs = write(dir.path(), "a.txt", b"x");
        let item = WorkItem::Path {
            source_id: 1,
            abs_path: abs,
            rel_path: "a.txt".into(),
            initial: true,
        };
        assert!(ingest(item, 9, 1 << 20).unwrap().is_initial());
    }

    #[test]
    fn rename_to_a_readable_destination_is_a_rename() {
        let dir = tempfile::tempdir().unwrap();
        let to = write(dir.path(), "new.txt", b"moved");
        let item = WorkItem::Rename {
            source_id: 1,
            from_rel: "old.txt".into(),
            from_abs: dir.path().join("old.txt"),
            to_rel: "new.txt".into(),
            to_abs: to,
        };
        match ingest(item, 9, 1 << 20).unwrap() {
            Ingested::Rename {
                from_rel,
                to_rel,
                hash,
                ..
            } => {
                assert_eq!(from_rel, "old.txt");
                assert_eq!(to_rel, "new.txt");
                assert_eq!(hash, blobs::hash(b"moved"));
            }
            other => panic!("expected Rename, got {other:?}"),
        }
    }

    #[test]
    fn rename_to_a_missing_destination_deletes_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let item = WorkItem::Rename {
            source_id: 1,
            from_rel: "old.txt".into(),
            from_abs: dir.path().join("old.txt"),
            to_rel: "new.txt".into(),
            to_abs: dir.path().join("new.txt"), // never created
        };
        match ingest(item, 9, 1 << 20).unwrap() {
            Ingested::Delete { rel_path, .. } => assert_eq!(rel_path, "old.txt"),
            other => panic!("expected Delete, got {other:?}"),
        }
    }

    #[test]
    fn sniff_binary_checks_only_the_leading_window() {
        assert!(!sniff_binary(b"plain text"));
        assert!(sniff_binary(b"a\0b"));
        // A NUL just past the sniff window is not detected.
        let mut data = vec![b'a'; BINARY_SNIFF_BYTES];
        data.push(0);
        assert!(!sniff_binary(&data));
    }

    #[cfg(unix)]
    #[test]
    fn mode_bits_are_captured_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let abs = write(dir.path(), "exec.sh", b"#!/bin/sh\n");
        std::fs::set_permissions(&abs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let item = WorkItem::Path {
            source_id: 1,
            abs_path: abs,
            rel_path: "exec.sh".into(),
            initial: false,
        };
        match ingest(item, 9, 1 << 20).unwrap() {
            Ingested::Content { mode_bits, .. } => assert_eq!(mode_bits, Some(0o755)),
            other => panic!("expected Content, got {other:?}"),
        }
    }
}
