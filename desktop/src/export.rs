//! SVG → PNG 导出：复刻 Web 版 export.js + svgForeignObjectToText.js。
//! mermaid 11.x 把节点文字放进 <foreignObject><div>，resvg 不解析 XHTML 子树，
//! 因此先把 FO 扁平化为原生 <text>/<tspan>，再交给 resvg（内嵌思源黑体）栅格化。

use crate::logger;
use regex::Regex;
use resvg::usvg::{fontdb, Options, Tree};
use rust_embed::RustEmbed;
use std::sync::{Arc, OnceLock};

const FONT_FAMILY: &str = "Source Han Sans SC";

#[derive(RustEmbed)]
#[folder = "../web/assets/fonts"]
struct FontAssets;

fn font_data() -> Option<&'static [u8]> {
    static FONT: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    FONT.get_or_init(|| {
        FontAssets::get("SourceHanSansSC-Regular.otf").map(|f| f.data.to_vec())
    })
    .as_deref()
}

fn attr_of(tag: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"(?i)\b{}\s*=\s*"([^"]*)""#, regex::escape(name))).ok()?;
    re.captures(tag).map(|c| c[1].to_string())
}

fn decode_entities(s: &str) -> String {
    let mut out = s
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");
    let dec = Regex::new(r"&#(\d+);").unwrap();
    out = dec
        .replace_all(&out, |c: &regex::Captures| {
            c[1]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .map(|ch| ch.to_string())
                .unwrap_or_default()
        })
        .into_owned();
    let hex = Regex::new(r"&#x([0-9a-fA-F]+);").unwrap();
    hex.replace_all(&out, |c: &regex::Captures| {
        u32::from_str_radix(&c[1], 16)
            .ok()
            .and_then(char::from_u32)
            .map(|ch| ch.to_string())
            .unwrap_or_default()
    })
    .into_owned()
}

fn css_get(style: &str, prop: &str) -> Option<String> {
    let re = Regex::new(&format!(r"(?i)(^|[\s;]){}\s*:\s*([^;]+)", regex::escape(prop))).ok()?;
    re.captures(style).map(|c| c[2].trim().to_string())
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn round2(n: f64) -> f64 {
    (n * 100.0).round() / 100.0
}

fn parse_leading_f64(s: &str) -> Option<f64> {
    let re = Regex::new(r"-?\d+(?:\.\d+)?").ok()?;
    re.find(s).and_then(|m| m.as_str().parse::<f64>().ok())
}

fn strip_inline_tags(line: &str) -> String {
    let br = Regex::new(r"(?i)<br\s*/?>").unwrap();
    let s = br.replace_all(line, "\n").into_owned();
    let tags = Regex::new(r"</?[a-zA-Z][^>]*>").unwrap();
    tags.replace_all(&s, "").into_owned()
}

fn extract_lines(inner: &str) -> Vec<String> {
    let mut body = inner.to_string();
    let div_re = Regex::new(r"(?is)^\s*<div\b[^>]*>([\s\S]*)</div>\s*$").unwrap();
    if let Some(c) = div_re.captures(&body) {
        body = c[1].to_string();
    }

    let p_re = Regex::new(r"(?is)<p\b[^>]*>([\s\S]*?)</p>").unwrap();
    let p_matches: Vec<String> = p_re
        .captures_iter(&body)
        .map(|c| c[1].to_string())
        .collect();
    if !p_matches.is_empty() {
        let mut lines = Vec::new();
        for m in p_matches {
            let stripped = strip_inline_tags(&m);
            for part in stripped.split('\n') {
                let line = decode_entities(part).trim().to_string();
                if !line.is_empty() {
                    lines.push(line);
                }
            }
        }
        return lines;
    }

    let br_split: Vec<String> = decode_entities(&strip_inline_tags(&body))
        .split('\n')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if br_split.len() > 1 {
        return br_split;
    }

    let single = decode_entities(&strip_inline_tags(&body)).trim().to_string();
    if single.is_empty() {
        Vec::new()
    } else {
        vec![single]
    }
}

struct StyleSource {
    style: Option<String>,
}

fn collect_style_sources(inner: &str) -> Vec<StyleSource> {
    let tag_re = Regex::new(r"(?i)<(div|p)\b([^>]*)>").unwrap();
    let style_re = Regex::new(r#"(?i)\bstyle\s*=\s*"([^"]*)""#).unwrap();
    tag_re
        .captures_iter(inner)
        .map(|c| {
            let attrs = &c[2];
            let style = style_re
                .captures(attrs)
                .map(|m| decode_entities(&m[1]));
            StyleSource { style }
        })
        .collect()
}

fn pick_text_style(sources: &[StyleSource]) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    for s in sources {
        let Some(style) = s.style.as_deref() else {
            continue;
        };
        let ff = css_get(style, "font-family");
        let fs = css_get(style, "font-size");
        let fw = css_get(style, "font-weight");
        let c = css_get(style, "color");
        if ff.is_some() || fs.is_some() || fw.is_some() || c.is_some() {
            return (ff, fs, fw, c);
        }
    }
    (None, None, None, None)
}

fn root_svg_attrs(svg: &str) -> String {
    let re = Regex::new(r"(?i)<svg\b([^>]*)>").unwrap();
    re.captures(svg)
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}

pub fn convert_foreign_object_to_text(svg: &str) -> String {
    if svg.is_empty() || !Regex::new(r"(?i)<foreignObject\b").unwrap().is_match(svg) {
        return svg.to_string();
    }

    let svg_attrs = root_svg_attrs(svg);
    let root_font_family = attr_of(&svg_attrs, "font-family");
    let root_font_size = attr_of(&svg_attrs, "font-size");
    let root_fill = attr_of(&svg_attrs, "fill").or_else(|| attr_of(&svg_attrs, "color"));

    let fo_re = Regex::new(r"(?i)<foreignObject\b([^>]*)>([\s\S]*?)</foreignObject>").unwrap();
    fo_re
        .replace_all(svg, |caps: &regex::Captures| {
            let attrs = &caps[1];
            let inner = &caps[2];
            let x = parse_leading_f64(&attr_of(attrs, "x").unwrap_or_else(|| "0".into())).unwrap_or(0.0);
            let y = parse_leading_f64(&attr_of(attrs, "y").unwrap_or_else(|| "0".into())).unwrap_or(0.0);
            let w = parse_leading_f64(&attr_of(attrs, "width").unwrap_or_else(|| "0".into())).unwrap_or(0.0);
            let h = parse_leading_f64(&attr_of(attrs, "height").unwrap_or_else(|| "0".into())).unwrap_or(0.0);

            let lines = extract_lines(inner);
            if lines.is_empty() {
                return String::new();
            }

            let sources = collect_style_sources(inner);
            let (picked_ff, picked_fs, picked_fw, picked_color) = pick_text_style(&sources);
            let font_family = picked_ff
                .or(root_font_family.clone())
                .unwrap_or_else(|| "Arial".to_string());
            let font_size = parse_leading_f64(
                &picked_fs
                    .or(root_font_size.clone())
                    .unwrap_or_else(|| "14".to_string()),
            )
            .unwrap_or(14.0);
            let fill = picked_color
                .or(root_fill.clone())
                .unwrap_or_else(|| "#333333".to_string());
            let font_weight = picked_fw.unwrap_or_else(|| "normal".to_string());

            let line_height = (font_size * 1.2).round();
            let total_height = line_height * lines.len() as f64;
            let fo_has_box = w > 0.0 && h > 0.0;

            let (cx, first_baseline_y) = if fo_has_box {
                (
                    round2(x + w / 2.0),
                    round2(y + (h - total_height) / 2.0 + font_size * 0.85),
                )
            } else {
                (0.0, round2(-total_height / 2.0 + font_size * 0.85))
            };

            let text_open = format!(
                "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"{}\" font-size=\"{}\" font-weight=\"{}\" fill=\"{}\">",
                cx,
                first_baseline_y,
                escape_attr(&font_family),
                font_size,
                escape_attr(&font_weight),
                escape_attr(&fill),
            );

            if lines.len() == 1 {
                return format!("{}{}</text>", text_open, escape_text(&lines[0]));
            }

            let mut tspans = String::new();
            for (i, line) in lines.iter().enumerate() {
                let dy = if i == 0 { "0".to_string() } else { line_height.to_string() };
                tspans.push_str(&format!(
                    "<tspan x=\"{}\" dy=\"{}\">{}</tspan>",
                    cx,
                    dy,
                    escape_text(line)
                ));
            }
            format!("{}{}</text>", text_open, tspans)
        })
        .into_owned()
}

fn normalize_font_family(svg: &str) -> String {
    let attr_re = Regex::new(r#"(?i)font-family\s*=\s*"[^"]*""#).unwrap();
    let s = attr_re
        .replace_all(svg, format!("font-family=\"{}\"", FONT_FAMILY))
        .into_owned();
    let css_re = Regex::new(r#"(?i)font-family\s*:\s*[^;"'}]+"#).unwrap();
    css_re
        .replace_all(&s, format!("font-family: {}", FONT_FAMILY))
        .into_owned()
}

pub fn extract_svg_dimensions(svg: &str) -> (f64, f64) {
    let vb = Regex::new(r#"viewBox\s*=\s*"([\d.\-eE]+)\s+([\d.\-eE]+)\s+([\d.]+)\s+([\d.]+)""#).unwrap();
    if let Some(c) = vb.captures(svg) {
        return (c[3].parse().unwrap_or(800.0), c[4].parse().unwrap_or(600.0));
    }
    let tag_re = Regex::new(r"(?i)<svg[^>]*>").unwrap();
    if let Some(tag) = tag_re.find(svg) {
        let tag = tag.as_str();
        let w = Regex::new(r#"width\s*=\s*"([\d.]+)"#).unwrap();
        let h = Regex::new(r#"height\s*=\s*"([\d.]+)"#).unwrap();
        if let (Some(wm), Some(hm)) = (w.captures(tag), h.captures(tag)) {
            return (
                wm[1].parse().unwrap_or(800.0),
                hm[1].parse().unwrap_or(600.0),
            );
        }
    }
    (800.0, 600.0)
}

pub fn parse_background_color(bg_type: &str) -> &'static str {
    match bg_type {
        "dark" => "#1e1e36",
        "light" => "#ffffff",
        "transparent" => "transparent",
        _ => "#1e1e36",
    }
}

fn hex_to_color(hex: &str) -> Option<tiny_skia::Color> {
    let hex = hex.trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(tiny_skia::Color::from_rgba8(r, g, b, 255))
}

pub fn svg_to_png(svg: &str, scale: f64, bg_color: &str) -> Result<Vec<u8>, String> {
    if svg.is_empty() {
        return Err("Invalid SVG string".to_string());
    }
    let font = font_data().ok_or_else(|| "Font asset SourceHanSansSC-Regular.otf missing".to_string())?;

    let (width, height) = extract_svg_dimensions(svg);
    let target_width = (width * scale).round() as i64;
    let target_height = (height * scale).round() as i64;
    if target_width > 8192 || target_height > 8192 {
        return Err(format!(
            "Output dimensions {}x{} exceed 8192px limit (original: {}x{}, scale: {}x). Try a lower scale.",
            target_width, target_height, width, height, scale
        ));
    }
    if target_width <= 0 || target_height <= 0 {
        return Err("Invalid SVG dimensions".to_string());
    }

    let normalized = convert_foreign_object_to_text(&normalize_font_family(svg));

    let mut db = fontdb::Database::new();
    db.load_font_data(font.to_vec());
    db.set_sans_serif_family(FONT_FAMILY);

    let mut options = Options::default();
    options.fontdb = Arc::new(db);
    options.font_family = FONT_FAMILY.to_string();

    let tree = Tree::from_str(&normalized, &options)
        .map_err(|e| format!("Failed to process SVG: {}", e))?;

    let mut pixmap = tiny_skia::Pixmap::new(target_width as u32, target_height as u32)
        .ok_or_else(|| "Failed to allocate PNG pixmap".to_string())?;

    if bg_color != "transparent" {
        if let Some(color) = hex_to_color(bg_color) {
            pixmap.fill(color);
        }
    }

    let tree_size = tree.size();
    let sx = target_width as f32 / tree_size.width();
    let sy = target_height as f32 / tree_size.height();
    let transform = tiny_skia::Transform::from_scale(sx, sy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let png = pixmap
        .encode_png()
        .map_err(|e| format!("PNG encoding failed: {}", e))?;
    logger::debug(&format!(
        "PNG generated successfully: {}x{}, {} bytes",
        target_width,
        target_height,
        png.len()
    ));
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_foreign_object_to_text() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><foreignObject width="0" height="0"><div xmlns="http://www.w3.org/1999/xhtml" style="font-family: &quot;trebuchet ms&quot;, verdana, arial, sans-serif; font-size: 14px;"><p>Hello<br/>World</p></div></foreignObject></svg>"#;
        let out = convert_foreign_object_to_text(svg);
        assert!(out.contains("<text"), "{}", out);
        assert!(out.contains("Hello"), "{}", out);
        assert!(out.contains("World"), "{}", out);
        assert!(!out.contains("foreignObject"), "{}", out);
        assert!(out.contains("font-family=\"&quot;trebuchet ms&quot;, verdana, arial, sans-serif\""), "{}", out);
    }

    #[test]
    fn normalizes_font_family() {
        let svg = r#"<svg font-family="Arial"><text style="font-family: 'Foo Bar'; color:red">x</text></svg>"#;
        let out = normalize_font_family(svg);
        assert!(out.contains(r#"font-family="Source Han Sans SC""#), "{}", out);
        assert!(out.contains("font-family: Source Han Sans SC"), "{}", out);
    }

    #[test]
    fn extracts_dimensions() {
        assert_eq!(extract_svg_dimensions(r#"<svg viewBox="0 0 300.5 200"></svg>"#), (300.5, 200.0));
        assert_eq!(extract_svg_dimensions(r#"<svg width="100" height="50"></svg>"#), (100.0, 50.0));
        assert_eq!(extract_svg_dimensions("<svg></svg>"), (800.0, 600.0));
    }

    #[test]
    fn renders_png() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50"><rect width="100" height="50" fill="#ff0000"/><text x="10" y="30" font-size="16">中文测试</text></svg>"##;
        let png = svg_to_png(svg, 1.0, "#1e1e36").expect("png");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
}
