//! Write the Geese logo files from the drawing below.
//!
//! The drawing is two geese in flight, reaching for each other with a wing
//! the way the two hands reach in the Sistine Chapel. Each goose is one body
//! outline and two wings, and a wing is built feather by feather: the inner
//! feathers overlap into a scalloped edge and the long outer ones splay like
//! fingers.
//!
//! The colors are FastATP's Gander palette. The name is Space Grotesk Bold,
//! kept as outlines in `brand/wordmark.json` so no page needs the font.

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// FastATP's `--color-mark`, the same on a dark page and a light one.
const ORANGE: &str = "#ff9a3d";

/// The page a file sits on: its text, a raised surface and its border.
struct Theme {
    name: &'static str,
    text: &'static str,
    raised: &'static str,
    border: &'static str,
}

const THEMES: [Theme; 2] = [
    Theme {
        name: "dark",
        text: "#eceef0",
        raised: "#20242a",
        border: "#333a42",
    },
    Theme {
        name: "light",
        text: "#15181b",
        raised: "#eceef0",
        border: "#cdd2d8",
    },
];

/// A point of an outline. A corner is not smoothed.
#[derive(Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
    corner: bool,
}

/// A smooth point.
const fn p(x: f64, y: f64) -> Point {
    Point {
        x,
        y,
        corner: false,
    }
}

/// A corner.
const fn c(x: f64, y: f64) -> Point {
    Point { x, y, corner: true }
}

/// A closed, smooth path through the points.
fn outline(points: &[Point]) -> String {
    let n = points.len();
    let t = 0.5 / 3.0;
    let mut d = format!("M{:.1} {:.1}", points[0].x, points[0].y);
    for i in 0..n {
        let (p0, p1) = (points[(i + n - 1) % n], points[i]);
        let (p2, p3) = (points[(i + 1) % n], points[(i + 2) % n]);
        let mut c1 = (p1.x + (p2.x - p0.x) * t, p1.y + (p2.y - p0.y) * t);
        let mut c2 = (p2.x - (p3.x - p1.x) * t, p2.y - (p3.y - p1.y) * t);
        if p1.corner {
            c1 = (p1.x + (p2.x - p1.x) / 3.0, p1.y + (p2.y - p1.y) / 3.0);
        }
        if p2.corner {
            c2 = (p2.x - (p2.x - p1.x) / 3.0, p2.y - (p2.y - p1.y) / 3.0);
        }
        let _ = write!(
            d,
            "C{:.1} {:.1} {:.1} {:.1} {:.1} {:.1}",
            c1.0, c1.1, c2.0, c2.1, p2.x, p2.y
        );
    }
    d + "Z"
}

fn turn(point: (f64, f64), degrees: f64) -> (f64, f64) {
    let r = degrees.to_radians();
    (
        point.0 * r.cos() - point.1 * r.sin(),
        point.0 * r.sin() + point.1 * r.cos(),
    )
}

/// The body, facing right, in a box about 330 wide: bill, head, the neck
/// stretched out, the body, the tail, and the feet trailing under the tail.
#[rustfmt::skip]
const BODY: [Point; 41] = [
    p(329.0, 90.0), p(331.0, 94.0), p(327.0, 98.0), p(319.0, 98.0), p(308.0, 98.5),
    p(296.0, 102.0), p(282.0, 105.0), p(266.0, 108.0), p(248.0, 111.0), p(228.0, 116.0),
    p(208.0, 124.0), p(186.0, 132.0), p(160.0, 138.0), p(130.0, 139.0), p(102.0, 134.0),
    p(78.0, 126.0), p(58.0, 120.0), p(36.0, 124.0), c(14.0, 128.0), c(8.0, 124.0),
    p(20.0, 116.0), c(4.0, 114.0), c(22.0, 108.0), c(-2.0, 100.0), p(6.0, 96.0),
    p(34.0, 97.0), p(62.0, 96.0), p(88.0, 94.0), p(112.0, 90.0), p(140.0, 86.0),
    p(170.0, 83.0), p(198.0, 84.0), p(222.0, 87.0), p(248.0, 87.0), p(264.0, 84.0),
    p(270.0, 77.0), p(280.0, 72.0), p(292.0, 72.0), p(301.0, 76.0), p(308.0, 82.0),
    p(319.0, 87.0),
];
/// The point a goose is placed, tilted and scaled about.
const CENTER: (i32, i32) = (165, 110);
/// Where a raised wing joins the body.
const SHOULDER_UP: (i32, i32) = (172, 94);
/// Where a lowered wing joins the body.
const SHOULDER_DOWN: (i32, i32) = (168, 112);

