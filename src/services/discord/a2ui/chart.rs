use serde::Deserialize;
use serde_json::Value;

const PALETTE: [([u8; 3], &str); 6] = [
    ([76, 161, 255], "🟦"),
    ([255, 160, 65], "🟧"),
    ([64, 211, 136], "🟩"),
    ([198, 141, 255], "🟪"),
    ([255, 100, 115], "🟥"),
    ([255, 221, 78], "🟨"),
];
const INK: [u8; 3] = [225, 234, 246];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Kind {
    Bar,
    StackedBar,
    Line,
    Scatter,
    Pie,
    Area,
}

#[derive(Debug, Deserialize)]
struct Series {
    name: String,
    values: Vec<Option<f64>>,
}

#[derive(Debug, Deserialize)]
pub struct Chart {
    kind: Kind,
    #[serde(default)]
    title: String,
    #[serde(default)]
    unit: String,
    #[serde(default, rename = "xLabel")]
    x_label: String,
    #[serde(default, rename = "yLabel")]
    y_label: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    x: Vec<f64>,
    series: Vec<Series>,
    width: Option<i32>,
    height: Option<i32>,
}

impl Chart {
    pub(super) fn parse(node: &Value) -> Result<Self, &'static str> {
        let chart =
            Self::deserialize(node).map_err(|_| "invalid Chart kind, dimensions or series")?;
        let n = chart.series.first().map_or(0, |s| s.values.len());
        if !(1..=6).contains(&chart.series.len())
            || !(1..=512).contains(&n)
            || chart.series.iter().any(|s| {
                s.name.is_empty()
                    || s.values.len() != n
                    || s.values.iter().flatten().any(|v| v.abs() > 1e100)
            })
            || (!chart.labels.is_empty() && chart.labels.len() != n)
            || (!chart.x.is_empty()
                && (!matches!(chart.kind, Kind::Scatter)
                    || chart.x.len() != n
                    || chart.x.iter().any(|v| v.abs() > 1e100)))
            || !(320..=1200).contains(&chart.width.unwrap_or(640))
            || !(200..=800).contains(&chart.height.unwrap_or(360))
        {
            return Err(
                "Chart needs 1–6 equal series of 1–512 points and a 320x200 to 1200x800 canvas",
            );
        }
        if matches!(chart.kind, Kind::Pie)
            && (chart.series.len() != 1
                || chart.series[0].values.iter().flatten().any(|&v| v < 0.)
                || !chart.series[0].values.iter().flatten().any(|&v| v > 0.))
        {
            return Err("Pie needs one series of nonnegative slices and a positive total");
        }
        Ok(chart)
    }

    pub(super) fn caption(&self) -> String {
        let mut lines = Vec::new();
        if !self.title.is_empty() {
            lines.push(format!("**{}**", self.title));
        }
        if matches!(self.kind, Kind::Pie) {
            lines.push(self.series[0].name.clone());
            lines.push(
                self.series[0]
                    .values
                    .iter()
                    .zip(PALETTE.into_iter().cycle())
                    .enumerate()
                    .map(|(i, (v, (_, icon)))| {
                        let label = self
                            .labels
                            .get(i)
                            .map_or_else(String::new, |l| format!("{l}: "));
                        let value = v.map_or_else(|| "–".to_owned(), |v| number(v, 1));
                        format!("{icon} {}. {label}{value}", i + 1)
                    })
                    .collect::<Vec<_>>()
                    .join(" · "),
            );
        } else if self.series.len() == 1 {
            lines.push(format!("{} {}", PALETTE[0].1, self.series[0].name));
        } else {
            lines.push(
                self.series
                    .iter()
                    .zip(PALETTE)
                    .enumerate()
                    .map(|(i, (s, (_, icon)))| format!("{icon} S{} {}", i + 1, s.name))
                    .collect::<Vec<_>>()
                    .join(" · "),
            );
            if !self.unit.is_empty() {
                lines.push(self.unit.clone());
            }
        }
        if !self.x_label.is_empty() {
            lines.push(format!("X: {}", self.x_label));
        }
        if !self.y_label.is_empty() {
            lines.push(format!("Y: {}", self.y_label));
        }
        if !matches!(self.kind, Kind::Pie)
            && self.labels.iter().any(|l| !l.is_ascii() || l.len() > 5)
        {
            lines.push(
                self.labels
                    .iter()
                    .enumerate()
                    .map(|(i, l)| format!("{} {l}", i + 1))
                    .collect::<Vec<_>>()
                    .join(" · "),
            );
        }
        lines.join("\n")
    }

    pub fn png(&self) -> Result<Vec<u8>, png::EncodingError> {
        let (w, h) = (self.width.unwrap_or(640), self.height.unwrap_or(360));
        let mut c = Canvas {
            w,
            h,
            pixels: [18, 26, 41, 255].repeat((w * h) as usize),
        };
        if matches!(self.kind, Kind::Pie) {
            c.pie(&self.series[0].values);
        } else {
            self.plot(&mut c);
        }
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&c.pixels)?;
        Ok(out)
    }

    fn plot(&self, c: &mut Canvas) {
        let (w, h) = (c.w, c.h);
        let n = self.series[0].values.len();
        let stacked = matches!(self.kind, Kind::StackedBar);
        let (mut low, mut high) = (0.0_f64, 0.0_f64);
        let mut spans = vec![[0.0_f64; 2]; n];
        for series in &self.series {
            for (slot, v) in spans.iter_mut().zip(&series.values) {
                if let Some(v) = v {
                    let total = &mut slot[usize::from(*v > 0.)];
                    *total = if stacked { *total + v } else { *v };
                    high = high.max(*total);
                    low = low.min(*total);
                }
            }
        }
        let (low, high, ticks) = y_ticks(low, high, if h < 300 { 4 } else { 5 });
        let scale = if w >= 600 { 3 } else { 2 };
        let left = scale * 6 * 7 + 6;
        let right = w - 36;
        let xlabel = axis_text(&self.x_label, 9, "X");
        let ylabel = axis_text(&self.y_label, ((left - 10) / 12).min(9) as usize, "Y");
        let bottom = h - 14 * scale - if xlabel.is_empty() { 0 } else { 18 };
        let top = 14 * scale;
        let y =
            |v: f64| bottom - ((v - low) / (high - low) * f64::from(bottom - top)).round() as i32;
        let step = f64::from(right - left) / n as f64;
        let (xmin, xmax) = self
            .x
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), &v| {
                (a.min(v), b.max(v))
            });
        let x = |i: usize| {
            left + if self.x.is_empty() {
                ((i as f64 + 0.5) * step) as i32
            } else if xmax == xmin {
                (right - left) / 2
            } else {
                ((self.x[i] - xmin) / (xmax - xmin) * f64::from(right - left)) as i32
            }
        };
        for (v, label) in ticks {
            let row = y(v);
            c.rect(left, row, right, row, [56, 72, 94]);
            c.text(left - 10, row - 3 * scale, &label, scale, true, INK);
        }
        c.rect(left, top, left, bottom, INK);
        c.rect(left, y(0.), right, y(0.), INK);
        if !xlabel.is_empty() {
            c.text(
                (left + right) / 2 - xlabel.len() as i32 * 6,
                h - 16,
                xlabel,
                2,
                false,
                INK,
            );
        }
        if !ylabel.is_empty() {
            c.text(6, 7, ylabel, 2, false, INK);
        } else if self.series.len() > 1 && self.unit.is_ascii() && self.unit.len() <= 7 {
            c.text(6, 7, &self.unit, 2, false, INK);
        }
        if self.x.is_empty() {
            let stride = n.div_ceil(((right - left) / (scale * 32)).max(1) as usize);
            for i in (0..n).step_by(stride) {
                let label = self
                    .labels
                    .get(i)
                    .filter(|l| l.is_ascii() && l.len() <= 5)
                    .cloned()
                    .unwrap_or_else(|| (i + 1).to_string());
                c.text(
                    x(i) - label.len() as i32 * 3 * scale,
                    bottom + 10,
                    &label,
                    scale,
                    false,
                    INK,
                );
            }
        } else {
            let marks: &[i32] = if xmin == xmax { &[3] } else { &[0, 2, 4, 6] };
            for &i in marks {
                let v = xmin + (xmax - xmin) * (f64::from(i) / 6.);
                let label = number(v, 0);
                let pos = left + (right - left) * i / 6;
                c.text(
                    pos - label.len() as i32 * 6,
                    bottom + 10,
                    &label,
                    2,
                    false,
                    INK,
                );
            }
        }
        if matches!(self.kind, Kind::Area) {
            for (series, (color, _)) in self.series.iter().zip(PALETTE) {
                for i in 1..n {
                    if let (Some(a), Some(b)) = (series.values[i - 1], series.values[i]) {
                        c.area((x(i - 1), y(a)), (x(i), y(b)), y(0.), color);
                    }
                }
            }
        }
        spans.fill([0.; 2]);
        for (k, (series, (color, _))) in self.series.iter().zip(PALETTE).enumerate() {
            if self.series.len() > 1 {
                c.text(
                    left + k as i32 * (right - left) / self.series.len() as i32,
                    7,
                    &format!("S{}", k + 1),
                    2,
                    false,
                    color,
                );
            }
            let mut prev = None;
            for (i, &v) in series.values.iter().enumerate() {
                let Some(v) = v else {
                    prev = None;
                    continue;
                };
                let px = x(i);
                match self.kind {
                    Kind::Bar | Kind::StackedBar => {
                        let base = &mut spans[i][usize::from(v > 0.)];
                        let count = if stacked { 1 } else { self.series.len() };
                        let bw = step * 0.8 / count as f64;
                        let start = px - (step * 0.4) as i32
                            + if stacked { 0 } else { (bw * k as f64) as i32 };
                        let (a, b) = (y(*base), y(*base + v));
                        if a != b {
                            c.rect(
                                start,
                                a.min(b),
                                start + (bw as i32 - 3).max(0),
                                a.max(b) - 1,
                                color,
                            );
                        }
                        if stacked {
                            *base += v;
                        }
                    }
                    Kind::Line | Kind::Scatter | Kind::Area => {
                        let py = y(v);
                        if let Some((a, b)) = prev {
                            c.line(a, b, px, py, color);
                        }
                        if matches!(self.kind, Kind::Line | Kind::Area) {
                            prev = Some((px, py));
                        }
                        c.rect(px - 4, py - 4, px + 4, py + 4, color);
                    }
                    Kind::Pie => unreachable!(),
                }
            }
        }
    }
}

