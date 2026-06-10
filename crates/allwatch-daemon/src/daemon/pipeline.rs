//! Wiring: watcher → filter/route → ingest workers → DB writer, plus the
//! startup scan that seeds `initial` revisions.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Result;
use crossbeam_channel::{Sender, bounded};
use ignore::WalkBuilder;
use tracing::{info, warn};

use allwatch_core::config::Config;
use allwatch_core::config::resolve::ResolvedRoot;
use allwatch_core::store::{Store, overrides, sources};
use allwatch_core::{discover, util};

use super::filter::{Decision, RepoFilter};
use super::ingest::{self, Ingested, WorkItem};
use super::{rescan, watcher, writer};

/// A running daemon pipeline. Call [`Pipeline::shutdown`] to stop cleanly.
pub struct Pipeline {
    watcher: Arc<watcher::Watcher>,
    /// Dropping this tells the rescan thread (which holds its own watcher and
    /// work-channel handles) to exit.
    rescan_stop: Option<Sender<()>>,
    handles: Vec<JoinHandle<()>>,
}

impl Pipeline {
    /// Stop watching and drain in-flight work. Joins all worker threads.
    pub fn shutdown(self) {
        let Pipeline {
            watcher,
            rescan_stop,
            handles,
        } = self;
        drop(rescan_stop); // rescan thread exits, releasing its watcher handle
        drop(watcher); // closes the raw channel; cascades through the pipeline
        for h in handles {
            let _ = h.join();
        }
    }
}

/// Persist sources, returning `(source_id, root)` pairs.
fn sync_sources(store: &mut Store, roots: &[ResolvedRoot]) -> Result<Vec<(i64, ResolvedRoot)>> {
    let now = util::now_unix();
    let mut out = Vec::with_capacity(roots.len());
    let mut keep = Vec::with_capacity(roots.len());
    store.transaction(|c| {
        for r in roots {
            let path = r.path.to_string_lossy().to_string();
            let id = sources::upsert(
                c,
                &path,
                &r.label,
                r.kind.as_str(),
                r.is_git_repo,
                r.respect_gitignore,
                now,
            )?;
            keep.push(path);
            out.push((id, r.clone()));
        }
        sources::deactivate_missing(c, &keep)?;
        Ok(())
    })?;
    Ok(out)
}

/// Effective override globs per source: global config plus stored per-source.
pub(crate) fn override_map(
    store: &Store,
    cfg: &Config,
    sources: &[(i64, ResolvedRoot)],
) -> Result<HashMap<i64, Vec<String>>> {
    let mut map = HashMap::new();
    for (id, _) in sources {
        let mut globs = cfg.gitignore.track_overrides.clone();
        globs.extend(overrides::list_effective(store.conn(), *id)?);
        map.insert(*id, globs);
    }
    Ok(map)
}

/// Build per-source filters, longest root first.
pub(crate) fn build_routes(
    sources: &[(i64, ResolvedRoot)],
    overrides: &HashMap<i64, Vec<String>>,
    max_file_size: u64,
) -> Result<Vec<(i64, RepoFilter)>> {
    let mut routes = Vec::with_capacity(sources.len());
    for (id, root) in sources {
        let globs = overrides.get(id).cloned().unwrap_or_default();
        let filter = RepoFilter::new(
            root.path.clone(),
            root.respect_gitignore,
            max_file_size,
            &globs,
        )?;
        routes.push((*id, filter));
    }
    routes.sort_by_key(|(_, f)| std::cmp::Reverse(f.root().components().count()));
    Ok(routes)
}

fn route(routes: &[(i64, RepoFilter)], abs: &Path) -> Option<(i64, String)> {
    for (sid, f) in routes {
        if abs.starts_with(f.root()) {
            return match f.decide(abs) {
                Decision::Keep => f.rel_path(abs).map(|rel| (*sid, rel)),
                Decision::Reject(_) => None,
            };
        }
    }
    None
}

