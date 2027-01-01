//! The tables that say which text the glyphs of BabelDOC's own fonts are (`reproduce_cmap` in `pdf_assembler.py`).
//!
//! MuPDF writes them while it takes unused glyphs out, and names some characters by their compatibility twin: a radical of Kangxi instead
//! of the plain character. Copied and searched text needs the plain one.

use regex::bytes::Regex;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization as _;

static RANGES: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s-u)(?:^|\s)beginbfrange\b(.*?)(?:^|\s)endbfrange\b"));
static RANGE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?-u)<([0-9a-fA-F]+)>\s*<([0-9a-fA-F]+)>\s*(?:\[([^\]]*)\]|<([0-9a-fA-F]+)>)"));
static CHARS: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s-u)(?:^|\s)beginbfchar\b(.*?)(?:^|\s)endbfchar\b"));
static BEGIN_RANGES: LazyLock<Regex> = LazyLock::new(|| regex(r"(?-u)(?:^|\s)beginbfrange\b"));
static BEGIN_CHARS: LazyLock<Regex> = LazyLock::new(|| regex(r"(?-u)(?:^|\s)beginbfchar\b"));
static HEX: LazyLock<Regex> = LazyLock::new(|| regex(r"(?-u)<([0-9a-fA-F]+)>"));
static COMMENT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?-u)%[^\r\n]*"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a constant pattern")
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Text {
    One(u32),
    /// Several characters, or something unknown: the hexadecimal digits as they are.
    Digits(String),
}

/// A glyph number or character code; `None` when it is too long to be one.
fn number(digits: &[u8]) -> Option<u32> {
    u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

fn plain(code: u32) -> u32 {
    if !matches!(code, 0x2F00..=0x2FD5 | 0xF900..=0xFAFF | 0x2F800..=0x2FA1F) {
        return code;
    }
    let mut normal = char::from_u32(code).into_iter().nfkc();
    match (normal.next(), normal.next()) {
        (Some(one), None) => one.into(),
        _ => code,
    }
}

fn text(digits: &[u8]) -> Option<Text> {
    let one = match digits.len() {
        0..=4 => number(digits),
        5..=6 => number(digits).filter(|value| (0x10000..=0x10FFFF).contains(value)),
        8 => number(digits).and_then(surrogates),
        _ => None,
    };
    match one {
        Some(code) => Some(Text::One(code)),
        None => Some(Text::Digits(std::str::from_utf8(digits).ok()?.to_lowercase())),
    }
}

/// Two units of UTF-16 that are one character.
fn surrogates(value: u32) -> Option<u32> {
    let mut read = char::decode_utf16([(value >> 16) as u16, value as u16]);
    match (read.next(), read.next()) {
        (Some(Ok(one)), None) => Some(one.into()),
        _ => None,
    }
}

/// The text `offset` places after `digits` in a range: its last unit of UTF-16 counts on.
fn later(digits: &str, offset: u32) -> Option<String> {
    if digits.len() < 4 || !digits.len().is_multiple_of(4) {
        return None;
    }
    let (head, last) = digits.split_at(digits.len() - 4);
    let last = u32::from_str_radix(last, 16).ok()?;
    let next = last + offset;
    let good = match last {
        0xD800..=0xDBFF => false,
        0xDC00..=0xDFFF => next <= 0xDFFF,
        0..=0xD7FF => next < 0xD800,
        _ => next <= 0xFFFF,
    };
    good.then(|| format!("{head}{next:04x}"))
}

fn has_rest(pattern: &Regex, body: &[u8]) -> bool {
    !pattern.replace_all(body, &b""[..]).iter().all(u8::is_ascii_whitespace)
}

fn store(all: &mut BTreeMap<u32, Text>, glyph: u32, text: Text) {
    let text = match text {
        Text::One(code) => Text::One(plain(code)),
        digits => digits,
    };
    all.insert(glyph, text);
}

fn blocks<'a>(pattern: &Regex, data: &'a [u8]) -> Vec<&'a [u8]> {
    pattern.captures_iter(data).filter_map(|found| found.get(1)).map(|body| body.as_bytes()).collect()
}

