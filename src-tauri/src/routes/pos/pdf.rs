//! 80mm thermal receipt PDF (port of legacy pdfkit layout). Pure Rust, built-in Helvetica fonts only.
use printpdf::{BuiltinFont, Color, IndirectFontRef, Line, LineDashPattern, Mm, PdfDocument, Point, Rgb};

pub struct ReceiptItem {
    pub name: String,
    pub qty: f64,
    pub price: f64,
    pub discount: f64,
    pub line_total: f64,
    pub batch_number: String,
}

pub struct Receipt {
    pub store_name: String,
    pub address: String,
    pub phone: String,
    pub currency: String,
    pub invoice_no: String,
    pub date: String,
    pub customer: Option<String>,
    pub items: Vec<ReceiptItem>,
    pub subtotal: f64,
    pub discount: f64,
    pub tax: f64,
    pub total: f64,
    pub payment_method: String,
}

// Adobe Helvetica / Helvetica-Bold widths for ASCII 32..=126 (1000 units per em).
const REG: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
const BOLD: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611,
    975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556,
    333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
];

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
    Right,
}

enum Op {
    Text { s: String, size: f32, bold: bool, gray: f32, x: f32, baseline: f32 },
    Line { y: f32, weight: f32, gray: f32, dashed: bool },
}

fn text_width(s: &str, size: f32, bold: bool) -> f32 {
    let t = if bold { &BOLD } else { &REG };
    s.bytes().map(|b| t[(b.clamp(32, 126) - 32) as usize] as f32).sum::<f32>() * size / 1000.0
}

/// Standard Helvetica has no glyphs outside Latin-1 (e.g. the rupee sign): map common symbols, drop the rest.
fn ascii(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{20B9}' => "Rs.".to_string(),
            '\u{20AC}' => "EUR ".to_string(),
            '\u{00A3}' => "GBP ".to_string(),
            c if c.is_ascii() && !c.is_ascii_control() => c.to_string(),
            _ => "?".to_string(),
        })
        .collect()
}

fn symbol(currency: &str) -> String {
    let c = if currency.is_empty() { "USD" } else { currency };
    match c.to_uppercase().as_str() {
        "USD" => "$".into(),
        "INR" => "\u{20B9}".into(),
        "EUR" => "\u{20AC}".into(),
        "GBP" => "\u{00A3}".into(),
        "CAD" => "CA$".into(),
        "AUD" => "A$".into(),
        _ => c.to_string(),
    }
}

struct Layout {
    ops: Vec<Op>,
}

impl Layout {
    /// One text line with its top at `y` (pdfkit convention); line height is 1.156 x size.
    fn text(&mut self, s: &str, x: f32, y: f32, w: f32, size: f32, bold: bool, gray: f32, align: Align) {
        let mut s = ascii(s);
        // Long names/addresses must not run off the 80mm page (money columns are right-aligned and left alone)
        if align != Align::Right {
            while text_width(&s, size, bold) > w && s.pop().is_some() {}
        }
        let tw = text_width(&s, size, bold);
        let x = match align {
            Align::Left => x,
            Align::Center => x + (w - tw) / 2.0,
            Align::Right => x + w - tw,
        };
        self.ops.push(Op::Text { s, size, bold, gray, x, baseline: y + size * 0.93 });
    }
    fn line(&mut self, y: f32, weight: f32, gray: f32, dashed: bool) {
        self.ops.push(Op::Line { y, weight, gray, dashed });
    }
}

const X: f32 = 8.0;
const W: f32 = 210.0;
fn lh(size: f32) -> f32 {
    size * 1.156
}