fn axis_text<'a>(label: &'a str, width: usize, key: &'a str) -> &'a str {
    if label.len() <= width && label.bytes().all(|b| b == b' ' || glyph(b) != [0; 5]) {
        label
    } else {
        key
    }
}

fn y_ticks(low: f64, high: f64, ticks: i32) -> (f64, f64, impl Iterator<Item = (f64, String)>) {
    let high = if high == low { 1. } else { high };
    let raw = (high - low) / f64::from(ticks);
    let factor = 1. - 8. * f64::EPSILON;
    let decade = 10.0_f64.powf(raw.log10().floor()).max(f64::from_bits(1));
    let step = [decade, 2. * decade, 5. * decade]
        .into_iter()
        .find(|&step| step >= raw * factor)
        .unwrap_or(10. * decade);
    let first = (low / step * factor).floor() as i32;
    let last = (high / step * factor).ceil() as i32;
    let value = move |i| f64::from(i) * step;
    (
        value(first),
        value(last),
        (first..=last).map(value).map(|v| (v, number(v, 1))),
    )
}

fn number(v: f64, extra_decimals: usize) -> String {
    if v == 0. {
        return "0".into();
    }
    if !(0.01..10000.).contains(&v.abs()) {
        return format!("{v:.extra_decimals$e}").replace(".0e", "e");
    }
    format!("{v:.p$}", p = 2 + extra_decimals)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .into()
}

