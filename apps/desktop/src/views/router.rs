use gpui::{AnyView, App, Window};
use gpui_kit::assets::IconName;

/// A page that can be displayed inside a [`Router`].
pub trait Route: Copy + PartialEq + 'static {
    /// A stable identifier used for sidebar items and future history support.
    fn id(self) -> &'static str;

    /// The English title shown in the header and sidebar.
    fn title(self) -> &'static str;

    /// The icon shown next to the route in the sidebar.
    fn icon(self) -> IconName;

    /// Builds the view for this route as a type-erased [`AnyView`].
    fn build_view(self, window: &mut Window, cx: &mut App) -> AnyView;
}

/// Holds the active route and the [`AnyView`] currently rendered in the content area.
pub struct Router<R: Route> {
    route: R,
    content: AnyView,
}

impl<R: Route> Router<R> {
    pub fn new(route: R, window: &mut Window, cx: &mut App) -> Self {
        let content = route.build_view(window, cx);
        Self { route, content }
    }

    pub fn route(&self) -> R {
        self.route
    }

    pub fn content(&self) -> AnyView {
        self.content.clone()
    }

    /// Switches to `route` and rebuilds the content view. Returns `true` when
    /// the route actually changed.
    pub fn navigate(&mut self, route: R, window: &mut Window, cx: &mut App) -> bool {
        if self.route == route {
            return false;
        }
        self.route = route;
        self.content = route.build_view(window, cx);
        true
    }
}