/// Glyph to text, or `None` when a part of the table is not understood: then it stays as it is.
fn read(data: &[u8]) -> Option<BTreeMap<u32, Text>> {
    let data = COMMENT.replace_all(data, &b""[..]);
    let (ranges, chars) = (blocks(&RANGES, &data), blocks(&CHARS, &data));
    if ranges.len() != BEGIN_RANGES.find_iter(&data).count() || chars.len() != BEGIN_CHARS.find_iter(&data).count() {
        return None;
    }
    let mut all = BTreeMap::new();
    for body in ranges {
        if has_rest(&RANGE, body) {
            return None;
        }
        for entry in RANGE.captures_iter(body) {
            let (first, last) = (number(&entry[1])?, number(&entry[2])?);
            // the codes of these fonts have two bytes
            if last < first || last > 0xFFFF {
                return None;
            }
            if let Some(list) = entry.get(3) {
                if has_rest(&HEX, list.as_bytes()) {
                    return None;
                }
                for (glyph, digits) in (first..=last).zip(blocks(&HEX, list.as_bytes())) {
                    store(&mut all, glyph, text(digits)?);
                }
                continue;
            }
            let start = text(entry.get(4)?.as_bytes())?;
            for glyph in first..=last {
                let offset = glyph - first;
                let next = match &start {
                    Text::One(code) if code + (last - first) <= 0x10FFFF => Text::One(code + offset),
                    Text::One(_) => return None,
                    Text::Digits(digits) if first == last => Text::Digits(digits.clone()),
                    Text::Digits(digits) => Text::Digits(later(digits, offset)?),
                };
                store(&mut all, glyph, next);
            }
        }
    }
    for body in chars {
        let digits = blocks(&HEX, body);
        if has_rest(&HEX, body) || !digits.len().is_multiple_of(2) {
            return None;
        }
        for [glyph, digits] in digits.as_chunks().0 {
            store(&mut all, number(glyph)?, text(digits)?);
        }
    }
    Some(all)
}

const HEAD: &str = "\
/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo <</Registry(Adobe)/Ordering(UCS)/Supplement 0>> def
/CMapName /Adobe-Identity-UCS def
/CMapType 2 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
";
const TAIL: &str = "\
endcmap
CMapName currentdict /CMap defineresource pop
end
end";

/// The table written again with plain characters; `None` when it is empty or not understood.
pub(crate) fn repaired(data: &[u8]) -> Option<String> {
    let all: Vec<_> = read(data)?.into_iter().collect();
    if all.is_empty() {
        return None;
    }
    let mut out = HEAD.to_owned();
    for block in all.chunks(100) {
        // writing to a string cannot fail
        let _ = writeln!(out, "{} beginbfchar", block.len());
        for (glyph, text) in block {
            let _ = match text {
                Text::Digits(digits) => writeln!(out, "<{glyph:04x}><{digits}>"),
                Text::One(code) if *code < 0x10000 => writeln!(out, "<{glyph:04x}><{code:04x}>"),
                Text::One(code) => {
                    let code = code - 0x10000;
                    writeln!(out, "<{glyph:04x}><{:04x}{:04x}>", 0xD800 + (code >> 10), 0xDC00 + (code & 0x3FF))
                }
            };
        }
        out.push_str("endbfchar\n");
    }
    out.push_str(TAIL);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(body: &str) -> Option<Vec<String>> {
        let text = repaired(body.as_bytes())?;
        Some(text.lines().filter(|line| line.starts_with('<') && !line.contains(' ')).map(str::to_owned).collect())
    }

    #[test]
    fn a_compatibility_character_becomes_the_plain_one() {
        // the radical "water" and a compatibility ideograph
        assert_eq!(entries("2 beginbfchar\n<0001> <2F54>\n<0002> <F900>\nendbfchar").unwrap(), ["<0001><6c34>", "<0002><8c48>"]);
    }

    #[test]
    fn ranges_and_lists_are_written_out() {
        let body = "1 beginbfrange\n<0003> <0005> <0041>\n<0006><0007>[<0061> <00620063>]\nendbfrange % the end";
        assert_eq!(entries(body).unwrap(), ["<0003><0041>", "<0004><0042>", "<0005><0043>", "<0006><0061>", "<0007><00620063>"]);
    }

    #[test]
    fn a_range_of_several_characters_counts_in_the_last() {
        assert_eq!(entries("1 beginbfrange <01> <02> <00660069> endbfrange").unwrap(), ["<0001><00660069>", "<0002><0066006a>"]);
    }

    #[test]
    fn a_character_beyond_the_first_plane_keeps_two_units() {
        assert_eq!(entries("1 beginbfchar <01> <D83DDE00> endbfchar").unwrap(), ["<0001><d83dde00>"]);
    }

    #[test]
    fn a_table_it_does_not_understand_stays() {
        for body in [
            "",
            "1 beginbfchar <01> endbfchar",
            "1 beginbfchar <01> /a endbfchar",
            "1 beginbfrange <02> <01> <0041> endbfrange",
            "1 beginbfchar <01> <0041>",
        ] {
            assert_eq!(repaired(body.as_bytes()), None, "{body}");
        }
    }
}