pub fn render(r: &Receipt) -> Result<Vec<u8>, String> {
    let sym = symbol(&r.currency);
    let money = |v: f64| format!("{sym}{v:.2}");
    let mut l = Layout { ops: Vec::new() };

    // 1. header
    let mut y = 10.0;
    l.text(&r.store_name.to_uppercase(), X, y, W, 10.0, true, 0.0, Align::Center);
    y += lh(10.0);
    let phone = if r.phone.is_empty() { String::new() } else { format!("Ph: {}", r.phone) };
    for t in [&r.address, &phone] {
        if !t.is_empty() {
            l.text(t, X, y, W, 7.0, false, 0.27, Align::Center);
            y += lh(7.0);
        }
    }
    y += 0.3 * lh(7.0);
    l.line(y, 1.0, 0.0, false);
    y += 0.4 * lh(7.0);

    // 2. meta
    l.text(&format!("INV #: {}", r.invoice_no), X, y, W, 7.0, false, 0.0, Align::Left);
    y += lh(7.0);
    l.text(&format!("DATE : {}", r.date), X, y, W, 7.0, false, 0.0, Align::Left);
    y += lh(7.0);
    if let Some(c) = &r.customer {
        l.text(&format!("CUST : {c}"), X, y, W, 7.0, false, 0.0, Align::Left);
        y += lh(7.0);
    }
    y += 0.3 * lh(7.0);
    l.line(y, 0.5, 0.33, true);
    y += 0.4 * lh(7.0);

    // 3. table header
    let mut ty = y;
    l.text("ITEM", X, ty, 108.0, 7.0, true, 0.0, Align::Left);
    l.text("QTY", X + 110.0, ty, 22.0, 7.0, true, 0.0, Align::Center);
    l.text("PRICE", X + 134.0, ty, 32.0, 7.0, true, 0.0, Align::Right);
    l.text("TOTAL", X + 168.0, ty, 42.0, 7.0, true, 0.0, Align::Right);
    ty += 10.0;
    l.line(ty, 0.5, 0.0, false);
    ty += 4.0;

    // 4. items
    for it in &r.items {
        let name: String = it.name.chars().take(22).collect();
        l.text(&name, X, ty, 108.0, 7.0, true, 0.0, Align::Left);
        l.text(&it.qty.to_string(), X + 110.0, ty, 22.0, 7.0, false, 0.0, Align::Center);
        l.text(&money(it.price), X + 134.0, ty, 32.0, 7.0, false, 0.0, Align::Right);
        l.text(&money(it.line_total), X + 168.0, ty, 42.0, 7.0, false, 0.0, Align::Right);
        ty += 10.0;
        if !it.batch_number.is_empty() {
            let off = if it.discount > 0.0 { format!(" ({}% off)", it.discount) } else { String::new() };
            l.text(&format!("Batch: #{}{off}", it.batch_number), X + 4.0, ty, W, 6.0, false, 0.33, Align::Left);
            ty += 8.0;
        }
    }
    y = ty + 2.0;
    l.line(y, 0.5, 0.33, true);
    y += 0.4 * lh(7.0);

    // 5. totals
    let row = |l: &mut Layout, label: &str, val: String, y: f32| {
        l.text(label, X + 90.0, y, 55.0, 7.0, false, 0.0, Align::Left);
        l.text(&val, X + 148.0, y, 60.0, 7.0, false, 0.0, Align::Right);
    };
    let mut sy = y;
    row(&mut l, "Subtotal:", money(r.subtotal), sy);
    if r.discount > 0.0 {
        sy += 10.0;
        row(&mut l, "Discount:", format!("-{}", money(r.discount)), sy);
    }
    sy += 10.0;
    row(&mut l, "Tax:", money(r.tax), sy);
    sy += 12.0;
    l.line(sy, 1.0, 0.0, false);
    sy += 4.0;
    l.text("NET TOTAL:", X + 80.0, sy, 65.0, 9.0, true, 0.0, Align::Left);
    l.text(&money(r.total), X + 148.0, sy, 60.0, 9.0, true, 0.0, Align::Right);
    sy += 13.0;
    l.line(sy, 0.5, 0.0, false);
    sy += 4.0;

    // 6. payment badge + 7. footer
    l.text(&format!("PAID VIA {}", r.payment_method), X, sy, W, 7.0, true, 0.0, Align::Center);
    let mut fy = sy + lh(7.0) + 1.5 * lh(7.0);
    l.text("Thank you for shopping with us!", X, fy, W, 7.0, false, 0.2, Align::Center);
    fy += lh(7.0) + 2.0;
    l.text("Please keep receipt for any returns or exchanges.", X, fy, W, 6.0, false, 0.47, Align::Center);
    fy += lh(6.0) + 3.0;
    l.text("Powered by Medishelf POS", X, fy, W, 5.0, false, 0.67, Align::Center);
    fy += lh(5.0);

    // Same height rule as the legacy receipt, grown if the content needs more room.
    let legacy = 160.0 + r.items.len() as f32 * 20.0 + if r.customer.is_some() { 15.0 } else { 0.0 } + if r.discount > 0.0 { 12.0 } else { 0.0 };
    let height = 320f32.max(legacy).max(fy + 8.0);

    let mm = |pt: f32| Mm(pt * 25.4 / 72.0);
    let (doc, page, layer) = PdfDocument::new("Receipt", mm(226.0), mm(height), "Receipt");
    let layer = doc.get_page(page).get_layer(layer);
    let reg: IndirectFontRef = doc.add_builtin_font(BuiltinFont::Helvetica).map_err(|e| e.to_string())?;
    let bold: IndirectFontRef = doc.add_builtin_font(BuiltinFont::HelveticaBold).map_err(|e| e.to_string())?;
    let gray = |g: f32| Color::Rgb(Rgb::new(g, g, g, None));
    for op in &l.ops {
        match op {
            Op::Text { s, size, bold: b, gray: g, x, baseline } => {
                layer.set_fill_color(gray(*g));
                layer.use_text(s.as_str(), *size, mm(*x), mm(height - baseline), if *b { &bold } else { &reg });
            }
            Op::Line { y, weight, gray: g, dashed } => {
                layer.set_outline_color(gray(*g));
                layer.set_outline_thickness(*weight);
                layer.set_line_dash_pattern(if *dashed {
                    LineDashPattern { dash_1: Some(3), gap_1: Some(2), ..Default::default() }
                } else {
                    LineDashPattern::default()
                });
                layer.add_line(Line { points: vec![(Point::new(mm(X), mm(height - y)), false), (Point::new(mm(X + W), mm(height - y)), false)], is_closed: false });
            }
        }
    }
    doc.save_to_bytes().map_err(|e| e.to_string())
}