struct Canvas {
    w: i32,
    h: i32,
    pixels: Vec<u8>,
}
impl Canvas {
    fn rect(&mut self, x: i32, y: i32, r: i32, b: i32, color: [u8; 3]) {
        for j in y.max(0)..=b.min(self.h - 1) {
            for i in x.max(0)..=r.min(self.w - 1) {
                let p = ((j * self.w + i) * 4) as usize;
                self.pixels[p..p + 3].copy_from_slice(&color);
            }
        }
    }
    fn line(&mut self, a: i32, b: i32, x: i32, y: i32, color: [u8; 3]) {
        let steps = (x - a).abs().max((y - b).abs()).max(1);
        for i in 0..=steps {
            let (u, v) = (a + (x - a) * i / steps, b + (y - b) * i / steps);
            self.rect(u - 1, v - 1, u + 1, v + 1, color);
        }
    }
    fn pie(&mut self, values: &[Option<f64>]) {
        let total: f64 = values.iter().flatten().sum();
        let mut sum = 0.;
        let ends = values
            .iter()
            .map(|v| {
                sum += v.unwrap_or_default();
                sum / total
            })
            .collect::<Vec<_>>();
        let (cx, cy) = (self.w / 2, self.h / 2);
        let r = cx.min(cy) - 18;
        for y in -r..=r {
            for x in -r..=r {
                if x * x + y * y <= r * r {
                    let fraction =
                        (f64::from(x).atan2(-f64::from(y)) / std::f64::consts::TAU).rem_euclid(1.);
                    let index = ends.partition_point(|&end| end <= fraction);
                    self.rect(
                        cx + x,
                        cy + y,
                        cx + x,
                        cy + y,
                        PALETTE[index.min(ends.len() - 1) % PALETTE.len()].0,
                    );
                }
            }
        }
        let divided = values.iter().flatten().filter(|&&v| v > 0.).take(2).count() == 2;
        let mut start = 0.;
        for (i, end) in ends.into_iter().enumerate() {
            if end > start {
                let radians = start * std::f64::consts::TAU;
                if divided && (end - start) * std::f64::consts::TAU * f64::from(r) > 6. {
                    self.line(
                        cx,
                        cy,
                        cx + (radians.sin() * f64::from(r)).round() as i32,
                        cy - (radians.cos() * f64::from(r)).round() as i32,
                        [18, 26, 41],
                    );
                }
                let middle = (start + end) * std::f64::consts::PI;
                let label = (i + 1).to_string();
                let distance = 0.72 * f64::from(r);
                if (end - start) * std::f64::consts::TAU * distance
                    >= (label.len() * 12 + 12) as f64
                {
                    self.text(
                        cx + (middle.sin() * distance) as i32 - label.len() as i32 * 6,
                        cy - (middle.cos() * distance) as i32 - 7,
                        &label,
                        2,
                        false,
                        [18, 26, 41],
                    );
                }
            }
            start = end;
        }
    }

