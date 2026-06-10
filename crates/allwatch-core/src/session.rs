//! UI-agnostic browse + diff orchestration shared by every front-end.
//!
//! A [`Session`] wraps a [`Client`] and owns all of the *non-rendering* state a
//! history browser needs: the sources/files/timeline lists, the current selection
//! and marks, and the diff cache. It reads through its `Client` and delegates the
//! mutating verbs to it; the TUI and GUI add their own rendering, input, scrolling,
//! and modal state on top. It produces a [`DiffDoc`] for the current selection.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;

use crate::client::Client;
use crate::diff::{DiffDoc, DiffLine};
use crate::store::blobs;
use crate::store::change_sets::{self, ChangeSetMember, ChangeSetRow};
use crate::store::files::{self, FileRow};
use crate::store::revisions::{self, RevisionRow};
use crate::store::sources::{self, SourceRow};
use crate::util;

/// Max change sets shown in the project-wide timeline.
const PROJECT_TIMELINE_LIMIT: i64 = 500;

/// Which list currently has the keyboard selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sources,
    Files,
    Timeline,
}

/// Whether the browser shows one file's timeline or the whole project's change
/// sets (cross-file activity).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineScope {
    File,
    Project,
}

/// What the diff pane compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffMode {
    /// Selected revision vs the current working file on disk.
    SelectedVsWorking,
    /// Two manually marked revisions (A vs B).
    Marked,
    /// Two marked folder versions (the whole source's tree at time A vs B).
    Folder,
}

/// A marked revision for an A↔B comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Rev(i64),
}

/// A marked folder version: one source's reconstructed tree as of `at`. Both
/// sides of a folder comparison must share a `source_id` (two points in time of
/// the same folder).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderVersion {
    pub source_id: i64,
    pub at: i64,
}

/// One side of a comparison.
#[derive(Debug, Clone, Copy)]
enum Side {
    Rev(i64),
    Working,
    /// No content (e.g. the predecessor of a created file, or a deletion).
    Empty,
}

/// Cache key for a rendered diff. The working side is fingerprinted by
/// (len, mtime) so edits on disk invalidate it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SideKey {
    Rev(i64),
    Working(u64, i64),
    Empty,
}

type DiffKey = (SideKey, SideKey, u16);

/// The outcome of evaluating whether the current selection can be restored.
pub enum RestoreTarget {
    /// Restorable; the revision id to confirm.
    Ready(i64),
    /// Not restorable, with a reason to surface to the user.
    Rejected(&'static str),
}

pub struct Session {
    client: Client,

    pub sources: Vec<SourceRow>,
    /// Indices into `sources` matching `source_filter` (all of them when empty).
    pub visible_sources: Vec<usize>,
    pub files: Vec<FileRow>,
    pub visible_files: Vec<usize>,
    pub revisions: Vec<RevisionRow>,

    /// Project-wide timeline (cross-file change sets), used in `Project` scope.
    pub scope: TimelineScope,
    pub changesets: Vec<ChangeSetRow>,
    pub sel_changeset: usize,
    pub changeset_members: Vec<ChangeSetMember>,
    pub sel_member: usize,

    pub focus: Focus,
    pub sel_source: usize,
    pub sel_file: usize,
    pub sel_rev: usize,

    pub source_filter: String,
    pub file_filter: String,
    pub mark_a: Option<Mark>,
    pub mark_b: Option<Mark>,
    /// Marked folder versions for a whole-folder A↔B comparison.
    pub mark_fa: Option<FolderVersion>,
    pub mark_fb: Option<FolderVersion>,
    pub diff_mode: DiffMode,

    /// The width (columns) handed to difftastic; set by the front-end.
    diff_width: u16,
    diff_dirty: bool,
    diff_cache: HashMap<DiffKey, DiffDoc>,
    /// The full (uncompacted) diff for the current selection. The cache stores
    /// full docs; [`Session::diff_doc`] is derived from this by compaction, so
    /// toggling compact / context never re-runs the diff engine.
    diff_doc_full: DiffDoc,
    /// Whether the diff pane elides unchanged regions (keeping `diff_context`
    /// lines of context) rather than showing full file content.
    diff_compact: bool,
    /// Lines of unchanged context kept around each change in compact mode.
    diff_context: usize,
    /// The diff for the current selection, recomputed by [`Session::regenerate_diff`].
    pub diff_doc: DiffDoc,
    pub diff_caption: String,

    last_change_seq: i64,
}

impl Session {
    pub fn new(client: Client) -> Result<Session> {
        let mut s = Session {
            client,
            sources: Vec::new(),
            visible_sources: Vec::new(),
            files: Vec::new(),
            visible_files: Vec::new(),
            revisions: Vec::new(),
            scope: TimelineScope::File,
            changesets: Vec::new(),
            sel_changeset: 0,
            changeset_members: Vec::new(),
            sel_member: 0,
            focus: Focus::Sources,
            sel_source: 0,
            sel_file: 0,
            sel_rev: 0,
            source_filter: String::new(),
            file_filter: String::new(),
            mark_a: None,
            mark_b: None,
            mark_fa: None,
            mark_fb: None,
            diff_mode: DiffMode::SelectedVsWorking,
            diff_width: 80,
            diff_dirty: false,
            diff_cache: HashMap::new(),
            diff_doc_full: DiffDoc::default(),
            diff_compact: true,
            diff_context: 3,
            diff_doc: DiffDoc::default(),
            diff_caption: String::new(),
            last_change_seq: 0,
        };
        s.reload_sources();
        s.regenerate_diff();
        s.last_change_seq = s.client.change_seq();
        Ok(s)
    }

    pub fn diff_engine_label(&self) -> &'static str {
        self.client.diff_engine_label()
    }

    pub fn db_path(&self) -> &Path {
        self.client.db_path()
    }

    // --- data loading -----------------------------------------------------

    pub fn reload_sources(&mut self) {
        self.sources = sources::list_active(self.client.conn()).unwrap_or_default();
        self.sel_source = self.sel_source.min(self.sources.len().saturating_sub(1));
        self.apply_source_filter();
        self.reload_files();
    }

    /// Recompute `visible_sources` from `source_filter` (case-insensitive
    /// substring over a source's label or path), keeping the selection on a
    /// visible source. `sel_source` stays an absolute index into `sources`.
    fn apply_source_filter(&mut self) {
        let needle = self.source_filter.to_lowercase();
        self.visible_sources = self
            .sources
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                needle.is_empty()
                    || s.label.to_lowercase().contains(&needle)
                    || s.path.to_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect();
        // Snap the selection onto a visible source if the filter hid it.
        if !self.visible_sources.contains(&self.sel_source) {
            self.sel_source = self.visible_sources.first().copied().unwrap_or(0);
        }
    }

