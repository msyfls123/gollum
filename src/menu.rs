use std::collections::HashSet;

use gpui::{App, KeyBinding, Menu, MenuItem};

use crate::accounts::Account;

/// Actions exposed by the application menu (macOS) and tray menu (Windows).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuAction {
    Quit,
    NewWindow,
    /// Focuses the window at the 1-based position in the currently open window list.
    FocusWindow(usize),
    CloseLoginWindow,
    CloseAccountWindow(String),
    SignOutAccount(String),
    ToggleFullscreen,
}

impl MenuAction {
    /// Stable identifier used by the Windows tray menu.
    pub fn id(&self) -> String {
        match self {
            Self::Quit => "quit".to_string(),
            Self::NewWindow => "new-window".to_string(),
            Self::FocusWindow(index) => format!("focus-window:{index}"),
            Self::CloseLoginWindow => "close-login-window".to_string(),
            Self::CloseAccountWindow(id) => format!("close-account-window:{id}"),
            Self::SignOutAccount(id) => format!("sign-out-account:{id}"),
            Self::ToggleFullscreen => "toggle-fullscreen".to_string(),
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "quit" => Some(Self::Quit),
            "new-window" => Some(Self::NewWindow),
            "close-login-window" => Some(Self::CloseLoginWindow),
            "toggle-fullscreen" => Some(Self::ToggleFullscreen),
            _ => {
                let (prefix, rest) = id.split_once(':')?;
                if rest.is_empty() {
                    return None;
                }
                match prefix {
                    "focus-window" => rest.parse::<usize>().ok().filter(|index| *index > 0).map(Self::FocusWindow),
                    "close-account-window" => Some(Self::CloseAccountWindow(rest.to_string())),
                    "sign-out-account" => Some(Self::SignOutAccount(rest.to_string())),
                    _ => None,
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEntry {
    Action {
        label: String,
        action: MenuAction,
        enabled: bool,
        accelerator: Option<String>,
    },
    Separator,
    Submenu {
        label: String,
        entries: Vec<MenuEntry>,
        enabled: bool,
    },
}

impl MenuEntry {
    fn action(label: impl Into<String>, action: MenuAction, enabled: bool) -> Self {
        Self::Action {
            label: label.into(),
            action,
            enabled,
            accelerator: None,
        }
    }

    fn action_with_shortcut(
        label: impl Into<String>,
        action: MenuAction,
        enabled: bool,
        accelerator: impl Into<String>,
    ) -> Self {
        Self::Action {
            label: label.into(),
            action,
            enabled,
            accelerator: Some(accelerator.into()),
        }
    }

    fn submenu(label: impl Into<String>, entries: Vec<Self>) -> Self {
        Self::Submenu {
            label: label.into(),
            entries,
            enabled: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuModel {
    pub label: String,
    pub entries: Vec<MenuEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuBarModel {
    pub menus: Vec<MenuModel>,
}

/// Builds the platform-independent menu tree.
///
/// ```text
/// Gollum
/// └── Quit                         Secondary+Q
/// Window
/// ├── New window                   Secondary+N
/// ├── ────────────
/// ├── Login window              (only while the login window is open)
/// │   ├── Open                     Secondary+1
/// │   └── Close
/// ├── Account: example@email.com  (only while that window is open)
/// │   ├── Open                     Secondary+2
/// │   ├── Close                    Secondary+W closes the focused window
/// │   └── Sign out
/// └── Toggle fullscreen
/// ```
///
/// The entries below `new window` represent windows that are currently open.
/// Each submenu operates on that existing window: `Open` shows/focuses it,
/// `Close` closes it, and `Sign out` closes it and removes the account from
/// local signed-in accounts. Window entries are numbered by their position
/// in the open window list; `Secondary+1` through `Secondary+9` focus that
/// window (`Command` on macOS, `Ctrl` on Windows).
///
/// Accelerator strings on entries are for the Windows tray menu; GPUI derives
/// macOS menu shortcuts from the registered key bindings.
pub fn build_menu_model(
    accounts: &[Account],
    login_open: bool,
    open_account_ids: &HashSet<String>,
) -> MenuBarModel {
    let mut window_entries = vec![
        MenuEntry::action_with_shortcut("New window", MenuAction::NewWindow, true, "Ctrl+N"),
        MenuEntry::Separator,
    ];
    let mut window_index = 0usize;

    if login_open {
        window_index += 1;
        window_entries.push(MenuEntry::submenu(
            "Login window",
            vec![
                MenuEntry::action_with_shortcut(
                    "Open",
                    MenuAction::FocusWindow(window_index),
                    true,
                    format!("Ctrl+{window_index}"),
                ),
                MenuEntry::action("Close", MenuAction::CloseLoginWindow, true),
            ],
        ));
    }

    for account in accounts {
        let account_id = account.id().to_string();
        if !open_account_ids.contains(&account_id) {
            continue;
        }
        window_index += 1;
        window_entries.push(MenuEntry::submenu(
            format!("Account: {}", account.email()),
            vec![
                MenuEntry::action_with_shortcut(
                    "Open",
                    MenuAction::FocusWindow(window_index),
                    true,
                    format!("Ctrl+{window_index}"),
                ),
                MenuEntry::action(
                    "Close",
                    MenuAction::CloseAccountWindow(account_id.clone()),
                    true,
                ),
                MenuEntry::action("Sign out", MenuAction::SignOutAccount(account_id), true),
            ],
        ));
    }

    if window_entries.len() > 2 {
        window_entries.push(MenuEntry::Separator);
    }
    window_entries.push(MenuEntry::action(
        "Toggle fullscreen",
        MenuAction::ToggleFullscreen,
        true,
    ));

    MenuBarModel {
        menus: vec![
            MenuModel {
                label: "Gollum".to_string(),
                entries: vec![MenuEntry::action_with_shortcut(
                    "Quit",
                    MenuAction::Quit,
                    true,
                    "Ctrl+Q",
                )],
            },
            MenuModel {
                label: "Window".to_string(),
                entries: window_entries,
            },
        ],
    }
}

pub fn to_gpui_menus(model: &MenuBarModel) -> Vec<Menu> {
    model
        .menus
        .iter()
        .map(|menu| {
            let mut label = menu.label.clone();
            // GPUI's macOS backend assigns the menu named exactly "Window" as
            // NSApp.windowsMenu, which makes AppKit inject its own system window
            // items (Minimize, Zoom, Move & Resize, ...). Append a zero-width
            // space to opt out while keeping the visible title "Window"; we
            // provide our own fullscreen item instead.
            #[cfg(target_os = "macos")]
            if label == "Window" {
                label.push('\u{200B}');
            }
            Menu::new(label).items(menu.entries.iter().map(to_gpui_menu_item))
        })
        .collect()
}

fn to_gpui_menu_item(entry: &MenuEntry) -> MenuItem {
    match entry {
        MenuEntry::Separator => MenuItem::separator(),
        MenuEntry::Action {
            label,
            action,
            enabled,
            ..
        } => {
            let item = match action {
                MenuAction::Quit => MenuItem::action(label.clone(), Quit),
                MenuAction::NewWindow => MenuItem::action(label.clone(), NewWindow),
                MenuAction::FocusWindow(index) => MenuItem::action(
                    label.clone(),
                    FocusWindow { index: *index },
                ),
                MenuAction::CloseLoginWindow => MenuItem::action(label.clone(), CloseLoginWindow),
                MenuAction::CloseAccountWindow(account_id) => MenuItem::action(
                    label.clone(),
                    CloseAccountWindow {
                        account_id: account_id.clone(),
                    },
                ),
                MenuAction::SignOutAccount(account_id) => MenuItem::action(
                    label.clone(),
                    SignOutAccount {
                        account_id: account_id.clone(),
                    },
                ),
                MenuAction::ToggleFullscreen => MenuItem::action(label.clone(), ToggleFullscreen),
            };
            item.disabled(!enabled)
        }
        MenuEntry::Submenu {
            label,
            entries,
            enabled,
        } => MenuItem::submenu(
            Menu::new(label.clone()).items(entries.iter().map(to_gpui_menu_item)),
        )
        .disabled(!enabled),
    }
}

gpui_kit::actions!(
    gollum,
    [Quit, NewWindow, CloseLoginWindow, CloseActiveWindow, ToggleFullscreen]
);

const WINDOW_SHORTCUTS: [&str; 9] = [
    "secondary-1",
    "secondary-2",
    "secondary-3",
    "secondary-4",
    "secondary-5",
    "secondary-6",
    "secondary-7",
    "secondary-8",
    "secondary-9",
];

#[derive(Clone, PartialEq, gpui_kit::Action)]
#[action(namespace = gollum, no_json)]
pub struct FocusWindow {
    pub index: usize,
}

#[derive(Clone, PartialEq, gpui_kit::Action)]
#[action(namespace = gollum, no_json)]
pub struct CloseAccountWindow {
    pub account_id: String,
}

#[derive(Clone, PartialEq, gpui_kit::Action)]
#[action(namespace = gollum, no_json)]
pub struct SignOutAccount {
    pub account_id: String,
}

fn key_binding_sources() -> Vec<(&'static str, Box<dyn gpui::Action>)> {
    let mut bindings: Vec<(&'static str, Box<dyn gpui::Action>)> = vec![
        ("secondary-q", Box::new(Quit)),
        ("secondary-n", Box::new(NewWindow)),
        ("secondary-w", Box::new(CloseActiveWindow)),
    ];
    for (offset, keystrokes) in WINDOW_SHORTCUTS.iter().enumerate() {
        bindings.push((*keystrokes, Box::new(FocusWindow { index: offset + 1 })));
    }
    bindings
}

fn key_bindings(cx: &App) -> Vec<KeyBinding> {
    key_binding_sources()
        .into_iter()
        .map(|(keystrokes, action)| {
            KeyBinding::load(keystrokes, action, None, false, None, cx)
                .expect("valid static keybinding")
        })
        .collect()
}

/// Registers global menu/window action handlers and keyboard shortcuts.
pub fn register_actions(cx: &mut App) {
    let bindings = key_bindings(cx);
    cx.bind_keys(bindings);

    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &NewWindow, cx| crate::controller::new_window(cx));
    cx.on_action(|action: &FocusWindow, cx| {
        crate::controller::focus_window_by_index(action.index, cx)
    });
    cx.on_action(|_: &CloseLoginWindow, cx| {
        crate::controller::close_login_window(cx)
    });
    cx.on_action(|_: &CloseActiveWindow, cx| {
        crate::controller::close_active_window(cx)
    });
    cx.on_action(|_: &ToggleFullscreen, cx| {
        crate::controller::toggle_active_window_fullscreen(cx)
    });
    cx.on_action(|action: &CloseAccountWindow, cx| {
        crate::controller::close_account_window(&action.account_id, cx)
    });
    cx.on_action(|action: &SignOutAccount, cx| {
        crate::controller::sign_out_account(&action.account_id, cx)
    });
}

/// Dispatches a menu action coming from a platform-specific surface such as
/// the Windows tray.
pub fn dispatch_menu_action(action: MenuAction, cx: &mut App) {
    match action {
        MenuAction::Quit => cx.quit(),
        MenuAction::NewWindow => crate::controller::new_window(cx),
        MenuAction::FocusWindow(index) => crate::controller::focus_window_by_index(index, cx),
        MenuAction::CloseLoginWindow => crate::controller::close_login_window(cx),
        MenuAction::CloseAccountWindow(account_id) => {
            crate::controller::close_account_window(&account_id, cx)
        }
        MenuAction::SignOutAccount(account_id) => {
            crate::controller::sign_out_account(&account_id, cx)
        }
        MenuAction::ToggleFullscreen => crate::controller::toggle_active_window_fullscreen(cx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthUser;
    use std::path::PathBuf;

    fn account(id: &str, email: &str) -> Account {
        Account {
            user: AuthUser {
                id: id.to_string(),
                email: email.to_string(),
                created_at: 0,
            },
            dir: PathBuf::from("/tmp/gollum/accounts").join(id),
        }
    }

    #[test]
    fn menu_shape_matches_the_specification() {
        let accounts = vec![
            account("a", "alice@example.com"),
            account("b", "bob@example.com"),
        ];
        let open: HashSet<String> = HashSet::from(["a".to_string()]);

        let model = build_menu_model(&accounts, true, &open);
        assert_eq!(model.menus.len(), 2);
        assert_eq!(model.menus[0].label, "Gollum");
        assert_eq!(
            model.menus[0].entries,
            vec![MenuEntry::action_with_shortcut(
                "Quit",
                MenuAction::Quit,
                true,
                "Ctrl+Q"
            )]
        );

        let window = &model.menus[1];
        assert_eq!(window.label, "Window");
        assert_eq!(
            window.entries[0],
            MenuEntry::action_with_shortcut(
                "New window",
                MenuAction::NewWindow,
                true,
                "Ctrl+N"
            )
        );
        assert_eq!(window.entries[1], MenuEntry::Separator);

        match &window.entries[2] {
            MenuEntry::Submenu {
                label,
                entries,
                enabled,
            } => {
                assert_eq!(label, "Login window");
                assert!(*enabled);
                assert_eq!(
                    entries[0],
                    MenuEntry::action_with_shortcut(
                        "Open",
                        MenuAction::FocusWindow(1),
                        true,
                        "Ctrl+1"
                    )
                );
                assert_eq!(
                    entries[1],
                    MenuEntry::action("Close", MenuAction::CloseLoginWindow, true)
                );
            }
            other => panic!("expected login window submenu, got {other:?}"),
        }

        assert_eq!(window.entries.len(), 6);
        match &window.entries[3] {
            MenuEntry::Submenu {
                label, entries, ..
            } => {
                assert_eq!(label, "Account: alice@example.com");
                assert_eq!(
                    entries[0],
                    MenuEntry::action_with_shortcut(
                        "Open",
                        MenuAction::FocusWindow(2),
                        true,
                        "Ctrl+2"
                    )
                );
                assert_eq!(
                    entries[1],
                    MenuEntry::action("Close", MenuAction::CloseAccountWindow("a".into()), true)
                );
                assert_eq!(
                    entries[2],
                    MenuEntry::action("Sign out", MenuAction::SignOutAccount("a".into()), true)
                );
            }
            other => panic!("expected account submenu, got {other:?}"),
        }

        assert_eq!(window.entries[4], MenuEntry::Separator);
        assert_eq!(
            window.entries[5],
            MenuEntry::action("Toggle fullscreen", MenuAction::ToggleFullscreen, true)
        );
    }

    #[test]
    fn lists_only_open_windows() {
        let accounts = vec![account("a", "alice@example.com")];
        let model = build_menu_model(&accounts, false, &HashSet::new());
        let window = &model.menus[1];
        assert_eq!(
            window.entries,
            vec![
                MenuEntry::action_with_shortcut(
                    "New window",
                    MenuAction::NewWindow,
                    true,
                    "Ctrl+N"
                ),
                MenuEntry::Separator,
                MenuEntry::action("Toggle fullscreen", MenuAction::ToggleFullscreen, true),
            ]
        );
    }

    #[test]
    fn window_shortcuts_match_menu_actions() {
        let sources = key_binding_sources();
        assert_eq!(sources.len(), 12);
        assert!(sources.iter().all(|(keystrokes, _)| keystrokes.starts_with("secondary-")));

        let action_for = |keystrokes: &str| {
            sources
                .iter()
                .find(|(candidate, _)| *candidate == keystrokes)
                .map(|(_, action)| action.as_ref())
        };

        assert!(action_for("secondary-q")
            .and_then(|action| action.as_any().downcast_ref::<Quit>())
            .is_some());
        assert!(action_for("secondary-n")
            .and_then(|action| action.as_any().downcast_ref::<NewWindow>())
            .is_some());
        assert!(action_for("secondary-w")
            .and_then(|action| action.as_any().downcast_ref::<CloseActiveWindow>())
            .is_some());

        for index in 1..=9 {
            let keystrokes = format!("secondary-{index}");
            let action = action_for(&keystrokes)
                .and_then(|action| action.as_any().downcast_ref::<FocusWindow>())
                .expect("focus window shortcut should be registered");
            assert_eq!(action.index, index);
        }
    }

    #[test]
    fn menu_action_ids_round_trip() {
        let actions = [
            MenuAction::Quit,
            MenuAction::NewWindow,
            MenuAction::FocusWindow(1),
            MenuAction::CloseLoginWindow,
            MenuAction::CloseAccountWindow("abc-123".into()),
            MenuAction::SignOutAccount("abc-123".into()),
            MenuAction::ToggleFullscreen,
        ];
        for action in actions {
            assert_eq!(MenuAction::from_id(&action.id()), Some(action));
        }
        assert_eq!(MenuAction::from_id("unknown"), None);
        assert_eq!(MenuAction::from_id("focus-window:0"), None);
        assert_eq!(MenuAction::from_id("focus-window:nope"), None);
        assert_eq!(MenuAction::from_id("close-account-window:"), None);
    }
}
