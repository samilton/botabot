// No console window for release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod auth;
mod backend;
mod fleet;
mod history;
mod session;
mod store;
mod theme;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    gpui_platform::application().with_assets(ely_core::Assets).run(|cx: &mut App| {
        ely_core::init(cx).expect("Ely failed to start");
        theme::install_ely(cx);
        fleet::bind_keys(cx);

        let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Botabot".into()),
                    ..Default::default()
                }),
                app_id: Some("dev.botabot.Botabot".into()),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| fleet::Fleet::new(window, cx)),
        )
        .expect("failed to open window");

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