    /// Position of the current selection within `visible_sources` (for list
    /// highlighting); 0 when nothing matches.
    pub fn sel_source_pos(&self) -> usize {
        self.visible_sources
            .iter()
            .position(|&i| i == self.sel_source)
            .unwrap_or(0)
    }

    pub fn reload_files(&mut self) {
        self.files = match self.sources.get(self.sel_source) {
            Some(s) => files::list_for_source(self.client.conn(), s.id).unwrap_or_default(),
            None => Vec::new(),
        };
        self.apply_filter();
        self.reload_revisions();
    }

    fn apply_filter(&mut self) {
        let needle = self.file_filter.to_lowercase();
        self.visible_files = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| needle.is_empty() || f.rel_path.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();
        if self.sel_file >= self.visible_files.len() {
            self.sel_file = self.visible_files.len().saturating_sub(1);
        }
    }

    fn reload_revisions(&mut self) {
        self.revisions = match self.selected_file() {
            Some(f) => revisions::list_for_file(self.client.conn(), f.id).unwrap_or_default(),
            None => Vec::new(),
        };
        self.sel_rev = 0;
        self.diff_mode = DiffMode::SelectedVsWorking;
        self.mark_diff_dirty();
    }

    pub fn selected_file(&self) -> Option<&FileRow> {
        self.visible_files
            .get(self.sel_file)
            .and_then(|&i| self.files.get(i))
    }

    pub fn selected_revision(&self) -> Option<&RevisionRow> {
        self.revisions.get(self.sel_rev)
    }

    /// Find a loaded revision by id. Used to render a pending confirmation
    /// against the id captured when the prompt opened, so a background refresh
    /// that shifts the selection can't make the modal describe a different one.
    pub fn revision_by_id(&self, id: i64) -> Option<&RevisionRow> {
        self.revisions.iter().find(|r| r.id == id)
    }

    pub fn current_source(&self) -> Option<&SourceRow> {
        self.sources.get(self.sel_source)
    }

    /// Select the active source that most specifically contains `path` (the
    /// deepest ancestor match), so launching the browser inside a tracked folder
    /// opens on that folder. No-op if no source contains `path`. Returns whether a
    /// source was selected. Reloads the file/timeline lists if the selection moved.
    pub fn focus_path(&mut self, path: &Path) -> bool {
        let best = self
            .sources
            .iter()
            .enumerate()
            .filter(|(_, s)| path.starts_with(&s.path))
            .max_by_key(|(_, s)| s.path.len())
            .map(|(i, _)| i);
        match best {
            Some(ix) => {
                if ix != self.sel_source {
                    self.sel_source = ix;
                    self.reload_files();
                }
                true
            }
            None => false,
        }
    }

    // --- project (cross-file) timeline ------------------------------------

    /// Switch between the per-file timeline and the project-wide change-set view.
    pub fn toggle_scope(&mut self) {
        self.scope = match self.scope {
            TimelineScope::File => TimelineScope::Project,
            TimelineScope::Project => TimelineScope::File,
        };
        self.focus = Focus::Sources;
        if self.scope == TimelineScope::Project {
            self.reload_changesets();
        }
        self.mark_diff_dirty();
    }

    pub fn reload_changesets(&mut self) {
        self.changesets = change_sets::list(self.client.conn(), false, PROJECT_TIMELINE_LIMIT)
            .unwrap_or_default();
        if self.sel_changeset >= self.changesets.len() {
            self.sel_changeset = self.changesets.len().saturating_sub(1);
        }
        self.reload_members();
    }

    fn reload_members(&mut self) {
        self.changeset_members = match self.changesets.get(self.sel_changeset) {
            Some(cs) => change_sets::revisions_in(self.client.conn(), cs.id).unwrap_or_default(),
            None => Vec::new(),
        };
        self.sel_member = 0;
        self.mark_diff_dirty();
    }

    pub fn selected_changeset(&self) -> Option<&ChangeSetRow> {
        self.changesets.get(self.sel_changeset)
    }

    pub fn selected_member(&self) -> Option<&ChangeSetMember> {
        self.changeset_members.get(self.sel_member)
    }

    // --- diff -------------------------------------------------------------