/// A changed `.gitignore` invalidates the cached matchers of every route it
/// can affect, so new rules apply without a daemon restart.
fn note_gitignore_change(routes: &[(i64, RepoFilter)], abs: &Path) {
    if abs.file_name().is_some_and(|n| n == ".gitignore") {
        for (_, f) in routes {
            if abs.starts_with(f.root()) {
                f.invalidate_gitignore_cache();
            }
        }
    }
}

/// Walk every root and seed `initial` work items for files needing a snapshot.
pub(crate) fn initial_scan(routes: &[(i64, RepoFilter)], work_tx: &Sender<WorkItem>) {
    for (sid, f) in routes {
        let walker = WalkBuilder::new(f.root())
            .standard_filters(false)
            .hidden(false)
            .parents(false)
            // Prune noise *directories* only; a regular file named `build` or
            // `dist` is a legitimate file (the live filter agrees).
            .filter_entry(|e| {
                !e.file_type().map(|t| t.is_dir()).unwrap_or(false)
                    || !discover::is_noise_dir_name(&e.file_name().to_string_lossy())
            })
            .build();
        for entry in walker.flatten() {
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let abs = entry.path();
            if f.decide(abs).is_keep() {
                if let Some(rel) = f.rel_path(abs) {
                    let _ = work_tx.send(WorkItem::Path {
                        source_id: *sid,
                        abs_path: abs.to_path_buf(),
                        rel_path: rel,
                        initial: true,
                    });
                }
            }
        }
    }
}

