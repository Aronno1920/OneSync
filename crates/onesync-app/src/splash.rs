//! The small animated window that is shown until the main window is ready. It is drawn with GDI+,
//! which is part of Windows, because a web page would appear only when most of the wait is over.

use onesync_core::{i18n, text};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Two rounds of the arrows, even if the program is ready earlier.
pub const SHOWN_FOR: Duration = Duration::from_millis(1800);

static OPENED: OnceLock<Instant> = OnceLock::new();
static CLOSED: AtomicBool = AtomicBool::new(false);

/// What it says.
struct Words {
    slogan: String,
    developer: String,
    right_to_left: bool,
}

impl Words {
    /// In the language that the program uses now.
    fn now() -> Self {
        Self {
            slogan: text!("welcome.title").to_string(),
            developer: text!("about.developer", company = crate::COMPANY).to_string(),
            right_to_left: i18n::current().right_to_left,
        }
    }
}

/// Show it in the middle of the screen that `place` (left, top, right, bottom) is on, or of the
/// main screen. If that does not work, the program starts all the same.
pub fn open(place: Option<[i32; 4]>) {
    if cfg!(windows) && OPENED.set(Instant::now()).is_ok() {
        let words = Words::now();
        std::thread::spawn(move || imp::show(&words, place));
    }
}

/// When it was opened, if there is one.
pub fn opened() -> Option<Instant> {
    OPENED.get().copied()
}

/// The main window is there now.
pub fn close() {
    CLOSED.store(true, Ordering::Relaxed);
}

