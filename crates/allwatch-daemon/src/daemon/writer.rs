//! The single DB-writer thread: batches ingested items into transactions.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{Receiver, RecvTimeoutError};
use tracing::{debug, info, warn};

use allwatch_core::store::gc::{self, GcOptions};
use allwatch_core::store::revisions::{self, EventKind, NewRevision};
use allwatch_core::store::{Connection, Store, change_sets, files, meta};
use allwatch_core::util;

use super::ingest::Ingested;

/// Default ceiling on a single coalesced change set: a continuous stream of
/// edits is force-closed after this long so it doesn't grow without bound.
const COALESCE_MAX: Duration = Duration::from_secs(60);

/// Idle gap after which the shared scan change set is considered closed. The
/// startup scan streams items continuously, so it stays well within this; a
/// repo seeded by a later periodic rescan opens its own "discovery scan" set
/// instead of joining the startup one.
const INITIAL_GAP: Duration = Duration::from_secs(300);

/// Groups consecutive flushes into one `auto` change set while activity stays
/// within an idle gap, so a multi-file burst records as one logical change.
struct Coalescer {
    id: Option<i64>,
    last: Option<Instant>,
    opened: Option<Instant>,
    /// One shared change set per scan burst (startup scan or a later rescan).
    initial_id: Option<i64>,
    initial_last: Option<Instant>,
    /// Whether a scan change set was ever opened (names later ones "discovery scan").
    initial_ever: bool,
    gap: Duration,
    max: Duration,
}

impl Coalescer {
    fn new(gap: Duration) -> Self {
        Self {
            id: None,
            last: None,
            opened: None,
            initial_id: None,
            initial_last: None,
            initial_ever: false,
            gap,
            max: COALESCE_MAX,
        }
    }

    /// The current auto change set if still fresh (within the idle gap and below
    /// the max duration); `None` means the caller should open a new one.
    fn fresh(&self, now: Instant) -> Option<i64> {
        match (self.id, self.last, self.opened) {
            (Some(id), Some(last), Some(opened))
                if now.duration_since(last) <= self.gap
                    && now.duration_since(opened) <= self.max =>
            {
                Some(id)
            }
            _ => None,
        }
    }

    /// The current scan change set if its burst is still ongoing.
    fn fresh_initial(&self, now: Instant) -> Option<i64> {
        match (self.initial_id, self.initial_last) {
            (Some(id), Some(last)) if now.duration_since(last) <= INITIAL_GAP => Some(id),
            _ => None,
        }
    }
}

/// Periodic GC settings handed to the writer.
#[derive(Debug, Clone, Copy)]
pub struct GcParams {
    pub retention_secs: Option<i64>,
    pub max_total_bytes: u64,
    pub vacuum_every_secs: i64,
    pub interval: Duration,
}

