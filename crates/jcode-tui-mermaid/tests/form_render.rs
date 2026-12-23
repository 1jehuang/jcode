//! Exercise the real worker and PNG encoder in a private cache. This binary
//! owns its theme, terminal picker and completion hook for the whole test.
#![cfg(feature = "renderer")]

use jcode_tui_mermaid as mermaid;
use jcode_tui_style::{ThemeMode, set_theme_mode};
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

static COMPLETED: OnceLock<mpsc::Sender<()>> = OnceLock::new();

#[test]
fn deferred_form_png_uses_mobile_geometry_and_terminal_ink() {
    let root = tempfile::tempdir().unwrap();
    let _guards = ["XDG_CACHE_HOME", "LOCALAPPDATA", "HOME"]
        .map(|key| jcode_env::EnvVarGuard::set(key, root.path()));
    let (tx, rx) = mpsc::channel();
    COMPLETED.set(tx).unwrap();
    mermaid::set_render_completed_hook(|| COMPLETED.get().unwrap().send(()).unwrap());
    mermaid::force_test_kitty_picker();
    let render = |source| {
        let request =
            || mermaid::render_mermaid_deferred_with_registration(source, Some(100), true);
        assert!(request().is_none(), "cold render should queue");
        rx.recv_timeout(Duration::from_secs(15)).unwrap();
        request().expect("completed render must be available on redraw")
    };

    let source = include_str!("../../../vendor/form-mermaid/tests/fixtures/retry.mmd");
    let scene = form_mermaid::layout(source).unwrap();
    for (mode, node, decision) in [
        (ThemeMode::Dark, [23, 40, 61, 255], [58, 44, 22, 255]),
        (ThemeMode::Light, [237, 245, 255, 255], [255, 242, 202, 255]),
    ] {
        set_theme_mode(mode);
        let result = render(source);
        let mermaid::RenderResult::Image {
            hash,
            ref path,
            width,
            height,
        } = result
        else {
            panic!("mobile fixture must render");
        };
        assert!(path.starts_with(root.path()));
        let stats = mermaid::debug_stats();
        assert_eq!(stats.last_viewbox_width, Some(scene.width as u32));
        assert_eq!(stats.last_viewbox_height, Some(scene.height as u32));
        let png = image::open(path).unwrap().into_rgba8();
        assert_eq!(png.dimensions(), (width, height));
        assert_eq!(png.get_pixel(0, 0)[3], 0, "page must be transparent");
        assert!(png.pixels().any(|p| p.0 == node));
        assert!(png.pixels().any(|p| p.0 == decision));
        assert_eq!(
            mermaid::mermaid_source_for_hash(hash).as_deref(),
            Some(source)
        );
        let lines = mermaid::result_to_lines(result, Some(100));
        let (id, _, _) = mermaid::parse_inline_image_placeholder(&lines[0]).unwrap();
        assert_eq!(id, hash);
        assert_eq!(mermaid::get_active_diagrams()[0].hash, hash);
    }

    // Repeated definitions still describe one node. A line-based estimator
    // must neither reject this graph nor treat its fitted PNG as undersized.
    let tall = format!("graph TD\n{}A --> B --> C --> D", "A[Start]\n".repeat(101));
    let mermaid::RenderResult::Image {
        width,
        height,
        path,
        ..
    } = render(&tall)
    else {
        panic!("Form accepts repeated node definitions");
    };
    assert!(width < height);
    let before = mermaid::cache_stat_syscalls();
    assert!(matches!(mermaid::render_mermaid_deferred(&tall, Some(100)),
        Some(mermaid::RenderResult::Image { path: cached, .. }) if cached == path));
    assert!(
        mermaid::cache_stat_syscalls() - before <= 1,
        "warm hit must not rescan disk"
    );

    let count = mermaid::active_diagram_count();
    assert!(matches!(
        render("graph TD; A --> B; B -->"),
        mermaid::RenderResult::Error(_)
    ));
    assert_eq!(mermaid::active_diagram_count(), count);
    assert_eq!(mermaid::debug_stats().deferred_pending, 0);
}
