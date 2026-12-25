//! Display width of terminal text and the units it may be split into.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// A character together with everything drawn onto it, such as combining marks or
/// the rest of an emoji sequence. `start..end` may contain escape sequences.
pub(crate) struct Cluster {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) width: usize,
    pub(crate) space: bool,
}

pub(crate) fn visible_width(text: &str) -> usize {
    return clusters(text)
        .iter()
        .map(|cluster| return cluster.width)
        .sum();
}

pub(crate) fn clusters(text: &str) -> Vec<Cluster> {
    let mut clusters = Vec::new();
    let mut visible = String::new();
    let mut start = 0;
    let mut end = 0;
    let mut position = 0;
    let mut rest = text;

    while let Some(ch) = rest.chars().next() {
        let escape = ch == '\x1b';
        let len = if escape {
            escape_sequence_len(rest)
        } else {
            ch.len_utf8()
        };

        if !escape {
            if !visible.is_empty() && !joins(&visible, ch) {
                clusters.push(measure(&visible, start, end));
                visible.clear();
            }
            if visible.is_empty() {
                start = position;
            }
            visible.push(ch);
            end = position + len;
        }

        position += len;
        rest = rest.get(len..).unwrap_or_default();
    }

    if !visible.is_empty() {
        clusters.push(measure(&visible, start, end));
    }

    return clusters;
}

fn measure(visible: &str, start: usize, end: usize) -> Cluster {
    let width = if visible.starts_with(char::is_control) {
        0
    } else {
        visible.width()
    };

    return Cluster {
        start,
        end,
        width,
        space: visible == " ",
    };
}

fn joins(cluster: &str, ch: char) -> bool {
    let Some(last) = cluster.chars().next_back() else {
        return false;
    };
    if last.is_control() || ch.is_control() {
        return false;
    }

    // Zero width covers non-spacing marks, joiners, variation selectors, tags and
    // Hangul vowel and trailing jamo.
    return ch.width() == Some(0)
        || matches!(ch, '\u{1F3FB}'..='\u{1F3FF}')
        || is_spacing_mark(ch)
        || (last == '\u{200D}' && !ch.is_ascii() && !ch.is_whitespace())
        || (is_regional_indicator(ch)
            && is_regional_indicator(last)
            && cluster
                .chars()
                .filter(|&c| return is_regional_indicator(c))
                .count()
                % 2
                == 1);
}

const fn is_regional_indicator(ch: char) -> bool {
    return matches!(ch, '\u{1F1E6}'..='\u{1F1FF}');
}

