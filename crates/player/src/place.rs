//! Where the video window goes. The first time it opens beside the results, on their display, so it does not cover
//! them; after that where the person left it, at the size they gave it. Its shape is the video's. The place and size
//! are kept in `video-window.json` beside the state file. presenter.m has the window and asks here for its frame.
//!
//! All numbers are AppKit's: points, y upwards, one plane for all displays. A window is kept by its top left corner and
//! its picture's size, since its title bar's height is AppKit's to choose.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    fn right(&self) -> f64 {
        self.x + self.w
    }
    fn top(&self) -> f64 {
        self.y + self.h
    }
    /// The area two rectangles share.
    fn shared(&self, o: &Rect) -> f64 {
        let w = self.right().min(o.right()) - self.x.max(o.x);
        let h = self.top().min(o.top()) - self.y.max(o.y);
        w.max(0.0) * h.max(0.0)
    }
    /// Moved into `o`, as far as it fits (its top left corner first).
    fn inside(mut self, o: &Rect) -> Rect {
        self.x = self.x.min(o.right() - self.w).max(o.x);
        self.y = self.y.max(o.y).min(o.top() - self.h);
        self
    }
}

/// Where the window was put, by the person or the first time by this module.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Home {
    x: f64,
    top: f64,
    /// The picture's size there.
    w: f64,
    h: f64,
    /// The picture's area to aim for in another shape. It is not taken from a frame a display made smaller.
    area: f64,
    /// The person moved or resized it; otherwise a video of another shape is placed beside the results again.
    by_hand: bool,
}

/// What the window's place depends on.
struct Scene<'a> {
    /// The video's width over its height.
    aspect: f64,
    /// The picture's area when none is remembered.
    area: f64,
    /// The title bar's height.
    chrome: f64,
    /// The results window, when it is open.
    results: Option<Rect>,
    /// The usable part of each display; the first is the one to open on.
    screens: &'a [Rect],
}

/// Space between the two windows.
const GAP: f64 = 12.0;
/// Beside the results the video may be this much smaller than its usual width; with less room it covers part of them.
const SMALLEST: f64 = 0.45;
/// The least of the title bar that must be on a display for a remembered place to count: enough to take hold of it.
const REACH: f64 = 100.0;

/// Whether two shapes are one shape: 854×480 and 1920×1080 are.
fn same_shape(a: f64, b: f64) -> bool {
    (a / b - 1.0).abs() < 0.01
}

/// A window with a picture of this shape and about this area, no larger than `room`.
fn sized(aspect: f64, area: f64, chrome: f64, room: (f64, f64)) -> (f64, f64) {
    let w = (area * aspect).sqrt().min(room.0).min((room.1 - chrome) * aspect).max(1.0);
    (w.round(), (w / aspect).round() + chrome)
}

/// Beside the results where there is room, else where it covers the least of them; the middle when they are not open.
fn beside(s: &Scene, area: f64) -> Rect {
    let scr = s.screens[0];
    let (w, h) = sized(s.aspect, area, s.chrome, (scr.w, scr.h));
    let Some(r) = s.results else {
        // A little above the middle, as AppKit centres a window.
        let y = scr.y + (scr.h - h) * 2.0 / 3.0;
        return Rect {
            x: (scr.x + (scr.w - w) / 2.0).round(),
            y: y.round(),
            w,
            h,
        };
    };
    let usual = sized(s.aspect, s.area, s.chrome, (scr.w, scr.h)).0;
    let rooms = [
        (scr.right() - r.right() - GAP, scr.h),
        (r.x - scr.x - GAP, scr.h),
        (scr.w, r.y - scr.y - GAP),
        (scr.w, scr.top() - r.top() - GAP),
    ];
    let mut best = (0, 0.0);
    for (i, &(rw, rh)) in rooms.iter().enumerate() {
        let fits = if rw > 0.0 && rh > s.chrome {
            sized(s.aspect, area, s.chrome, (rw, rh)).0 / usual
        } else {
            0.0
        };
        if fits > best.1 + 0.01 {
            best = (i, fits);
        }
    }
    if best.1 >= SMALLEST {
        let (w, h) = sized(s.aspect, area, s.chrome, rooms[best.0]);
        let (x, top) = match best.0 {
            0 => (r.right() + GAP, r.top()),
            1 => (r.x - GAP - w, r.top()),
            2 => (r.x, r.y - GAP),
            _ => (r.x, r.top() + GAP + h),
        };
        return Rect { x, y: top - h, w, h }.inside(&scr);
    }
    let corner = |right: bool, top: bool| Rect {
        x: if right { scr.right() - w } else { scr.x },
        y: if top { scr.top() - h } else { scr.y },
        w,
        h,
    };
    [corner(true, false), corner(false, false), corner(true, true), corner(false, true)]
        .into_iter()
        .min_by(|a, b| a.shared(&r).total_cmp(&b.shared(&r)))
        .expect("four corners")
}

