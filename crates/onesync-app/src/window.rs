//! The main window. Whenever it is opened, it is maximized on the screen that the user is working
//! on. What it looked like before never matters for that. It only decides which size and position
//! the window gets once the user restores it.

use crate::platform;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use tauri::{AppHandle, Manager, Monitor, PhysicalSize, Webview};

/// Left, top, right and bottom of a part of the desktop, in pixels.
pub type Area = [i32; 4];

/// The page needs a moment to be drawn in another size. Until then, there would be a small page in
/// a large window.
const DRAWING: Duration = Duration::from_millis(150);

/// Only the copy for automated tests is different. Its window is visible from the beginning, has a
/// size of its own and is outside the screen.
pub fn opens_maximized(app: &AppHandle) -> bool {
    app.config().app.windows.first().is_some_and(|w| !w.visible)
}

#[derive(Clone, Copy)]
pub struct Screen {
    /// What the taskbar leaves of it.
    pub free: Area,
    scale: f64,
}

impl From<Monitor> for Screen {
    fn from(m: Monitor) -> Self {
        let area = m.work_area();
        let (left, top) = (area.position.x, area.position.y);
        let free = [left, top, left + area.size.width as i32, top + area.size.height as i32];
        Self { free, scale: m.scale_factor() }
    }
}

/// The screen with the mouse pointer, because somebody has just clicked there.
fn screen_of_the_user(app: &AppHandle) -> Option<Screen> {
    let pointer = app.cursor_position().ok();
    let there = pointer.and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten());
    there.or_else(|| app.primary_monitor().ok().flatten()).map(Screen::from)
}

/// Where OneSync opens for the first time. Decided only once: the window has to follow on the
/// screen of the splash screen, even if the pointer has moved to another one in the meantime.
pub fn first_screen(app: &AppHandle) -> Option<Screen> {
    static SCREEN: OnceLock<Option<Screen>> = OnceLock::new();
    *SCREEN.get_or_init(|| screen_of_the_user(app))
}

/// Where the window goes if the user restores it: completely on its screen, and otherwise as close
/// to the last place as possible. From another screen, it comes to the middle with the same size.
/// Without a usable place, it gets three quarters of the screen.
fn restored(free: Area, last: Option<Area>, smallest: [i64; 2]) -> Area {
    // The last place comes from a file and may contain anything.
    let [left, top, right, bottom] = free.map(i64::from);
    let last = last.map(|p| p.map(i64::from)).filter(|p| p[0] < p[2] && p[1] < p[3]);
    let size = last.map_or([(right - left) * 3 / 4, (bottom - top) * 3 / 4], |p| [p[2] - p[0], p[3] - p[1]]);
    let width = size[0].max(smallest[0]).min(right - left);
    let height = size[1].max(smallest[1]).min(bottom - top);
    let here = last.filter(|p| p[0] < right && p[2] > left && p[1] < bottom && p[3] > top);
    let (x, y) = here.map_or(((left + right - width) / 2, (top + bottom - height) / 2), |p| (p[0], p[1]));
    let (x, y) = (x.clamp(left, right - width), y.clamp(top, bottom - height));
    [x, y, x + width, y + height].map(|n| n as i32)
}

fn place_on(app: &AppHandle, screen: Screen, last: Option<Area>) -> Area {
    let [left, top, right, bottom] = screen.free;
    let frame = platform::frame(screen.scale);
    // The borders at the sides and below cannot be seen and may be outside the screen.
    let border = frame[0] / 2;
    let config = app.config().app.windows.first();
    let content = config.map_or([None; 2], |c| [c.min_width, c.min_height]);
    let whole = |i: usize| (content[i].unwrap_or(0.0) * screen.scale).ceil() as i64 + i64::from(frame[i]);
    restored([left - border, top, right + border, bottom + border], last, [whole(0), whole(1)])
}

/// The place that the window got at the start, to notice whether the user has changed it.
static GIVEN: OnceLock<Option<Area>> = OnceLock::new();

/// While OneSync is starting: puts the hidden window on its screen, and gives the page the size
/// that it will have there. So it is drawn like this long before anybody can see it.
pub fn prepare(app: &AppHandle, hidden: bool) {
    let Some(w) = app.get_webview_window("main").filter(|_| opens_maximized(app)) else { return };
    // If nobody has opened the window yet, its screen is not decided yet either.
    let screen = if hidden { screen_of_the_user(app) } else { first_screen(app) };
    let Some(screen) = screen else { return };
    platform::set_window_place(&w, place_on(app, screen, last_place(app)));
    let _ = GIVEN.set(platform::window_place(&w));
    if cfg!(windows) {
        // Maximized, the borders are outside the screen. Only the title bar takes some of the space.
        let ([left, top, right, bottom], [width, height]) = (screen.free, platform::frame(screen.scale));
        let page: &Webview = w.as_ref();
        let _ = page.set_size(PhysicalSize::new(right - left, bottom - top - (height - width)));
    }
}

