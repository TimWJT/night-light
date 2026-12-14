//! Direct2D + DirectWrite plumbing for the panel: factories, the render target
//! (software or hardware, same drawing code), text, colours and SVG icon paths.
//!
//! Everything here lives only while the panel is open and is dropped with it,
//! so the tray-only process holds no graphics objects at all.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows_numerics::{Matrix3x2, Vector2};

/// Which Direct2D rasterizer draws the panel. Both run the exact same code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Software,
    Hardware,
}

impl Backend {
    /// `--renderer=hardware` / `--renderer=software`, or `NIGHT_LIGHT_RENDERER`.
    /// Software is the default.
    pub fn from_env() -> Self {
        let arg = std::env::args()
            .find_map(|a| a.strip_prefix("--renderer=").map(str::to_owned))
            .or_else(|| std::env::var("NIGHT_LIGHT_RENDERER").ok())
            .unwrap_or_default();
        if arg.eq_ignore_ascii_case("hardware") || arg.eq_ignore_ascii_case("hw") {
            Backend::Hardware
        } else {
            Backend::Software
        }
    }
}

pub struct Gfx {
    pub d2d: ID2D1Factory,
    pub dw: IDWriteFactory,
    /// Round caps and joins (the icons).
    pub round: ID2D1StrokeStyle,
    /// Flat caps, round joins (the curve).
    pub joined: ID2D1StrokeStyle,
    /// 3 on, 6 off (grid).
    pub grid: ID2D1StrokeStyle,
    /// 4 on, 4 off (the "now" line).
    pub now: ID2D1StrokeStyle,
    formats: RefCell<HashMap<(u32, u32, u32), IDWriteTextFormat>>,
    icons: RefCell<HashMap<&'static str, ID2D1PathGeometry>>,
}

impl Gfx {
    pub fn new() -> Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut p = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_FLAT,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let round = d2d.CreateStrokeStyle(&p, None)?;
            p.startCap = D2D1_CAP_STYLE_FLAT;
            p.endCap = D2D1_CAP_STYLE_FLAT;
            let joined = d2d.CreateStrokeStyle(&p, None)?;
            p.dashStyle = D2D1_DASH_STYLE_CUSTOM;
            p.lineJoin = D2D1_LINE_JOIN_MITER;
            let grid = d2d.CreateStrokeStyle(&p, Some(&[3.0, 6.0]))?;
            let now = d2d.CreateStrokeStyle(&p, Some(&[4.0, 4.0]))?;
            Ok(Gfx {
                d2d,
                dw,
                round,
                joined,
                grid,
                now,
                formats: RefCell::new(HashMap::new()),
                icons: RefCell::new(HashMap::new()),
            })
        }
    }

    /// A render target for `hwnd` at `dpi`, sized in device pixels.
    pub fn target(&self, hwnd: HWND, w: u32, h: u32, dpi: f32, backend: Backend) -> Result<ID2D1HwndRenderTarget> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: match backend {
                Backend::Software => D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                Backend::Hardware => D2D1_RENDER_TARGET_TYPE_HARDWARE,
            },
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_UNKNOWN, alphaMode: D2D1_ALPHA_MODE_UNKNOWN },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hp = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width: w.max(1), height: h.max(1) },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        unsafe { self.d2d.CreateHwndRenderTarget(&props, &hp) }
    }

    /// Segoe UI at `size` DIPs and `weight` (400 regular, 500 medium, 600 semibold).
    pub fn format(&self, size: f32, weight: u32, align: Align) -> IDWriteTextFormat {
        let key = ((size * 10.0) as u32, weight, align as u32);
        if let Some(f) = self.formats.borrow().get(&key) {
            return f.clone();
        }
        let f = unsafe {
            let f = self
                .dw
                .CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    DWRITE_FONT_WEIGHT(weight as i32),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )
                .expect("CreateTextFormat");
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = f.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            f
        };
        self.formats.borrow_mut().insert(key, f.clone());
        f
    }

    /// Width of `text` in DIPs.
    pub fn measure(&self, text: &str, size: f32, weight: u32) -> f32 {
        let t: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.dw.CreateTextLayout(&t, &self.format(size, weight, Align::Left), 10_000.0, 1_000.0) else {
                return 0.0;
            };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            m.widthIncludingTrailingWhitespace
        }
    }

    /// An SVG path (`d`) as a geometry in its own viewBox units, built once.
    pub fn icon(&self, d: &'static str, filled: bool) -> Option<ID2D1PathGeometry> {
        if let Some(g) = self.icons.borrow().get(d) {
            return Some(g.clone());
        }
        let g = unsafe {
            let g = self.d2d.CreatePathGeometry().ok()?;
            let sink = g.Open().ok()?;
            if filled {
                sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            }
            svg_path(&sink, d, filled);
            sink.Close().ok()?;
            g
        };
        self.icons.borrow_mut().insert(d, g.clone());
        Some(g)
    }

    /// A path through `pts`, optionally closed down to `close_to_y`.
    pub fn polyline(&self, pts: &[(f32, f32)], close_to_y: Option<f32>) -> Option<ID2D1PathGeometry> {
        let (first, rest) = pts.split_first()?;
        unsafe {
            let g = self.d2d.CreatePathGeometry().ok()?;
            let sink = g.Open().ok()?;
            let begin = if close_to_y.is_some() { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW };
            sink.BeginFigure(v2(first.0, first.1), begin);
            for p in rest {
                sink.AddLine(v2(p.0, p.1));
            }
            match close_to_y {
                Some(y) => {
                    let last = pts[pts.len() - 1];
                    sink.AddLine(v2(last.0, y));
                    sink.AddLine(v2(first.0, y));
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                }
                None => sink.EndFigure(D2D1_FIGURE_END_OPEN),
            }
            sink.Close().ok()?;
            Some(g)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left = 0,
    Center = 1,
    Right = 2,
}

// ---- small helpers -------------------------------------------------------------------------

pub fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

pub fn rf(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

pub fn affine(scale: f32, dx: f32, dy: f32) -> Matrix3x2 {
    Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: dx, M32: dy }
}

pub fn identity() -> Matrix3x2 {
    affine(1.0, 0.0, 0.0)
}

/// 0xRRGGBB plus alpha.
pub fn col(rgb: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 0xff) as f32 / 255.0,
        g: ((rgb >> 8) & 0xff) as f32 / 255.0,
        b: (rgb & 0xff) as f32 / 255.0,
        a,
    }
}