    fn area(&mut self, (a, b): (i32, i32), (x, y): (i32, i32), zero: i32, color: [u8; 3]) {
        for i in a..x {
            let v = b + (y - b) * (i - a) / (x - a);
            for j in v.min(zero)..=v.max(zero) {
                self.blend(i, j, color, 1);
            }
        }
    }

    fn blend(&mut self, x: i32, y: i32, color: [u8; 3], coverage: u16) {
        if x < 0 || x >= self.w || y < 0 || y >= self.h || coverage == 0 {
            return;
        }
        let p = ((y * self.w + x) * 4) as usize;
        for (pixel, ink) in self.pixels[p..p + 3].iter_mut().zip(color) {
            *pixel = ((u16::from(*pixel) * (4 - coverage) + u16::from(ink) * coverage) / 4) as u8;
        }
    }

    fn text(&mut self, mut x: i32, y: i32, s: &str, size: i32, end: bool, color: [u8; 3]) {
        if end {
            x -= s.len().min(9) as i32 * 6 * size;
        }
        for ch in s.bytes().take(9) {
            let bits = glyph(ch);
            let dot = |a: i32, b: i32| {
                f64::from(u8::from(
                    (0..5).contains(&a) && (0..7).contains(&b) && bits[a as usize] & (1 << b) != 0,
                ))
            };
            for j in 0..7 * size {
                for i in 0..5 * size {
                    let mut coverage = 0;
                    for dy in [0.25, 0.75] {
                        for dx in [0.25, 0.75] {
                            let u = (f64::from(i) + dx) / f64::from(size) - 0.5;
                            let v = (f64::from(j) + dy) / f64::from(size) - 0.5;
                            let (a, b) = (u.floor() as i32, v.floor() as i32);
                            let (t, s) = (u - f64::from(a), v - f64::from(b));
                            let top = dot(a, b) * (1. - t) + dot(a + 1, b) * t;
                            let bottom = dot(a, b + 1) * (1. - t) + dot(a + 1, b + 1) * t;
                            coverage += u16::from(top * (1. - s) + bottom * s >= 0.5);
                        }
                    }
                    self.blend(x + i, y + j, color, coverage);
                }
            }
            x += 6 * size;
        }
    }
}