/// Spawn the full pipeline. The returned [`Pipeline`] owns the watcher and worker
/// threads. `cfg_path`, when given, lets the periodic rescan re-read the config
/// so sources added there are picked up without a restart.
pub fn spawn(
    cfg: &Config,
    cfg_path: Option<&Path>,
    db_path: &Path,
    roots: Vec<ResolvedRoot>,
) -> Result<Pipeline> {
    let max_file_size = cfg.storage.max_file_bytes()?;
    let zstd_level = cfg.storage.zstd_level;
    let debounce = Duration::from_millis(cfg.daemon.debounce_ms);
    let flush = Duration::from_millis(cfg.daemon.flush_interval_ms);
    let changeset_gap = Duration::from_millis(cfg.daemon.changeset_gap_ms);
    let batch_max = cfg.daemon.batch_max_events;
    let gc_params = writer::GcParams {
        retention_secs: match cfg.storage.retention_days {
            0 => None,
            d => Some(d as i64 * 86_400),
        },
        max_total_bytes: cfg.storage.max_total_bytes()?,
        vacuum_every_secs: cfg.storage.vacuum_every_secs()? as i64,
        interval: Duration::from_secs(300),
    };

    let mut store = Store::open(db_path)?;
    let sources = sync_sources(&mut store, &roots)?;
    let overrides = override_map(&store, cfg, &sources)?;

    // Two independent route sets: one for the live filter thread, one for the
    // startup scan thread (RepoFilter is not Clone — each thread owns its own).
    // The live set is shared behind a lock so the periodic rescan can extend it.
    let live_routes = Arc::new(RwLock::new(build_routes(
        &sources,
        &overrides,
        max_file_size,
    )?));
    let scan_routes = build_routes(&sources, &overrides, max_file_size)?;

    let watch_paths: Vec<PathBuf> = sources.iter().map(|(_, r)| r.path.clone()).collect();
    info!("watching {} source(s)", watch_paths.len());

    // Bounded channels give backpressure: a burst (e.g. untarring a tree) slows
    // the watcher/scan instead of growing memory without limit.
    let (raw_tx, raw_rx) = bounded::<watcher::RawEvent>(4096);
    let (work_tx, work_rx) = bounded::<WorkItem>(4096);
    let (db_tx, db_rx) = bounded::<Ingested>(512);

    let mut handles: Vec<JoinHandle<()>> = Vec::new();

    // Writer thread (owns the rw connection).
    handles.push(std::thread::spawn(move || {
        if let Err(e) = writer::run(
            store,
            db_rx,
            zstd_level,
            batch_max,
            flush,
            changeset_gap,
            gc_params,
        ) {
            tracing::error!("writer thread failed: {e:#}");
        }
    }));

    // Ingest worker pool.
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().saturating_sub(1))
        .unwrap_or(3)
        .clamp(1, 8);
    for _ in 0..workers {
        let work_rx = work_rx.clone();
        let db_tx = db_tx.clone();
        handles.push(std::thread::spawn(move || {
            for item in work_rx.iter() {
                if let Some(out) = ingest::ingest(item, zstd_level, max_file_size) {
                    let _ = db_tx.send(out);
                }
            }
        }));
    }
    drop(work_rx); // workers hold their own clones
    drop(db_tx); // workers hold their own clones

    // Filter/route thread for live events.
    let live_work_tx = work_tx.clone();
    let filter_routes = live_routes.clone();
    handles.push(std::thread::spawn(move || {
        for ev in raw_rx.iter() {
            let routes = filter_routes.read().unwrap();
            match ev {
                watcher::RawEvent::Path(path) => {
                    note_gitignore_change(&routes, &path);
                    if let Some((sid, rel)) = route(&routes, &path) {
                        let _ = live_work_tx.send(WorkItem::Path {
                            source_id: sid,
                            abs_path: path,
                            rel_path: rel,
                            initial: false,
                        });
                    }
                }
                watcher::RawEvent::Rename { from, to } => {
                    note_gitignore_change(&routes, &from);
                    note_gitignore_change(&routes, &to);
                    let from_r = route(&routes, &from);
                    let to_r = route(&routes, &to);
                    match (from_r, to_r) {
                        // Same source: preserve identity (and history).
                        (Some((sf, from_rel)), Some((st, to_rel))) if sf == st => {
                            let _ = live_work_tx.send(WorkItem::Rename {
                                source_id: sf,
                                from_rel,
                                from_abs: from,
                                to_rel,
                                to_abs: to,
                            });
                        }
                        // Cross-source or one side filtered out: fall back to a
                        // plain delete (of `from`) + create (of `to`). The
                        // missing-path → deletion behaviour of `ingest` records
                        // the removal; a kept `to` records as a new file.
                        (from_r, to_r) => {
                            if let Some((sf, from_rel)) = from_r {
                                let _ = live_work_tx.send(WorkItem::Path {
                                    source_id: sf,
                                    abs_path: from,
                                    rel_path: from_rel,
                                    initial: false,
                                });
                            }
                            if let Some((st, to_rel)) = to_r {
                                let _ = live_work_tx.send(WorkItem::Path {
                                    source_id: st,
                                    abs_path: to,
                                    rel_path: to_rel,
                                    initial: false,
                                });
                            }
                        }
                    }
                }
            }
        }
    }));

    // Register the watcher BEFORE the startup scan so changes that happen during
    // the scan are captured (dedupe-on-hash collapses any overlap).
    let watcher = Arc::new(watcher::spawn(&watch_paths, debounce, raw_tx)?);

    // Periodic rescan thread: picks up git repos (and config additions) that
    // appear after startup.
    let rescan_work_tx = work_tx.clone();
    let mut rescan_stop = None;
    if cfg.discover.rescan {
        match cfg.discover.rescan_every_secs() {
            Ok(0) => info!("periodic rescan disabled (rescan_every = 0)"),
            Ok(secs) => {
                let (stop_tx, stop_rx) = bounded::<()>(1);
                let ctx = rescan::Rescanner {
                    cfg: cfg.clone(),
                    cfg_path: cfg_path.map(Path::to_path_buf),
                    db_path: db_path.to_path_buf(),
                    max_file_size,
                    watcher: watcher.clone(),
                    routes: live_routes,
                    work_tx: rescan_work_tx,
                };
                handles.push(std::thread::spawn(move || {
                    rescan::run(ctx, Duration::from_secs(secs), stop_rx);
                }));
                rescan_stop = Some(stop_tx);
                info!("rescanning for new sources every {secs}s");
            }
            Err(e) => warn!("invalid [discover].rescan_every; periodic rescan disabled: {e}"),
        }
    }

    // Startup scan thread.
    handles.push(std::thread::spawn(move || {
        initial_scan(&scan_routes, &work_tx);
        // work_tx dropped here, releasing the scan's hold on the work channel.
    }));

    Ok(Pipeline {
        watcher,
        rescan_stop,
        handles,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use allwatch_core::config::resolve::SourceKind;

    fn resolved(path: &Path) -> ResolvedRoot {
        ResolvedRoot {
            path: path.to_path_buf(),
            label: path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            is_git_repo: false,
            respect_gitignore: true,
            kind: SourceKind::ExplicitWatch,
        }
    }

    #[test]
    fn build_routes_sorts_longest_root_first() {
        let tmp = tempfile::tempdir().unwrap();
        let outer = dunce::canonicalize(tmp.path()).unwrap();
        let inner = outer.join("nested");
        std::fs::create_dir_all(&inner).unwrap();
        let sources = vec![(1i64, resolved(&outer)), (2i64, resolved(&inner))];
        let routes = build_routes(&sources, &HashMap::new(), 1 << 20).unwrap();
        // The deeper root has more components, so it sorts first (and wins).
        assert_eq!(routes[0].0, 2);
        assert_eq!(routes[1].0, 1);
    }

    #[test]
    fn route_honors_nesting_and_rejects_filtered_or_outside_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let outer = dunce::canonicalize(tmp.path()).unwrap();
        let inner = outer.join("nested");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("a.txt"), "x").unwrap();
        std::fs::write(outer.join("b.txt"), "y").unwrap();
        let sources = vec![(1i64, resolved(&outer)), (2i64, resolved(&inner))];
        let routes = build_routes(&sources, &HashMap::new(), 1 << 20).unwrap();

        // A file in the nested root routes there (longest-first wins).
        assert_eq!(
            route(&routes, &inner.join("a.txt")),
            Some((2, "a.txt".into()))
        );
        // A file only under the outer root routes to it.
        assert_eq!(
            route(&routes, &outer.join("b.txt")),
            Some((1, "b.txt".into()))
        );
        // A rejected path (git internals) does not route.
        assert!(route(&routes, &outer.join(".git/config")).is_none());
        // A path under no root does not route.
        assert!(route(&routes, Path::new("/definitely/elsewhere.txt")).is_none());
    }

    #[test]
    fn override_map_merges_global_and_stored_overrides() {
        let mut store = Store::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let sid = store
            .transaction(|c| {
                let sid =
                    sources::upsert(c, &root.to_string_lossy(), "r", "explicit", true, true, 1)?;
                overrides::add(c, Some(sid), "**/stored.txt", 1)?;
                Ok(sid)
            })
            .unwrap();

        let mut cfg = Config::default();
        cfg.gitignore.track_overrides = vec!["**/global.txt".to_string()];

        let map = override_map(&store, &cfg, &[(sid, resolved(&root))]).unwrap();
        let mut globs = map.get(&sid).cloned().unwrap();
        globs.sort();
        assert_eq!(globs, ["**/global.txt", "**/stored.txt"]);
    }

    #[test]
    fn sync_sources_upserts_then_deactivates_removed_roots() {
        let mut store = Store::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let a = dunce::canonicalize(tmp.path()).unwrap();
        let b = a.join("b");
        std::fs::create_dir_all(&b).unwrap();

        let out = sync_sources(&mut store, &[resolved(&a), resolved(&b)]).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(sources::list_active(store.conn()).unwrap().len(), 2);

        // Dropping `b` from the set deactivates it; `a` stays active.
        sync_sources(&mut store, &[resolved(&a)]).unwrap();
        let active: Vec<String> = sources::list_active(store.conn())
            .unwrap()
            .into_iter()
            .map(|s| s.path)
            .collect();
        assert_eq!(active, [a.to_string_lossy().to_string()]);
    }
}