// Marks that take a column of their own, which neither `std` nor `unicode-width`
// can tell from letters: general category `Mc` of Unicode 16 (ranges also span
// non-spacing marks and unassigned code points), Thai and Lao SARA AM, and the
// halfwidth kana voicing marks.
const fn is_spacing_mark(ch: char) -> bool {
    return matches!(ch, '\u{903}' | '\u{93B}' | '\u{93E}'..='\u{94F}' | '\u{982}'..='\u{983}' | '\u{9BE}'..='\u{9CC}' | '\u{9D7}' | '\u{A03}' | '\u{A3E}'..='\u{A40}' | '\u{A83}' | '\u{ABE}'..='\u{ACC}' | '\u{B02}'..='\u{B03}' | '\u{B3E}'..='\u{B57}' | '\u{BBE}'..='\u{BCC}' | '\u{BD7}' | '\u{C01}'..='\u{C03}' | '\u{C41}'..='\u{C44}' | '\u{C82}'..='\u{C83}' | '\u{CBE}'..='\u{CD6}' | '\u{CF3}'..='\u{D03}' | '\u{D3E}'..='\u{D4C}' | '\u{D57}' | '\u{D82}'..='\u{D83}' | '\u{DCF}'..='\u{DDF}' | '\u{DF2}'..='\u{DF3}' | '\u{E33}' | '\u{EB3}' | '\u{F3E}'..='\u{F3F}' | '\u{F7F}' | '\u{102B}'..='\u{103C}' | '\u{1056}'..='\u{1057}' | '\u{1062}'..='\u{1064}' | '\u{1067}'..='\u{106D}' | '\u{1083}'..='\u{108C}' | '\u{108F}' | '\u{109A}'..='\u{109C}' | '\u{1715}' | '\u{1734}' | '\u{17B6}'..='\u{17C8}' | '\u{1923}'..='\u{1938}' | '\u{1A19}'..='\u{1A1A}' | '\u{1A55}'..='\u{1A72}' | '\u{1B04}' | '\u{1B35}'..='\u{1B44}' | '\u{1B82}' | '\u{1BA1}'..='\u{1BAA}' | '\u{1BE7}'..='\u{1BF3}' | '\u{1C24}'..='\u{1C35}' | '\u{1CE1}' | '\u{1CF7}' | '\u{302E}'..='\u{302F}' | '\u{A823}'..='\u{A827}' | '\u{A880}'..='\u{A881}' | '\u{A8B4}'..='\u{A8C3}' | '\u{A952}'..='\u{A953}' | '\u{A983}' | '\u{A9B4}'..='\u{A9C0}' | '\u{AA2F}'..='\u{AA34}' | '\u{AA4D}' | '\u{AA7B}'..='\u{AA7D}' | '\u{AAEB}'..='\u{AAEF}' | '\u{AAF5}' | '\u{ABE3}'..='\u{ABEA}' | '\u{ABEC}' | '\u{FF9E}'..='\u{FF9F}' | '\u{11000}'..='\u{11002}' | '\u{11082}' | '\u{110B0}'..='\u{110B8}' | '\u{1112C}' | '\u{11145}'..='\u{11146}' | '\u{11182}' | '\u{111B3}'..='\u{111C0}' | '\u{111CE}' | '\u{1122C}'..='\u{11235}' | '\u{112E0}'..='\u{112E2}' | '\u{11302}'..='\u{11303}' | '\u{1133E}'..='\u{1134D}' | '\u{11357}' | '\u{11362}'..='\u{11363}' | '\u{113B8}'..='\u{113CF}' | '\u{11435}'..='\u{11445}' | '\u{114B0}'..='\u{114C1}' | '\u{115AF}'..='\u{115BE}' | '\u{11630}'..='\u{1163E}' | '\u{116AC}'..='\u{116B6}' | '\u{1171E}'..='\u{11726}' | '\u{1182C}'..='\u{11838}' | '\u{11930}'..='\u{1193D}' | '\u{11940}' | '\u{11942}' | '\u{119D1}'..='\u{119DF}' | '\u{119E4}' | '\u{11A39}' | '\u{11A57}'..='\u{11A58}' | '\u{11A97}' | '\u{11C2F}'..='\u{11C3E}' | '\u{11CA9}'..='\u{11CB4}' | '\u{11D8A}'..='\u{11D96}' | '\u{11EF5}'..='\u{11EF6}' | '\u{11F03}' | '\u{11F34}'..='\u{11F41}' | '\u{1612A}'..='\u{1612C}' | '\u{16F51}'..='\u{16F87}' | '\u{16FF0}'..='\u{16FF1}' | '\u{1D165}'..='\u{1D166}' | '\u{1D16D}'..='\u{1D172}');
}

pub(crate) fn escape_sequence_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let Some(&second) = bytes.get(1) else {
        return 1;
    };

    if second == b'[' {
        let mut index = 2usize;
        while let Some(&byte) = bytes.get(index) {
            if (0x20..=0x3f).contains(&byte) {
                index += 1;
            } else {
                break;
            }
        }
        let Some(&final_byte) = bytes.get(index) else {
            return bytes.len();
        };
        if (0x40..=0x7e).contains(&final_byte) {
            return index + 1;
        }
        return index;
    }

    if second == b']' {
        let mut index = 2usize;
        while let Some(&byte) = bytes.get(index) {
            if byte == 0x07 {
                return index + 1;
            }
            if byte == 0x1b && bytes.get(index + 1) == Some(&b'\\') {
                return index + 2;
            }
            index += 1;
        }
        return bytes.len();
    }

    if matches!(second, b'P' | b'X' | b'^' | b'_') {
        let mut index = 2usize;
        while let Some(&byte) = bytes.get(index) {
            if byte == 0x1b && bytes.get(index + 1) == Some(&b'\\') {
                return index + 2;
            }
            index += 1;
        }
        return bytes.len();
    }

    if (0x20..=0x2f).contains(&second) {
        let mut index = 2usize;
        while let Some(&byte) = bytes.get(index) {
            if (0x20..=0x2f).contains(&byte) {
                index += 1;
            } else {
                break;
            }
        }
        if let Some(&final_byte) = bytes.get(index) {
            if (0x30..=0x7e).contains(&final_byte) {
                return index + 1;
            }
        }
        return index;
    }

    if (0x30..=0x7e).contains(&second) {
        return 2;
    }

    return 1;
}
