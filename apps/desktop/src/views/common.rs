use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, EventEmitter, FontWeight, IntoElement,
    ParentElement, Render, Styled, Window, div, px, rgb,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    sidebar::{Sidebar, SidebarMenu, SidebarMenuItem, SidebarToggleButton},
    v_flex,
};

use crate::auth::AuthUser;
use crate::elements::default_avatar;
use crate::views::call::CallView;
use crate::views::home::HomeView;
use crate::views::location::LocationView;
use crate::views::router::{Route, Router};

/// Events emitted by [`CommonView`] for [`crate::views::MainView`] to handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommonViewEvent {
    OpenSettings,
    Logout,
}

impl EventEmitter<CommonViewEvent> for CommonView {}

/// Routes available inside the common content area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommonRoute {
    Home,
    Location,
    Calls,
}

impl CommonRoute {
    pub const ALL: &'static [Self] = &[Self::Home, Self::Location, Self::Calls];
}

impl Route for CommonRoute {
    fn id(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Location => "location",
            Self::Calls => "calls",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Location => "Location",
            Self::Calls => "Calls",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Home => IconName::House,
            Self::Location => IconName::MapPin,
            Self::Calls => IconName::Video,
        }
    }

    fn build_view(self, window: &mut Window, cx: &mut App) -> gpui::AnyView {
        match self {
            Self::Home => cx.new(|_| HomeView::new()).into(),
            Self::Location => cx.new(|cx| LocationView::new(window, cx)).into(),
            Self::Calls => cx.new(|cx| CallView::new(window, cx)).into(),
        }
    }
}

/// Root page of [`crate::views::MainView`]'s navigation stack.
///
/// It owns the sidebar and a [`Router`] whose content is rendered on the right.
pub struct CommonView {
    user: AuthUser,
    router: Router<CommonRoute>,
    collapsed: bool,
}

impl CommonView {
    pub fn new(user: AuthUser, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            user,
            router: Router::new(CommonRoute::Home, window, cx),
            collapsed: false,
        }
    }

    fn navigate(
        &mut self,
        route: CommonRoute,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.router.navigate(route, window, cx) {
            cx.notify();
        }
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        cx.notify();
    }

    fn render_sidebar_header(&self) -> AnyElement {
        if self.collapsed {
            div()
                .size(px(32.0))
                .rounded_lg()
                .bg(rgb(0x000000))
                .text_color(rgb(0xffffff))
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child("g")
                .into_any_element()
        } else {
            h_flex()
                .items_center()
                .gap_2()
                .w_full()
                .h(px(32.0))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("gollum"),
                )
                .into_any_element()
        }
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut route_items = Vec::new();
        for route in CommonRoute::ALL.iter().copied() {
            let active = self.router.route() == route;
            route_items.push(
                SidebarMenuItem::new(route.title())
                    .id(route.id())
                    .icon(route.icon())
                    .active(active)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.navigate(route, window, cx);
                    })),
            );
        }

        let settings_item = SidebarMenuItem::new("Settings")
            .id("open-settings")
            .icon(IconName::Settings)
            .on_click(cx.listener(|_view, _, _, cx| {
                cx.emit(CommonViewEvent::OpenSettings);
            }));

        Sidebar::<SidebarMenu>::new("common-sidebar")
            .w(px(220.0))
            .collapsible(true)
            .collapsed(self.collapsed)
            .header(self.render_sidebar_header())
            .children([SidebarMenu::new().children(route_items).child(settings_item)])
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let account_email = self.user.email.clone();
        let account_view = cx.entity().downgrade();

        h_flex()
            .items_center()
            .justify_between()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        SidebarToggleButton::new()
                            .collapsed(self.collapsed)
                            .accessibility_label("Toggle sidebar")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_sidebar(cx);
                            })),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.router.route().title()),
                    ),
            )
            .child(
                Button::new("account-menu")
                    .ghost()
                    .rounded_full()
                    .p_0()
                    .w(px(36.0))
                    .h(px(36.0))
                    .child(default_avatar(&self.user.email, 32.0))
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        let email = account_email.clone();
                        let view = account_view.clone();
                        menu.accessibility_label("Account menu")
                            .min_w(px(220.0))
                            .item(PopupMenuItem::label(email))
                            .separator()
                            .item(PopupMenuItem::new("Log out").on_click(
                                move |_, _window, cx| {
                                    if let Some(view) = view.upgrade() {
                                        view.update(cx, |_view, cx| {
                                            cx.emit(CommonViewEvent::Logout);
                                        });
                                    }
                                },
                            ))
                    }),
            )
    }
}

impl Render for CommonView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_sidebar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .child(self.render_header(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.router.content()),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_route_metadata_is_stable() {
        assert_eq!(
            CommonRoute::ALL,
            &[CommonRoute::Home, CommonRoute::Location, CommonRoute::Calls]
        );
        assert_eq!(CommonRoute::Home.id(), "home");
        assert_eq!(CommonRoute::Home.title(), "Home");
        assert_eq!(CommonRoute::Home.icon(), IconName::House);
        assert_eq!(CommonRoute::Location.id(), "location");
        assert_eq!(CommonRoute::Location.title(), "Location");
        assert_eq!(CommonRoute::Location.icon(), IconName::MapPin);
        assert_eq!(CommonRoute::Calls.id(), "calls");
        assert_eq!(CommonRoute::Calls.title(), "Calls");
        assert_eq!(CommonRoute::Calls.icon(), IconName::Video);
    }
}
