//! ANSI SGR colors (16/256/RGB colors, bold, dim) → egui text layout.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId};
use std::borrow::Cow;

// One Dark-style colors for the black terminal background.
pub const COLORS: [Color32; 8] = [
    Color32::from_rgb(0x5c, 0x63, 0x70),
    Color32::from_rgb(0xe0, 0x6c, 0x75),
    Color32::from_rgb(0x98, 0xc3, 0x79),
    Color32::from_rgb(0xe5, 0xc0, 0x7b),
    Color32::from_rgb(0x61, 0xaf, 0xef),
    Color32::from_rgb(0xc6, 0x78, 0xdd),
    Color32::from_rgb(0x56, 0xb6, 0xc2),
    Color32::from_rgb(0xdc, 0xdf, 0xe4),
];
pub const BRIGHT: [Color32; 8] = [
    Color32::from_rgb(0x7f, 0x84, 0x8e),
    Color32::from_rgb(0xf4, 0x84, 0x8c),
    Color32::from_rgb(0xb5, 0xdc, 0x96),
    Color32::from_rgb(0xf2, 0xd2, 0x96),
    Color32::from_rgb(0x82, 0xc4, 0xf8),
    Color32::from_rgb(0xd9, 0x96, 0xea),
    Color32::from_rgb(0x7c, 0xcc, 0xd6),
    Color32::WHITE,
];

/// xterm 256-color palette entry, using the console's own palette for 0..16.
pub fn color_256(idx: u8) -> Color32 {
    match idx {
        0..8 => COLORS[idx as usize],
        8..16 => BRIGHT[idx as usize - 8],
        16..232 => {
            let i = idx - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color32::from_rgb(level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        i => {
            let v = 8 + (i - 232) * 10;
            Color32::from_rgb(v, v, v)
        }
    }
}

/// Remove ANSI CSI escape sequences without allocating when none are present.
pub fn strip(line: &str) -> Cow<'_, str> {
    if !line.contains('\x1b') {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find('\x1b') {
        out.push_str(&rest[..start]);
        let seq = &rest[start..];
        let Some(body) = seq.strip_prefix("\x1b[") else {
            rest = &seq[1..];
            continue;
        };
        let Some(end) = body.find(|c: char| c.is_ascii_alphabetic()) else {
            rest = "";
            break;
        };
        rest = &body[end + 1..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Case-insensitive substring match against `line` with ANSI escapes stripped.
/// `needle_lower` must already be lowercased.
pub fn matches_filter(line: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let plain = strip(line);
    if needle_lower.is_ascii() {
        let needle = needle_lower.as_bytes();
        plain.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
    } else {
        plain.to_lowercase().contains(needle_lower)
    }
}

pub fn layout(line: &str, base: Color32, font: FontId) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut color = base;
    let mut bold = false;
    let mut dim = false;
    let push = |job: &mut LayoutJob, text: &str, color: Color32, bold: bool, dim: bool| {
        if text.is_empty() {
            return;
        }
        let mut c = if bold && color == base { Color32::WHITE } else { color };
        if dim {
            c = c.gamma_multiply(0.65);
        }
        job.append(text, 0.0, TextFormat { font_id: font.clone(), color: c, ..Default::default() });
    };

    let mut rest = line;
    while let Some(start) = rest.find('\x1b') {
        push(&mut job, &rest[..start], color, bold, dim);
        let seq = &rest[start..];
        // CSI: ESC [ params final-byte
        let Some(body) = seq.strip_prefix("\x1b[") else {
            rest = &seq[1..];
            continue;
        };
        let Some(end) = body.find(|c: char| c.is_ascii_alphabetic()) else {
            rest = "";
            break;
        };
        if &body[end..end + 1] == "m" {
            let params = &body[..end];
            if params.is_empty() {
                (color, bold, dim) = (base, false, false);
            } else {
                let mut codes = params.split(';').filter_map(|p| p.parse::<u32>().ok());
                while let Some(c) = codes.next() {
                    match c {
                        0 => (color, bold, dim) = (base, false, false),
                        1 => bold = true,
                        2 => dim = true,
                        22 => (bold, dim) = (false, false),
                        39 => color = base,
                        30..=37 => color = COLORS[(c - 30) as usize],
                        90..=97 => color = BRIGHT[(c - 90) as usize],
                        38 => match codes.next() {
                            Some(5) => {
                                if let Some(idx) = codes.next().and_then(|n| u8::try_from(n).ok()) {
                                    color = color_256(idx);
                                }
                            }
                            Some(2) => {
                                if let (Some(r), Some(g), Some(b)) = (
                                    codes.next().and_then(|n| u8::try_from(n).ok()),
                                    codes.next().and_then(|n| u8::try_from(n).ok()),
                                    codes.next().and_then(|n| u8::try_from(n).ok()),
                                ) {
                                    color = Color32::from_rgb(r, g, b);
                                }
                            }
                            _ => {}
                        },
                        // Consume extended background parameters so they aren't misread as SGR codes.
                        48 => match codes.next() {
                            Some(5) => {
                                let _ = codes.next();
                            }
                            Some(2) => {
                                let _ = (codes.next(), codes.next(), codes.next());
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
            }
        }
        rest = &body[end + 1..];
    }
    push(&mut job, rest, color, bold, dim);
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_codes() {
        let job = layout("\x1b[32mok\x1b[0m done \x1b[2K", Color32::GRAY, FontId::monospace(12.0));
        assert_eq!(job.text, "ok done ");
        assert_eq!(job.sections[0].format.color, COLORS[2]);
        assert_eq!(strip("\x1b[32mok\x1b[0m done \x1b[2K"), "ok done ");
        assert!(matches!(strip("plain"), Cow::Borrowed("plain")));
    }

    #[test]
    fn extended_colors_do_not_bleed_into_basic_sgr() {
        let job =
            layout("\x1b[48;5;32mbg\x1b[0m \x1b[38;2;10;20;30mrgb\x1b[0m", Color32::GRAY, FontId::monospace(12.0));
        assert_eq!(job.text, "bg rgb");
        // `32` inside `48;5;32` is a background index, not foreground green, so "bg" and " " share GRAY.
        assert_eq!(job.sections.len(), 2);
        assert_eq!(job.sections[0].format.color, Color32::GRAY);
        assert_eq!(job.sections[1].format.color, Color32::from_rgb(10, 20, 30));
    }

    #[test]
    fn filter_ignores_ansi_escapes() {
        assert!(!matches_filter("\x1b[32mok\x1b[0m", "32"));
        assert!(matches_filter("\x1b[32mDeploy OK\x1b[0m", "deploy ok"));
    }
}
