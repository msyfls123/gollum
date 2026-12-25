use gpui::{FontWeight, IntoElement, ParentElement, Styled, div, px, rgb};

use crate::avatar::avatar_for;

/// Deterministic circular initial avatar for an e-mail address, using the
/// palette from [`avatar_for`].
pub fn default_avatar(email: &str, size: f32) -> impl IntoElement {
    let avatar = avatar_for(email);
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(avatar.bg_color))
        .text_color(rgb(0x000000))
        .text_size(px(size * 0.45))
        .font_weight(FontWeight::SEMIBOLD)
        .child(avatar.initial)
}
