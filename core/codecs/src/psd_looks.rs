//! What Photoshop keeps of a layer besides its pixels, read as the
//! editor's own: an adjustment layer as an adjustment, a layer's effects
//! as effects. Each says whether it is what Photoshop has or only close
//! to it, so that what is only close can be said on opening.

use chitrakar_color::AuthoredColor;
use chitrakar_doc::{Adjustment, Effect, GradientStop};

/// A run of big-endian numbers. Read past its end it says nothing, and
/// what was being read is given up on.
struct Be<'a>(&'a [u8]);

impl<'a> Be<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.0.len() {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
    fn i16(&mut self) -> Option<i16> {
        self.u16().map(|v| v as i16)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits).filter(|v| v.is_finite())
    }
    fn f64(&mut self) -> Option<f64> {
        let b = self.take(8)?;
        Some(f64::from_be_bytes(b.try_into().ok()?)).filter(|v| v.is_finite())
    }
    /// A key: four letters, or a name with its length before it.
    fn key(&mut self) -> Option<&'a [u8]> {
        match self.u32()? as usize {
            0 => self.take(4),
            n => self.take(n),
        }
    }
    fn skip_unicode(&mut self) -> Option<()> {
        let n = self.u32()? as usize;
        self.take(n.checked_mul(2)?).map(|_| ())
    }
}

/// A Photoshop descriptor's value: only the kinds effects are said in are
/// kept, the rest read past.
#[derive(Debug, Clone)]
enum Value {
    Object(Vec<(Vec<u8>, Value)>),
    List(Vec<Value>),
    Number(f64),
    Choice(Vec<u8>),
    Bool(bool),
    Other,
}

/// How deep one descriptor may hold another, and how many values a whole
/// one may come to: far past any Photoshop writes, so a file made to run
/// the stack or the memory out is given up on instead.
const DEEP: usize = 24;
const MANY: usize = 100_000;

impl Value {
    fn object(r: &mut Be, deep: usize, left: &mut usize) -> Option<Value> {
        if deep > DEEP {
            return None;
        }
        r.skip_unicode()?;
        r.key()?;
        let n = r.u32()? as usize;
        let mut out = Vec::new();
        for _ in 0..n {
            let key = r.key()?.to_vec();
            out.push((key, Value::read(r, deep + 1, left)?));
        }
        Some(Value::Object(out))
    }

    fn read(r: &mut Be, deep: usize, left: &mut usize) -> Option<Value> {
        *left = left.checked_sub(1)?;
        if deep > DEEP {
            return None;
        }
        Some(match r.take(4)? {
            b"Objc" | b"GlbO" => Value::object(r, deep, left)?,
            b"VlLs" => {
                let n = r.u32()? as usize;
                let mut out = Vec::new();
                for _ in 0..n {
                    out.push(Value::read(r, deep + 1, left)?);
                }
                Value::List(out)
            }
            b"doub" => Value::Number(r.f64()?),
            b"UntF" => {
                r.take(4)?;
                Value::Number(r.f64()?)
            }
            b"UnFl" => {
                r.take(4)?;
                Value::Number(r.f32()? as f64)
            }
            b"long" => Value::Number(r.u32()? as i32 as f64),
            b"comp" => {
                r.take(8)?;
                Value::Other
            }
            b"bool" => Value::Bool(r.u8()? != 0),
            b"enum" => {
                r.key()?;
                Value::Choice(r.key()?.to_vec())
            }
            b"TEXT" => {
                r.skip_unicode()?;
                Value::Other
            }
            b"type" | b"GlbC" => {
                r.skip_unicode()?;
                r.key()?;
                Value::Other
            }
            b"alis" | b"tdta" => {
                let n = r.u32()? as usize;
                r.take(n)?;
                Value::Other
            }
            // A reference: none is met in an effect, and nothing after
            // one could be found again.
            _ => return None,
        })
    }

    /// A versioned descriptor, as a block keeps one.
    fn versioned(r: &mut Be) -> Option<Value> {
        r.u32()?;
        Value::object(r, 0, &mut MANY.clone())
    }

