use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Render, Styled, Window, div,
};
use gpui_kit::component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
    h_flex,
    v_flex,
};

/// Demo page rendered when the `Home` route is active.
pub struct HomeView {
    count: i32,
}

impl HomeView {
    pub fn new() -> Self {
        Self { count: 0 }
    }
}

impl Default for HomeView {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for HomeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .p_6()
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Home"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("This page is rendered by the Home route."),
            )
            .child(div().text_3xl().child(self.count.to_string()))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("home-decrement")
                            .secondary()
                            .label("−")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.count -= 1;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("home-increment")
                            .secondary()
                            .label("+")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.count += 1;
                                cx.notify();
                            })),
                    ),
            )
    }
}
