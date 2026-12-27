use std::path::PathBuf;

use gpui::{
    App, Axis, Context, EventEmitter, InteractiveElement as _, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, Window, div, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
    h_flex,
    label::Label,
    radio::{Radio, RadioGroup},
    setting::{SettingField, SettingGroup, SettingItem, SettingPage, Settings},
    v_flex,
};

use crate::settings::{
    ThemePreference, account_settings_path, load_theme_preference_from,
    set_account_theme_preference,
};

const SETTINGS_SIDEBAR_WIDTH: f32 = 250.0;
const BACK_BAR_HEIGHT: f32 = 48.0;
const THIRD_PARTY_LICENSES: &str = include_str!("../../../../THIRD_PARTY_LICENSES.md");

/// Emitted by [`SettingView`] when the user navigates back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingViewEvent {
    Back,
}

impl EventEmitter<SettingViewEvent> for SettingView {}

/// Settings page backed by gpui-kit's `Settings` component.
pub struct SettingView {
    account_dir: PathBuf,
    preference: ThemePreference,
}

impl SettingView {
    pub fn new(account_dir: PathBuf, _cx: &App) -> Self {
        let preference = load_theme_preference_from(&account_settings_path(&account_dir));
        Self {
            account_dir,
            preference,
        }
    }

    fn set_preference(
        &mut self,
        preference: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preference == preference {
            return;
        }
        self.preference = preference;
        set_account_theme_preference(&self.account_dir, preference, Some(window), cx);
        cx.notify();
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = cx.theme().sidebar;
        let sidebar_foreground = cx.theme().sidebar_foreground;
        let sidebar_border = cx.theme().sidebar_border;
        let background = cx.theme().background;

        h_flex()
            .w_full()
            .flex_shrink_0()
            .child(
                h_flex()
                    .w(px(SETTINGS_SIDEBAR_WIDTH))
                    .h(px(BACK_BAR_HEIGHT))
                    .flex_shrink_0()
                    .items_center()
                    .px_3()
                    .bg(sidebar)
                    .text_color(sidebar_foreground)
                    .border_r_1()
                    .border_color(sidebar_border)
                    .child(
                        Button::new("settings-back")
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .label("Back")
                            .on_click(cx.listener(|_view, _, _, cx| {
                                cx.emit(SettingViewEvent::Back);
                            })),
                    ),
            )
            .child(div().flex_1().h(px(BACK_BAR_HEIGHT)).bg(background))
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let preference = self.preference;
        let weak_view = cx.entity().downgrade();

        let theme_item = SettingItem::new(
            "Theme",
            SettingField::render(move |_options, _window, _cx| {
                let view = weak_view.clone();
                RadioGroup::horizontal("theme-preference")
                    .selected_index(Some(preference.index()))
                    .children(ThemePreference::ALL.iter().map(|item| {
                        Radio::new(item.id()).label(item.label())
                    }))
                    .on_change(move |index, window, cx| {
                        let Some(preference) = ThemePreference::from_index(*index) else {
                            return;
                        };
                        if let Some(view) = view.upgrade() {
                            view.update(cx, |view, cx| {
                                view.set_preference(preference, window, cx);
                            });
                        }
                    })
            }),
        )
        .description("Choose the application color theme")
        .layout(Axis::Vertical);

        let general = SettingPage::new("General")
            .icon(IconName::Settings)
            .resettable(false)
            .group(
                SettingGroup::new()
                    .title("Appearance")
                    .description("Customize how gollum looks")
                    .item(theme_item),
            );

        let version = env!("CARGO_PKG_VERSION");
        let version_group = SettingGroup::new()
            .title("gollum")
            .item(
                SettingItem::new(
                    "Version",
                    SettingField::render(move |_options, _window, cx| {
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(version)
                    }),
                )
                .description("Current application version"),
            );

        let license_count = THIRD_PARTY_LICENSES
            .lines()
            .filter(|line| line.starts_with("## "))
            .count();
        let licenses_group = SettingGroup::new()
            .title("Licenses")
            .description("Direct third-party dependencies included in gollum")
            .item(
                SettingItem::render(move |_options, _window, cx| {
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .id("settings-licenses-scroll")
                                .h(px(300.0))
                                .w_full()
                                .overflow_y_scroll()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().border)
                                .bg(cx.theme().muted)
                                .p_3()
                                .child(
                                    Label::new(THIRD_PARTY_LICENSES)
                                        .id("settings-licenses-text")
                                        .text_xs()
                                        .selectable(true),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "{license_count} direct third-party dependencies. Full license texts are available in the corresponding crates."
                                )),
                        )
                })
                .keywords(["licenses", "open source", "third party", "copyright"]),
            );

        let about = SettingPage::new("About")
            .icon(IconName::Info)
            .resettable(false)
            .group(version_group)
            .group(licenses_group);

        Settings::new("gollum-settings")
            .searchable(false)
            .sidebar_width(px(SETTINGS_SIDEBAR_WIDTH))
            .sidebar_size_range(px(SETTINGS_SIDEBAR_WIDTH)..px(SETTINGS_SIDEBAR_WIDTH))
            .page(general)
            .page(about)
    }
}

impl Render for SettingView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_top_bar(cx))
            .child(div().flex_1().min_h_0().child(self.render_settings(cx)))
    }
}
