//! Display width of terminal text and the units it may be split into.

use std::iter;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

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
    let visible: String = visible_chars(text).map(|(_, ch)| return ch).collect();
    let mut chars = visible_chars(text);

    return visible
        .graphemes(true)
        .filter_map(|grapheme| {
            let mut members = chars.by_ref().take(grapheme.chars().count());
            let first = members.next()?;
            let (last, ch) = members.last().unwrap_or(first);

            return Some(Cluster {
                start: first.0,
                end: last + ch.len_utf8(),
                width: grapheme_width(grapheme),
                space: grapheme == " ",
            });
        })
        .collect();
}

fn visible_chars(text: &str) -> impl Iterator<Item = (usize, char)> {
    let mut position = 0;

    return iter::from_fn(move || {
        loop {
            let rest = text.get(position..)?;
            let ch = rest.chars().next()?;
            if ch == '\x1b' {
                position += escape_sequence_len(rest);
                continue;
            }

            let start = position;
            position += ch.len_utf8();
            return Some((start, ch));
        }
    });
}

fn grapheme_width(grapheme: &str) -> usize {
    if grapheme.starts_with(char::is_control) {
        return 0;
    }

    return grapheme.width();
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