    fn ext(&self) -> Option<String> {
        let rel = match self.scope {
            TimelineScope::Project => self.selected_member().map(|m| m.rel_path.clone()),
            TimelineScope::File => self.selected_file().map(|f| f.rel_path.clone()),
        }?;
        std::path::Path::new(&rel)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_string())
    }

    fn side_bytes(&self, side: Side) -> Vec<u8> {
        match side {
            Side::Empty => Vec::new(),
            Side::Rev(id) => revisions::content(self.client.conn(), id)
                .ok()
                .flatten()
                .unwrap_or_default(),
            Side::Working => self
                .selected_file()
                .and_then(|f| std::fs::read(&f.abs_path).ok())
                .unwrap_or_default(),
        }
    }

    fn side_size(&self, side: Side) -> u64 {
        match side {
            Side::Empty => 0,
            Side::Rev(id) => revisions::get(self.client.conn(), id)
                .ok()
                .flatten()
                .map(|r| r.size_orig.max(0) as u64)
                .unwrap_or(0),
            Side::Working => self
                .selected_file()
                .and_then(|f| std::fs::metadata(&f.abs_path).ok())
                .map(|m| m.len())
                .unwrap_or(0),
        }
    }

    /// Whether a side's content was sniffed as binary (so we skip text diffing).
    fn side_is_binary(&self, side: Side) -> bool {
        match side {
            Side::Empty => false,
            Side::Rev(id) => revisions::get(self.client.conn(), id)
                .ok()
                .flatten()
                .and_then(|r| r.blob_hash)
                .map(|h| blobs::is_binary(self.client.conn(), &h).unwrap_or(false))
                .unwrap_or(false),
            Side::Working => self
                .selected_file()
                .and_then(|f| {
                    use std::io::Read;
                    let mut fh = std::fs::File::open(&f.abs_path).ok()?;
                    let mut buf = [0u8; 8192];
                    let n = fh.read(&mut buf).ok()?;
                    Some(buf[..n].contains(&0))
                })
                .unwrap_or(false),
        }
    }

    fn side_key(&self, side: Side) -> SideKey {
        match side {
            Side::Empty => SideKey::Empty,
            Side::Rev(id) => SideKey::Rev(id),
            Side::Working => {
                let (len, mtime) = self
                    .selected_file()
                    .and_then(|f| std::fs::metadata(&f.abs_path).ok())
                    .map(|m| {
                        let mtime = m
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        (m.len(), mtime)
                    })
                    .unwrap_or((0, 0));
                SideKey::Working(len, mtime)
            }
        }
    }

    fn side_label(&self, side: Side) -> String {
        match side {
            Side::Empty => "∅".to_string(),
            Side::Working => "working".to_string(),
            Side::Rev(id) => self
                .revisions
                .iter()
                .find(|r| r.id == id)
                .map(|r| self.rel_time(r.captured_at))
                .unwrap_or_else(|| format!("rev {id}")),
        }
    }

    /// Resolve the two sides to compare for the current mode.
    fn resolve_sides(&self) -> Result<(Side, Side, String), &'static str> {
        // Project scope: show what the selected change set did to the selected
        // file — its recorded revision against the file's prior state.
        if self.scope == TimelineScope::Project {
            let m = self.selected_member().ok_or("Select a change set.")?;
            let cs_label = self
                .selected_changeset()
                .map(|c| c.display_label())
                .unwrap_or_default();
            let before = match revisions::predecessor(self.client.conn(), m.file_id, m.revision_id)
                .ok()
                .flatten()
            {
                Some(prev) => Side::Rev(prev),
                None => Side::Empty,
            };
            let after = if m.is_deletion() {
                Side::Empty
            } else {
                Side::Rev(m.revision_id)
            };
            let caption = format!("{}  ·  {}", m.rel_path, cs_label);
            return Ok((before, after, caption));
        }
        match self.diff_mode {
            DiffMode::Marked => match (self.mark_a, self.mark_b) {
                (Some(Mark::Rev(a)), Some(Mark::Rev(b))) => {
                    let caption = format!(
                        "A {} ↔ B {}",
                        self.side_label(Side::Rev(a)),
                        self.side_label(Side::Rev(b))
                    );
                    Ok((Side::Rev(a), Side::Rev(b), caption))
                }
                _ => Err("Mark two revisions (a / b) to compare."),
            },
            DiffMode::SelectedVsWorking => match self.selected_revision() {
                Some(rev) => {
                    let caption = format!("{} ↔ working", self.rel_time(rev.captured_at));
                    Ok((Side::Rev(rev.id), Side::Working, caption))
                }
                None => Err("No revisions for this file."),
            },
            // Handled before resolve_sides in compute_diff_full (aggregate path).
            DiffMode::Folder => Err("Mark two folder versions (A / B) to compare."),
        }
    }

    /// Mark the diff stale; the front-end recomputes it once selection settles.
    pub fn mark_diff_dirty(&mut self) {
        self.diff_dirty = true;
    }

    pub fn is_diff_dirty(&self) -> bool {
        self.diff_dirty
    }

    /// Set the column width handed to difftastic. Marks the diff dirty if it
    /// changed. Returns whether it changed.
    pub fn set_diff_width(&mut self, width: u16) -> bool {
        if width > 0 && width != self.diff_width {
            self.diff_width = width;
            self.mark_diff_dirty();
            true
        } else {
            false
        }
    }

    /// Recompute [`Session::diff_doc`] / [`Session::diff_caption`] for the current
    /// selection or marks, honoring the cache and the size cap. Clears the dirty flag.
    pub fn regenerate_diff(&mut self) {
        self.diff_dirty = false;
        let (full, caption) = self.compute_diff_full();
        self.diff_caption = caption;
        self.diff_doc_full = full;
        self.apply_compaction();
    }

    /// Compute the full (uncompacted) diff doc and caption for the current
    /// selection, honoring the cache, the binary check, and the size cap.
    fn compute_diff_full(&mut self) -> (DiffDoc, String) {
        let width = self.diff_width.max(20);

        // Whole-folder comparison is an aggregate of per-file diffs, not a
        // single two-sided diff, so it has its own builder.
        if self.diff_mode == DiffMode::Folder {
            return self.build_folder_diff(width);
        }

        let (a, b, caption) = match self.resolve_sides() {
            Ok(sides) => sides,
            Err(msg) => return (DiffDoc::message(msg), String::new()),
        };

        // Binary content: show a placeholder rather than diffing bytes as text.
        if self.side_is_binary(a) || self.side_is_binary(b) {
            let size = self.side_size(a).max(self.side_size(b));
            return (
                DiffDoc::message(format!(
                    "Binary file ({}) — diff not shown",
                    crate::util::size::format_bytes(size)
                )),
                caption,
            );
        }

        let key: DiffKey = (self.side_key(a), self.side_key(b), width);
        if let Some(doc) = self.diff_cache.get(&key) {
            return (doc.clone(), caption);
        }

        if self.side_size(a) > self.client.diff_max_bytes()
            || self.side_size(b) > self.client.diff_max_bytes()
        {
            return (
                DiffDoc::message(format!(
                    "— file too large to diff (limit {}) —",
                    crate::util::size::format_bytes(self.client.diff_max_bytes())
                )),
                caption,
            );
        }

        let a_bytes = self.side_bytes(a);
        let b_bytes = self.side_bytes(b);
        let ext = self.ext();
        let doc = self.client.diff(&a_bytes, &b_bytes, ext.as_deref(), width);

        if self.diff_cache.len() > 128 {
            self.diff_cache.clear();
        }
        self.diff_cache.insert(key, doc.clone());
        (doc, caption)
    }

    /// Derive [`Session::diff_doc`] from the cached full doc, eliding unchanged
    /// regions when compact mode is on. Cheap — never touches the cache or the
    /// diff engine, so toggling compact / context is instant.
    fn apply_compaction(&mut self) {
        self.diff_doc = if self.diff_compact {
            crate::diff::compact::compact(&self.diff_doc_full, self.diff_context)
        } else {
            self.diff_doc_full.clone()
        };
    }

    /// Toggle between compact (elide unchanged regions) and full file content.
    pub fn toggle_compact(&mut self) {
        self.diff_compact = !self.diff_compact;
        self.apply_compaction();
    }

    /// Adjust the lines of context kept around changes in compact mode (clamped
    /// to 0..=99). No-op if unchanged.
    pub fn adjust_context(&mut self, delta: i32) {
        let n = (self.diff_context as i32 + delta).clamp(0, 99) as usize;
        if n != self.diff_context {
            self.diff_context = n;
            self.apply_compaction();
        }
    }

    pub fn diff_compact(&self) -> bool {
        self.diff_compact
    }

    pub fn diff_context(&self) -> usize {
        self.diff_context
    }

    // --- folder (whole-source) comparison ---------------------------------

    /// Mark the current selection's point in time as folder version A or B: the
    /// selected revision's timestamp in file scope, or the selected change set's
    /// timestamp in project scope, for the currently selected source.
    pub fn set_folder_mark(&mut self, is_a: bool) -> Option<String> {
        let source_id = self.current_source()?.id;
        let at = match self.scope {
            TimelineScope::Project => self.selected_changeset()?.captured_at,
            TimelineScope::File => self.selected_revision()?.captured_at,
        };
        let fv = FolderVersion { source_id, at };
        if is_a {
            self.mark_fa = Some(fv);
        } else {
            self.mark_fb = Some(fv);
        }
        if self.diff_mode == DiffMode::Folder {
            self.mark_diff_dirty();
        }
        let which = if is_a { "A" } else { "B" };
        Some(format!("marked folder {which} = {}", self.rel_time(at)))
    }

    /// Switch the diff pane to the whole-folder A↔B comparison. Returns a status
    /// message if both versions are not yet marked.
    pub fn compare_folders(&mut self) -> Option<String> {
        if self.mark_fa.is_none() || self.mark_fb.is_none() {
            return Some("mark two folder versions first (A / B)".into());
        }
        self.diff_mode = DiffMode::Folder;
        self.mark_diff_dirty();
        None
    }

    /// Build the aggregate diff of the two marked folder versions: a summary
    /// header plus, for every file that differs, a header line and that file's
    /// diff (files identical across both snapshots are skipped via a cheap blob
    /// hash compare). Reuses the per-file diff engine.
    fn build_folder_diff(&mut self, width: u16) -> (DiffDoc, String) {
        use std::collections::BTreeMap;

        let (a, b) = match (self.mark_fa, self.mark_fb) {
            (Some(a), Some(b)) => (a, b),
            _ => {
                return (
                    DiffDoc::message("Mark two folder versions (A / B) to compare."),
                    String::new(),
                );
            }
        };
        if a.source_id != b.source_id {
            return (
                DiffDoc::message(
                    "Folder A and B are different sources — mark two versions of the same folder.",
                ),
                String::new(),
            );
        }

        let conn = self.client.conn();
        let map_a: BTreeMap<String, i64> = revisions::snapshot_at(conn, a.source_id, a.at)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, p, r)| (p, r))
            .collect();
        let map_b: BTreeMap<String, i64> = revisions::snapshot_at(conn, b.source_id, b.at)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, p, r)| (p, r))
            .collect();

        // Union of paths (BTreeMap keys are already sorted).
        let mut paths: Vec<&String> = map_a.keys().chain(map_b.keys()).collect();
        paths.sort();
        paths.dedup();

        const MAX_FILES: usize = 200;
        let (mut added, mut removed, mut modified, mut shown, mut truncated) = (0, 0, 0, 0, 0);
        let mut file_lines: Vec<DiffLine> = Vec::new();

        for p in paths {
            let ra = map_a.get(p).copied();
            let rb = map_b.get(p).copied();
            let status = match (ra, rb) {
                (Some(x), Some(y)) => {
                    // Compare stored blob hashes without decompressing.
                    let ha = revisions::get(self.client.conn(), x)
                        .ok()
                        .flatten()
                        .and_then(|r| r.blob_hash);
                    let hb = revisions::get(self.client.conn(), y)
                        .ok()
                        .flatten()
                        .and_then(|r| r.blob_hash);
                    if ha == hb {
                        continue; // identical — skip
                    }
                    modified += 1;
                    "~ modified"
                }
                (None, Some(_)) => {
                    added += 1;
                    "+ added"
                }
                (Some(_), None) => {
                    removed += 1;
                    "- removed"
                }
                (None, None) => continue,
            };

            if shown >= MAX_FILES {
                truncated += 1;
                continue;
            }
            shown += 1;

            file_lines.push(DiffLine::meta(format!("▸ {p}  [{status}]")));
            let a_side = ra.map(Side::Rev).unwrap_or(Side::Empty);
            let b_side = rb.map(Side::Rev).unwrap_or(Side::Empty);
            if self.side_is_binary(a_side) || self.side_is_binary(b_side) {
                file_lines.push(DiffLine::meta("  (binary — diff not shown)"));
            } else if self.side_size(a_side) > self.client.diff_max_bytes()
                || self.side_size(b_side) > self.client.diff_max_bytes()
            {
                file_lines.push(DiffLine::meta("  (file too large — diff not shown)"));
            } else {
                let ext = std::path::Path::new(p).extension().and_then(|e| e.to_str());
                let ab = self.side_bytes(a_side);
                let bb = self.side_bytes(b_side);
                file_lines.extend(self.client.diff(&ab, &bb, ext, width).lines);
            }
            file_lines.push(DiffLine::default()); // blank separator
        }

        let total = added + removed + modified;
        let mut lines: Vec<DiffLine> = Vec::new();
        if total == 0 {
            lines.push(DiffLine::meta("— folders are identical —"));
        } else {
            lines.push(DiffLine::meta(format!(
                "{total} file(s): {added} added, {removed} removed, {modified} modified"
            )));
            lines.push(DiffLine::default());
            lines.extend(file_lines);
            if truncated > 0 {
                lines.push(DiffLine::meta(format!(
                    "… {truncated} more changed file(s) not shown"
                )));
            }
        }

        let src_label = self
            .sources
            .iter()
            .find(|s| s.id == a.source_id)
            .map(|s| s.label.clone())
            .unwrap_or_default();
        let caption = format!(
            "{src_label}  ·  A {} ↔ B {}",
            self.rel_time(a.at),
            self.rel_time(b.at)
        );
        (DiffDoc { lines }, caption)
    }

    // --- time formatting --------------------------------------------------

    /// Relative time like "2m ago" (no timezone needed).
    pub fn rel_time(&self, ts: i64) -> String {
        let now = util::now_unix();
        let d = now - ts;
        if d < 0 {
            "just now".into()
        } else if d < 60 {
            format!("{d}s ago")
        } else if d < 3600 {
            format!("{}m ago", d / 60)
        } else if d < 86_400 {
            format!("{}h ago", d / 3600)
        } else {
            format!("{}d ago", d / 86_400)
        }
    }

    // --- navigation -------------------------------------------------------

    pub fn cycle_focus(&mut self, forward: bool) {
        // Project scope has two panes (change sets / files-in-change-set).
        if self.scope == TimelineScope::Project {
            self.focus = match self.focus {
                Focus::Files => Focus::Sources,
                _ => Focus::Files,
            };
            return;
        }
        self.focus = match (self.focus, forward) {
            (Focus::Sources, true) => Focus::Files,
            (Focus::Files, true) => Focus::Timeline,
            (Focus::Timeline, true) => Focus::Sources,
            (Focus::Sources, false) => Focus::Timeline,
            (Focus::Files, false) => Focus::Sources,
            (Focus::Timeline, false) => Focus::Files,
        };
    }

    pub fn move_selection(&mut self, delta: i32) {
        if self.scope == TimelineScope::Project {
            match self.focus {
                Focus::Files => {
                    let n = self.changeset_members.len();
                    if n > 0 {
                        self.sel_member = step(self.sel_member, delta, n);
                        self.mark_diff_dirty();
                    }
                }
                // Sources pane = change-set list; Timeline is unused here.
                _ => {
                    let n = self.changesets.len();
                    if n > 0 {
                        self.sel_changeset = step(self.sel_changeset, delta, n);
                        self.reload_members();
                    }
                }
            }
            return;
        }
        match self.focus {
            Focus::Sources => {
                if !self.visible_sources.is_empty() {
                    let pos = step(self.sel_source_pos(), delta, self.visible_sources.len());
                    self.sel_source = self.visible_sources[pos];
                    self.reload_files();
                }
            }
            Focus::Files => {
                let n = self.visible_files.len();
                if n > 0 {
                    self.sel_file = step(self.sel_file, delta, n);
                    self.reload_revisions();
                }
            }
            Focus::Timeline => {
                let n = self.revisions.len();
                if n > 0 {
                    self.sel_rev = step(self.sel_rev, delta, n);
                    self.diff_mode = DiffMode::SelectedVsWorking;
                    self.mark_diff_dirty();
                }
            }
        }
    }

    pub fn jump_selection(&mut self, top: bool) {
        if self.scope == TimelineScope::Project {
            match self.focus {
                Focus::Files if !self.changeset_members.is_empty() => {
                    self.sel_member = if top {
                        0
                    } else {
                        self.changeset_members.len() - 1
                    };
                    self.mark_diff_dirty();
                }
                _ if !self.changesets.is_empty() => {
                    self.sel_changeset = if top { 0 } else { self.changesets.len() - 1 };
                    self.reload_members();
                }
                _ => {}
            }
            return;
        }
        match self.focus {
            Focus::Sources if !self.visible_sources.is_empty() => {
                self.sel_source = if top {
                    self.visible_sources[0]
                } else {
                    self.visible_sources[self.visible_sources.len() - 1]
                };
                self.reload_files();
            }
            Focus::Files if !self.visible_files.is_empty() => {
                self.sel_file = if top { 0 } else { self.visible_files.len() - 1 };
                self.reload_revisions();
            }
            Focus::Timeline if !self.revisions.is_empty() => {
                self.sel_rev = if top { 0 } else { self.revisions.len() - 1 };
                self.diff_mode = DiffMode::SelectedVsWorking;
                self.mark_diff_dirty();
            }
            _ => {}
        }
    }

    /// Focus the sources pane and select a *visible* source by its position in
    /// the filtered list (e.g. from a mouse click). Reloads the file/timeline
    /// lists if the selection changed.
    pub fn select_source(&mut self, ix: usize) {
        let Some(&abs) = self.visible_sources.get(ix) else {
            return;
        };
        self.focus = Focus::Sources;
        if abs != self.sel_source {
            self.sel_source = abs;
            self.reload_files();
        }
    }

    /// Focus the files pane and select a visible file by absolute index. Reloads
    /// the timeline if the selection changed.
    pub fn select_file(&mut self, ix: usize) {
        if ix >= self.visible_files.len() {
            return;
        }
        self.focus = Focus::Files;
        if ix != self.sel_file {
            self.sel_file = ix;
            self.reload_revisions();
        }
    }

    /// Focus the timeline pane and select a revision by absolute index.
    pub fn select_rev(&mut self, ix: usize) {
        if ix >= self.revisions.len() {
            return;
        }
        self.focus = Focus::Timeline;
        self.sel_rev = ix;
        self.diff_mode = DiffMode::SelectedVsWorking;
        self.mark_diff_dirty();
    }

    pub fn set_diff_mode(&mut self, mode: DiffMode) {
        self.diff_mode = mode;
        self.mark_diff_dirty();
    }

    /// Mark the selected revision as A or B. Returns a status message, if any.
    pub fn set_mark(&mut self, is_a: bool) -> Option<String> {
        let (id, at) = self.selected_revision().map(|r| (r.id, r.captured_at))?;
        let label = self.rel_time(at);
        let msg = if is_a {
            self.mark_a = Some(Mark::Rev(id));
            format!("marked A = {label}")
        } else {
            self.mark_b = Some(Mark::Rev(id));
            format!("marked B = {label}")
        };
        if self.diff_mode == DiffMode::Marked {
            self.mark_diff_dirty();
        }
        Some(msg)
    }

    // --- filtering (search) ----------------------------------------------

    pub fn push_filter(&mut self, c: char) {
        self.file_filter.push(c);
        self.apply_filter();
        self.reload_revisions();
    }

    pub fn pop_filter(&mut self) {
        self.file_filter.pop();
        self.apply_filter();
        self.reload_revisions();
    }

    pub fn push_source_filter(&mut self, c: char) {
        self.source_filter.push(c);
        self.apply_source_filter();
        self.reload_files();
    }

    pub fn pop_source_filter(&mut self) {
        self.source_filter.pop();
        self.apply_source_filter();
        self.reload_files();
    }

    // --- restore / track --------------------------------------------------

    /// Whether the current selection can be restored.
    pub fn restore_target(&self) -> RestoreTarget {
        match self.selected_revision() {
            Some(rev) if !rev.is_deletion() => RestoreTarget::Ready(rev.id),
            Some(_) => RestoreTarget::Rejected("cannot restore a deletion marker"),
            None => RestoreTarget::Rejected("no revision selected"),
        }
    }

    /// Restore a revision to disk and reload the timeline. Returns a status message.
    pub fn restore(&mut self, rev_id: i64) -> String {
        // The id comes from the selected file's own timeline, so no path guard.
        match self.client.restore_revision(rev_id, None) {
            Ok(path) => {
                self.reload_revisions();
                format!("restored {}", path.display())
            }
            Err(e) => Client::busy_status("restore", &e),
        }
    }

    /// Add a gitignore track-override for the selected file. Returns a status message.
    pub fn toggle_track(&mut self) -> Option<String> {
        let (src, file) = (
            self.current_source()?.clone(),
            self.selected_file()?.clone(),
        );
        // Opens a brief read/write connection alongside the daemon; WAL +
        // busy_timeout serialize the write, but a VACUUM in flight can still
        // time out, so surface a friendly hint rather than a raw SQLite error.
        let msg = match self.client.add_track_override(Some(src.id), &file.rel_path) {
            Ok(()) => format!("tracking {} (restart daemon to apply)", file.rel_path),
            Err(e) => Client::busy_status("track", &e),
        };
        Some(msg)
    }

    /// Pin the current state of every tracked file as a named label. Opens a
    /// brief read/write connection (metadata-only; safe alongside the daemon).
    pub fn create_label(&mut self, name: &str) -> String {
        let name = name.trim();
        if name.is_empty() {
            return "label name cannot be empty".to_string();
        }
        let msg = match self.client.create_label(name) {
            Ok(id) => format!("labeled current state as {name:?} (change set {id})"),
            Err(e) => Client::busy_status("label", &e),
        };
        self.force_refresh();
        msg
    }

    /// Whether the project view has a change set selected to roll back to.
    pub fn revert_target(&self) -> Option<i64> {
        self.selected_changeset().map(|c| c.id)
    }

    /// Roll the working tree back to the selected change set. Returns a status message.
    pub fn revert_changeset(&mut self, change_set_id: i64) -> String {
        let msg = match self.client.revert_changeset(change_set_id) {
            Ok(report) => {
                let mut s = format!(
                    "rolled back: {} restored, {} removed",
                    report.restored.len(),
                    report.deleted.len()
                );
                if !report.skipped.is_empty() {
                    s.push_str(&format!(", {} skipped", report.skipped.len()));
                }
                s.push_str(&format!(
                    " — undo: change set {}",
                    report.undo_change_set_id
                ));
                s
            }
            Err(e) => Client::busy_status("revert", &e),
        };
        self.force_refresh();
        msg
    }

    // --- refresh ----------------------------------------------------------

    /// Force a full reload (preserving the selected revision where possible) and
    /// invalidate the diff cache.
    pub fn force_refresh(&mut self) {
        let sel_rev_id = self.selected_revision().map(|r| r.id);
        let sel_cs_id = self.selected_changeset().map(|c| c.id);
        self.reload_sources();
        if let Some(id) = sel_rev_id {
            if let Some(idx) = self.revisions.iter().position(|r| r.id == id) {
                self.sel_rev = idx;
            }
        }
        if self.scope == TimelineScope::Project {
            self.reload_changesets();
            if let Some(id) = sel_cs_id {
                if let Some(idx) = self.changesets.iter().position(|c| c.id == id) {
                    self.sel_changeset = idx;
                    self.reload_members();
                }
            }
        }
        self.diff_cache.clear();
        self.mark_diff_dirty();
        self.last_change_seq = self.client.change_seq();
    }

    /// Reload if the daemon committed new data since the last check. Returns true
    /// if anything was reloaded.
    pub fn maybe_refresh(&mut self) -> bool {
        let seq = self.client.change_seq();
        if seq == self.last_change_seq {
            return false;
        }
        self.last_change_seq = seq;
        let sel_rev_id = self.selected_revision().map(|r| r.id);
        let sel_cs_id = self.selected_changeset().map(|c| c.id);
        self.reload_files();
        if let Some(id) = sel_rev_id {
            if let Some(idx) = self.revisions.iter().position(|r| r.id == id) {
                self.sel_rev = idx;
            }
        }
        if self.scope == TimelineScope::Project {
            self.reload_changesets();
            if let Some(id) = sel_cs_id {
                if let Some(idx) = self.changesets.iter().position(|c| c.id == id) {
                    self.sel_changeset = idx;
                    self.reload_members();
                }
            }
        }
        // The working file may have changed; invalidate cached working diffs.
        self.diff_cache.clear();
        self.mark_diff_dirty();
        true
    }
}