/// The window's frame for a video of this shape.
fn frame(home: Option<&Home>, s: &Scene) -> Rect {
    let Some(h) = home else { return beside(s, s.area) };
    let bar = Rect {
        x: h.x,
        y: h.top - s.chrome,
        w: h.w,
        h: s.chrome,
    };
    // The display that shows most of the title bar; a place no display shows (it was unplugged) does not count.
    let on = s.screens.iter().max_by(|a, b| a.shared(&bar).total_cmp(&b.shared(&bar)));
    let Some(scr) = on.filter(|d| d.shared(&bar) >= REACH.min(h.w) * s.chrome / 2.0) else {
        return beside(s, h.area);
    };
    let whole = Rect {
        x: h.x,
        y: h.top - h.h - s.chrome,
        w: h.w,
        h: h.h + s.chrome,
    };
    if same_shape(h.w / h.h, s.aspect) {
        if whole.w <= scr.w && whole.h <= scr.h {
            return whole;
        }
    } else if !h.by_hand {
        return beside(s, h.area);
    }
    let (w, height) = sized(s.aspect, h.area, s.chrome, (scr.w, scr.h));
    Rect {
        x: h.x,
        y: h.top - height,
        w,
        h: height,
    }
    .inside(scr)
}

#[derive(Default)]
struct Kept {
    home: Option<Home>,
    loaded: bool,
    changed: bool,
}

static KEPT: Mutex<Kept> = Mutex::new(Kept {
    home: None,
    loaded: false,
    changed: false,
});

fn path() -> PathBuf {
    crate::options::state_path().with_file_name("video-window.json")
}

/// The remembered place, read from its file the first time a video opens.
fn kept() -> MutexGuard<'static, Kept> {
    let mut k = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if !std::mem::replace(&mut k.loaded, true) {
        k.home = load(&path());
    }
    k
}

fn to_json(h: &Home) -> Value {
    json!({"x": h.x, "top": h.top, "width": h.w, "height": h.h, "area": h.area, "by_hand": h.by_hand})
}

/// The file's place; None when there is no file or it does not say one.
fn load(path: &Path) -> Option<Home> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let n = |k: &str| v[k].as_f64().filter(|n| n.is_finite());
    let size = |k: &str| n(k).filter(|n| (1.0..1e9).contains(n));
    Some(Home {
        x: n("x")?,
        top: n("top")?,
        w: size("width")?,
        h: size("height")?,
        area: size("area")?,
        by_hand: v["by_hand"].as_bool()?,
    })
}

fn save(path: &Path, h: &Home) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{:#}\n", to_json(h)))?;
    std::fs::rename(&tmp, path)
}

/// The functions presenter.m calls (`vf_placer` in presenter.h), on the main thread.
#[repr(C)]
pub struct Placer {
    frame: extern "C" fn(aspect: f64, area: f64, chrome: f64, results: *const Rect, screens: *const Rect, n: i32) -> Rect,
    moved: extern "C" fn(at: Rect, chrome: f64, resized: i32),
    save: extern "C" fn(),
}

pub static PLACER: Placer = Placer {
    frame: frame_fn,
    moved: moved_fn,
    save: save_fn,
};

/// The frame for a video of this shape. `results` is null when that window is not open.
extern "C" fn frame_fn(aspect: f64, area: f64, chrome: f64, results: *const Rect, screens: *const Rect, n: i32) -> Rect {
    // SAFETY: presenter.m gives `n` displays, and one rectangle or null for the results, alive for the call.
    let (results, screens) = unsafe { (results.as_ref().copied(), std::slice::from_raw_parts(screens, n.max(0) as usize)) };
    let s = Scene {
        aspect,
        area,
        chrome,
        results,
        screens,
    };
    if screens.is_empty() {
        return Rect {
            w: (area * aspect).sqrt(),
            h: (area / aspect).sqrt() + chrome,
            ..Default::default()
        };
    }
    let mut k = kept();
    let f = frame(k.home.as_ref(), &s);
    // The first place is remembered too, except the middle of the display: the results may open there later.
    if k.home.is_none() && results.is_some() {
        k.home = Some(Home {
            x: f.x,
            top: f.top(),
            w: f.w,
            h: f.h - chrome,
            area,
            by_hand: false,
        });
        k.changed = true;
    }
    f
}

/// The person moved the window here, or gave it this size too.
extern "C" fn moved_fn(at: Rect, chrome: f64, resized: i32) {
    let mut k = kept();
    let (w, h) = (at.w, (at.h - chrome).max(1.0));
    let area = k.home.map(|h| h.area).filter(|_| resized == 0).unwrap_or(w * h);
    k.home = Some(Home {
        x: at.x,
        top: at.top(),
        w,
        h,
        area,
        by_hand: true,
    });
    k.changed = true;
}

