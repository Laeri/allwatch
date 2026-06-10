//! notify-debouncer-full setup: recursive watches feeding a channel of events.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use crossbeam_channel::Sender;
use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};
use tracing::{debug, warn};

/// A raw watch event: either a single affected path, or a rename whose `from`
/// and `to` the debouncer paired into one event (so we can preserve identity).
#[derive(Debug, Clone)]
pub enum RawEvent {
    Path(PathBuf),
    Rename { from: PathBuf, to: PathBuf },
}

/// Keeps the debounced watcher alive; dropping it stops watching and closes the
/// event channel (the handler holds the only `Sender`).
pub struct Watcher {
    debouncer: Mutex<Debouncer<RecommendedWatcher, RecommendedCache>>,
}

impl Watcher {
    /// Add another root to the running watcher (used by the periodic rescan).
    pub fn watch(&self, root: &Path) -> Result<()> {
        self.debouncer
            .lock()
            .unwrap()
            .watch(root, RecursiveMode::Recursive)
            .with_context(|| format!("watching {}", root.display()))
    }
}

/// Start a recursive, debounced watcher over `roots`, forwarding every
/// non-access event into `tx`.
pub fn spawn(roots: &[PathBuf], debounce: Duration, tx: Sender<RawEvent>) -> Result<Watcher> {
    let handler = move |result: DebounceEventResult| match result {
        Ok(events) => {
            for ev in events {
                for raw in classify_event(&ev) {
                    let _ = tx.send(raw);
                }
            }
        }
        Err(errors) => {
            for e in errors {
                warn!("watch error: {e}");
            }
        }
    };

    let mut debouncer = new_debouncer(debounce, None, handler).context("creating file watcher")?;

    for root in roots {
        match debouncer.watch(root, RecursiveMode::Recursive) {
            Ok(()) => debug!("watching {}", root.display()),
            Err(e) => warn!("cannot watch {}: {e}", root.display()),
        }
    }

    Ok(Watcher {
        debouncer: Mutex::new(debouncer),
    })
}

/// Classify one debounced event into the [`RawEvent`]s to forward.
///
/// Access (read) events change no content and are dropped. A paired rename (the
/// debouncer merges From+To into one event with two paths) keeps file identity
/// and becomes a single [`RawEvent::Rename`]; everything else is forwarded one
/// [`RawEvent::Path`] per affected path.
fn classify_event(ev: &Event) -> Vec<RawEvent> {
    if matches!(ev.kind, EventKind::Access(_)) {
        return Vec::new();
    }
    match ev.kind {
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if ev.paths.len() == 2 => {
            vec![RawEvent::Rename {
                from: ev.paths[0].clone(),
                to: ev.paths[1].clone(),
            }]
        }
        _ => ev.paths.iter().map(|p| RawEvent::Path(p.clone())).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, CreateKind};

    fn event(kind: EventKind, paths: Vec<PathBuf>) -> Event {
        Event {
            kind,
            paths,
            attrs: Default::default(),
        }
    }

    #[test]
    fn access_events_are_filtered_out() {
        let ev = event(
            EventKind::Access(AccessKind::Read),
            vec![PathBuf::from("/x/a.txt")],
        );
        assert!(classify_event(&ev).is_empty());
    }

    #[test]
    fn a_paired_rename_becomes_one_rename_event() {
        let ev = event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            vec![PathBuf::from("/x/old"), PathBuf::from("/x/new")],
        );
        let out = classify_event(&ev);
        assert_eq!(out.len(), 1);
        match &out[0] {
            RawEvent::Rename { from, to } => {
                assert_eq!(from, &PathBuf::from("/x/old"));
                assert_eq!(to, &PathBuf::from("/x/new"));
            }
            other => panic!("expected Rename, got {other:?}"),
        }
    }

    #[test]
    fn other_events_forward_one_path_each() {
        let ev = event(
            EventKind::Create(CreateKind::File),
            vec![PathBuf::from("/x/a"), PathBuf::from("/x/b")],
        );
        let out = classify_event(&ev);
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0], RawEvent::Path(p) if p == &PathBuf::from("/x/a")));
        assert!(matches!(&out[1], RawEvent::Path(p) if p == &PathBuf::from("/x/b")));
    }

    #[test]
    fn an_unpaired_rename_falls_through_to_per_path() {
        // RenameMode::Both but a single path is not a true pair; forward it as-is.
        let ev = event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            vec![PathBuf::from("/x/only")],
        );
        let out = classify_event(&ev);
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0], RawEvent::Path(_)));
    }
}
