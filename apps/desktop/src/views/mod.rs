//! Full-screen GPUI views displayed by the application.

mod app;
mod call;
mod common;
mod home;
mod location;
mod login;
mod main;
mod router;
mod settings;

pub use app::AppView;
pub use call::CallView;
pub use common::{CommonRoute, CommonView, CommonViewEvent};
pub use home::HomeView;
pub use location::LocationView;
pub use login::{AuthMode, LoginView, LoginViewEvent, auth_error_message};
pub use main::MainView;
pub use router::{Route, Router};
pub use settings::{SettingView, SettingViewEvent};