/// Drain `rx`, committing batches of revisions and periodically running GC.
/// Returns when the channel closes.
pub fn run(
    mut store: Store,
    rx: Receiver<Ingested>,
    zstd_level: i32,
    batch_max: usize,
    flush_interval: Duration,
    changeset_gap: Duration,
    gc: GcParams,
) -> Result<()> {
    let mut batch: Vec<Ingested> = Vec::new();
    let mut last_flush = Instant::now();
    let mut last_gc = Instant::now();
    let mut coalescer = Coalescer::new(changeset_gap);

    loop {
        match rx.recv_timeout(flush_interval) {
            Ok(item) => {
                batch.push(item);
                // Flush on a full batch OR once the oldest buffered event has
                // waited a full interval — otherwise a steady trickle of events
                // (each resetting recv_timeout) would defer commits until the
                // batch fills, starving the TUI's live view.
                if batch.len() >= batch_max || last_flush.elapsed() >= flush_interval {
                    try_flush(&mut store, &mut batch, zstd_level, &mut coalescer);
                    last_flush = Instant::now();
                }
                // GC must run here too: sustained churn (a long build, a busy
                // log writer) keeps resetting recv_timeout, and that is exactly
                // when retention/size caps matter most.
                if last_gc.elapsed() >= gc.interval {
                    maybe_gc(&mut store, &gc);
                    last_gc = Instant::now();
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if !batch.is_empty() && last_flush.elapsed() >= flush_interval {
                    try_flush(&mut store, &mut batch, zstd_level, &mut coalescer);
                    last_flush = Instant::now();
                }
                if last_gc.elapsed() >= gc.interval {
                    maybe_gc(&mut store, &gc);
                    last_gc = Instant::now();
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                try_flush(&mut store, &mut batch, zstd_level, &mut coalescer);
                break;
            }
        }
    }
    Ok(())
}

/// Flush a batch, logging (not propagating) errors so a transient DB failure
/// never kills the writer thread and silently stops all recording. `flush`
/// takes the batch up front, so a failed batch is dropped (and logged), and the
/// rolled-back transaction leaves the store usable for the next batch.
fn try_flush(
    store: &mut Store,
    batch: &mut Vec<Ingested>,
    zstd_level: i32,
    coalescer: &mut Coalescer,
) {
    if batch.is_empty() {
        return;
    }
    let n = batch.len();
    if let Err(e) = flush(store, batch, zstd_level, coalescer) {
        warn!("flush failed, dropping {n} buffered event(s): {e:#}");
    }
}

fn maybe_gc(store: &mut Store, gc: &GcParams) {
    let opts = GcOptions {
        now: util::now_unix(),
        retention_secs: gc.retention_secs,
        max_total_bytes: gc.max_total_bytes,
        vacuum_every_secs: gc.vacuum_every_secs,
    };
    match gc::run(store, &opts) {
        Ok(stats) if stats.revisions_deleted > 0 || stats.blobs_deleted > 0 => {
            info!(
                "gc: removed {} revisions, {} blobs (size {} -> {}{})",
                stats.revisions_deleted,
                stats.blobs_deleted,
                stats.size_before,
                stats.size_after,
                if stats.vacuumed { ", vacuumed" } else { "" }
            );
        }
        Ok(_) => {}
        Err(e) => warn!("gc failed: {e:#}"),
    }
}

/// Rewrite a same-batch delete+create of identical content into a single rename,
/// so file identity (and history) is preserved on platforms whose watcher does
/// not deliver paired rename events (e.g. macOS FSEvents). Matching is by
/// `(source, content-hash)`; empty files are skipped to avoid false positives.
fn coalesce_renames(c: &Connection, items: Vec<Ingested>) -> Result<Vec<Ingested>> {
    // Index deletes by the content their file currently holds.
    let mut delete_by_hash: HashMap<(i64, Vec<u8>), usize> = HashMap::new();
    for (i, it) in items.iter().enumerate() {
        if let Ingested::Delete {
            source_id,
            rel_path,
            ..
        } = it
        {
            if let Some(fid) = files::find_id(c, *source_id, rel_path)? {
                if let Some(rev) = revisions::latest(c, fid)? {
                    if rev.size_orig > 0 {
                        if let Some(h) = rev.blob_hash {
                            delete_by_hash.entry((*source_id, h)).or_insert(i);
                        }
                    }
                }
            }
        }
    }
    if delete_by_hash.is_empty() {
        return Ok(items);
    }
    // Match newly-created files to a pending delete of identical content.
    let mut consumed = vec![false; items.len()];
    let mut from_rel_for: HashMap<usize, String> = HashMap::new();
    for (i, it) in items.iter().enumerate() {
        let Ingested::Content {
            source_id,
            rel_path,
            hash,
            initial,
            size_orig,
            ..
        } = it
        else {
            continue;
        };
        if *initial || *size_orig == 0 {
            continue;
        }
        let is_create = match files::find_id(c, *source_id, rel_path)? {
            Some(fid) => !revisions::has_any(c, fid)?,
            None => true,
        };
        if !is_create {
            continue;
        }
        let key = (*source_id, hash.as_bytes().to_vec());
        if let Some(&di) = delete_by_hash.get(&key) {
            if !consumed[di] {
                if let Ingested::Delete { rel_path: from, .. } = &items[di] {
                    from_rel_for.insert(i, from.clone());
                    consumed[di] = true;
                }
            }
        }
    }
    if from_rel_for.is_empty() {
        return Ok(items);
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, it) in items.into_iter().enumerate() {
        if consumed[i] {
            continue; // the delete that became a rename
        }
        match (from_rel_for.remove(&i), it) {
            (
                Some(from_rel),
                Ingested::Content {
                    source_id,
                    abs_path,
                    rel_path,
                    hash,
                    compressed,
                    size_orig,
                    mode_bits,
                    is_binary,
                    ..
                },
            ) => out.push(Ingested::Rename {
                source_id,
                from_rel,
                to_rel: rel_path,
                to_abs: abs_path,
                hash,
                compressed,
                size_orig,
                mode_bits,
                is_binary,
            }),
            (_, other) => out.push(other),
        }
    }
    Ok(out)
}

fn delete_revision(file_id: i64, zstd_level: i32, now: i64, cs: Option<i64>) -> NewRevision {
    NewRevision {
        file_id,
        hash: None,
        compressed: None,
        size_orig: 0,
        zstd_level,
        captured_at: now,
        mode_bits: None,
        event_kind: EventKind::Delete,
        change_set_id: cs,
        old_rel_path: None,
        is_binary: false,
    }
}

fn flush(
    store: &mut Store,
    batch: &mut Vec<Ingested>,
    zstd_level: i32,
    coalescer: &mut Coalescer,
) -> Result<()> {
    let items = std::mem::take(batch);
    let event_count = items.len();
    let now = util::now_unix();
    let has_live = items.iter().any(|i| !i.is_initial());
    let has_initial = items.iter().any(Ingested::is_initial);

    // Decide change-set reuse from the *current* coalescer state (a pure read);
    // the coalescer is only advanced after the transaction commits, so a rolled
    // back flush never leaves it pointing at a change set that was never written.
    let now_inst = Instant::now();
    let reuse_live = if has_live {
        coalescer.fresh(now_inst)
    } else {
        None
    };
    let reuse_initial = coalescer.fresh_initial(now_inst);
    let initial_name = if coalescer.initial_ever {
        "discovery scan"
    } else {
        "initial scan"
    };

    let (written, live_id, initial_id) = store.transaction(move |c| {
        // Turn same-batch delete+create pairs into renames (preserves identity on
        // platforms without paired rename events).
        let items = coalesce_renames(c, items)?;
        // One auto change set groups all live edits in (and adjacent to) this
        // flush; one system change set collects the whole startup scan.
        let live_cs = if has_live {
            Some(match reuse_live {
                Some(id) => id,
                None => change_sets::open_auto(c, now)?,
            })
        } else {
            None
        };
        let initial_cs = if has_initial {
            Some(match reuse_initial {
                Some(id) => id,
                None => change_sets::insert_system(c, initial_name, "scan", now)?,
            })
        } else {
            None
        };

        let mut written = 0usize;
        // Consume `items` by value so each blob's compressed bytes move into the
        // revision instead of being cloned.
        for item in items {
            let cs = if item.is_initial() {
                initial_cs
            } else {
                live_cs
            };
            match item {
                Ingested::Content {
                    source_id,
                    abs_path,
                    rel_path,
                    hash,
                    compressed,
                    size_orig,
                    mode_bits,
                    is_binary,
                    initial,
                } => {
                    let file_id =
                        files::upsert(c, source_id, &rel_path, &abs_path.to_string_lossy(), now)?;
                    let kind = if initial {
                        EventKind::Initial
                    } else if revisions::has_any(c, file_id)? {
                        EventKind::Modify
                    } else {
                        EventKind::Create
                    };
                    let mut rev = NewRevision::content(
                        file_id, hash, compressed, size_orig, zstd_level, now, mode_bits, kind,
                    );
                    rev.change_set_id = cs;
                    rev.is_binary = is_binary;
                    if let revisions::Outcome::Inserted(_) = revisions::insert(c, &rev)? {
                        written += 1;
                    }
                }
                Ingested::Delete {
                    source_id,
                    rel_path,
                    ..
                } => {
                    // Only files with recorded history take a deletion marker.
                    // Upserting here would leave permanent zero-revision rows
                    // for never-tracked paths (e.g. a deleted directory).
                    if let Some(file_id) = files::find_id(c, source_id, &rel_path)? {
                        let rev = delete_revision(file_id, zstd_level, now, cs);
                        if let revisions::Outcome::Inserted(_) = revisions::insert(c, &rev)? {
                            written += 1;
                        }
                    }
                }
                Ingested::Rename {
                    source_id,
                    from_rel,
                    to_rel,
                    to_abs,
                    hash,
                    compressed,
                    size_orig,
                    mode_bits,
                    is_binary,
                } => {
                    let to_abs_s = to_abs.to_string_lossy().to_string();
                    match files::rename_within_source(
                        c, source_id, &from_rel, &to_rel, &to_abs_s, now,
                    )? {
                        // Identity preserved: one row carries the timeline across.
                        Some(file_id) => {
                            let mut rev = NewRevision::content(
                                file_id,
                                hash,
                                compressed,
                                size_orig,
                                zstd_level,
                                now,
                                mode_bits,
                                EventKind::Rename,
                            );
                            rev.change_set_id = cs;
                            rev.old_rel_path = Some(from_rel);
                            rev.is_binary = is_binary;
                            if let revisions::Outcome::Inserted(_) = revisions::insert(c, &rev)? {
                                written += 1;
                            }
                        }
                        // Destination occupied or source untracked: delete + create.
                        None => {
                            if let Some(from_id) = files::find_id(c, source_id, &from_rel)? {
                                let del = delete_revision(from_id, zstd_level, now, cs);
                                if let revisions::Outcome::Inserted(_) = revisions::insert(c, &del)?
                                {
                                    written += 1;
                                }
                            }
                            let to_id = files::upsert(c, source_id, &to_rel, &to_abs_s, now)?;
                            let kind = if revisions::has_any(c, to_id)? {
                                EventKind::Modify
                            } else {
                                EventKind::Create
                            };
                            let mut rev = NewRevision::content(
                                to_id, hash, compressed, size_orig, zstd_level, now, mode_bits,
                                kind,
                            );
                            rev.change_set_id = cs;
                            rev.is_binary = is_binary;
                            if let revisions::Outcome::Inserted(_) = revisions::insert(c, &rev)? {
                                written += 1;
                            }
                        }
                    }
                }
            }
        }
        if written > 0 {
            meta::bump_change_seq(c)?;
        }
        Ok((written, live_cs, initial_cs))
    })?;

    // Commit succeeded: advance the coalescer to the change sets actually used.
    if has_live {
        if reuse_live.is_none() {
            coalescer.opened = Some(now_inst);
        }
        coalescer.id = live_id;
        coalescer.last = Some(now_inst);
    }
    if has_initial {
        if reuse_initial.is_none() {
            coalescer.initial_id = initial_id;
            coalescer.initial_ever = true;
        }
        coalescer.initial_last = Some(now_inst);
    }

    if written > 0 {
        debug!("committed {written} revisions ({event_count} events)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use allwatch_core::store::{Store, blobs, files, revisions, sources};

    fn content_item(source_id: i64, body: &[u8]) -> Ingested {
        Ingested::Content {
            source_id,
            abs_path: std::path::PathBuf::from("/x/a.txt"),
            rel_path: "a.txt".to_string(),
            hash: blobs::hash(body),
            compressed: blobs::compress(body, 9).unwrap(),
            size_orig: body.len() as u64,
            mode_bits: None,
            is_binary: false,
            initial: false,
        }
    }

    fn coalescer() -> Coalescer {
        Coalescer::new(Duration::from_millis(3000))
    }

    #[test]
    fn flush_failure_is_recoverable() {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| sources::upsert(c, "/x", "x", "explicit", false, false, 1))
            .unwrap();

        // A batch referencing a non-existent source fails the FK on the files insert;
        // the transaction rolls back and `flush` returns an error.
        let mut cz = coalescer();
        let mut bad = vec![content_item(99_999, b"oops")];
        assert!(flush(&mut store, &mut bad, 9, &mut cz).is_err());

        // The store remains usable: a valid batch records normally afterwards.
        let mut good = vec![content_item(sid, b"hello")];
        flush(&mut store, &mut good, 9, &mut cz).unwrap();
        let fid = files::find_id(store.conn(), sid, "a.txt").unwrap().unwrap();
        assert_eq!(
            revisions::list_for_file(store.conn(), fid).unwrap().len(),
            1
        );

        // The live edit was grouped into an auto change set.
        let grouped: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM revisions WHERE change_set_id IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(grouped, 1);
    }

    #[test]
    fn rename_preserves_file_identity() {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| sources::upsert(c, "/x", "x", "explicit", false, false, 1))
            .unwrap();
        let mut cz = coalescer();

        // Create a.txt, then rename it to b.txt.
        let mut create = vec![content_item(sid, b"hello")];
        flush(&mut store, &mut create, 9, &mut cz).unwrap();
        let fid = files::find_id(store.conn(), sid, "a.txt").unwrap().unwrap();

        let mut rename = vec![Ingested::Rename {
            source_id: sid,
            from_rel: "a.txt".to_string(),
            to_rel: "b.txt".to_string(),
            to_abs: std::path::PathBuf::from("/x/b.txt"),
            hash: blobs::hash(b"hello"),
            compressed: blobs::compress(b"hello", 9).unwrap(),
            size_orig: 5,
            mode_bits: None,
            is_binary: false,
        }];
        flush(&mut store, &mut rename, 9, &mut cz).unwrap();

        // Same file row carries over (no new file id) and now lives at b.txt.
        assert!(
            files::find_id(store.conn(), sid, "a.txt")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            files::find_id(store.conn(), sid, "b.txt").unwrap(),
            Some(fid)
        );
        let revs = revisions::list_for_file(store.conn(), fid).unwrap();
        assert_eq!(revs.len(), 2, "history follows the rename");
        assert_eq!(revs[0].event_kind, "rename");
        assert_eq!(revs[0].old_rel_path.as_deref(), Some("a.txt"));
    }

    #[test]
    fn coalesced_delete_create_becomes_rename() {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| sources::upsert(c, "/x", "x", "explicit", false, false, 1))
            .unwrap();
        let mut cz = coalescer();

        // a.txt exists with some content.
        let mut create = vec![content_item(sid, b"hello world")];
        flush(&mut store, &mut create, 9, &mut cz).unwrap();
        let fid = files::find_id(store.conn(), sid, "a.txt").unwrap().unwrap();

        // Same batch: delete a.txt and create b.txt with identical content (what a
        // rename looks like on a watcher that doesn't pair rename events).
        let del = Ingested::Delete {
            source_id: sid,
            abs_path: std::path::PathBuf::from("/x/a.txt"),
            rel_path: "a.txt".to_string(),
        };
        let create_b = Ingested::Content {
            source_id: sid,
            abs_path: std::path::PathBuf::from("/x/b.txt"),
            rel_path: "b.txt".to_string(),
            hash: blobs::hash(b"hello world"),
            compressed: blobs::compress(b"hello world", 9).unwrap(),
            size_orig: 11,
            mode_bits: None,
            is_binary: false,
            initial: false,
        };
        let mut batch = vec![del, create_b];
        flush(&mut store, &mut batch, 9, &mut cz).unwrap();

        // Identity preserved: a.txt's row now lives at b.txt with a rename event.
        assert!(
            files::find_id(store.conn(), sid, "a.txt")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            files::find_id(store.conn(), sid, "b.txt").unwrap(),
            Some(fid)
        );
        let revs = revisions::list_for_file(store.conn(), fid).unwrap();
        assert_eq!(revs[0].event_kind, "rename");
        assert_eq!(revs[0].old_rel_path.as_deref(), Some("a.txt"));
    }

    fn named(source_id: i64, rel: &str, body: &[u8]) -> Ingested {
        Ingested::Content {
            source_id,
            abs_path: std::path::PathBuf::from(format!("/x/{rel}")),
            rel_path: rel.to_string(),
            hash: blobs::hash(body),
            compressed: blobs::compress(body, 9).unwrap(),
            size_orig: body.len() as u64,
            mode_bits: None,
            is_binary: false,
            initial: false,
        }
    }

    fn delete_item(source_id: i64, rel: &str) -> Ingested {
        Ingested::Delete {
            source_id,
            abs_path: std::path::PathBuf::from(format!("/x/{rel}")),
            rel_path: rel.to_string(),
        }
    }

    #[test]
    fn coalescer_fresh_tracks_idle_gap_and_max_lifetime() {
        let t0 = Instant::now();
        let mut cz = Coalescer::new(Duration::from_secs(3));
        // No change set open yet.
        assert_eq!(cz.fresh(t0), None);

        cz.id = Some(7);
        cz.last = Some(t0);
        cz.opened = Some(t0);
        // Within the idle gap and below the max lifetime: reuse it.
        assert_eq!(cz.fresh(t0 + Duration::from_secs(2)), Some(7));
        // Past the idle gap: a new change set should be opened.
        assert_eq!(cz.fresh(t0 + Duration::from_secs(4)), None);

        // Kept active by recent edits, but the set has lived past COALESCE_MAX.
        cz.last = Some(t0 + Duration::from_secs(59));
        assert_eq!(cz.fresh(t0 + Duration::from_secs(61)), None);
    }

    #[test]
    fn deleting_an_untracked_path_creates_no_file_row() {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| sources::upsert(c, "/x", "x", "explicit", false, false, 1))
            .unwrap();
        let mut cz = coalescer();

        // A delete for a path that was never tracked (e.g. a removed directory)
        // must not leave a phantom zero-revision files row behind.
        let mut batch = vec![delete_item(sid, "some-dir")];
        flush(&mut store, &mut batch, 9, &mut cz).unwrap();
        assert!(
            files::find_id(store.conn(), sid, "some-dir")
                .unwrap()
                .is_none(),
            "no files row for a never-tracked deleted path"
        );

        // A tracked file still records its deletion normally.
        let mut create = vec![named(sid, "real.txt", b"x")];
        flush(&mut store, &mut create, 9, &mut cz).unwrap();
        let mut del = vec![delete_item(sid, "real.txt")];
        flush(&mut store, &mut del, 9, &mut cz).unwrap();
        let fid = files::find_id(store.conn(), sid, "real.txt")
            .unwrap()
            .unwrap();
        let revs = revisions::list_for_file(store.conn(), fid).unwrap();
        assert_eq!(revs[0].event_kind, "delete");
    }

    #[test]
    fn a_late_scan_burst_opens_its_own_discovery_change_set() {
        let t0 = Instant::now();
        let mut cz = Coalescer::new(Duration::from_secs(3));
        assert_eq!(cz.fresh_initial(t0), None);

        cz.initial_id = Some(9);
        cz.initial_last = Some(t0);
        cz.initial_ever = true;
        // Within the scan idle gap: the same set is reused.
        assert_eq!(cz.fresh_initial(t0 + Duration::from_secs(200)), Some(9));
        // A rescan seeding files much later opens a fresh set.
        assert_eq!(
            cz.fresh_initial(t0 + INITIAL_GAP + Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn coalesce_skips_empty_files() {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| sources::upsert(c, "/x", "x", "explicit", false, false, 1))
            .unwrap();
        let mut cz = coalescer();
        let mut create = vec![named(sid, "a.txt", b"")];
        flush(&mut store, &mut create, 9, &mut cz).unwrap();

        // delete a.txt + create an empty b.txt must NOT be read as a rename
        // (empty files would match each other's hash spuriously).
        let batch = vec![delete_item(sid, "a.txt"), named(sid, "b.txt", b"")];
        let out = coalesce_renames(store.conn(), batch).unwrap();
        assert!(!out.iter().any(|i| matches!(i, Ingested::Rename { .. })));
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn coalesce_ignores_delete_create_with_differing_content() {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| sources::upsert(c, "/x", "x", "explicit", false, false, 1))
            .unwrap();
        let mut cz = coalescer();
        let mut create = vec![named(sid, "a.txt", b"hello")];
        flush(&mut store, &mut create, 9, &mut cz).unwrap();

        // Different content ⇒ not a rename, just an independent delete + create.
        let batch = vec![
            delete_item(sid, "a.txt"),
            named(sid, "b.txt", b"totally different"),
        ];
        let out = coalesce_renames(store.conn(), batch).unwrap();
        assert!(!out.iter().any(|i| matches!(i, Ingested::Rename { .. })));
    }

    #[test]
    fn rename_to_occupied_destination_falls_back_to_delete_plus_create() {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| sources::upsert(c, "/x", "x", "explicit", false, false, 1))
            .unwrap();
        let mut cz = coalescer();
        // a.txt and b.txt already exist as distinct files.
        let mut create = vec![named(sid, "a.txt", b"hello"), named(sid, "b.txt", b"world")];
        flush(&mut store, &mut create, 9, &mut cz).unwrap();
        let fid_a = files::find_id(store.conn(), sid, "a.txt").unwrap().unwrap();
        let fid_b = files::find_id(store.conn(), sid, "b.txt").unwrap().unwrap();

        // Rename a.txt -> b.txt while b.txt is occupied: identity cannot move,
        // so it degrades to deleting a.txt and modifying b.txt.
        let mut rename = vec![Ingested::Rename {
            source_id: sid,
            from_rel: "a.txt".to_string(),
            to_rel: "b.txt".to_string(),
            to_abs: std::path::PathBuf::from("/x/b.txt"),
            hash: blobs::hash(b"renamed-in"),
            compressed: blobs::compress(b"renamed-in", 9).unwrap(),
            size_orig: 10,
            mode_bits: None,
            is_binary: false,
        }];
        flush(&mut store, &mut rename, 9, &mut cz).unwrap();

        // b.txt keeps its own identity (a.txt did not take it over).
        assert_eq!(
            files::find_id(store.conn(), sid, "b.txt").unwrap(),
            Some(fid_b)
        );
        // a.txt was recorded as deleted.
        assert!(files::get(store.conn(), fid_a).unwrap().unwrap().deleted);
        let a_revs = revisions::list_for_file(store.conn(), fid_a).unwrap();
        assert_eq!(a_revs[0].event_kind, "delete");
        // b.txt picked up the renamed-in content as a modify.
        let b_revs = revisions::list_for_file(store.conn(), fid_b).unwrap();
        assert_eq!(b_revs.len(), 2);
        assert_eq!(b_revs[0].event_kind, "modify");
    }
}
