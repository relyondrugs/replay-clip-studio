//! Shape, zoom and colour of a clip. The Editor shows these with the same numbers
//! the saved file is made from, so what you see is what you get.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Shape {
    /// As it was recorded.
    #[default]
    Same,
    Wide,
    Tall,
    Square,
}
impl Shape {
    fn ratio(self) -> Option<(u32, u32)> {
        match self {
            Shape::Same => None,
            Shape::Wide => Some((16, 9)),
            Shape::Tall => Some((9, 16)),
            Shape::Square => Some((1, 1)),
        }
    }
}
/// Which part of the picture is kept, and in what shape.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub shape: Shape,
    /// 1.0 is as much of the picture as fits; up to 4.0.
    pub zoom: f32,
    /// 0.0 is the left or top end, 1.0 the other one.
    pub x: f32,
    pub y: f32,
    /// The whole picture over a blurred copy of itself instead of cutting the sides.
    pub blur: bool,
}
impl Default for Frame {
    fn default() -> Self {
        Self {
            shape: Shape::Same,
            zoom: 1.0,
            x: 0.5,
            y: 0.5,
            blur: false,
        }
    }
}
impl Frame {
    pub fn plain(&self) -> bool {
        self.shape == Shape::Same && self.zoom <= 1.0
    }
    pub fn valid(&self) -> bool {
        (1.0..=4.0).contains(&self.zoom)
            && (0.0..=1.0).contains(&self.x)
            && (0.0..=1.0).contains(&self.y)
    }
    /// Size of the saved picture. Its short side is the recording's short side.
    pub fn canvas(&self, [w, h]: [u32; 2]) -> [u32; 2] {
        let even = |n: f64| ((n / 2.0).round() as u32 * 2).max(2);
        let Some((a, b)) = self.shape.ratio() else {
            return [w, h].map(|n| even(f64::from(n)));
        };
        let short = f64::from(w.min(h));
        let (a, b) = (f64::from(a), f64::from(b));
        let k = short / a.min(b);
        [even(a * k), even(b * k)]
    }
    /// Where the whole recording lies on a canvas of this size: x, y, width, height.
    /// Parts outside the canvas are cut off.
    pub fn place(&self, [w, h]: [u32; 2], canvas: [f32; 2]) -> [f32; 4] {
        let (kx, ky) = (
            canvas[0] / w.max(1) as f32,
            canvas[1] / h.max(1) as f32,
        );
        let k = if self.blur { kx.min(ky) } else { kx.max(ky) } * self.zoom;
        let (pw, ph) = (w as f32 * k, h as f32 * k);
        [
            (canvas[0] - pw) * self.x,
            (canvas[1] - ph) * self.y,
            pw,
            ph,
        ]
    }
    /// Filters for a recording of this size, starting with a comma; empty when the
    /// picture stays as it is.
    pub(crate) fn graph(&self, from: [u32; 2]) -> String {
        if self.plain() {
            return String::new();
        }
        let [w, h] = self.canvas(from);
        let [x, y, pw, ph] = self.place(from, [w as f32, h as f32]);
        let (pw, ph) = ((pw / 2.0).round() as i32 * 2, (ph / 2.0).round() as i32 * 2);
        if !self.blur || (pw >= w as i32 && ph >= h as i32) {
            let (pw, ph) = (pw.max(w as i32), ph.max(h as i32));
            let at = |n: f32, most: i32| (-n.round() as i32).clamp(0, most);
            return format!(
                ",scale={pw}:{ph}:flags=lanczos,crop={w}:{h}:{}:{}",
                at(x, pw - w as i32),
                at(y, ph - h as i32)
            );
        }
        // The background is blurred small, which looks the same and costs little.
        let (sw, sh) = ((w / 16).max(2) * 2, (h / 16).max(2) * 2);
        format!(
            ",split[fa][fb];[fa]scale={sw}:{sh}:force_original_aspect_ratio=increase,crop={sw}:{sh},gblur=sigma=5,lutyuv=y='16+(val-16)*0.6',scale={w}:{h}:flags=bilinear,setsar=1[fc];[fb]scale={pw}:{ph}:flags=lanczos,setsar=1[fd];[fc][fd]overlay={}:{}",
            x.round() as i32,
            y.round() as i32
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Look {
    #[default]
    None,
    Vivid,
    Punch,
    Warm,
    Cool,
    Brighten,
    Soft,
    Film,
    Mono,
}
impl Look {
    pub const ALL: [(Look, &'static str); 9] = [
        (Look::None, "No look"),
        (Look::Vivid, "Vivid"),
        (Look::Punch, "Punchy"),
        (Look::Warm, "Warm"),
        (Look::Cool, "Cool"),
        (Look::Brighten, "Bright shadows"),
        (Look::Soft, "Soft"),
        (Look::Film, "Old film"),
        (Look::Mono, "Black and white"),
    ];
    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|l| l.0 == self).unwrap().1
    }
    /// Saturation, tint, gamma, contrast, lift.
    fn recipe(self) -> (f32, [f32; 3], f32, f32, f32) {
        let even = [1.0; 3];
        match self {
            Look::None => (1.0, even, 1.0, 1.0, 0.0),
            Look::Vivid => (1.4, even, 1.0, 1.06, 0.0),
            Look::Punch => (1.12, even, 1.06, 1.24, 0.0),
            Look::Warm => (1.06, [1.09, 1.0, 0.86], 1.0, 1.03, 0.0),
            Look::Cool => (1.02, [0.88, 0.99, 1.1], 1.0, 1.03, 0.0),
            Look::Brighten => (1.08, even, 0.7, 1.0, 0.0),
            Look::Soft => (0.84, even, 0.95, 0.86, 0.02),
            Look::Film => (0.72, [1.06, 1.0, 0.88], 1.0, 1.06, 0.03),
            Look::Mono => (0.0, even, 1.0, 1.12, 0.0),
        }
    }
}
/// A look at a strength from 0 to 1, as plain numbers.
pub struct Tone {
    mix: [[f32; 3]; 3],
    gamma: f32,
    contrast: f32,
    lift: f32,
}
impl Tone {
    /// `None` when nothing would change.
    pub fn new(look: Look, strength: f32) -> Option<Self> {
        let s = strength.clamp(0.0, 1.0);
        if look == Look::None || s < 0.005 {
            return None;
        }
        let (sat, tint, gamma, contrast, lift) = look.recipe();
        let to = |v: f32| 1.0 + (v - 1.0) * s;
        let (sat, tint) = (to(sat), tint.map(to));
        const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
        let mix = [0, 1, 2].map(|r| {
            [0, 1, 2].map(|c| {
                let own = if r == c { sat } else { 0.0 };
                (own + (1.0 - sat) * LUMA[c]) * tint[r]
            })
        });
        Some(Self {
            mix,
            gamma: to(gamma),
            contrast: to(contrast),
            lift: lift * s,
        })
    }
    /// For RGB pictures; starts with a comma.
    pub(crate) fn graph(&self) -> String {
        let m = &self.mix;
        let row = |r: usize, n: &str| {
            format!(
                "{n}r={:.4}:{n}g={:.4}:{n}b={:.4}",
                m[r][0], m[r][1], m[r][2]
            )
        };
        let curve = format!(
            "'clip((pow(val/255,{:.4})-0.5)*{:.4}+0.5+{:.4},0,1)*255+0.5'",
            self.gamma, self.contrast, self.lift
        );
        format!(
            ",colorchannelmixer={}:{}:{},lutrgb=r={curve}:g={curve}:b={curve}",
            row(0, "r"),
            row(1, "g"),
            row(2, "b")
        )
    }
    /// The same on a still picture.
    pub fn paint(&self, rgba: &mut [u8]) {
        let curve: Vec<u8> = (0..256)
            .map(|v| {
                let v = (v as f32 / 255.0).powf(self.gamma);
                let v = (v - 0.5) * self.contrast + 0.5 + self.lift;
                (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
            })
            .collect();
        for p in rgba.chunks_exact_mut(4) {
            let from = [p[0], p[1], p[2]].map(f32::from);
            for (to, m) in p.iter_mut().zip(&self.mix) {
                let v = m[0] * from[0] + m[1] * from[1] + m[2] * from[2];
                *to = curve[v.round().clamp(0.0, 255.0) as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shapes_cut_or_fit_and_stay_inside_the_picture() {
        let hd = [1920, 1080];
        let mut f = Frame::default();
        assert!(f.plain() && f.graph(hd).is_empty());
        f.shape = Shape::Tall;
        assert_eq!(f.canvas(hd), [1080, 1920]);
        assert_eq!(f.canvas([1080, 1920]), [1080, 1920]);
        let [x, y, w, h] = f.place(hd, [1080.0, 1920.0]);
        assert!(h == 1920.0 && y == 0.0 && (x + (w - 1080.0) / 2.0).abs() < 0.01);
        f.x = 1.0;
        assert!((f.place(hd, [1080.0, 1920.0])[0] + (w - 1080.0)).abs() < 0.01);
        f.blur = true;
        let [x, y, w, h] = f.place(hd, [1080.0, 1920.0]);
        assert!(x == 0.0 && w == 1080.0 && h == 607.5 && y > 600.0);
        assert!(f.graph(hd).contains("overlay="));
        f.shape = Shape::Square;
        assert_eq!(f.canvas(hd), [1080, 1080]);
        f = Frame {
            zoom: 2.0,
            ..Default::default()
        };
        assert_eq!(f.graph(hd), ",scale=3840:2160:flags=lanczos,crop=1920:1080:960:540");
    }
    #[test]
    fn a_look_fades_to_nothing_and_grey_stays_grey() {
        assert!(Tone::new(Look::Vivid, 0.0).is_none());
        assert!(Tone::new(Look::None, 1.0).is_none());
        let mut px = [200, 40, 90, 255];
        Tone::new(Look::Mono, 1.0).unwrap().paint(&mut px);
        assert!(px[0] == px[1] && px[1] == px[2] && px[3] == 255);
        let mut grey = [120, 120, 120, 255];
        Tone::new(Look::Vivid, 1.0).unwrap().paint(&mut grey);
        assert!(grey[0] == grey[1] && grey[0].abs_diff(120) < 3);
    }
}
