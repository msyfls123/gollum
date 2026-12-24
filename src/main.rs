use gpui::{App, QuitMode};
use gpui_kit::application;

fn main() {
    let app = application()
        .with_assets(gpui_kit::assets::AllAssets)
        .with_quit_mode(QuitMode::LastWindowClosed);
    app.run(|cx: &mut App| {
        gpui_kit::init(cx);
        gollum::settings::init(cx);
        gollum::controller::init(cx);
        gollum::controller::open_startup_window(cx);
    });
}