/// One feather as a blade from its base, and the point its tip reaches.
fn feather(base: (f64, f64), angle: f64, length: f64, width: f64) -> (String, (f64, f64)) {
    let r = angle.to_radians();
    let (along, across) = ((r.cos(), r.sin()), (-r.sin(), r.cos()));
    let at = |t: f64, s: f64| {
        (
            base.0 + along.0 * length * t + across.0 * width * s,
            base.1 + along.1 * length * t + across.1 * width * s,
        )
    };
    #[rustfmt::skip]
    let blade = [
        (-0.05, -0.36), (0.35, -0.5), (0.7, -0.46), (0.9, -0.3), (0.985, -0.1),
        (0.985, 0.1), (0.9, 0.3), (0.7, 0.46), (0.35, 0.5), (-0.05, 0.36),
    ];
    let points: Vec<Point> = blade
        .iter()
        .map(|&(t, s)| {
            let (x, y) = at(t, s);
            p(x, y)
        })
        .collect();
    (outline(&points), at(1.0, 0.0))
}

/// A wing with its shoulder at the origin, the arm along +x, feathers
/// trailing to +y.
///
/// `droop` turns the outer feathers back, like a limp hand; `point`
/// lengthens the leading ones, like a pointing finger. Answers with the
/// paths and the leading tip.
fn wing(k: f64, droop: f64, point: f64) -> (Vec<String>, (f64, f64)) {
    let (arm_len, hand_len) = (92.0 * k, 120.0 * k);
    let arm = [
        c(-26.0 * k, -4.0 * k),
        p(-6.0 * k, -14.0 * k),
        p(0.45 * arm_len, -20.0 * k),
        p(0.85 * arm_len, -17.0 * k),
        p(arm_len + 0.3 * hand_len, -8.0 * k),
        p(arm_len + 0.58 * hand_len, 3.0 * k),
        p(arm_len + 0.3 * hand_len, 18.0 * k),
        p(arm_len, 30.0 * k),
        p(0.5 * arm_len, 40.0 * k),
        p(0.0, 46.0 * k),
        c(-30.0 * k, 44.0 * k),
    ];
    let mut paths = vec![outline(&arm)];
    // the inner feathers: tight, a scalloped trailing edge
    for i in 0..15 {
        let t = f64::from(i) / 14.0;
        let base = (-22.0 * k + t * (arm_len + 22.0 * k), 22.0 * k - 6.0 * k * t);
        let (path, _) = feather(base, 106.0 - 26.0 * t, (84.0 - 4.0 * t) * k, 30.0 * k);
        paths.push(path);
    }
    // the outer feathers: long and splayed, the fingers
    let lengths = [
        96.0, 108.0, 119.0, 128.0, 134.0, 137.0, 136.0, 131.0, 122.0, 110.0,
    ];
    let mut tip = (0.0, 0.0);
    for (i, length) in (0..).zip(lengths) {
        let t = f64::from(i) / 9.0;
        let base = (arm_len + t * 0.56 * hand_len, 16.0 * k - 13.0 * k * t);
        let angle = 74.0 - (74.0 - 8.0) * t.powf(0.9) + droop;
        let reach = length * k * (1.0 + point * t.powi(6));
        let (path, end) = feather(base, angle, reach, (18.0 - 5.0 * t) * k);
        paths.push(path);
        tip = end;
    }
    (paths, tip)
}