#[cfg(windows)]
mod imp {
    use super::{Words, CLOSED};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{POINT, RECT, SIZE};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW, MonitorFromRect, SelectObject,
        AC_SRC_ALPHA, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, MONITORINFO,
        MONITOR_DEFAULTTONEAREST,
    };
    // Not everything by name, because one of the constants in there is called `Ok`.
    use windows_sys::Win32::Graphics::GdiPlus::{self as gdip, GpBitmap, GpGraphics, PointF, RectF};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, LoadCursorW, PeekMessageW, RegisterClassW,
        SetWindowPos, SystemParametersInfoW, UpdateLayeredWindow, HWND_TOPMOST, IDC_APPSTARTING, MSG, PM_REMOVE,
        SPI_GETCLIENTAREAANIMATION, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, ULW_ALPHA, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    // All measures are for a screen without scaling, counted from the corner of the card. Colors
    // are written as opacity, red, green and blue.
    const CARD: RectF = RectF { X: 0.0, Y: 0.0, Width: 400.0, Height: 250.0 };
    const SHADOW: f32 = 20.0;
    const LINE: RectF = RectF { X: 125.0, Y: 208.0, Width: 150.0, Height: 3.0 };
    const WHITE: u32 = 0xFFFF_FFFF;
    const ORANGE: u32 = 0xFFFF_B74D;

    /// The white arrow of the program icon, seen from the middle of the icon. The orange one is
    /// the same, turned around.
    const ARROW: [(f32, f32); 7] =
        [(-80.0, -51.5), (16.0, -51.5), (16.0, -83.5), (84.0, -32.0), (16.0, 19.5), (16.0, -12.5), (-80.0, -12.5)];
    const ICON: (PointF, f32) = (PointF { X: 200.0, Y: 71.0 }, 0.5);

    // Seconds. The orange arrow follows the white one, and both are back in place after a round.
    const ROUND: f32 = 0.9;
    const LATER: f32 = 0.1;
    const PASS: f32 = 1.1;
    const FADE: f32 = 0.18;

    /// From 0 to 1, slow at both ends.
    fn ease(x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub(super) struct Text<'a> {
        pub(super) words: &'a str,
        font: &'static str,
        size: f32,
        color: u32,
        area: RectF,
        /// Near is where a line begins, which depends on the direction of the text.
        align: gdip::StringAlignment,
        right_to_left: bool,
    }

    pub(super) fn texts(w: &Words) -> [Text<'_>; 4] {
        let area = |x, y, width, height| RectF { X: x, Y: y, Width: width, Height: height };
        let (font, size, right_to_left) = ("Segoe UI", 12.0, w.right_to_left);
        // The developer where a line begins, the version at the other end.
        let (developer, version, end) = if right_to_left { (92.0, 18.0, gdip::StringAlignmentNear) } else { (18.0, 312.0, gdip::StringAlignmentFar) };
        [
            Text { words: "OneSync", font: "Segoe UI Semibold", size: 34.0, color: WHITE, area: area(20.0, 117.0, 360.0, 48.0), align: gdip::StringAlignmentCenter, right_to_left: false },
            // Two lines, for languages that need more words.
            Text { words: &w.slogan, font, size: 14.0, color: 0xD9FF_FFFF, area: area(30.0, 163.0, 340.0, 38.0), align: gdip::StringAlignmentCenter, right_to_left },
            Text { words: &w.developer, font, size, color: 0xBFFF_FFFF, area: area(developer, 223.0, 290.0, 17.0), align: gdip::StringAlignmentNear, right_to_left },
            Text { words: env!("CARGO_PKG_VERSION"), font, size, color: 0xBFFF_FFFF, area: area(version, 223.0, 70.0, 17.0), align: end, right_to_left: false },
        ]
    }

    /// A picture in memory that GDI+ draws on and that Windows can put on the screen.
    pub(super) struct Picture {
        dc: HDC,
        bitmap: HBITMAP,
        dots: *mut u32,
        count: usize,
        image: *mut GpBitmap,
        on: *mut GpGraphics,
    }

    // SAFETY, for all calls of GDI+: it checks every object that it gets. If one could not be
    // created, the pointer is null, the call does nothing, and this part of the picture is
    // missing. Everything that is created here is also released here.
    impl Picture {
        pub(super) fn new(size: SIZE, scale: f32) -> Option<Self> {
            let header = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                biHeight: -size.cy, // the first row on top
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            const PREMULTIPLIED: i32 = 0x000E_200B; // what a window with transparent parts needs
            let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
            let (mut dots, mut image, mut on) = (null_mut(), null_mut(), null_mut());
            // SAFETY: as above. The bitmap has 4 bytes for each of its dots.
            unsafe {
                let bitmap = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut dots, null_mut(), 0);
                if bitmap.is_null() {
                    return None;
                }
                let dc = CreateCompatibleDC(null_mut());
                SelectObject(dc, bitmap);
                gdip::GdipCreateBitmapFromScan0(size.cx, size.cy, size.cx * 4, PREMULTIPLIED, dots as _, &mut image);
                gdip::GdipGetImageGraphicsContext(image as _, &mut on);
                gdip::GdipSetSmoothingMode(on, gdip::SmoothingModeAntiAlias);
                gdip::GdipSetPixelOffsetMode(on, gdip::PixelOffsetModeHalf);
                gdip::GdipSetTextRenderingHint(on, gdip::TextRenderingHintAntiAliasGridFit);
                gdip::GdipScaleWorldTransform(on, scale, scale, gdip::MatrixOrderPrepend);
                gdip::GdipTranslateWorldTransform(on, SHADOW, SHADOW, gdip::MatrixOrderPrepend);
                Some(Self { dc, bitmap, dots: dots as _, count: (size.cx * size.cy) as usize, image, on })
            }
        }

        fn dots(&mut self) -> &mut [u32] {
            // SAFETY: the bitmap has this many dots and lives as long as the picture.
            unsafe { std::slice::from_raw_parts_mut(self.dots, self.count) }
        }

        /// A rounded area, in one color or changing from top to bottom.
        fn block(&self, r: RectF, corner: f32, top: u32, bottom: u32) {
            let d = (2.0 * corner).min(r.Width).min(r.Height);
            let (right, low) = (r.X + r.Width - d, r.Y + r.Height - d);
            let (from, to) = (PointF { X: 0.0, Y: r.Y }, PointF { X: 0.0, Y: r.Y + r.Height });
            let (mut path, mut brush) = (null_mut(), null_mut());
            // SAFETY: as above.
            unsafe {
                gdip::GdipCreatePath(gdip::FillModeAlternate, &mut path);
                for (x, y, angle) in [(r.X, r.Y, 180.0), (right, r.Y, 270.0), (right, low, 0.0), (r.X, low, 90.0)] {
                    gdip::GdipAddPathArc(path, x, y, d, d, angle, 90.0);
                }
                gdip::GdipClosePathFigure(path);
                gdip::GdipCreateLineBrush(&from, &to, top, bottom, gdip::WrapModeTileFlipXY, &mut brush);
                gdip::GdipFillPath(self.on, brush as _, path);
                gdip::GdipDeleteBrush(brush as _);
                gdip::GdipDeletePath(path);
            }
        }

        fn text(&self, t: &Text) {
            let (words, font) = (wide(t.words), wide(t.font));
            let mut brush = null_mut();
            with_font(t, &font, |face, layout| {
                // SAFETY: as above, and both strings end with null.
                unsafe {
                    gdip::GdipCreateSolidFill(t.color, &mut brush);
                    gdip::GdipDrawString(self.on, words.as_ptr(), -1, face, &t.area, layout, brush as _);
                    gdip::GdipDeleteBrush(brush as _);
                }
            });
        }

        /// Whether a text is shown completely.
        #[cfg(test)]
        pub(super) fn fits(&self, t: &Text) -> bool {
            let (words, font) = (wide(t.words), wide(t.font));
            let (mut needed, mut shown, mut lines) = (RectF::default(), 0, 0);
            with_font(t, &font, |face, layout| {
                // SAFETY: as above, and both strings end with null.
                unsafe {
                    gdip::GdipMeasureString(self.on, words.as_ptr(), -1, face, &t.area, layout, &mut needed, &mut shown, &mut lines)
                };
            });
            shown as usize == words.len() - 1
        }

        /// `side` is 1 for the white arrow and -1 for the orange one.
        fn arrow(&self, side: f32, color: u32, way: f32, opacity: f32) {
            let (middle, size) = ICON;
            let points = ARROW.map(|(x, y)| PointF {
                X: middle.X + side * (x * size + way),
                Y: middle.Y + side * y * size,
            });
            let color = color & 0x00FF_FFFF | ((opacity * 255.0) as u32) << 24;
            let mut brush = null_mut();
            // SAFETY: as above, and the number of points is right.
            unsafe {
                gdip::GdipCreateSolidFill(color, &mut brush);
                gdip::GdipFillPolygon(self.on, brush as _, points.as_ptr(), points.len() as i32, gdip::FillModeAlternate);
                gdip::GdipDeleteBrush(brush as _);
            }
        }

        /// Everything that stays the same.
        fn still(&mut self, words: &Words) -> Vec<u32> {
            let grown = |r: RectF, n: f32| RectF { X: r.X - n, Y: r.Y - n, Width: r.Width + 2.0 * n, Height: r.Height + 2.0 * n };
            for n in 1..SHADOW as u32 {
                let faint = (1 + (SHADOW as u32 - n) / 4) << 24;
                self.block(grown(RectF { Y: 3.0, ..CARD }, n as f32 - 3.0), 10.0 + n as f32, faint, faint);
            }
            self.block(CARD, 10.0, 0xFF2A_7577, 0xFF13_5053);
            self.block(grown(CARD, -1.0), 9.0, 0xFF10_5659, 0xFF0B_3A3D);
            self.block(LINE, 1.5, 0x33FF_FFFF, 0x33FF_FFFF);
            texts(words).iter().for_each(|t| self.text(t));
            self.dots().to_vec()
        }

        /// Everything that moves, `t` seconds after the start.
        fn moving(&self, t: f32) {
            for (side, color, late) in [(-1.0, ORANGE, LATER), (1.0, WHITE, 0.0)] {
                let x = ease((t - late).max(0.0) % ROUND / (ROUND - LATER));
                // It leaves in its direction and comes in again from behind.
                self.arrow(side, color, 64.0 * x, 1.0 - ease(1.4 * x));
                self.arrow(side, color, 64.0 * (x - 1.0), ease(1.4 * x - 0.4));
            }
            let part = 50.0;
            let from = t % PASS / PASS * (LINE.Width + part) - part;
            let (left, right) = (from.max(0.0), (from + part).min(LINE.Width));
            self.block(RectF { X: LINE.X + left, Width: right - left, ..LINE }, 1.5, ORANGE, ORANGE);
            // SAFETY: as above.
            unsafe { gdip::GdipFlush(self.on, gdip::FlushIntentionSync) };
        }
    }

    impl Drop for Picture {
        fn drop(&mut self) {
            // SAFETY: as above.
            unsafe {
                gdip::GdipDeleteGraphics(self.on);
                gdip::GdipDisposeImage(self.image as _);
                DeleteDC(self.dc);
                DeleteObject(self.bitmap);
            }
        }
    }

    /// Hands out what is needed to draw or measure a text.
    fn with_font(t: &Text, name: &[u16], mut act: impl FnMut(*const gdip::GpFont, *const gdip::GpStringFormat)) {
        let (mut family, mut face, mut plain, mut layout) = (null_mut(), null_mut(), null_mut(), null_mut());
        // SAFETY: as above. `plain` belongs to GDI+.
        unsafe {
            gdip::GdipCreateFontFamilyFromName(name.as_ptr(), null_mut(), &mut family);
            gdip::GdipCreateFont(family, t.size, gdip::FontStyleRegular, gdip::UnitPixel, &mut face);
            gdip::GdipStringFormatGetGenericTypographic(&mut plain);
            gdip::GdipCloneStringFormat(plain, &mut layout);
            gdip::GdipSetStringFormatAlign(layout, t.align);
            if t.right_to_left {
                let mut flags = 0;
                gdip::GdipGetStringFormatFlags(layout, &mut flags);
                gdip::GdipSetStringFormatFlags(layout, flags | gdip::StringFormatFlagsDirectionRightToLeft);
            }
            gdip::GdipSetStringFormatTrimming(layout, gdip::StringTrimmingEllipsisWord);
            act(face, layout);
            gdip::GdipDeleteStringFormat(layout);
            gdip::GdipDeleteFont(face);
            gdip::GdipDeleteFontFamily(family);
        }
    }

    /// Runs `act` while GDI+ is ready for use.
    pub(super) fn with_gdip(act: impl FnOnce()) {
        let input = gdip::GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        let mut token = 0;
        // SAFETY: the input is complete, and nothing of GDI+ is left after `act`.
        unsafe {
            if gdip::GdiplusStartup(&mut token, &input, null_mut()) == 0 {
                act();
                gdip::GdiplusShutdown(token);
            }
        }
    }

    pub(super) fn size(scale: f32) -> SIZE {
        let dots = |n: f32| ((n + 2.0 * SHADOW) * scale).round() as i32;
        SIZE { cx: dots(CARD.Width), cy: dots(CARD.Height) }
    }

    pub fn show(words: &Words, place: Option<[i32; 4]>) {
        let [left, top, right, bottom] = place.unwrap_or_default();
        let place = RECT { left, top, right, bottom };
        let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let class = wide("OneSyncSplash");
        // Above everything else and without taking the focus. The button in the taskbar comes
        // with the main window.
        let style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        // SAFETY: strings end with null, and structures state their size. The window is used in
        // this thread only and ends with it.
        unsafe {
            GetMonitorInfoW(MonitorFromRect(&place, MONITOR_DEFAULTTONEAREST), &mut screen);
            let (free, program) = (screen.rcWork, GetModuleHandleW(null()));
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(DefWindowProcW),
                hInstance: program,
                hCursor: LoadCursorW(null_mut(), IDC_APPSTARTING),
                lpszClassName: class.as_ptr(),
                ..Default::default()
            });
            let none = null_mut();
            let window = CreateWindowExW(style, class.as_ptr(), null(), WS_POPUP, free.left, free.top, 1, 1, none, none, program, null());
            if window.is_null() {
                return;
            }
            let scale = GetDpiForWindow(window) as f32 / 96.0;
            let size = size(scale);
            let at = POINT { x: (free.left + free.right - size.cx) / 2, y: (free.top + free.bottom - size.cy) / 2 };
            // Where animations are switched off in Windows, only what shows progress moves.
            let mut fades = 1;
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &raw mut fades as _, 0);

            with_gdip(|| {
                let Some(mut picture) = Picture::new(size, scale) else { return };
                let still = picture.still(words);
                SetWindowPos(window, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                let start = Instant::now();
                let mut end = None;
                loop {
                    let mut message = MSG::default();
                    while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        DispatchMessageW(&message);
                    }
                    if CLOSED.load(Ordering::Relaxed) && end.is_none() {
                        end = Some(Instant::now());
                    }
                    let t = start.elapsed().as_secs_f32();
                    let rest = end.map_or(1.0, |e| 1.0 - e.elapsed().as_secs_f32() / FADE);
                    if rest <= 0.0 {
                        break;
                    }
                    picture.dots().copy_from_slice(&still);
                    picture.moving(t);
                    let opacity = if fades != 0 { rest.min(t / FADE) } else { 1.0 };
                    let blend = BLENDFUNCTION {
                        SourceConstantAlpha: (opacity * 255.0) as u8,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                        ..Default::default()
                    };
                    UpdateLayeredWindow(window, null_mut(), &at, &size, picture.dc, &POINT::default(), 0, &blend, ULW_ALPHA);
                    std::thread::sleep(Duration::from_millis(15));
                }
            });
            DestroyWindow(window);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn show(words: &super::Words, _place: Option<[i32; 4]>) {
        let _ = (&words.slogan, &words.developer, words.right_to_left);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{imp, Words};
    use onesync_core::i18n;

    /// In every language, also in the one for tests with its longer texts, and on every screen.
    #[test]
    fn all_words_fit() {
        imp::with_gdip(|| {
            for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
                let picture = imp::Picture::new(imp::size(scale), scale).unwrap();
                for code in i18n::languages().iter().map(|(code, ..)| *code).chain(["qps-ploc"]) {
                    i18n::set_language(code);
                    let words = Words::now();
                    assert!(words.developer.contains("bdSpark"), "{code}: {}", words.developer);
                    for t in imp::texts(&words) {
                        assert!(picture.fits(&t), "{code}, scaling {scale}: {}", t.words);
                    }
                }
                let words = Words { slogan: "Keep folders the same ".repeat(9), developer: "Developed by ".repeat(9), right_to_left: false };
                let fits = imp::texts(&words).map(|t| picture.fits(&t));
                assert_eq!(fits, [true, false, false, true], "too long texts have to be noticed");
            }
        });
    }
}