/// Opens the window: maximized and in front, whatever it was like before. Only for the main thread.
pub fn open(app: &AppHandle) {
    let Some(w) = app.get_webview_window("main") else { return };
    // What counts is what Windows says. Tauri only remembers what it was told: for Tauri, a hidden
    // window is maximized as soon as somebody asks for it, and one with the size of a screen that
    // it had before still is.
    let visible = || w.is_visible().unwrap_or(false);
    let done = || visible() && platform::fills_screen(&w);
    if opens_maximized(app) && !done() {
        static OPENED: AtomicBool = AtomicBool::new(false);
        let screen = if OPENED.swap(true, Ordering::SeqCst) {
            w.current_monitor().ok().flatten().map(Screen::from)
        } else {
            first_screen(app)
        };
        let last = platform::window_place(&w);
        let place = screen.map(|s| place_on(app, s, last)).or(last);
        // A small window that is visible simply grows. Otherwise the user sees only the result.
        let grows = visible() && !w.is_minimized().unwrap_or(false) && !w.is_maximized().unwrap_or(false);
        let curtain = (!grows).then(|| platform::Curtain::new(&w));
        let page: &Webview = w.as_ref();
        let before = page.size().ok();
        let mut moved = false;
        for again in [false, true, true] {
            // Windows measures the screen again only if the window is put into its place first.
            moved = again || place != last;
            // Closed while it was maximized, it only has to be shown.
            if moved || !platform::fills_screen(&w) {
                platform::maximize(&w, place.filter(|_| moved));
            }
            // Tauri has to know as well, or it would hide the window with the next change.
            let _ = w.unminimize();
            let _ = w.show();
            if done() {
                break;
            }
        }
        if moved || before != w.inner_size().ok() {
            std::thread::spawn(move || {
                std::thread::sleep(DRAWING);
                drop(curtain);
            });
        }
    } else {
        let _ = w.show();
        let _ = w.unminimize();
    }
    let _ = w.set_focus();
}

fn place_file(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join(".window-state.json"))
}

fn last_place(app: &AppHandle) -> Option<Area> {
    serde_json::from_slice(&std::fs::read(place_file(app)?).ok()?).ok()
}

/// At the end of the program: keeps the place of the restored window for the next time, if the user
/// has changed it. So a small screen that is used once does not make the window small for good.
pub fn remember(app: &AppHandle) {
    let window = app.get_webview_window("main").filter(|_| opens_maximized(app));
    let place = window.and_then(|w| platform::window_place(&w));
    if let (Some(p), Some(file)) = (place.filter(|_| GIVEN.get() != Some(&place)), place_file(app)) {
        let _ = file.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(file, serde_json::json!(p).to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::{restored, Area};

    const SMALLEST: [i64; 2] = [860, 560];
    const MAIN: Area = [0, 0, 1920, 1040];
    const SCREENS: [Area; 7] = [
        MAIN,
        [0, 0, 1366, 728],        // a small laptop
        [0, 0, 1280, 657],        // what a scaling of 150 % leaves of the main one
        [70, 40, 1920, 1080],     // with bars on the left and on top
        [1920, -300, 5760, 1820], // to the right of the main one, larger and higher up
        [-2560, 100, 0, 1500],    // to the left of it
        [0, -1440, 2560, -48],    // above it
    ];

    #[test]
    fn a_restored_window_is_always_completely_on_its_screen() {
        let nonsense = [
            [0; 4],
            [9000, 9000, 10000, 9700],
            [-32000, -32000, -31840, -31972],
            [500, 500, -500, -500],
            [i32::MIN, i32::MIN, i32::MAX, i32::MAX],
            [i32::MAX, i32::MAX, i32::MIN, i32::MIN],
            [100, 100, 100_000, 700],
            [100, -50, 1100, 700],
            [10, 10, 60, 40],
        ];
        for free in SCREENS {
            for last in nonsense.iter().chain(&SCREENS).copied().map(Some).chain([None]) {
                let place @ [left, top, right, bottom] = restored(free, last, SMALLEST);
                let inside = left >= free[0] && top >= free[1] && right <= free[2] && bottom <= free[3];
                assert!(inside && right - left >= 860 && bottom - top >= 560, "{last:?} on {free:?}: {place:?}");
            }
        }
    }

    #[test]
    fn it_stays_as_close_to_its_last_place_as_possible() {
        for place in [[140, 80, 1180, 800], MAIN, [0, 0, 960, 1040], [920, 340, 1920, 1040]] {
            assert_eq!(restored(MAIN, Some(place), SMALLEST), place);
        }
        assert_eq!(restored(SCREENS[5], Some([-2000, 200, -900, 900]), SMALLEST), [-2000, 200, -900, 900]);
        // Partly outside, it is moved. If it is too large, it gets smaller.
        assert_eq!(restored(MAIN, Some([1500, 700, 2500, 1400]), SMALLEST), [920, 340, 1920, 1040]);
        assert_eq!(restored(SCREENS[1], Some([140, 80, 1540, 880]), SMALLEST), [0, 0, 1366, 728]);
        // On a screen with a higher scaling, the smallest window has more pixels.
        assert_eq!(restored(MAIN, Some([140, 80, 1180, 800]), [1314, 899]), [140, 80, 1454, 979]);
        // From another screen, it comes to the middle.
        assert_eq!(restored(MAIN, Some([-2000, 200, -1000, 900]), SMALLEST), [460, 170, 1460, 870]);
    }

    #[test]
    fn without_a_last_place_it_depends_on_the_screen() {
        assert_eq!(restored(MAIN, None, SMALLEST), [240, 130, 1680, 910]);
        assert_eq!(restored([1920, -300, 5760, 1820], None, SMALLEST), [2400, -35, 5280, 1555]);
        assert_eq!(restored([0, 0, 1280, 657], None, SMALLEST), [160, 48, 1120, 608]);
    }
}