/// A goose in flight.
struct Goose {
    /// The near wing's angle in degrees: 0 is straight ahead, negative is
    /// raised.
    near: i32,
    /// The far wing's angle.
    far: i32,
    /// How far the whole goose is tipped, in degrees.
    tilt: i32,
    /// 1 facing right, -1 facing left.
    face: i32,
    near_paths: Vec<String>,
    near_tip: (f64, f64),
    far_paths: Vec<String>,
}

impl Goose {
    fn new(near: i32, far: i32, tilt: i32, face: i32, droop: f64, point: f64) -> Goose {
        let (near_paths, near_tip) = wing(1.0, droop, point);
        let (far_paths, _) = wing(0.94, 0.0, 0.0);
        Goose {
            near,
            far,
            tilt,
            face,
            near_paths,
            near_tip,
            far_paths,
        }
    }

    /// A raised wing is mirrored so its feathers still trail toward the tail.
    fn joint(angle: i32) -> ((i32, i32), i32) {
        if angle < 0 {
            (SHOULDER_UP, -1)
        } else {
            (SHOULDER_DOWN, 1)
        }
    }

    /// Where the near wing's leading feather ends, measured from the goose's
    /// center.
    fn tip(&self) -> (f64, f64) {
        let (shoulder, flip) = Goose::joint(self.near);
        let mirrored = (self.near_tip.0, self.near_tip.1 * f64::from(flip));
        let (x, y) = turn(mirrored, f64::from(self.near));
        let x = (x + f64::from(shoulder.0 - CENTER.0)) * f64::from(self.face);
        let y = y + f64::from(shoulder.1 - CENTER.1);
        turn((x, y), f64::from(self.tilt * self.face))
    }

