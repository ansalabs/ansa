//! Compare the pinned GPUI renderer with the product startup smoke.

#[cfg(not(feature = "upstream-candidate"))]
use gpui::{
    App, AppContext, Application, Context, ParentElement, Render, Window, WindowOptions, div,
};

#[cfg(not(feature = "upstream-candidate"))]
struct Probe;

#[cfg(not(feature = "upstream-candidate"))]
impl Render for Probe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
        div().child("GPUI startup probe")
    }
}

#[cfg(not(feature = "upstream-candidate"))]
fn main() {
    let activate = std::env::args().any(|arg| arg == "--activate");
    let launcher_window = std::env::args().any(|arg| arg == "--launcher-window");
    let set_title = std::env::args().any(|arg| arg == "--set-title");
    eprintln!("GPUI probe: creating application");
    Application::new().run(move |cx: &mut App| {
        let mut options = WindowOptions::default();
        if launcher_window {
            use gpui::{Bounds, WindowBounds, WindowKind, px, size};
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(780.), px(552.)),
                cx,
            )));
            options.window_min_size = Some(size(px(600.), px(360.)));
            options.titlebar = None;
            #[cfg(target_os = "linux")]
            {
                options.window_decorations = Some(gpui::WindowDecorations::Client);
            }
            options.kind = WindowKind::Normal;
            options.is_resizable = false;
            options.app_id = Some("dev.ansa.startup-probe".into());
        }
        let handle = cx
            .open_window(options, |_, cx| cx.new(|_| Probe))
            .expect("create GPUI probe window");
        eprintln!("GPUI probe: window created");
        handle
            .update(cx, |_, window, _| {
                if set_title {
                    window.set_window_title("GPUI startup probe");
                }
                window.on_next_frame(|window, _| {
                    eprintln!("GPUI probe: first frame callback");
                    window.on_next_frame(|_, cx| {
                        println!("GPUI probe: two frame callbacks reached");
                        cx.quit();
                    });
                });
                if activate {
                    window.activate_window();
                }
            })
            .expect("update GPUI probe window");
    });
}

#[cfg(feature = "upstream-candidate")]
fn main() {
    eprintln!("The startup probe requires the pinned GPUI platform.");
    std::process::exit(2);
}