    fn get(&self, key: &[u8]) -> Option<&Value> {
        match self {
            Value::Object(v) => v.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn number(&self, key: &[u8]) -> Option<f32> {
        match self.get(key)? {
            Value::Number(v) => Some(*v as f32),
            _ => None,
        }
    }
    fn on(&self, key: &[u8]) -> Option<bool> {
        match self.get(key)? {
            Value::Bool(v) => Some(*v),
            _ => None,
        }
    }
    fn choice(&self, key: &[u8]) -> Option<&[u8]> {
        match self.get(key)? {
            Value::Choice(v) => Some(v),
            _ => None,
        }
    }
    /// A colour written as red, green and blue, or as a grey; any other
    /// kind is not read.
    fn colour(&self, key: &[u8]) -> Option<[f32; 3]> {
        let c = self.get(key)?;
        let of = |k: &[u8]| c.number(k).map(|v| (v / 255.0).clamp(0.0, 1.0));
        match (of(b"Rd  "), of(b"Grn "), of(b"Bl  ")) {
            (Some(r), Some(g), Some(b)) => Some([r, g, b]),
            _ => {
                let v = 1.0 - (c.number(b"Gry ")? / 100.0).clamp(0.0, 1.0);
                Some([v; 3])
            }
        }
    }
}

fn authored([r, g, b]: [f32; 3]) -> AuthoredColor {
    AuthoredColor::Srgb { r, g, b, a: 1.0 }
}

/// What Photoshop calls the adjustment a block keeps.
pub(crate) fn named(key: &[u8; 4]) -> Option<&'static str> {
    Some(match key {
        b"levl" => "Levels",
        b"curv" => "Curves",
        b"brit" | b"CgEd" => "Brightness/Contrast",
        b"blnc" => "Color Balance",
        b"hue2" | b"hue " => "Hue/Saturation",
        b"selc" => "Selective Color",
        b"mixr" => "Channel Mixer",
        b"grdm" => "Gradient Map",
        b"phfl" => "Photo Filter",
        b"expA" => "Exposure",
        b"vibA" => "Vibrance",
        b"thrs" => "Threshold",
        b"post" => "Posterize",
        b"nvrt" => "Invert",
        b"blwh" => "Black & White",
        b"clrL" => "Color Lookup",
        _ => return None,
    })
}

/// An adjustment, and whether it does what Photoshop's does or only
/// something close to it.
#[derive(Debug, Clone)]
pub(crate) struct Read {
    pub adjustment: Adjustment,
    pub close: bool,
    /// A part of it there is no room for, in words.
    pub without: Option<&'static str>,
}

/// One channel of Photoshop's Levels.
#[derive(Clone, Copy, PartialEq)]
struct Channel {
    in_black: f32,
    in_white: f32,
    out_black: f32,
    out_white: f32,
    gamma: f32,
}

impl Channel {
    const PLAIN: Channel = Channel {
        in_black: 0.0,
        in_white: 1.0,
        out_black: 0.0,
        out_white: 1.0,
        gamma: 1.0,
    };

    fn at(&self, v: f32) -> f32 {
        let span = (self.in_white - self.in_black).max(1e-3);
        let v = ((v - self.in_black) / span).clamp(0.0, 1.0);
        self.out_black + v.powf(1.0 / self.gamma) * (self.out_white - self.out_black)
    }

