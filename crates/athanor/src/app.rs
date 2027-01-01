//! Starting the app: fonts, settings, theme and the first window.

use std::borrow::Cow;

use athanor_cli::Mode;
use gpui::{
    App, Bounds, Focusable, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size,
};

use crate::state::AppState;
use crate::ui::icons::Assets;
use crate::ui::shell::Shell;

const FONTS: [&[u8]; 12] = [
    include_bytes!("../../../assets/fonts/AdwaitaSans-Regular.ttf"),
    include_bytes!("../../../assets/fonts/AdwaitaSans-Medium.ttf"),
    include_bytes!("../../../assets/fonts/AdwaitaSans-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/AdwaitaSans-Bold.ttf"),
    include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../../../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/Inter-Bold.ttf"),
    include_bytes!("../../../assets/fonts/GoMono-Regular.ttf"),
    include_bytes!("../../../assets/fonts/GoMono-Bold.ttf"),
    include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../../../assets/fonts/JetBrainsMono-Bold.ttf"),
];

pub fn run(mode: Mode, arg: Option<String>) {
    gpui::application().with_assets(Assets).run(move |cx: &mut App| {
        if let Err(e) =
            cx.text_system().add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect())
        {
            eprintln!("loading the bundled fonts: {e:#}");
        }
        let state = AppState::init(cx);
        crate::update::init(state.clone(), cx);
        let (placement, own_bar) = {
            let s = &state.read(cx).settings;
            (s.window, s.appearance.custom_title_bar)
        };
        let bounds = Bounds::centered(None, size(px(placement.width), px(placement.height)), cx);
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Athanor".into()),
                appears_transparent: own_bar,
                ..Default::default()
            }),
            window_bounds: Some(if placement.maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }),
            window_min_size: Some(size(px(720.), px(440.))),
            app_id: Some("athanor".into()),
            focus: true,
            show: true,
            ..Default::default()
        };
        let opened = cx.open_window(options, {
            let state = state.clone();
            move |window, cx| {
                // Panel windows torn off the world view close with the main window.
                window.on_window_should_close(cx, |_, cx| {
                    cx.quit();
                    true
                });
                // Follow the system's light or dark setting.
                let s = state.clone();
                window
                    .observe_window_appearance(move |window, cx| {
                        let appearance = window.appearance();
                        s.update(cx, |s, cx| s.set_system_appearance(appearance, cx));
                    })
                    .detach();
                let s = state.clone();
                let shell = cx.new(|cx| {
                    // Keep the window's size for the next start.
                    cx.observe_window_bounds(window, move |_: &mut Shell, window, cx| {
                        let maximized = window.is_maximized();
                        let b = window.window_bounds().get_bounds();
                        let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
                        s.update(cx, |s, cx| {
                            s.update_quietly(cx, |st| {
                                st.window.maximized = maximized;
                                if !maximized {
                                    st.window.width = w;
                                    st.window.height = h;
                                }
                            })
                        });
                    })
                    .detach();
                    Shell::new(state.clone(), mode, arg, window, cx)
                });
                let focus = shell.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                shell
            }
        });
        if let Err(e) = opened {
            eprintln!("opening the window: {e:#}");
            cx.quit();
            return;
        }
        // CodeWalker's `vehicles` and `peds` open their viewer forms.
        match mode {
            Mode::Vehicles => crate::actors::open_vehicles(cx),
            Mode::Peds => crate::actors::open_peds(cx),
            _ => {}
        }
        cx.on_app_quit(move |cx| {
            state.update(cx, |s, _| s.save_now());
            crate::update::install_on_quit(cx);
            // End here, once the GPU is idle, instead of freeing the world's video memory
            // piece by piece on the way out: with a large project loaded that froze the desktop.
            athanor_render::quit_all();
            athanor_render::end_process();
            #[allow(unreachable_code)]
            async {}
        })
        .detach();
        cx.activate(true);
    });
}