/// CSS `filter: grayscale(1)` applied to a colour.
pub fn gray(rgb: u32) -> u32 {
    let r = ((rgb >> 16) & 0xff) as f32;
    let g = ((rgb >> 8) & 0xff) as f32;
    let b = (rgb & 0xff) as f32;
    let y = (0.2126 * r + 0.7152 * g + 0.0722 * b).round().clamp(0.0, 255.0) as u32;
    (y << 16) | (y << 8) | y
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn pcwstr(v: &[u16]) -> PCWSTR {
    PCWSTR(v.as_ptr())
}

// ---- SVG path data -------------------------------------------------------------------------

/// Builds an SVG path (`M L H V Q A Z`, absolute and relative) into `sink`.
/// Covers exactly what the panel's icons use.
unsafe fn svg_path(sink: &ID2D1GeometrySink, d: &str, filled: bool) {
    let toks = tokenize(d);
    let mut i = 0;
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    let mut open = false;
    let mut cmd = 'M';
    let begin = if filled { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW };
    let num = |i: &mut usize| -> f32 {
        let v = match toks.get(*i) {
            Some(Tok::Num(n)) => *n,
            _ => 0.0,
        };
        *i += 1;
        v
    };
    while i < toks.len() {
        if let Tok::Cmd(c) = toks[i] {
            cmd = c;
            i += 1;
            if c == 'Z' || c == 'z' {
                if open {
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    open = false;
                }
                x = sx;
                y = sy;
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
        match cmd.to_ascii_uppercase() {
            'M' => {
                let (nx, ny) = (num(&mut i) + ox, num(&mut i) + oy);
                if open {
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                }
                sink.BeginFigure(v2(nx, ny), begin);
                open = true;
                x = nx;
                y = ny;
                sx = nx;
                sy = ny;
                // Further pairs after a moveto are linetos.
                cmd = if rel { 'l' } else { 'L' };
            }
            'L' => {
                x = num(&mut i) + ox;
                y = num(&mut i) + oy;
                sink.AddLine(v2(x, y));
            }
            'H' => {
                x = num(&mut i) + ox;
                sink.AddLine(v2(x, y));
            }
            'V' => {
                y = num(&mut i) + oy;
                sink.AddLine(v2(x, y));
            }
            'Q' => {
                let (cx, cy) = (num(&mut i) + ox, num(&mut i) + oy);
                x = num(&mut i) + ox;
                y = num(&mut i) + oy;
                sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: v2(cx, cy), point2: v2(x, y) });
            }
            'A' => {
                let rx = num(&mut i);
                let ry = num(&mut i);
                let rot = num(&mut i);
                let large = num(&mut i) != 0.0;
                let sweep = num(&mut i) != 0.0;
                x = num(&mut i) + ox;
                y = num(&mut i) + oy;
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: v2(x, y),
                    size: D2D_SIZE_F { width: rx, height: ry },
                    rotationAngle: rot,
                    sweepDirection: if sweep { D2D1_SWEEP_DIRECTION_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE },
                    arcSize: if large { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
                });
            }
            _ => i += 1,
        }
    }
    if open {
        sink.EndFigure(if filled { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
    }
}

#[derive(Debug, PartialEq)]
enum Tok {
    Cmd(char),
    Num(f32),
}

fn tokenize(d: &str) -> Vec<Tok> {
    let b = d.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        if c.is_ascii_alphabetic() {
            out.push(Tok::Cmd(c));
            i += 1;
        } else if c == '-' || c == '.' || c.is_ascii_digit() {
            let start = i;
            let mut seen_dot = false;
            if c == '-' {
                i += 1;
            }
            while i < b.len() {
                let ch = b[i] as char;
                if ch.is_ascii_digit() {
                    i += 1;
                } else if ch == '.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if let Ok(n) = d[start..i].parse() {
                out.push(Tok::Num(n));
            }
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_packed_svg_numbers() {
        let t = tokenize("m11 5-7 7.5.8-2.4");
        assert_eq!(
            t,
            vec![
                Tok::Cmd('m'),
                Tok::Num(11.0),
                Tok::Num(5.0),
                Tok::Num(-7.0),
                Tok::Num(7.5),
                Tok::Num(0.8),
                Tok::Num(-2.4)
            ]
        );
    }

    #[test]
    fn css_grayscale_matches_luminance() {
        assert_eq!(gray(0xffffff), 0xffffff);
        assert_eq!(gray(0x000000), 0);
        assert_eq!(gray(0xff0000) & 0xff, 54);
    }
}