fn glyph(ch: u8) -> [u8; 5] {
    match ch {
        b'a' => [32, 84, 84, 84, 120],
        b'b' => [127, 72, 68, 68, 56],
        b'c' => [56, 68, 68, 68, 32],
        b'd' => [56, 68, 68, 72, 127],
        b'e' => [56, 84, 84, 84, 24],
        b'f' => [8, 126, 9, 1, 2],
        b'g' => [12, 82, 82, 82, 62],
        b'h' => [127, 8, 4, 4, 120],
        b'i' => [0, 68, 125, 64, 0],
        b'j' => [32, 64, 68, 61, 0],
        b'k' => [127, 16, 40, 68, 0],
        b'l' => [0, 65, 127, 64, 0],
        b'm' => [124, 4, 24, 4, 120],
        b'n' => [124, 8, 4, 4, 120],
        b'o' => [56, 68, 68, 68, 56],
        b'p' => [124, 20, 20, 20, 8],
        b'q' => [8, 20, 20, 24, 124],
        b'r' => [124, 8, 4, 4, 8],
        b's' => [72, 84, 84, 84, 32],
        b't' => [4, 63, 68, 64, 32],
        b'u' => [60, 64, 64, 32, 124],
        b'v' => [28, 32, 64, 32, 28],
        b'w' => [60, 64, 48, 64, 60],
        b'x' => [68, 40, 16, 40, 68],
        b'y' => [12, 80, 80, 80, 60],
        b'z' => [68, 100, 84, 76, 68],
        b'0' => [62, 81, 73, 69, 62],
        b'1' => [0, 66, 127, 64, 0],
        b'2' => [98, 81, 73, 73, 70],
        b'3' => [34, 65, 73, 73, 54],
        b'4' => [24, 20, 18, 127, 16],
        b'5' => [39, 69, 69, 69, 57],
        b'6' => [62, 73, 73, 73, 50],
        b'7' => [1, 113, 9, 5, 3],
        b'8' => [54, 73, 73, 73, 54],
        b'9' => [6, 73, 73, 41, 30],
        b'A' => [126, 9, 9, 9, 126],
        b'B' => [127, 73, 73, 73, 54],
        b'C' => [62, 65, 65, 65, 34],
        b'D' => [127, 65, 65, 34, 28],
        b'E' => [127, 73, 73, 73, 65],
        b'F' => [127, 9, 9, 9, 1],
        b'G' => [62, 65, 73, 73, 122],
        b'H' => [127, 8, 8, 8, 127],
        b'I' => [0, 65, 127, 65, 0],
        b'J' => [32, 64, 65, 63, 1],
        b'K' => [127, 8, 20, 34, 65],
        b'L' => [127, 64, 64, 64, 64],
        b'M' => [127, 2, 12, 2, 127],
        b'N' => [127, 4, 8, 16, 127],
        b'O' => [62, 65, 65, 65, 62],
        b'P' => [127, 9, 9, 9, 6],
        b'Q' => [62, 65, 81, 33, 94],
        b'R' => [127, 9, 25, 41, 70],
        b'S' => [38, 73, 73, 73, 50],
        b'T' => [1, 1, 127, 1, 1],
        b'U' => [63, 64, 64, 64, 63],
        b'V' => [31, 32, 64, 32, 31],
        b'W' => [127, 32, 24, 32, 127],
        b'X' => [99, 20, 8, 20, 99],
        b'Y' => [7, 8, 112, 8, 7],
        b'Z' => [97, 81, 73, 69, 67],
        b'.' => [0, 96, 96, 0, 0],
        b'-' => [8; 5],
        b'%' => [35, 19, 8, 100, 98],
        b'/' => [32, 16, 8, 4, 2],
        b'+' => [8, 8, 62, 8, 8],
        b':' => [0, 54, 54, 0, 0],
        _ => [0; 5],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_chart(kind: &str, values: Value) -> Value {
        serde_json::json!({
            "kind":kind, "width":320, "height":200, "unit":"ms",
            "series":[{"name":"Sample","values":values}]
        })
    }

    fn canvas() -> Canvas {
        Canvas {
            w: 320,
            h: 200,
            pixels: [18, 26, 41, 255].repeat(320 * 200),
        }
    }

    fn pixel(c: &Canvas, x: i32, y: i32) -> &[u8] {
        let p = ((y * c.w + x) * 4) as usize;
        &c.pixels[p..p + 3]
    }

    #[test]
    fn pie_and_area_render_palette_and_preserve_gaps() {
        let mut input = test_chart("pie", serde_json::json!([1, 3, null, 0, 2, 0, 4]));
        input["labels"] = serde_json::json!(["A", "B", "C", "D", "E", "F", "G"]);
        let pie = Chart::parse(&input).unwrap();
        assert!(pie.caption().contains("🟦 7. G: 4"));
        assert!(pie.caption().contains("🟩 3. C: –"));
        let mut c = canvas();
        c.pie(&pie.series[0].values);
        assert_eq!(pixel(&c, 190, 100), PALETTE[1].0);
        assert_eq!(pixel(&c, 160, 130), PALETTE[4].0);
        assert_eq!(pixel(&c, 130, 100), PALETTE[0].0);
        assert_eq!(pixel(&c, 0, 0), [18, 26, 41]);
        assert_eq!(&pie.png().unwrap()[..8], b"\x89PNG\r\n\x1a\n");
        for invalid in [
            serde_json::json!([-1, 2]),
            serde_json::json!([0, null]),
            serde_json::json!([null, null]),
        ] {
            assert!(Chart::parse(&test_chart("pie", invalid)).is_err());
        }
        let area =
            Chart::parse(&test_chart("area", serde_json::json!([8, 8, null, -8, -8]))).unwrap();
        c = canvas();
        area.plot(&mut c);
        let tint = [32, 59, 94];
        assert_eq!(pixel(&c, 128, 70), tint);
        assert_eq!(pixel(&c, 244, 130), tint);
        assert_eq!(pixel(&c, 187, 70), [18, 26, 41]);
        assert_eq!(&area.png().unwrap()[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn chart_legends_and_axis_labels_fit_the_plot() {
        let mut input = test_chart("line", serde_json::json!([1, 2]));
        let single = Chart::parse(&input).unwrap();
        assert_eq!(single.caption(), "🟦 Sample");
        let mut c = canvas();
        single.plot(&mut c);
        assert!(
            c.pixels[..(c.w * 21 * 4) as usize]
                .chunks_exact(4)
                .all(|p| p == [18, 26, 41, 255])
        );
        input["series"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"name":"Other","values":[1,2]}));
        let multi = Chart::parse(&input).unwrap();
        assert_eq!(multi.caption(), "🟦 S1 Sample · 🟧 S2 Other\nms");
        input["xLabel"] = serde_json::json!("Time");
        input["yLabel"] = serde_json::json!("Size");
        let labeled = Chart::parse(&input).unwrap();
        assert_eq!(
            labeled.caption(),
            "🟦 S1 Sample · 🟧 S2 Other\nms\nX: Time\nY: Size"
        );
        c = canvas();
        labeled.plot(&mut c);
        assert!((7..21).any(|j| (6..54).any(|i| pixel(&c, i, j) != [18, 26, 41])));
        assert!((184..200).any(|j| (160..214).any(|i| pixel(&c, i, j) != [18, 26, 41])));
        for (label, width, key, expected) in [
            ("기간", 9, "X", "X"),
            ("Long axis title", 6, "Y", "Y"),
            ("", 6, "Y", ""),
            ("Size", 6, "Y", "Size"),
        ] {
            assert_eq!(axis_text(label, width, key), expected);
        }
        input["xLabel"] = serde_json::json!("기간");
        assert!(
            Chart::parse(&input)
                .unwrap()
                .caption()
                .ends_with("X: 기간\nY: Size")
        );
        input["yLabel"] = serde_json::json!("Throughput");
        input["series"].as_array_mut().unwrap().pop();
        c = Canvas {
            w: 640,
            h: 360,
            pixels: [18, 26, 41, 255].repeat(640 * 360),
        };
        Chart::parse(&input).unwrap().plot(&mut c);
        assert!((7..21).any(|j| (6..18).any(|i| pixel(&c, i, j) != [18, 26, 41])));
        assert!((7..21).all(|j| (18..132).all(|i| pixel(&c, i, j) == [18, 26, 41])));
    }

    #[test]
    fn chart_glyphs_have_smooth_edges_and_solid_strokes() {
        for size in [2, 3] {
            let mut c = canvas();
            c.text(10, 10, "0A", size, false, INK);
            let pixels = c
                .pixels
                .chunks_exact(4)
                .map(|p| &p[..3])
                .collect::<Vec<_>>();
            assert!(pixels.iter().any(|&p| p == INK));
            assert!(pixels.iter().any(|&p| p != INK && p != [18, 26, 41]));
        }
    }

    #[test]
    fn vertical_tick_labels_use_aligned_nice_steps() {
        let labels = |low, high, ticks| {
            y_ticks(low, high, ticks)
                .2
                .map(|(_, label)| label)
                .collect::<Vec<_>>()
        };
        for ticks in [4, 5] {
            assert_eq!(labels(0., 80., ticks), ["0", "20", "40", "60", "80"]);
            assert_eq!(labels(0., 130., ticks), ["0", "50", "100", "150"]);
        }
        assert_eq!(labels(-31., 76., 5), ["-50", "0", "50", "100"]);
        let (low, high, _) = y_ticks(-1., 10_000_000_001., 5);
        assert_eq!((low, high), (-5_000_000_000., 15_000_000_000.));
        assert_eq!(
            labels(0., 0.025, 5),
            ["0", "5e-3", "0.01", "0.015", "0.02", "0.025"]
        );
        let total = [76.4, 12.9, 10.7].into_iter().fold(0., |sum, v| sum + v);
        assert_eq!(labels(0., total, 5), ["0", "20", "40", "60", "80", "100"]);
        assert_eq!(labels(-total, 0., 4), ["-100", "-50", "0"]);
        assert_eq!(labels(0., 0., 5), ["0", "0.2", "0.4", "0.6", "0.8", "1"]);
    }
}