    fn svg(&self, fill: &str, cx: f64, cy: f64) -> String {
        let one = |paths: &[String], angle: i32, dx: i32| {
            let (shoulder, flip) = Goose::joint(angle);
            let body: String = paths
                .iter()
                .map(|d| format!(r#"<path d="{d}"/>"#))
                .collect();
            format!(
                r#"<g transform="translate({} {}) rotate({angle}) scale(1 {flip})">{body}</g>"#,
                shoulder.0 + dx,
                shoulder.1
            )
        };
        format!(
            r#"<g fill="{fill}" transform="translate({cx:.1} {cy:.1}) rotate({}) scale({} 1) translate({} {})">{}<path d="{}"/>{}</g>"#,
            self.tilt * self.face,
            self.face,
            -CENTER.0,
            -CENTER.1,
            one(&self.far_paths, self.far, 14),
            outline(&BODY),
            one(&self.near_paths, self.near, 0),
        )
    }
}

/// The mark's box: x, y, width, height.
const MARK_BOX: [i32; 4] = [0, -50, 800, 540];
/// Where the lower goose's center sits.
const LOWER_AT: (f64, f64) = (190.0, 430.0);
/// From the lower goose's wingtip to the upper goose's.
const GAP: (f64, f64) = (10.0, -8.0);

/// The mark: the lower goose reaches up, like Adam; the upper goose, in
/// orange, arrives from the right and reaches down with a pointing feather.
fn mark(text_color: &str) -> String {
    let lower = Goose::new(-34, -62, -8, 1, 8.0, 0.0);
    let upper = Goose::new(34, 62, 4, -1, 0.0, 0.22);
    let (lower_tip, upper_tip) = (lower.tip(), upper.tip());
    let x = LOWER_AT.0 + lower_tip.0 + GAP.0 - upper_tip.0;
    let y = LOWER_AT.1 + lower_tip.1 + GAP.1 - upper_tip.1;
    lower.svg(text_color, LOWER_AT.0, LOWER_AT.1) + &upper.svg(ORANGE, x, y)
}

fn document(note: &str, view: [i32; 4], body: &str) -> String {
    let [x, y, w, h] = view;
    format!(
        "<!-- {note}. Written by `cargo xtask brand` -->\n<svg \
         xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{x} {y} {w} {h}\" role=\"img\" \
         aria-label=\"Geese\">\n  {body}\n</svg>\n"
    )
}

/// `Geese` as outlines, drawn once from the font.
struct Wordmark {
    width: f64,
    cap_height: f64,
    path: String,
}

impl Wordmark {
    fn read(folder: &Path) -> Result<Wordmark, Box<dyn Error>> {
        let text = fs::read_to_string(folder.join("wordmark.json"))?;
        let json: serde_json::Value = serde_json::from_str(&text)?;
        let number = |name: &str| {
            json[name]
                .as_f64()
                .ok_or_else(|| format!("wordmark.json has no number {name:?}"))
        };
        Ok(Wordmark {
            width: number("width")?,
            cap_height: number("capHeight")?,
            path: json["path"]
                .as_str()
                .ok_or("wordmark.json has no path")?
                .to_owned(),
        })
    }
}

/// The mark beside the name, the name as outlines so no font is needed.
fn lockup(text_color: &str, word: &Wordmark) -> ([i32; 4], String) {
    let [x0, y0, w, h] = MARK_BOX;
    let (height, cap) = (100.0, 46.0);
    let k = height / f64::from(h);
    let letters = cap / word.cap_height;
    let left = f64::from(w) * k + 22.0;
    let body = format!(
        "<g transform=\"scale({k:.4}) translate({} {})\">{}</g>\n  <path fill=\"{text_color}\" \
         transform=\"translate({left:.1} {:.1}) scale({letters:.5})\" d=\"{}\"/>",
        -x0,
        -y0,
        mark(text_color),
        (height - cap) / 2.0,
        word.path
    );
    // a whole number of units wide; the width is a few hundred, so the
    // conversion cannot overflow
    #[allow(clippy::cast_possible_truncation)]
    let width = (left + word.width * letters).round_ties_even() as i32;
    ([0, 0, width, 100], body)
}

/// The mark in a circle, for an avatar.
fn roundel(theme: &Theme) -> String {
    let [x0, y0, w, h] = MARK_BOX.map(f64::from);
    let k = 156.0 / w;
    format!(
        "<circle cx=\"100\" cy=\"100\" r=\"99\" fill=\"{}\" stroke=\"{}\" \
         stroke-width=\"2\"/>\n  <g transform=\"translate({:.1} {:.1}) scale({k:.4})\">{}</g>",
        theme.raised,
        theme.border,
        100.0 - (x0 + w / 2.0) * k,
        100.0 - (y0 + h / 2.0) * k,
        mark(theme.text)
    )
}

/// A head for the browser tab, facing right, the neck rising from the lower
/// left.
#[rustfmt::skip]
const HEAD: [Point; 31] = [
    p(169.0, 57.0), p(171.0, 61.0), p(167.0, 65.0), p(159.0, 65.5), p(148.0, 66.0),
    p(139.0, 69.0), p(132.0, 75.0), p(124.0, 86.0), p(114.0, 100.0), p(100.0, 117.0),
    p(82.0, 135.0), p(60.0, 153.0), p(36.0, 171.0), p(10.0, 188.0), p(-16.0, 205.0),
    c(-44.0, 222.0), c(-62.0, 202.0), p(-30.0, 186.0), p(0.0, 168.0), p(26.0, 151.0),
    p(52.0, 130.0), p(74.0, 108.0), p(90.0, 86.0), p(100.0, 66.0), p(105.0, 50.0),
    p(110.0, 42.0), p(120.0, 37.0), p(132.0, 38.0), p(142.0, 43.0), p(149.0, 50.0),
    p(160.0, 54.0),
];
const FAVICON_BOX: [i32; 4] = [58, 22, 120, 120];

/// Every logo file, by name, as it should be.
pub fn files(folder: &Path) -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let word = Wordmark::read(folder)?;
    let head = format!(r#"<path fill="{ORANGE}" d="{}"/>"#, outline(&HEAD));
    let mut out = vec![(
        "favicon.svg".to_owned(),
        document(
            "one Geese goose's head, for a browser tab",
            FAVICON_BOX,
            &head,
        ),
    )];
    for theme in &THEMES {
        let name = theme.name;
        out.push((
            format!("mark-{name}.svg"),
            document(
                &format!(
                    "the Geese mark for a {name} page: two geese reaching, the upper one in orange"
                ),
                MARK_BOX,
                &mark(theme.text),
            ),
        ));
        let (view, body) = lockup(theme.text, &word);
        out.push((
            format!("lockup-{name}.svg"),
            document(
                &format!("the Geese mark and name for a {name} page"),
                view,
                &body,
            ),
        ));
        out.push((
            format!("roundel-{name}.svg"),
            document(
                &format!("the Geese mark in a circle for a {name} page, for an avatar"),
                [0, 0, 200, 200],
                &roundel(theme),
            ),
        ));
    }
    Ok(out)
}

/// The `brand/` folder at the root of the repository.
pub fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../brand")
}

/// Report the files that are out of date, or write them. Answers whether
/// the folder is as it should be afterwards.
pub fn run(folder: &Path, write: bool) -> Result<bool, Box<dyn Error>> {
    let mut stale = 0;
    for (name, text) in files(folder)? {
        let path = folder.join(&name);
        if fs::read_to_string(&path).is_ok_and(|held| held == text) {
            continue;
        }
        stale += 1;
        if write {
            fs::write(&path, text)?;
            println!("wrote {name}");
        } else {
            println!("out of date: {name}");
        }
    }
    Ok(write || stale == 0)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn every_svg_in_the_folder_is_drawn_here() {
        let drawn: BTreeSet<String> = files(&folder())
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let held: BTreeSet<String> = fs::read_dir(folder())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".svg"))
            .collect();