extern "C" fn save_fn() {
    let mut k = kept();
    let Some(h) = k.home.filter(|_| k.changed) else { return };
    k.changed = false;
    if let Err(e) = save(&path(), &h) {
        crate::settings::log_line("app.log", "app", &format!("could not save the video window's place: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: f64 = 16.0 / 9.0;
    const TALL: f64 = 9.0 / 16.0;
    const BAR: f64 = 28.0;
    const AREA: f64 = 862.0 * 485.0;

    fn r(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }
    fn scene<'a>(aspect: f64, results: Option<Rect>, screens: &'a [Rect]) -> Scene<'a> {
        Scene {
            aspect,
            area: AREA,
            chrome: BAR,
            results,
            screens,
        }
    }
    fn within(a: &Rect, b: &Rect) -> bool {
        (a.shared(b) - a.w * a.h).abs() < 1.0
    }

    #[test]
    fn opens_beside_the_results_where_there_is_room() {
        for scr in [
            r(0.0, 0.0, 3840.0, 2135.0),
            r(0.0, 0.0, 1920.0, 1055.0),
            r(1728.0, 200.0, 1728.0, 1079.0),
        ] {
            let results = r(scr.x + (scr.w - 862.0) / 2.0, scr.y + (scr.h - 513.0) / 2.0, 862.0, 513.0);
            for aspect in [WIDE, TALL, 1.0, 2.39] {
                let f = beside(&scene(aspect, Some(results), &[scr]), AREA);
                assert_eq!(f.shared(&results), 0.0, "{f:?} on {scr:?}");
                assert!(within(&f, &scr), "{f:?} in {scr:?}");
                assert!(same_shape(f.w / (f.h - BAR), aspect), "{f:?}");
            }
        }
        // Plenty of room: the usual size, to the right, tops level.
        let results = r(100.0, 1000.0, 862.0, 513.0);
        let f = beside(&scene(WIDE, Some(results), &[r(0.0, 0.0, 3840.0, 2135.0)]), AREA);
        assert_eq!((f.x, f.top(), f.w), (974.0, 1513.0, 862.0));
    }

    #[test]
    fn without_room_it_covers_the_least() {
        let scr = r(0.0, 0.0, 1280.0, 775.0);
        let results = r(0.0, 175.0, 1100.0, 600.0);
        let f = beside(&scene(WIDE, Some(results), &[scr]), AREA);
        assert!(within(&f, &scr));
        assert_eq!((f.right(), f.y, f.w), (1280.0, 0.0, 862.0));
        // Results closed: the middle of the display.
        let f = beside(&scene(WIDE, None, &[scr]), AREA);
        assert_eq!(f.x + f.w / 2.0, 640.0);
    }

    fn home(x: f64, top: f64, w: f64, h: f64) -> Home {
        Home {
            x,
            top,
            w,
            h,
            area: w * h,
            by_hand: true,
        }
    }

    #[test]
    fn a_place_given_by_hand_is_kept_through_other_shapes() {
        let screens = [r(0.0, 0.0, 1920.0, 1055.0)];
        let h = home(1000.0, 500.0, 800.0, 450.0);
        let at = |aspect: f64| frame(Some(&h), &scene(aspect, None, &screens));
        assert_eq!(at(WIDE), r(1000.0, 22.0, 800.0, 478.0));
        assert_eq!(at(854.0 / 480.0), at(WIDE), "the same shape at another quality");
        let tall = at(TALL);
        assert!(within(&tall, &screens[0]) && tall.h > tall.w, "{tall:?}");
        assert_eq!(tall.x, 1000.0);
        assert!(
            ((tall.w * (tall.h - BAR)) / h.area - 1.0).abs() < 0.01,
            "as large as the other: {tall:?}"
        );
    }

    #[test]
    fn a_place_whose_display_is_gone_is_not_used() {
        let (main, second) = (r(0.0, 0.0, 1728.0, 1079.0), r(1728.0, 0.0, 3840.0, 2135.0));
        let h = home(3000.0, 1500.0, 1600.0, 900.0);
        let table = r(400.0, 280.0, 862.0, 513.0);
        let results = Some(table);
        assert_eq!(frame(Some(&h), &scene(WIDE, results, &[main, second])).x, 3000.0);
        let f = frame(Some(&h), &scene(WIDE, results, &[main]));
        assert!(within(&f, &main) && f.shared(&table) == 0.0, "{f:?}");
        // Still there but smaller now: the window is made to fit.
        let small = r(1728.0, 700.0, 1400.0, 850.0);
        let f = frame(Some(&h), &scene(WIDE, results, &[main, small]));
        assert!(within(&f, &small) && same_shape(f.w / (f.h - BAR), WIDE), "{f:?}");
        // Mostly off the side but with enough of its title bar to take hold of: where the person left it.
        let edge = home(1550.0, 600.0, 800.0, 450.0);
        assert_eq!(frame(Some(&edge), &scene(WIDE, results, &[main])).x, 1550.0);
    }

    #[test]
    fn the_file_round_trips_and_junk_is_left_out() {
        let dir = std::env::temp_dir().join(format!("vf-place-{}", std::process::id()));
        let p = dir.join("video-window.json");
        assert_eq!(load(&p), None);
        let h = home(-1200.5, 900.0, 800.0, 450.0);
        save(&p, &h).unwrap();
        assert_eq!(load(&p), Some(h));
        for junk in [
            "",
            "[]",
            "{\"x\": 1}",
            r#"{"x":1,"top":1,"width":0,"height":9,"area":9,"by_hand":true}"#,
        ] {
            std::fs::write(&p, junk).unwrap();
            assert_eq!(load(&p), None, "{junk}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
