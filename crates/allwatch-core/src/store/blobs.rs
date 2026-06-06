//! Content-addressed blob helpers: hashing, compression, and reads.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

/// blake3 digest of `data`.
pub fn hash(data: &[u8]) -> blake3::Hash {
    blake3::hash(data)
}

/// zstd-compress `data` at the given level.
pub fn compress(data: &[u8], level: i32) -> Result<Vec<u8>> {
    Ok(zstd::encode_all(data, level)?)
}

/// zstd-decompress `data`.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    Ok(zstd::decode_all(data)?)
}

/// Read and decompress a blob's content by hash. `None` if the blob is absent.
pub fn read(conn: &Connection, hash: &[u8]) -> Result<Option<Vec<u8>>> {
    let compressed: Option<Vec<u8>> = conn
        .query_row(
            "SELECT content FROM blobs WHERE hash = ?1",
            params![hash],
            |r| r.get(0),
        )
        .optional()?;
    match compressed {
        Some(c) => Ok(Some(decompress(&c)?)),
        None => Ok(None),
    }
}

/// Whether a blob's content was sniffed as binary. `false` if the blob is absent.
pub fn is_binary(conn: &Connection, hash: &[u8]) -> Result<bool> {
    let v: Option<i64> = conn
        .query_row(
            "SELECT is_binary FROM blobs WHERE hash = ?1",
            params![hash],
            |r| r.get(0),
        )
        .optional()?;
    Ok(v.unwrap_or(0) != 0)
}

/// Total stored (compressed) blob bytes.
pub fn total_stored_bytes(conn: &Connection) -> Result<u64> {
    let n: i64 = conn.query_row("SELECT COALESCE(SUM(size_stored), 0) FROM blobs", [], |r| {
        r.get(0)
    })?;
    Ok(n.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use proptest::prelude::*;

    /// Store a blob row directly and return its hash bytes.
    fn put_blob(conn: &Connection, body: &[u8], is_binary: bool) -> Vec<u8> {
        let h = hash(body);
        let comp = compress(body, 9).unwrap();
        conn.execute(
            "INSERT INTO blobs(hash, size_orig, size_stored, zstd_level, content, refcount, is_binary, created_at)
             VALUES (?1, ?2, ?3, 9, ?4, 1, ?5, 0)",
            params![
                h.as_bytes().as_slice(),
                body.len() as i64,
                comp.len() as i64,
                comp,
                is_binary as i64
            ],
        )
        .unwrap();
        h.as_bytes().to_vec()
    }

    #[test]
    fn hash_is_deterministic_and_content_sensitive() {
        assert_eq!(hash(b"hello"), hash(b"hello"));
        assert_ne!(hash(b"hello"), hash(b"hello!"));
    }

    #[test]
    fn compress_decompress_roundtrips_fixed_inputs() {
        for body in [&b""[..], b"plain text", &[0u8, 1, 2, 0, 255, 0][..]] {
            let comp = compress(body, 9).unwrap();
            assert_eq!(decompress(&comp).unwrap(), body);
        }
    }

    #[test]
    fn read_returns_content_for_known_hash_and_none_otherwise() {
        let store = Store::open_in_memory().unwrap();
        let h = put_blob(store.conn(), b"payload!", false);
        assert_eq!(
            read(store.conn(), &h).unwrap().as_deref(),
            Some(&b"payload!"[..])
        );
        assert!(read(store.conn(), &[0u8; 32]).unwrap().is_none());
    }

    #[test]
    fn is_binary_reflects_the_stored_flag() {
        let store = Store::open_in_memory().unwrap();
        let text = put_blob(store.conn(), b"text", false);
        let bin = put_blob(store.conn(), b"\0\0bin", true);
        assert!(!is_binary(store.conn(), &text).unwrap());
        assert!(is_binary(store.conn(), &bin).unwrap());
        // An absent blob is reported as non-binary rather than erroring.
        assert!(!is_binary(store.conn(), &[9u8; 32]).unwrap());
    }

    #[test]
    fn total_stored_bytes_sums_stored_sizes() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(total_stored_bytes(store.conn()).unwrap(), 0);
        put_blob(store.conn(), b"one", false);
        put_blob(store.conn(), b"another", false);
        let summed: i64 = store
            .conn()
            .query_row("SELECT SUM(size_stored) FROM blobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total_stored_bytes(store.conn()).unwrap(), summed as u64);
    }

    proptest! {
        /// Storage integrity: any bytes survive a compress→decompress round-trip,
        /// at every supported zstd level (empty and binary inputs included).
        #[test]
        fn compress_roundtrips_arbitrary_bytes(
            data in proptest::collection::vec(any::<u8>(), 0..4096),
            level in 1i32..=19,
        ) {
            let comp = compress(&data, level).unwrap();
            prop_assert_eq!(decompress(&comp).unwrap(), data);
        }

        /// Hashing is a pure function of the bytes.
        #[test]
        fn hash_is_stable_across_calls(data in proptest::collection::vec(any::<u8>(), 0..4096)) {
            prop_assert_eq!(hash(&data), hash(&data));
        }
    }
}