    /// Where a curve has to be held to for it to follow this one: its
    /// ends, a step either side of them, and evenly between.
    fn knots(&self) -> Vec<f32> {
        let (a, b) = (self.in_black, self.in_white);
        let step = 1.0 / 255.0;
        let mut at = vec![0.0, a - step, a, a + step, b - step, b, b + step, 1.0];
        at.extend((1..16).map(|i| a + (b - a) * (i as f32 / 16.0).powi(2)));
        at
    }
}

/// A curve through `at`, read off `f`.
fn curve_of(mut at: Vec<f32>, f: impl Fn(f32) -> f32) -> Vec<[f32; 2]> {
    at.retain(|v| (0.0..=1.0).contains(v));
    at.sort_by(f32::total_cmp);
    at.dedup_by(|a, b| (*a - *b).abs() < 1.0 / 1024.0);
    let all: Vec<[f32; 2]> = at.into_iter().map(|v| [v, f(v).clamp(0.0, 1.0)]).collect();
    // Only where it bends, and either side of there, which is what holds
    // the straight parts straight: a point along one says nothing, and is
    // one more to be moved by hand.
    let bends = |i: usize| {
        let (Some(j), Some(b)) = (i.checked_sub(1), all.get(i + 1)) else {
            return true;
        };
        let (a, p) = (all[j], all[i]);
        let t = (p[0] - a[0]) / (b[0] - a[0]);
        (a[1] + (b[1] - a[1]) * t - p[1]).abs() > 1e-4
    };
    (0..all.len())
        .filter(|&i| (i.saturating_sub(1)..=(i + 1).min(all.len() - 1)).any(bends))
        .map(|i| all[i])
        .collect()
}

fn levels(r: &mut Be) -> Option<Read> {
    if r.u16()? != 2 {
        return None;
    }
    let mut one = || -> Option<Channel> {
        let v = [r.i16()?, r.i16()?, r.i16()?, r.i16()?, r.i16()?];
        let [ib, iw, ob, ow] = [v[0], v[1], v[2], v[3]].map(|v| (v as f32 / 255.0).clamp(0.0, 1.0));
        Some(Channel {
            in_black: ib,
            in_white: iw,
            out_black: ob,
            out_white: ow,
            gamma: (v[4] as f32 / 100.0).clamp(0.1, 9.99),
        })
    };
    let all = one()?;
    let own = [one()?, one()?, one()?];
    if own.iter().all(|c| *c == Channel::PLAIN) {
        return Some(Read {
            adjustment: Adjustment::Levels {
                in_black: all.in_black,
                in_white: all.in_white,
                gamma: all.gamma,
                out_black: all.out_black,
                out_white: all.out_white,
                shown: true,
            },
            close: false,
            without: None,
        });
    }
    // A channel's own, and then the one for them all: there is one set of
    // levels here for all three, so it is the curves that they are.
    let channel = |c: Channel| {
        if c == Channel::PLAIN && all == Channel::PLAIN {
            return Vec::new();
        }
        let mut at = c.knots();
        if all != Channel::PLAIN {
            at.extend(all.knots());
        }
        curve_of(at, |v| all.at(c.at(v)))
    };
    Some(Read {
        adjustment: Adjustment::Curves {
            points: Vec::new(),
            red: channel(own[0]),
            green: channel(own[1]),
            blue: channel(own[2]),
        },
        close: false,
        without: None,
    })
}

/// How many points a curve may have here: Photoshop writes nineteen at
/// the most, and one drawn by hand is read at thirty-three.
const POINTS: usize = 64;

fn curves(r: &mut Be) -> Option<Read> {
    let drawn = r.u8()? != 0;
    let version = r.u16()?;
    if version != 1 && version != 4 {
        return None;
    }
    let which = r.u32()?;
    let one = |r: &mut Be| -> Option<Vec<[f32; 2]>> {
        if drawn {
            let map = r.take(256)?;
            return Some(
                (0..=32)
                    .map(|i| (i * 8).min(255))
                    .map(|i| [i as f32 / 255.0, map[i] as f32 / 255.0])
                    .collect(),
            );
        }
        let n = r.u16()? as usize;
        if n > POINTS {
            return None;
        }
        (0..n)
            .map(|_| {
                let (out, inn) = (r.i16()?, r.i16()?);
                Some([inn, out].map(|v| (v as f32 / 255.0).clamp(0.0, 1.0)))
            })
            .collect()
    };
    // Which channel each is: a bit each in a file of the first kind, in
    // their order in one of the other. (The section some files end in
    // says the same again, with those past the thirty-second.)
    let channels: Vec<u32> = if version == 1 {
        (0..32).filter(|i| which & (1 << i) != 0).collect()
    } else {
        (0..which.min(64)).collect()
    };
    let mut found: [Vec<[f32; 2]>; 4] = Default::default();
    for c in channels {
        let read = one(r)?;
        if let Some(slot) = found.get_mut(c as usize) {
            *slot = read;
        }
    }
    let straight = |c: &Vec<[f32; 2]>| c.iter().all(|p| (p[0] - p[1]).abs() < 1e-4);
    let bent = |c: &Vec<[f32; 2]>| !straight(c) && c.len() > 2;
    let close = drawn || found.iter().any(bent);
    for c in &mut found {
        if straight(c) {
            c.clear();
        }
    }
    let [points, red, green, blue] = found;
    let own = [red, green, blue];
    // Photoshop takes a channel through its own curve first and the one
    // for them all after it; here it is the other way about. Where there
    // are both, each channel is given the two as one.
    if !points.is_empty() && own.iter().any(|c| !c.is_empty()) {
        let all = chitrakar_render::curve_lut(&points);
        let read = |lut: &[f32], v: f32| {
            let x = v.clamp(0.0, 1.0) * (lut.len() - 1) as f32;
            let i = (x as usize).min(lut.len() - 2);
            lut[i] + (lut[i + 1] - lut[i]) * (x - i as f32)
        };
        let [red, green, blue] = own.map(|c| {
            let its = chitrakar_render::curve_lut(&c);
            let mut at: Vec<f32> = (0..=32).map(|i| i as f32 / 32.0).collect();
            at.extend(c.iter().map(|p| p[0]));
            curve_of(at, |v| read(&all, read(&its, v)))
        });
        return Some(Read {
            adjustment: Adjustment::Curves {
                points: Vec::new(),
                red,
                green,
                blue,
            },
            close,
            without: None,
        });
    }
    let [red, green, blue] = own;
    Some(Read {
        adjustment: Adjustment::Curves {
            points,
            red,
            green,
            blue,
        },
        close,
        without: None,
    })
}

fn hue(r: &mut Be) -> Option<Read> {
    if r.u16()? != 2 {
        return None;
    }
    let colorize = r.u8()? != 0;
    r.u8()?;
    let part = |v: i16, of: f32| (v as f32 / of).clamp(-1.0, 1.0);
    let tint = [r.i16()?, r.i16()?, r.i16()?];
    let all = [r.i16()?, r.i16()?, r.i16()?];
    if colorize {
        return Some(Read {
            adjustment: Adjustment::HueSaturation {
                hue_degrees: (tint[0] as f32).rem_euclid(360.0),
                saturation: (tint[1] as f32 / 50.0 - 1.0).clamp(-1.0, 1.0),
                lightness: part(tint[2], 100.0),
                colorize: true,
            },
            close: true,
            without: None,
        });
    }
    let mut bands = Vec::with_capacity(6);
    for _ in 0..6 {
        // The range each speaks to, which here is a sixth of the wheel.
        r.take(8)?;
        bands.push([
            part(r.i16()?, 30.0),
            part(r.i16()?, 100.0),
            part(r.i16()?, 100.0),
        ]);
    }
    if all == [0; 3] && bands.iter().flatten().any(|v| *v != 0.0) {
        return Some(Read {
            adjustment: Adjustment::SelectiveHsl { bands },
            close: true,
            without: None,
        });
    }
    // Both the whole and a range of it are two layers here, and one is
    // all there is room for: the whole.
    let ranged = bands.iter().flatten().any(|v| *v != 0.0);
    Some(Read {
        adjustment: Adjustment::HueSaturation {
            hue_degrees: all[0] as f32,
            saturation: part(all[1], 100.0),
            lightness: part(all[2], 100.0),
            colorize: false,
        },
        close: true,
        without: ranged.then_some("what is done to single colours"),
    })
}

/// A colour in Lab, `l` out of a hundred, as a screen shows it.
fn lab(l: f32, a: f32, b: f32) -> [f32; 3] {
    super::psd::lab_to_srgb8(l / 100.0, (a + 128.0) / 255.0, (b + 128.0) / 255.0)
        .map(|v| v as f32 / 255.0)
}

/// A colour as the older blocks write one: which kind it is, then four
/// numbers.
fn colour(r: &mut Be) -> Option<[f32; 3]> {
    let kind = r.u16()?;
    let v = [r.u16()?, r.u16()?, r.u16()?, r.u16()?];
    let whole = |v: u16| v as f32 / 65535.0;
    Some(match kind {
        0 => [whole(v[0]), whole(v[1]), whole(v[2])],
        // Hue, saturation and brightness.
        1 => {
            let (h, s, b) = (whole(v[0]) * 6.0, whole(v[1]), whole(v[2]));
            let at = |n: f32| {
                let k = (n + h).rem_euclid(6.0);
                b - b * s * k.min(4.0 - k).clamp(0.0, 1.0)
            };
            [at(5.0), at(3.0), at(1.0)]
        }
        7 => {
            let ab = |v: u16| v as i16 as f32 / 100.0;
            lab(v[0] as f32 / 100.0, ab(v[1]), ab(v[2]))
        }
        8 => [1.0 - (v[0] as f32 / 10000.0).min(1.0); 3],
        _ => return None,
    })
}

fn photo_filter(r: &mut Be) -> Option<Read> {
    let glass = match r.u16()? {
        2 => colour(r)?,
        // How much of each of the three there is under the light a print
        // is judged by, white being one.
        3 => {
            let mut v = || Some((r.u32()? as i32 as f32 / 32768.0).clamp(0.0, 2.0));
            let (x, y, z) = (v()?, v()?, v()?);
            let f = |t: f32| {
                if t > 216.0 / 24389.0 {
                    t.cbrt()
                } else {
                    (24389.0 / 27.0 * t + 16.0) / 116.0
                }
            };
            lab(
                116.0 * f(y) - 16.0,
                500.0 * (f(x) - f(y)),
                200.0 * (f(y) - f(z)),
            )
        }
        _ => return None,
    };
    let density = (r.u32()? as f32 / 100.0).clamp(0.0, 1.0);
    Some(Read {
        adjustment: Adjustment::PhotoFilter {
            color: authored(glass),
            density,
            preserve_luminosity: r.u8()? != 0,
        },
        close: true,
        without: None,
    })
}

fn gradient_map(r: &mut Be) -> Option<Read> {
    let version = r.u16()?;
    if version != 1 && version != 3 {
        return None;
    }
    let reverse = r.u8()? != 0;
    r.u8()?;
    // One of the newer kind says how it goes from colour to colour, in
    // four letters, where the older goes straight on to a name's length.
    let classic = match r.0.first()? {
        0 => true,
        _ => r.take(4)? == b"Gcls",
    };
    r.skip_unicode()?;
    let n = r.u16()? as usize;
    if n > 1000 {
        return None;
    }
    let mut stops = Vec::with_capacity(n);
    let mut even = true;
    for _ in 0..n {
        let at = (r.u32()? as f32 / 4096.0).clamp(0.0, 1.0);
        even &= r.u32()? == 50;
        // A stop of the brush's own colour, which no file says, is read
        // as whatever numbers stand there.
        let c = colour(r)?;
        r.u16()?;
        stops.push(GradientStop {
            offset: if reverse { 1.0 - at } else { at },
            color: authored(c),
        });
    }
    if stops.len() < 2 {
        return None;
    }
    if reverse {
        stops.reverse();
    }
    // By the brightness of light, where Photoshop's goes by a grey of the
    // shown values: the same on greys, and apart on strong colours.
    let greys = stops
        .iter()
        .all(|s| matches!(&s.color, AuthoredColor::Srgb { r, g, b, .. } if r == g && g == b));
    Some(Read {
        adjustment: Adjustment::GradientMap { stops },
        close: !(even && classic && greys),
        without: None,
    })
}

fn mixer(r: &mut Be) -> Option<Read> {
    if r.u16()? != 1 {
        return None;
    }
    let monochrome = r.u16()? != 0;
    let mut row = || -> Option<([f32; 3], f32)> {
        let v = [r.i16()?, r.i16()?, r.i16()?].map(|v| (v as f32 / 100.0).clamp(-2.0, 2.0));
        r.i16()?;
        Some((v, (r.i16()? as f32 / 100.0).clamp(-1.0, 1.0)))
    };
    let red = row()?;
    let (green, blue) = if monochrome {
        (([0.0, 1.0, 0.0], 0.0), ([0.0, 0.0, 1.0], 0.0))
    } else {
        (row()?, row()?)
    };
    // One that only sends channels about is the same in light as shown.
    let sends = |v: &([f32; 3], f32)| {
        v.1 == 0.0 && v.0.iter().all(|x| *x == 0.0 || *x == 1.0) && v.0.iter().sum::<f32>() <= 1.0
    };
    let close = ![red, green, blue].iter().all(sends);
    Some(Read {
        adjustment: Adjustment::ChannelMixer {
            red: red.0,
            green: green.0,
            blue: blue.0,
            constant: [red.1, green.1, blue.1],
            monochrome,
        },
        close,
        without: None,
    })
}

/// An adjustment layer's own record as an adjustment here, where there is
/// one that does what it does or near enough; `None` where there is none,
/// or the record does not read.
pub(crate) fn adjustment(key: &[u8; 4], data: &[u8]) -> Option<Read> {
    let r = &mut Be(data);
    let same = |adjustment| {
        Some(Read {
            adjustment,
            close: false,
            without: None,
        })
    };
    let close = |adjustment| {
        Some(Read {
            adjustment,
            close: true,
            without: None,
        })
    };
    match key {
        b"levl" => levels(r),
        b"curv" => curves(r),
        b"hue2" => hue(r),
        b"phfl" => photo_filter(r),
        b"grdm" => gradient_map(r),
        b"mixr" => mixer(r),
        b"nvrt" => same(Adjustment::Invert { amount: 1.0 }),
        // (Photoshop's bands are as wide each in what comes in, where these
        // begin half way between their tones.)
        b"post" => close(Adjustment::Posterize {
            levels: r.u16()?.clamp(2, 255) as f32,
        }),
        b"thrs" => close(Adjustment::Threshold {
            level: r.u16()?.min(255) as f32 / 255.0,
        }),
        // Of both of what a layer keeps of it, the newer: what its
        // sliders say, and whether they work as they did before CS3.
        b"CgEd" => {
            let v = Value::versioned(r)?;
            let (b, c) = (v.number(b"Brgh")?, v.number(b"Cntr")?);
            if v.on(b"useLegacy") == Some(true) {
                return Some(shifted(b, c));
            }
            close(Adjustment::BrightnessContrast {
                brightness: (b / 100.0).clamp(-1.0, 1.0),
                contrast: (c / 100.0).clamp(-1.0, 1.0),
            })
        }
        b"brit" => Some(shifted(r.i16()? as f32, r.i16()? as f32)),
        b"blnc" => {
            let mut three = || -> Option<[f32; 3]> {
                Some([r.i16()?, r.i16()?, r.i16()?].map(|v| (v as f32 / 100.0).clamp(-1.0, 1.0)))
            };
            let (shadows, midtones, highlights) = (three()?, three()?, three()?);
            close(Adjustment::ColorBalance {
                shadows,
                midtones,
                highlights,
                preserve_luminosity: r.u8()? != 0,
            })
        }
        b"expA" => {
            r.u16()?;
            let (stops, offset, gamma) = (r.f32()?, r.f32()?, r.f32()?);
            Some(Read {
                adjustment: Adjustment::Exposure {
                    stops: stops.clamp(-20.0, 20.0),
                },
                close: offset != 0.0 || gamma != 1.0,
                without: (offset != 0.0 || gamma != 1.0).then_some("the offset and gamma"),
            })
        }
        b"vibA" => {
            let v = Value::versioned(r)?;
            let part = |k: &[u8]| (v.number(k).unwrap_or(0.0) / 100.0).clamp(-1.0, 1.0);
            let (vibrance, saturation) = (part(b"vibrance"), part(b"Strt"));
            if vibrance == 0.0 && saturation != 0.0 {
                return close(Adjustment::HueSaturation {
                    hue_degrees: 0.0,
                    saturation,
                    lightness: 0.0,
                    colorize: false,
                });
            }
            Some(Read {
                adjustment: Adjustment::Vibrance { amount: vibrance },
                close: true,
                without: (saturation != 0.0).then_some("the saturation"),
            })
        }
        b"blwh" => {
            let v = Value::versioned(r)?;
            // What a pure colour comes out as, shown; the mix here is of
            // light.
            let part = |k: &[u8]| {
                let shown = (v.number(k).unwrap_or(0.0) / 100.0).clamp(-2.0, 3.0);
                chitrakar_color::srgb_to_linear(shown.abs().min(1.0)) * shown.signum()
            };
            Some(Read {
                adjustment: Adjustment::BlackAndWhite {
                    red: part(b"Rd  "),
                    green: part(b"Grn "),
                    blue: part(b"Bl  "),
                },
                close: true,
                without: (v.on(b"useTint") == Some(true)).then_some("the tint"),
            })
        }
        _ => None,
    }
}

/// Brightness and Contrast as Photoshop's worked before CS3, and still do
/// with Use Legacy: every value moved by as much, and stretched about the
/// middle. As a curve, which is a straight line held at its ends.
fn shifted(brightness: f32, contrast: f32) -> Read {
    let c = (contrast / 100.0).clamp(-1.0, 1.0);
    // At its end a step from black to white.
    let k = ((c + 1.0) * std::f32::consts::FRAC_PI_4).tan().min(255.0);
    let mid = 127.0 / 255.0;
    let b = brightness / 255.0;
    let f = |v: f32| ((v + b - mid) * k + mid).clamp(0.0, 1.0);
    // Where it meets black and white.
    let at = |y: f32| mid - b + (y - mid) / k.max(1e-3);
    let step = 1.0 / 255.0;
    let mut knots = vec![0.0, 0.25, 0.5, 0.75, 1.0];
    for v in [at(0.0), at(1.0)] {
        knots.extend([v - step, v, v + step]);
    }
    Read {
        adjustment: Adjustment::Curves {
            points: curve_of(knots, f),
            red: Vec::new(),
            green: Vec::new(),
            blue: Vec::new(),
        },
        close: contrast != 0.0,
        without: None,
    }
}

/// A layer's effects, as many as there are here for, and what each of
/// those there are not is called.
#[derive(Debug, Clone, Default)]
pub(crate) struct Effects {
    pub effects: Vec<Effect>,
    pub lost: Vec<&'static str>,
}

/// Effects from an `lfx2`, `lmfx` or `lfxs` block. `light` is the angle
/// the whole file is lit from, which an effect may say it takes.
pub(crate) fn effects(data: &[u8], light: Option<f32>) -> Option<Effects> {
    let r = &mut Be(data);
    r.u32()?;
    let v = Value::versioned(r)?;
    let mut out = Effects::default();
    // Switched off for the layer altogether.
    if v.on(b"masterFXSwitch") == Some(false) {
        return Some(out);
    }
    let on = |e: &&Value| e.on(b"enab").unwrap_or(true);
    // Each kind on its own, or several of a kind in a list, uppermost
    // first.
    let of = |one: &[u8], many: &[u8]| -> Vec<&Value> {
        let mut found: Vec<&Value> = v.get(one).into_iter().collect();
        if let Some(Value::List(l)) = v.get(many) {
            if found.is_empty() {
                found = l.iter().rev().collect();
            }
        }
        found.into_iter().filter(on).collect()
    };
    let part = |e: &Value, k: &[u8]| (e.number(k).unwrap_or(100.0) / 100.0).clamp(0.0, 1.0);
    let size = |e: &Value, k: &[u8]| e.number(k).unwrap_or(0.0).clamp(0.0, 1000.0);
    let toward = |e: &Value| {
        let own = e.number(b"lagl").unwrap_or(120.0);
        let angle = if e.on(b"uglg") == Some(true) {
            light.unwrap_or(own)
        } else {
            own
        };
        let (sin, cos) = angle.to_radians().sin_cos();
        // Toward the light, down being down the page.
        [cos, -sin]
    };
    // Laid as paint is: what a mode of its own does over what is under
    // it, no effect here has. Black multiplied, and white screened, are
    // black and white laid.
    let laid = |e: &Value, c: [f32; 3]| match e.choice(b"Md  ") {
        None | Some(b"Nrml" | b"normal") => true,
        Some(b"Mltp" | b"multiply" | b"Drkn" | b"darken") => c == [0.0; 3],
        Some(b"Scrn" | b"screen" | b"Lghn" | b"lighten") => c == [1.0; 3],
        _ => false,
    };
    let near = |k: f32| if k.abs() < 1e-4 { 0.0 } else { k };
    let mut lost = |what: &'static str| {
        if !out.lost.contains(&what) {
            out.lost.push(what);
        }
    };
    for (one, many, inside) in [
        (&b"DrSh"[..], &b"dropShadowMulti"[..], false),
        (&b"IrSh"[..], &b"innerShadowMulti"[..], true),
    ] {
        for e in of(one, many) {
            let Some(c) = e.colour(b"Clr ") else {
                lost(if inside {
                    "an inner shadow"
                } else {
                    "a drop shadow"
                });
                continue;
            };
            if !laid(e, c) {
                lost(if inside {
                    "how an inner shadow blends"
                } else {
                    "how a drop shadow blends"
                });
            }
            let [lx, ly] = toward(e);
            let away = size(e, b"Dstn");
            let (dx, dy) = (near(-lx * away), near(-ly * away));
            // Its Size is where it has faded out, twice how far a blur
            // here is said to go.
            let blur = size(e, b"blur") / 2.0;
            let spread = (size(e, b"Ckmt") / 100.0).min(0.99);
            let (color, opacity) = (authored(c), part(e, b"Opct"));
            out.effects.push(if inside {
                Effect::InnerShadow {
                    dx,
                    dy,
                    blur,
                    color,
                    opacity,
                    spread,
                }
            } else {
                Effect::DropShadow {
                    dx,
                    dy,
                    blur,
                    color,
                    opacity,
                    spread,
                }
            });
        }
    }
    // A glow is a shadow with nowhere to fall.
    for (key, inside) in [(&b"OrGl"[..], false), (&b"IrGl"[..], true)] {
        for e in of(key, b"") {
            let edge = e.choice(b"glwS").is_none_or(|s| s == b"SrcE");
            let Some(c) = e.colour(b"Clr ").filter(|_| edge) else {
                lost(if inside {
                    "an inner glow"
                } else {
                    "an outer glow"
                });
                continue;
            };
            if !laid(e, c) {
                lost("how a glow blends");
            }
            let blur = size(e, b"blur") / 2.0;
            let spread = (size(e, b"Ckmt") / 100.0).min(0.99);
            let (color, opacity) = (authored(c), part(e, b"Opct"));
            let (dx, dy) = (0.0, 0.0);
            out.effects.push(if inside {
                Effect::InnerShadow {
                    dx,
                    dy,
                    blur,
                    color,
                    opacity,
                    spread,
                }
            } else {
                Effect::DropShadow {
                    dx,
                    dy,
                    blur,
                    color,
                    opacity,
                    spread,
                }
            });
        }
    }
    for e in of(b"SoFi", b"solidFillMulti") {
        let Some(c) = e.colour(b"Clr ") else {
            lost("a color overlay");
            continue;
        };
        if !matches!(e.choice(b"Md  "), None | Some(b"Nrml" | b"normal")) {
            lost("a color overlay in a blend mode");
            continue;
        }
        out.effects.push(Effect::ColorOverlay {
            color: authored(c),
            opacity: part(e, b"Opct"),
        });
    }
    for e in of(b"FrFX", b"frameFXMulti") {
        let plain = e.choice(b"PntT").is_none_or(|p| p == b"SClr");
        let Some(c) = e.colour(b"Clr ").filter(|_| plain) else {
            lost("a stroke of a gradient or a pattern");
            continue;
        };
        if !matches!(e.choice(b"Styl"), None | Some(b"OutF")) {
            lost("a stroke inside its edge or astride it");
            continue;
        }
        if !matches!(e.choice(b"Md  "), None | Some(b"Nrml" | b"normal")) {
            lost("how a stroke blends");
        }
        out.effects.push(Effect::Outline {
            width: size(e, b"Sz  "),
            color: authored(c),
            opacity: part(e, b"Opct"),
        });
    }
    for e in of(b"ebbl", b"") {
        let inner = e.choice(b"bvlS").is_none_or(|s| s == b"InrB");
        let (Some(highlight), Some(shadow), true) = (e.colour(b"hglC"), e.colour(b"sdwC"), inner)
        else {
            lost("a bevel");
            continue;
        };
        let [mut lx, mut ly] = toward(e);
        // Lit from below, as it is where its direction is down.
        if e.choice(b"bvlD") == Some(b"Out ") {
            (lx, ly) = (-lx, -ly);
        }
        lost("just how a bevel is lit");
        out.effects.push(Effect::Bevel {
            size: size(e, b"blur").max(0.1),
            depth: (e.number(b"srgR").unwrap_or(100.0) / 100.0).clamp(0.0, 10.0),
            lx: near(lx),
            ly: near(ly),
            altitude: e.number(b"Lald").unwrap_or(30.0).clamp(0.0, 90.0),
            highlight: authored(highlight),
            shadow: authored(shadow),
            opacity: part(e, b"hglO").max(part(e, b"sdwO")),
        });
    }
    for (one, many, what) in [
        (
            &b"GrFl"[..],
            &b"gradientFillMulti"[..],
            "a gradient overlay",
        ),
        (&b"patternFill"[..], &b""[..], "a pattern overlay"),
        (&b"ChFX"[..], &b""[..], "a satin"),
    ] {
        if !of(one, many).is_empty() {
            lost(what);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shorts(v: &[i16]) -> Vec<u8> {
        v.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// Levels of the whole picture come in as Levels, on the values a
    /// screen shows; a channel's own, as the curves they are.
    #[test]
    fn levels_are_levels_and_a_channels_own_are_curves() {
        let plain = [0i16, 255, 0, 255, 100];
        let mut b = shorts(&[2, 26, 230, 0, 255, 150]);
        for _ in 0..3 {
            b.extend(shorts(&plain));
        }
        let read = adjustment(b"levl", &b).unwrap();
        assert!(!read.close);
        let Adjustment::Levels {
            in_black,
            in_white,
            gamma,
            shown,
            ..
        } = read.adjustment
        else {
            panic!()
        };
        assert!(shown && (in_black - 26.0 / 255.0).abs() < 1e-6);
        assert!((in_white - 230.0 / 255.0).abs() < 1e-6 && gamma == 1.5);

        let mut b = shorts(&[2]);
        b.extend(shorts(&plain));
        b.extend(shorts(&[51, 204, 0, 255, 100]));
        b.extend(shorts(&plain));
        b.extend(shorts(&plain));
        let Adjustment::Curves {
            points, red, green, ..
        } = adjustment(b"levl", &b).unwrap().adjustment
        else {
            panic!()
        };
        assert!(points.is_empty() && green.is_empty());
        let lut = chitrakar_render::curve_lut(&red);
        for (at, want) in [(40, 0.0), (51, 0.0), (128, 0.503), (204, 1.0), (240, 1.0)] {
            let got = lut[(at as f32 / 255.0 * 256.0).round() as usize];
            assert!((got - want).abs() < 0.01, "{at}: {got}, not {want}");
        }
    }

    /// A curve's points come across as they are, out before in; one for
    /// all three and one of a channel's are taken in Photoshop's order,
    /// the channel's first.
    #[test]
    fn curves_come_with_their_points() {
        let mut b = vec![0, 0, 1, 0, 0, 0, 1];
        b.extend(shorts(&[3, 0, 0, 180, 128, 255, 255]));
        let read = adjustment(b"curv", &b).unwrap();
        let Adjustment::Curves { points, red, .. } = read.adjustment else {
            panic!()
        };
        assert_eq!(points[1], [128.0 / 255.0, 180.0 / 255.0]);
        assert!(red.is_empty() && read.close);

        // All three turned round, and red stopped short of white.
        let mut b = vec![0, 0, 1, 0, 0, 0, 3];
        b.extend(shorts(&[2, 255, 0, 0, 255]));
        b.extend(shorts(&[2, 0, 0, 102, 255]));
        let Adjustment::Curves { points, red, .. } = adjustment(b"curv", &b).unwrap().adjustment
        else {
            panic!()
        };
        assert!(points.is_empty());
        let end = red.last().unwrap()[1];
        assert!(
            (end - 0.6).abs() < 0.01,
            "white to 102, turned round: {end}"
        );
    }

    /// The old brightness and contrast is a line held at its ends.
    #[test]
    fn a_legacy_brightness_moves_every_value_by_as_much() {
        let Adjustment::Curves { points, .. } = adjustment(b"brit", &shorts(&[51, 0, 127, 0]))
            .unwrap()
            .adjustment
        else {
            panic!()
        };
        let lut = chitrakar_render::curve_lut(&points);
        assert!((lut[0] - 0.2).abs() < 0.005 && (lut[128] - 0.7).abs() < 0.005);
        assert!(lut[210] > 0.995);
    }

    fn key(out: &mut Vec<u8>, k: &[u8]) {
        if k.len() == 4 {
            out.extend([0; 4]);
        } else {
            out.extend((k.len() as u32).to_be_bytes());
        }
        out.extend(k);
    }

    fn object(items: &[(&[u8], Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![0; 4];
        key(&mut out, b"null");
        out.extend((items.len() as u32).to_be_bytes());
        for (k, v) in items {
            key(&mut out, k);
            out.extend(v);
        }
        out
    }

    fn held(o: Vec<u8>) -> Vec<u8> {
        [b"Objc".to_vec(), o].concat()
    }
    fn unit(v: f64) -> Vec<u8> {
        [b"UntF#Pxl".to_vec(), v.to_be_bytes().to_vec()].concat()
    }
    fn yes(v: bool) -> Vec<u8> {
        [b"bool".to_vec(), vec![v as u8]].concat()
    }
    fn number(v: f64) -> Vec<u8> {
        [b"doub".to_vec(), v.to_be_bytes().to_vec()].concat()
    }
    fn choice(v: &[u8]) -> Vec<u8> {
        let mut out = b"enum".to_vec();
        key(&mut out, b"BlnM");
        key(&mut out, v);
        out
    }

    fn worn(items: &[(&[u8], Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 0, 0, 0, 0, 16];
        out.extend(object(items));
        out
    }

    /// A layer's effects as the editor's own: a shadow falls away from
    /// the light the file is lit by; one switched off is not worn; what
    /// there is none of is said; and a record cut short is none, not a
    /// panic.
    #[test]
    fn effects_come_in_as_the_editors_own() {
        let red = held(object(&[
            (b"Rd  ", number(255.0)),
            (b"Grn ", number(0.0)),
            (b"Bl  ", number(0.0)),
        ]));
        let black = held(object(&[
            (b"Rd  ", number(0.0)),
            (b"Grn ", number(0.0)),
            (b"Bl  ", number(0.0)),
        ]));
        let shadow = held(object(&[
            (b"enab", yes(true)),
            (b"Md  ", choice(b"Mltp")),
            (b"Clr ", black.clone()),
            (b"Opct", unit(35.0)),
            (b"uglg", yes(true)),
            (b"lagl", unit(120.0)),
            (b"Dstn", unit(18.0)),
            (b"Ckmt", unit(20.0)),
            (b"blur", unit(40.0)),
        ]));
        let stroke = |on: bool, place: &[u8]| {
            held(object(&[
                (b"enab", yes(on)),
                (b"Styl", choice(place)),
                (b"Clr ", red.clone()),
                (b"Opct", unit(100.0)),
                (b"Sz  ", unit(3.0)),
            ]))
        };
        let all = worn(&[
            (b"masterFXSwitch", yes(true)),
            (b"DrSh", shadow),
            (b"FrFX", stroke(true, b"OutF")),
            (b"GrFl", held(object(&[(b"enab", yes(true))]))),
        ]);
        let read = effects(&all, Some(90.0)).unwrap();
        let Effect::DropShadow {
            dx,
            dy,
            blur,
            opacity,
            spread,
            ..
        } = &read.effects[0]
        else {
            panic!()
        };
        assert_eq!((*dx, *dy), (0.0, 18.0), "straight down, lit from above");
        assert_eq!((*blur, *opacity, *spread), (20.0, 0.35, 0.2));
        assert!(matches!(read.effects[1], Effect::Outline { width, .. } if width == 3.0));
        assert_eq!(read.lost, ["a gradient overlay"]);

        let off = effects(&worn(&[(b"FrFX", stroke(false, b"OutF"))]), None).unwrap();
        assert!(off.effects.is_empty() && off.lost.is_empty());
        let inside = effects(&worn(&[(b"FrFX", stroke(true, b"InsF"))]), None).unwrap();
        assert!(inside.effects.is_empty() && inside.lost.len() == 1);
        for cut in 0..all.len() {
            let _ = effects(&all[..cut], None);
        }
    }
}