        assert_eq!(drawn, held);
    }

    #[test]
    fn every_file_is_up_to_date() {
        // a stale file means the drawing changed without
        // `cargo xtask brand --write`
        for (name, text) in files(&folder()).unwrap() {
            let held = fs::read_to_string(folder().join(&name)).unwrap();
            assert!(held == text, "{name} is out of date");
        }
        assert!(run(&folder(), false).unwrap());
    }

    #[test]
    fn every_file_is_one_svg_document() {
        for (name, text) in files(&folder()).unwrap() {
            let mut lines = text.lines();
            assert!(lines.next().unwrap().starts_with("<!-- "), "{name}");
            let open = lines.next().unwrap();
            assert!(
                open.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox=""#),
                "{name}"
            );
            assert_eq!(text.matches("<svg").count(), 1, "{name}");
            assert!(text.ends_with("</svg>\n"), "{name}");
            // every element opened is closed
            assert_eq!(
                text.matches("<g ").count(),
                text.matches("</g>").count(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_stale_file_is_reported_then_written() {
        let scratch = tempfile::tempdir().unwrap();
        fs::copy(
            folder().join("wordmark.json"),
            scratch.path().join("wordmark.json"),
        )
        .unwrap();
        fs::write(scratch.path().join("favicon.svg"), "old").unwrap();

        assert!(!run(scratch.path(), false).unwrap());
        assert_eq!(
            fs::read_to_string(scratch.path().join("favicon.svg")).unwrap(),
            "old"
        );
        assert!(run(scratch.path(), true).unwrap());
        assert!(run(scratch.path(), false).unwrap());
    }

    #[test]
    fn a_folder_with_no_wordmark_is_an_error() {
        let scratch = tempfile::tempdir().unwrap();

        assert!(run(scratch.path(), false).is_err());
    }
}