fn step(cur: usize, delta: i32, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let max = len as i32 - 1;
    (cur as i32 + delta).clamp(0, max) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::DiffEngine;
    use crate::store::revisions::{EventKind, NewRevision};
    use crate::store::{Store, meta};

    fn content(file_id: i64, body: &[u8], at: i64, kind: EventKind) -> NewRevision {
        NewRevision::content(
            file_id,
            blobs::hash(body),
            blobs::compress(body, 9).unwrap(),
            body.len() as u64,
            9,
            at,
            Some(0o644),
            kind,
        )
    }

    fn deletion(file_id: i64, at: i64) -> NewRevision {
        NewRevision {
            file_id,
            hash: None,
            compressed: None,
            size_orig: 0,
            zstd_level: 9,
            captured_at: at,
            mode_bits: None,
            event_kind: EventKind::Delete,
            change_set_id: None,
            old_rel_path: None,
            is_binary: false,
        }
    }

    fn engine() -> DiffEngine {
        // Force the built-in fallback so tests never depend on the `difft` binary.
        DiffEngine::from_config("similar", "inline")
    }

    /// One source with `a.txt` (3 revisions), `b.txt`, `config.toml`, plus a label.
    fn seed(db: &Path) {
        let mut store = Store::open(db).unwrap();
        store
            .transaction(|c| {
                let sid = sources::upsert(c, "/tmp/repo", "repo", "explicit", true, true, 1)?;
                let a = files::upsert(c, sid, "a.txt", "/tmp/repo/a.txt", 1)?;
                for (i, body) in [b"a1".as_slice(), b"a2", b"a3"].iter().enumerate() {
                    revisions::insert(c, &content(a, body, 10 + i as i64, EventKind::Modify))?;
                }
                let b = files::upsert(c, sid, "b.txt", "/tmp/repo/b.txt", 1)?;
                revisions::insert(c, &content(b, b"bbb", 20, EventKind::Create))?;
                let cfg = files::upsert(c, sid, "config.toml", "/tmp/repo/config.toml", 1)?;
                revisions::insert(c, &content(cfg, b"k=1", 21, EventKind::Create))?;
                // A label gives the project timeline a change set to show.
                change_sets::insert_label(c, "snapshot", 30)?;
                meta::bump_change_seq(c)?;
                Ok(())
            })
            .unwrap();
    }

    fn session() -> (tempfile::TempDir, Session) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("history.db");
        seed(&db);
        let client = Client::open_readonly(db, engine(), 1 << 20).unwrap();
        let sess = Session::new(client).unwrap();
        (dir, sess)
    }

    #[test]
    fn new_loads_sources_files_and_revisions() {
        let (_dir, sess) = session();
        assert_eq!(sess.sources.len(), 1);
        assert_eq!(sess.files.len(), 3);
        assert_eq!(sess.visible_files.len(), 3);
        assert_eq!(sess.focus, Focus::Sources);
        // First file by rel_path is a.txt: 3 edits plus the label's pinned snapshot.
        assert_eq!(sess.selected_file().unwrap().rel_path, "a.txt");
        assert_eq!(sess.revisions.len(), 4);
    }

    #[test]
    fn source_filter_narrows_visible_sources_and_keeps_selection_visible() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("h.db");
        {
            let mut store = Store::open(&db).unwrap();
            store
                .transaction(|c| {
                    sources::upsert(c, "/tmp/alpha", "alpha", "explicit", true, true, 1)?;
                    sources::upsert(c, "/tmp/beta", "beta", "explicit", true, true, 1)?;
                    sources::upsert(c, "/tmp/gamma", "gamma", "explicit", true, true, 1)?;
                    Ok(())
                })
                .unwrap();
        }
        let client = Client::open_readonly(db, engine(), 1 << 20).unwrap();
        let mut sess = Session::new(client).unwrap();
        assert_eq!(sess.visible_sources.len(), 3);

        // Filtering by label narrows the visible list (case-insensitive).
        for ch in "BET".chars() {
            sess.push_source_filter(ch);
        }
        assert_eq!(sess.visible_sources.len(), 1);
        assert_eq!(sess.current_source().unwrap().label, "beta");
        assert_eq!(sess.sel_source_pos(), 0);

        // Clearing the filter restores all sources.
        for _ in 0..3 {
            sess.pop_source_filter();
        }
        assert_eq!(sess.visible_sources.len(), 3);

        // Matching against the path also works.
        for ch in "gamma".chars() {
            sess.push_source_filter(ch);
        }
        assert_eq!(sess.visible_sources.len(), 1);
        assert_eq!(sess.current_source().unwrap().label, "gamma");
    }

    #[test]
    fn folder_compare_aggregates_added_and_modified_files() {
        let (_dir, mut sess) = session();
        let sid = sess.current_source().unwrap().id;
        // A: the folder near its start (only a.txt's first revision exists).
        // B: after b.txt and config.toml were created and a.txt was edited.
        sess.mark_fa = Some(FolderVersion {
            source_id: sid,
            at: 10,
        });
        sess.mark_fb = Some(FolderVersion {
            source_id: sid,
            at: 25,
        });
        assert!(sess.compare_folders().is_none());
        sess.regenerate_diff();

        let text: String = sess
            .diff_doc
            .lines
            .iter()
            .map(|l| l.text())
            .collect::<Vec<_>>()
            .join("\n");
        // a.txt changed content (modified); b.txt and config.toml are new (added).
        assert!(text.contains("a.txt"), "{text}");
        assert!(text.contains("b.txt"), "{text}");
        assert!(text.contains("config.toml"), "{text}");
        assert!(text.contains("modified"), "{text}");
        assert!(text.contains("added"), "{text}");
        assert!(sess.diff_caption.contains('↔'));
    }

    #[test]
    fn folder_compare_rejects_two_different_sources() {
        let (_dir, mut sess) = session();
        sess.mark_fa = Some(FolderVersion {
            source_id: 1,
            at: 10,
        });
        sess.mark_fb = Some(FolderVersion {
            source_id: 999,
            at: 25,
        });
        sess.compare_folders();
        sess.regenerate_diff();
        let text = sess.diff_doc.lines[0].text();
        assert!(text.contains("different sources"), "{text}");
    }

    #[test]
    fn focus_path_selects_the_deepest_matching_source() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("h.db");
        {
            let mut store = Store::open(&db).unwrap();
            store
                .transaction(|c| {
                    let outer =
                        sources::upsert(c, "/tmp/repo", "outer", "explicit", true, true, 1)?;
                    let inner =
                        sources::upsert(c, "/tmp/repo/sub", "inner", "explicit", true, true, 1)?;
                    files::upsert(c, outer, "a.txt", "/tmp/repo/a.txt", 1)?;
                    files::upsert(c, inner, "b.txt", "/tmp/repo/sub/b.txt", 1)?;
                    Ok(())
                })
                .unwrap();
        }
        let client = Client::open_readonly(db, engine(), 1 << 20).unwrap();
        let mut sess = Session::new(client).unwrap();
        // A cwd under the nested source picks it over its ancestor (deepest match).
        assert!(sess.focus_path(Path::new("/tmp/repo/sub/x/y")));
        assert_eq!(sess.current_source().unwrap().label, "inner");
        // A cwd only under the outer source picks the outer one.
        assert!(sess.focus_path(Path::new("/tmp/repo/other")));
        assert_eq!(sess.current_source().unwrap().label, "outer");
        // A cwd outside every source is a no-op and leaves the selection put.
        let before = sess.sel_source;
        assert!(!sess.focus_path(Path::new("/elsewhere")));
        assert_eq!(sess.sel_source, before);
    }

    #[test]
    fn cycle_focus_cycles_in_both_directions() {
        let (_dir, mut sess) = session();
        assert_eq!(sess.focus, Focus::Sources);
        sess.cycle_focus(true);
        assert_eq!(sess.focus, Focus::Files);
        sess.cycle_focus(true);
        assert_eq!(sess.focus, Focus::Timeline);
        sess.cycle_focus(true);
        assert_eq!(sess.focus, Focus::Sources);
        sess.cycle_focus(false);
        assert_eq!(sess.focus, Focus::Timeline);
    }

    #[test]
    fn move_selection_clamps_at_list_bounds() {
        let (_dir, mut sess) = session();
        sess.focus = Focus::Files;
        sess.move_selection(1);
        assert_eq!(sess.sel_file, 1);
        sess.move_selection(100); // clamp to last
        assert_eq!(sess.sel_file, 2);
        sess.move_selection(-100); // clamp to first
        assert_eq!(sess.sel_file, 0);
    }

    #[test]
    fn select_by_index_focuses_pane_and_reloads() {
        let (_dir, mut sess) = session();
        // Clicking a file focuses Files, selects it, and reloads its timeline.
        sess.select_file(1);
        assert_eq!(sess.focus, Focus::Files);
        assert_eq!(sess.sel_file, 1);
        assert_eq!(sess.selected_file().unwrap().rel_path, "b.txt");
        // b.txt: its Create plus the label snapshot pinned for every tracked file.
        assert_eq!(sess.revisions.len(), 2);
        // Clicking a revision focuses Timeline and sets the working-diff mode.
        sess.focus = Focus::Files;
        sess.select_rev(0);
        assert_eq!(sess.focus, Focus::Timeline);
        assert_eq!(sess.sel_rev, 0);
        assert_eq!(sess.diff_mode, DiffMode::SelectedVsWorking);
        // Out-of-range indices are ignored.
        sess.select_file(99);
        assert_eq!(sess.sel_file, 1);
    }

    #[test]
    fn jump_selection_goes_to_top_and_bottom() {
        let (_dir, mut sess) = session();
        sess.focus = Focus::Files;
        sess.jump_selection(false);
        assert_eq!(sess.sel_file, 2);
        sess.jump_selection(true);
        assert_eq!(sess.sel_file, 0);
    }

    #[test]
    fn filter_narrows_then_restores_visible_files() {
        let (_dir, mut sess) = session();
        for ch in "con".chars() {
            sess.push_filter(ch);
        }
        assert_eq!(sess.visible_files.len(), 1);
        assert_eq!(sess.selected_file().unwrap().rel_path, "config.toml");
        for _ in 0..3 {
            sess.pop_filter();
        }
        assert_eq!(sess.visible_files.len(), 3);
    }

    #[test]
    fn filter_is_case_insensitive() {
        let (_dir, mut sess) = session();
        for ch in "CONFIG".chars() {
            sess.push_filter(ch);
        }
        assert_eq!(sess.visible_files.len(), 1);
        assert_eq!(sess.selected_file().unwrap().rel_path, "config.toml");
    }

    #[test]
    fn filter_with_no_match_clears_the_visible_list() {
        let (_dir, mut sess) = session();
        for ch in "zzz".chars() {
            sess.push_filter(ch);
        }
        assert!(sess.visible_files.is_empty());
        assert!(sess.selected_file().is_none());
    }

    #[test]
    fn marks_switch_diff_to_a_vs_b() {
        let (_dir, mut sess) = session();
        sess.focus = Focus::Timeline;
        sess.sel_rev = 0;
        let msg = sess.set_mark(true).unwrap();
        assert!(msg.starts_with("marked A"));
        sess.sel_rev = 2;
        sess.set_mark(false).unwrap();
        assert!(matches!(sess.mark_a, Some(Mark::Rev(_))));
        assert!(matches!(sess.mark_b, Some(Mark::Rev(_))));
        sess.set_diff_mode(DiffMode::Marked);
        sess.regenerate_diff();
        assert!(sess.diff_caption.starts_with("A "));
        assert!(sess.diff_caption.contains('↔'));
    }

    #[test]
    fn toggle_scope_enters_and_leaves_the_project_timeline() {
        let (_dir, mut sess) = session();
        assert_eq!(sess.scope, TimelineScope::File);
        sess.toggle_scope();
        assert_eq!(sess.scope, TimelineScope::Project);
        assert_eq!(sess.focus, Focus::Sources);
        assert!(
            !sess.changesets.is_empty(),
            "the seeded label is a change set"
        );
        assert!(sess.selected_changeset().is_some());
        assert!(!sess.changeset_members.is_empty());
        sess.toggle_scope();
        assert_eq!(sess.scope, TimelineScope::File);
    }

    #[test]
    fn restore_target_is_ready_for_a_content_revision() {
        let (_dir, mut sess) = session();
        sess.focus = Focus::Timeline;
        sess.sel_rev = 0;
        assert!(matches!(sess.restore_target(), RestoreTarget::Ready(_)));
    }

    #[test]
    fn restore_target_rejects_a_deletion_marker() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("h.db");
        {
            let mut store = Store::open(&db).unwrap();
            store
                .transaction(|c| {
                    let sid = sources::upsert(c, "/tmp/r", "r", "explicit", true, true, 1)?;
                    let fid = files::upsert(c, sid, "x.txt", "/tmp/r/x.txt", 1)?;
                    revisions::insert(c, &content(fid, b"data", 10, EventKind::Create))?;
                    revisions::insert(c, &deletion(fid, 11))?;
                    Ok(())
                })
                .unwrap();
        }
        let client = Client::open_readonly(db, engine(), 1 << 20).unwrap();
        let mut sess = Session::new(client).unwrap();
        sess.focus = Focus::Timeline;
        sess.sel_rev = 0; // newest revision is the deletion marker
        assert!(matches!(sess.restore_target(), RestoreTarget::Rejected(_)));
    }

    #[test]
    fn maybe_refresh_only_reloads_after_a_change_seq_bump() {
        let (_dir, mut sess) = session();
        assert!(!sess.maybe_refresh(), "no external change yet");
        // Simulate the daemon committing new data on another connection.
        {
            let store = Store::open(sess.db_path()).unwrap();
            meta::bump_change_seq(store.conn()).unwrap();
        }
        assert!(sess.maybe_refresh(), "a bump triggers a reload");
        assert!(!sess.maybe_refresh(), "the bump is consumed once");
    }

    #[test]
    fn rel_time_buckets_durations() {
        let (_dir, sess) = session();
        let now = util::now_unix();
        assert_eq!(sess.rel_time(now + 10), "just now");
        assert_eq!(sess.rel_time(now - 120), "2m ago");
        assert_eq!(sess.rel_time(now - 7200), "2h ago");
        assert_eq!(sess.rel_time(now - 2 * 86_400), "2d ago");
    }

    #[test]
    fn set_diff_width_marks_dirty_only_on_change() {
        let (_dir, mut sess) = session();
        sess.regenerate_diff();
        assert!(!sess.is_diff_dirty());
        assert!(sess.set_diff_width(120));
        assert!(sess.is_diff_dirty());
        sess.regenerate_diff();
        assert!(!sess.set_diff_width(120)); // unchanged -> no-op
        assert!(!sess.is_diff_dirty());
    }

    #[test]
    fn regenerate_diff_is_stable_for_a_fixed_selection() {
        let (_dir, mut sess) = session();
        sess.focus = Focus::Timeline;
        sess.sel_rev = 1;
        sess.regenerate_diff();
        let first = sess.diff_doc.clone();
        sess.regenerate_diff(); // served from the cache
        assert_eq!(sess.diff_doc, first);
        assert!(!sess.diff_doc.is_empty());
    }
}
