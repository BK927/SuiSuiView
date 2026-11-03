//! ZIP entry names decoded exactly as zip 2.x did. Page names feed
//! `zip_book_id` and saved bookmarks, so a decoder change gives existing
//! archives a new identity and drops their bookmarks. zip 9 reads unflagged
//! names as UTF-8 whenever they parse; zip 2.x used CP437 unless bit 11 was set.
//!
//! What users see comes from `readable_entry_name` instead. Page order stays on
//! the identity name: sorting by the readable one would renumber pages of
//! existing books and move their saved positions.
use std::borrow::Cow;

const UTF8_NAME_FLAG: u16 = 1 << 11;

/// CP437 maps every byte to a distinct char, so an identity name decoded that
/// way converts back to its exact bytes; archivers that wrote UTF-8 without
/// the flag get their real name back. Anything else is returned unchanged.
pub(crate) fn readable_entry_name(name: &str) -> Cow<'_, str> {
    if name.is_ascii() {
        return Cow::Borrowed(name);
    }
    let bytes: Option<Vec<u8>> = name.chars().map(cp437_byte).collect();
    match bytes.map(String::from_utf8) {
        Some(Ok(readable)) => Cow::Owned(readable),
        _ => Cow::Borrowed(name),
    }
}

fn cp437_byte(ch: char) -> Option<u8> {
    if ch.is_ascii() {
        return Some(ch as u8);
    }
    let index = CP437_HIGH.iter().position(|&high| high == ch)?;
    Some(0x80 + index as u8)
}

pub(super) fn decode_zip_entry_name(raw: &[u8], flags: u16) -> String {
    if flags & UTF8_NAME_FLAG != 0 {
        String::from_utf8_lossy(raw).into_owned()
    } else {
        raw.iter().map(|&byte| cp437_char(byte)).collect()
    }
}

fn cp437_char(byte: u8) -> char {
    match byte {
        0x00..=0x7f => char::from(byte),
        _ => CP437_HIGH[usize::from(byte - 0x80)],
    }
}

/// IBM code page 437, bytes 0x80..=0xFF.
const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ',
    'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ',
    'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕',
    '╣', '║', '╗', '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦',
    '╠', '═', '╬', '╧', '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐',
    '▀', 'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', '≡', '±',
    '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

#[cfg(test)]
mod tests {
    use super::{decode_zip_entry_name, readable_entry_name, UTF8_NAME_FLAG};

    #[test]
    fn readable_names_recover_utf8_written_without_the_flag() {
        let identity = decode_zip_entry_name("만화/페이지-01.png".as_bytes(), 0);
        assert_eq!(readable_entry_name(&identity), "만화/페이지-01.png");
        for byte in 0..=u8::MAX {
            let identity = decode_zip_entry_name(&[byte], 0);
            assert_eq!(
                super::cp437_byte(identity.chars().next().unwrap()),
                Some(byte)
            );
        }
    }

    #[test]
    fn readable_names_leave_everything_else_alone() {
        // Already UTF-8 (flagged), plain ASCII, and true CP437 text.
        assert_eq!(readable_entry_name("만화/001.png"), "만화/001.png");
        assert_eq!(readable_entry_name("page-001.png"), "page-001.png");
        assert_eq!(readable_entry_name("Curaçao.png"), "Curaçao.png");
    }

    #[test]
    fn unflagged_names_stay_cp437_even_when_they_parse_as_utf8() {
        assert_eq!(decode_zip_entry_name("é.png".as_bytes(), 0), "├⌐.png");
        assert_eq!(decode_zip_entry_name(b"Cura\x87ao", 0), "Curaçao");
        assert_eq!(decode_zip_entry_name(b"\xcc\xcd\xcd\xb9", 0), "╠══╣");
    }

    #[test]
    fn flagged_names_are_lossy_utf8() {
        assert_eq!(
            decode_zip_entry_name("만화/001.png".as_bytes(), UTF8_NAME_FLAG),
            "만화/001.png"
        );
        assert_eq!(
            decode_zip_entry_name(b"a\xff.png", UTF8_NAME_FLAG),
            "a\u{fffd}.png"
        );
    }
}
