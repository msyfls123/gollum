use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement, Render, Styled, Subscription,
    Window, div,
};
use gpui_kit::base::{NavMotion, NavStack, NavStackState};
use gpui_kit::component::ActiveTheme;

use crate::accounts::Account;
use crate::controller;
use crate::views::common::{CommonView, CommonViewEvent};
use crate::views::settings::{SettingView, SettingViewEvent};

/// Authenticated application shell backed by a `NavStack`.
pub struct MainView {
    account: Account,
    stack: Entity<NavStackState>,
    _common: Entity<CommonView>,
    _common_subscription: Subscription,
    setting_view: Option<Entity<SettingView>>,
    _setting_subscription: Option<Subscription>,
}

impl MainView {
    pub fn new(
        account: Account,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let stack = cx.new(|_| NavStackState::new());
        let common = cx.new(|cx| CommonView::new(account.user.clone(), window, cx));
        let common_subscription = cx.subscribe_in(
            &common,
            window,
            |this: &mut Self, _, event: &CommonViewEvent, window, cx| {
                this.handle_common_event(event, window, cx);
            },
        );

        stack.update(cx, |stack, cx| {
            stack.push(common.clone(), NavMotion::Immediate, cx);
        });

        Self {
            account,
            stack,
            _common: common,
            _common_subscription: common_subscription,
            setting_view: None,
            _setting_subscription: None,
        }
    }

    fn handle_common_event(
        &mut self,
        event: &CommonViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            CommonViewEvent::OpenSettings => self.open_settings(window, cx),
            CommonViewEvent::Logout => self.logout(cx),
        }
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.setting_view.is_some() {
            return;
        }

        let account_dir = self.account.dir.clone();
        let setting_view = cx.new(|cx| SettingView::new(account_dir, cx));
        let subscription = cx.subscribe_in(
            &setting_view,
            window,
            |this: &mut Self, _, event: &SettingViewEvent, _window, cx| {
                if matches!(event, SettingViewEvent::Back) {
                    this.stack.update(cx, |stack, cx| {
                        stack.pop(NavMotion::Animated, cx);
                    });
                    this.setting_view = None;
                    this._setting_subscription = None;
                    cx.notify();
                }
            },
        );

        self._setting_subscription = Some(subscription);
        self.stack.update(cx, |stack, cx| {
            stack.push(setting_view.clone(), NavMotion::Animated, cx);
        });
        self.setting_view = Some(setting_view);
        cx.notify();
    }

    fn logout(&mut self, cx: &mut Context<Self>) {
        controller::sign_out_account(&self.account.user.id, cx);
    }
}

impl Render for MainView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(NavStack::new(&self.stack).size_full())
    }
}
