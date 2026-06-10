//! Periodic re-discovery: while the daemon runs, re-resolve the configured
//! watch set and start tracking git repos (or watch entries) that appeared
//! after startup — no restart needed.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Result;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use tracing::{debug, info, warn};

use allwatch_core::config::resolve::{ResolvedRoot, resolve};
use allwatch_core::config::{self, Config};
use allwatch_core::store::{Store, meta, sources};
use allwatch_core::util;

use super::filter::RepoFilter;
use super::ingest::WorkItem;
use super::{pipeline, watcher};

/// Everything the rescan thread needs to extend a running pipeline.
pub(crate) struct Rescanner {
    /// Config the daemon started with; fallback when `cfg_path` is unreadable.
    pub cfg: Config,
    /// Re-read each tick so `allwatch add` / `discover --add` apply live.
    pub cfg_path: Option<PathBuf>,
    pub db_path: PathBuf,
    pub max_file_size: u64,
    pub watcher: Arc<watcher::Watcher>,
    pub routes: Arc<RwLock<Vec<(i64, RepoFilter)>>>,
    pub work_tx: Sender<WorkItem>,
}

/// Tick every `interval` until `stop_rx` is signalled or dropped.
pub(crate) fn run(r: Rescanner, interval: Duration, stop_rx: Receiver<()>) {
    loop {
        match stop_rx.recv_timeout(interval) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        match rescan_once(&r) {
            Ok(0) => debug!("rescan: no new sources"),
            Ok(n) => info!("rescan: started watching {n} new source(s)"),
            Err(e) => warn!("rescan failed: {e:#}"),
        }
    }
}

fn current_config(r: &Rescanner) -> Config {
    let Some(path) = &r.cfg_path else {
        return r.cfg.clone();
    };
    match config::load(path) {
        Ok(cfg) => cfg,
        Err(e) => {
            warn!("rescan: cannot reload {}: {e:#}", path.display());
            r.cfg.clone()
        }
    }
}

/// Resolved roots not already covered by (or covering) a watched root. A new
/// root that overlaps an existing watch is skipped: watching both would record
/// the shared files twice, so restructuring still requires a restart.
fn select_new(resolved: Vec<ResolvedRoot>, existing: &[PathBuf]) -> Vec<ResolvedRoot> {
    resolved
        .into_iter()
        .filter(|root| {
            !existing
                .iter()
                .any(|e| root.path.starts_with(e) || e.starts_with(&root.path))
        })
        .collect()
}

/// One rescan pass: resolve the (re-read) config, then persist, watch, route,
/// and initial-scan any roots that are new to this daemon run.
pub(crate) fn rescan_once(r: &Rescanner) -> Result<usize> {
    let cfg = current_config(r);
    let existing: Vec<PathBuf> = {
        let routes = r.routes.read().unwrap();
        routes.iter().map(|(_, f)| f.root().to_path_buf()).collect()
    };
    let fresh = select_new(resolve(&cfg)?, &existing);
    if fresh.is_empty() {
        return Ok(0);
    }

    // Persist the new sources on a short-lived rw connection; WAL + the busy
    // timeout serialize this against the writer thread, exactly like the CLI's
    // own mutations (restore, gc, label).
    let mut store = Store::open(&r.db_path)?;
    let now = util::now_unix();
    let pairs = store.transaction(|c| {
        let mut out = Vec::with_capacity(fresh.len());
        for root in &fresh {
            let id = sources::upsert(
                c,
                &root.path.to_string_lossy(),
                &root.label,
                root.kind.as_str(),
                root.is_git_repo,
                root.respect_gitignore,
                now,
            )?;
            out.push((id, root.clone()));
        }
        // Even an empty repo should show up in open UIs right away.
        meta::bump_change_seq(c)?;
        Ok(out)
    })?;
    let overrides = pipeline::override_map(&store, &cfg, &pairs)?;
    drop(store);

    let live = pipeline::build_routes(&pairs, &overrides, r.max_file_size)?;
    let scan = pipeline::build_routes(&pairs, &overrides, r.max_file_size)?;

    // Watch first, then route, then scan — the same ordering as startup, so
    // changes landing mid-scan are still captured (dedupe-on-hash collapses
    // any overlap).
    for (_, f) in &live {
        match r.watcher.watch(f.root()) {
            Ok(()) => info!("rescan: watching new source {}", f.root().display()),
            Err(e) => warn!("rescan: {e:#}"),
        }
    }
    {
        let mut routes = r.routes.write().unwrap();
        routes.extend(live);
        routes.sort_by_key(|(_, f)| std::cmp::Reverse(f.root().components().count()));
    }
    pipeline::initial_scan(&scan, &r.work_tx);
    Ok(pairs.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use allwatch_core::config::resolve::SourceKind;
    use std::path::Path;

    fn resolved(path: &Path) -> ResolvedRoot {
        ResolvedRoot {
            path: path.to_path_buf(),
            label: "r".into(),
            is_git_repo: true,
            respect_gitignore: true,
            kind: SourceKind::DiscoveredRepo,
        }
    }

    #[test]
    fn select_new_skips_known_nested_and_enclosing_roots() {
        let known = PathBuf::from("/home/u/proj/app");
        let candidates = vec![
            resolved(&known),                          // already watched
            resolved(&known.join("vendored")),         // nested in a watch
            resolved(Path::new("/home/u/proj")),       // would enclose one
            resolved(Path::new("/home/u/proj/other")), // genuinely new
        ];
        let out = select_new(candidates, &[known]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].path, Path::new("/home/u/proj/other"));
    }
}
