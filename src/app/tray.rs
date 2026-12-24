use std::time::Duration;

use gpui::{App, AppContext as _, Global, TaskExt};
use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::menu::{self, MenuAction, MenuBarModel, MenuEntry};

struct TrayState {
    tray: TrayIcon,
}

impl Global for TrayState {}

/// Creates the Windows notification-area icon and starts polling its menu
/// events on the GPUI foreground executor.
pub fn init(cx: &mut App) {
    let Some(model) = cx
        .try_global::<crate::controller::AppController>()
        .map(|controller| controller.menu_model())
    else {
        return;
    };

    let Some(icon) = build_icon() else {
        return;
    };

    let menu = build_menu(&model);
    let builder = TrayIconBuilder::new()
        .with_tooltip("gollum")
        .with_icon(icon)
        .with_menu(Box::new(menu));

    let Ok(tray) = builder.build() else {
        return;
    };

    cx.set_global(TrayState { tray });

    cx.spawn(async move |cx| {
        loop {
            let timer = cx.update(|cx| cx.background_executor().timer(Duration::from_millis(80)));
            timer.await;
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if let Some(action) = MenuAction::from_id(event.id.0.as_str()) {
                    cx.update(|cx| menu::dispatch_menu_action(action, cx));
                }
            }
        }
    })
    .detach();
}

pub fn apply_menu(model: &MenuBarModel, cx: &mut App) {
    if !cx.has_global::<TrayState>() {
        return;
    }
    let menu = build_menu(model);
    cx.global::<TrayState>()
        .tray
        .set_menu(Some(Box::new(menu)));
}

fn build_menu(model: &MenuBarModel) -> Menu {
    let root = Menu::new();
    for menu_model in &model.menus {
        let submenu = build_submenu(&menu_model.label, &menu_model.entries, true);
        let _ = root.append(&submenu);
    }
    root
}

fn build_submenu(label: &str, entries: &[MenuEntry], enabled: bool) -> Submenu {
    let submenu = Submenu::with_id(format!("submenu:{label}"), label, enabled);
    for entry in entries {
        match entry {
            MenuEntry::Separator => {
                let _ = submenu.append(&PredefinedMenuItem::separator());
            }
            MenuEntry::Action {
                label,
                action,
                enabled,
                accelerator,
            } => {
                let accelerator = accelerator
                    .as_deref()
                    .and_then(|value| value.parse::<Accelerator>().ok());
                let item = MenuItem::with_id(action.id(), label, *enabled, accelerator);
                let _ = submenu.append(&item);
            }
            MenuEntry::Submenu {
                label,
                entries,
                enabled,
            } => {
                let child = build_submenu(label, entries, *enabled);
                let _ = submenu.append(&child);
            }
        }
    }
    submenu
}

fn build_icon() -> Option<Icon> {
    const SIZE: u32 = 32;
    const RADIUS: i32 = 7;
    const GLYPH: [&str; 7] = [
        ".###.",
        "#...#",
        "#...#",
        "#...#",
        ".####",
        "....#",
        ".###.",
    ];
    const SCALE: u32 = 4;

    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    let glyph_width = 5 * SCALE;
    let glyph_height = 7 * SCALE;
    let offset_x = (SIZE - glyph_width) / 2;
    let offset_y = (SIZE - glyph_height) / 2;

    for y in 0..SIZE {
        for x in 0..SIZE {
            if !inside_rounded_square(x as i32, y as i32, SIZE as i32, RADIUS) {
                continue;
            }

            let mut white = false;
            if x >= offset_x
                && x < offset_x + glyph_width
                && y >= offset_y
                && y < offset_y + glyph_height
            {
                let glyph_x = ((x - offset_x) / SCALE) as usize;
                let glyph_y = ((y - offset_y) / SCALE) as usize;
                white = GLYPH[glyph_y].as_bytes()[glyph_x] == b'#';
            }

            let index = ((y * SIZE + x) * 4) as usize;
            let value = if white { 255 } else { 0 };
            rgba[index] = value;
            rgba[index + 1] = value;
            rgba[index + 2] = value;
            rgba[index + 3] = 255;
        }
    }

    Icon::from_rgba(rgba, SIZE, SIZE).ok()
}

fn inside_rounded_square(x: i32, y: i32, size: i32, radius: i32) -> bool {
    if x < 0 || y < 0 || x >= size || y >= size {
        return false;
    }
    let center_x = if x < radius {
        radius - 1
    } else if x >= size - radius {
        size - radius
    } else {
        x
    };
    let center_y = if y < radius {
        radius - 1
    } else if y >= size - radius {
        size - radius
    } else {
        y
    };
    let dx = x - center_x;
    let dy = y - center_y;
    dx * dx + dy * dy <= radius * radius
}
