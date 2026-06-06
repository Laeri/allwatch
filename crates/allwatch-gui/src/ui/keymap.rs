//! gpui actions and their default key bindings, mirroring the TUI keymap.

use gpui::{actions, App, KeyBinding};

actions!(
    allwatch,
    [
        Up,
        Down,
        Top,
        Bottom,
        FocusNext,
        FocusPrev,
        MarkA,
        MarkB,
        MarkFolderA,
        MarkFolderB,
        CompareFolders,
        DiffMarked,
        DiffVsCurrent,
        ScrollDiffUp,
        ScrollDiffDown,
        ToggleCompact,
        IncContext,
        DecContext,
        Restore,
        Refresh,
        Search,
        Help,
        Cancel,
        Quit,
        ConfirmYes,
        ConfirmNo,
    ]
);

/// The key context all bindings are scoped to; the root element sets the same.
pub const CONTEXT: &str = "allwatch";

pub fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("j", Down, Some(CONTEXT)),
        KeyBinding::new("down", Down, Some(CONTEXT)),
        KeyBinding::new("k", Up, Some(CONTEXT)),
        KeyBinding::new("up", Up, Some(CONTEXT)),
        KeyBinding::new("g", Top, Some(CONTEXT)),
        KeyBinding::new("shift-g", Bottom, Some(CONTEXT)),
        KeyBinding::new("tab", FocusNext, Some(CONTEXT)),
        KeyBinding::new("shift-tab", FocusPrev, Some(CONTEXT)),
        KeyBinding::new("a", MarkA, Some(CONTEXT)),
        KeyBinding::new("b", MarkB, Some(CONTEXT)),
        KeyBinding::new("shift-a", MarkFolderA, Some(CONTEXT)),
        KeyBinding::new("shift-b", MarkFolderB, Some(CONTEXT)),
        KeyBinding::new("f", CompareFolders, Some(CONTEXT)),
        KeyBinding::new("d", DiffMarked, Some(CONTEXT)),
        KeyBinding::new("shift-d", DiffVsCurrent, Some(CONTEXT)),
        KeyBinding::new("ctrl-u", ScrollDiffUp, Some(CONTEXT)),
        KeyBinding::new("ctrl-d", ScrollDiffDown, Some(CONTEXT)),
        KeyBinding::new("c", ToggleCompact, Some(CONTEXT)),
        KeyBinding::new("+", IncContext, Some(CONTEXT)),
        KeyBinding::new("=", IncContext, Some(CONTEXT)),
        KeyBinding::new("-", DecContext, Some(CONTEXT)),
        KeyBinding::new("r", Restore, Some(CONTEXT)),
        KeyBinding::new("shift-r", Refresh, Some(CONTEXT)),
        KeyBinding::new("/", Search, Some(CONTEXT)),
        KeyBinding::new("?", Help, Some(CONTEXT)),
        KeyBinding::new("escape", Cancel, Some(CONTEXT)),
        KeyBinding::new("q", Quit, Some(CONTEXT)),
        KeyBinding::new("y", ConfirmYes, Some(CONTEXT)),
        KeyBinding::new("n", ConfirmNo, Some(CONTEXT)),
    ]);
}
