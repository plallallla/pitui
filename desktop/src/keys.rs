//! Actions and their key bindings.

use gpui::{App, KeyBinding, actions};

actions!(
    pitui,
    [OpenRepository, Refresh, Quit, SelectPrev, SelectNext]
);

/// `cmd` on macOS and `ctrl` elsewhere, bound globally so the workspace root
/// only has to stay focused.
pub fn install(cx: &mut App) {
    #[cfg(target_os = "macos")]
    let (open, refresh, quit) = ("cmd-o", "cmd-r", "cmd-q");
    #[cfg(not(target_os = "macos"))]
    let (open, refresh, quit) = ("ctrl-o", "ctrl-r", "ctrl-q");

    cx.bind_keys([
        KeyBinding::new(open, OpenRepository, None),
        KeyBinding::new(refresh, Refresh, None),
        KeyBinding::new(quit, Quit, None),
        KeyBinding::new("up", SelectPrev, None),
        KeyBinding::new("down", SelectNext, None),
    ]);
}
