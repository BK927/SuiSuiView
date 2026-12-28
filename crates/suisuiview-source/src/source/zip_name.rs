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

const CP_OEMCP: u32 = 1;

/// CP437 maps every byte to a distinct char, so an identity name decoded that
/// way converts back to its exact bytes; archivers that wrote UTF-8 without
/// the flag get their real name back, and so do those that wrote this PC's
/// OEM code page. Anything else is returned unchanged.
pub fn readable_entry_name(name: &str) -> Cow<'_, str> {
    readable_in_code_page(name, CP_OEMCP)
}

fn readable_in_code_page(name: &str, code_page: u32) -> Cow<'_, str> {
    if name.is_ascii() {
        return Cow::Borrowed(name);
    }
    let bytes: Option<Vec<u8>> = name.chars().map(cp437_byte).collect();
    match bytes.map(String::from_utf8) {
        Some(Ok(readable)) => Cow::Owned(readable),
        Some(Err(error)) if name.contains(is_box_drawing) => {
            code_page_text(error.as_bytes(), code_page).map_or(Cow::Borrowed(name), Cow::Owned)
        }
        _ => Cow::Borrowed(name),
    }
}

/// CP437 bytes 0xB0..=0xDF, where the common Hangul syllables of CP949 start.
/// Without this check "Curaçao" would turn into Hangul too, because its bytes
/// are also valid CP949. The plain lines '─' and '═' prove nothing: people do
/// write them in names.
fn is_box_drawing(ch: char) -> bool {
    matches!(ch, '\u{2500}'..='\u{2593}') && !matches!(ch, '\u{2500}' | '\u{2550}')
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        flags: u32,
        multi_byte: *const u8,
        multi_byte_len: i32,
        wide: *mut u16,
        wide_len: i32,
    ) -> i32;
}

/// `bytes` decoded in a Windows code page, or None if any of them is invalid
/// there.
#[cfg(windows)]
fn code_page_text(bytes: &[u8], code_page: u32) -> Option<String> {
    const MB_ERR_INVALID_CHARS: u32 = 8;
    let len = i32::try_from(bytes.len()).ok()?;
    // No code page yields more UTF-16 units than it has bytes.
    let mut wide = vec![0_u16; bytes.len()];
    // SAFETY: both buffers hold `len` elements and outlive the call.
    let units = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            len,
        )
    };
    let units = usize::try_from(units).ok().filter(|&units| units > 0)?;
    String::from_utf16(&wide[..units]).ok()
}

#[cfg(not(windows))]
fn code_page_text(_bytes: &[u8], _code_page: u32) -> Option<String> {
    None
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

/// In Shift-JIS, Big5 and GBK the second byte of a character can be 0x5C, the
/// backslash. The CP437 reading takes it for a path separator, so "表.jpg"
/// falls apart into "ò" and the hidden file ".jpg". This reads such a pair as
/// one character, with '_' for its second byte. None when the name holds no
/// such pair.
pub(super) fn decode_joining_split_characters(raw: &[u8], flags: u16) -> Option<String> {
    if flags & UTF8_NAME_FLAG != 0 || std::str::from_utf8(raw).is_ok() {
        return None;
    }
    let mut name = String::with_capacity(raw.len());
    let mut joined = false;
    let mut bytes = raw.iter().copied();
    while let Some(byte) = bytes.next() {
        name.push(cp437_char(byte));
        if !matches!(byte, 0x81..=0xfe) {
            continue;
        }
        match bytes.next() {
            Some(b'\\') => {
                name.push('_');
                joined = true;
            }
            Some(second) => name.push(cp437_char(second)),
            None => {}
        }
    }
    joined.then_some(name)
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
    #[cfg(windows)]
    use super::readable_in_code_page;
    use super::{
        decode_joining_split_characters, decode_zip_entry_name, readable_entry_name, UTF8_NAME_FLAG,
    };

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

    #[cfg(windows)]
    #[test]
    fn readable_names_recover_korean_written_in_the_code_page() {
        const KOREAN: u32 = 949;
        let identity = decode_zip_entry_name(b"\xb0\xa1\xb3\xaa.jpg", 0);
        assert_eq!(identity, "░í│¬.jpg");
        assert_eq!(readable_in_code_page(&identity, KOREAN), "가나.jpg");
        // The bytes of these names are valid in the code page as well.
        for name in [
            "Curaçao.png",
            "Résumé.jpg",
            "만화/001.png",
            "A──B.jpg",
            "══ 1 ══.png",
        ] {
            assert_eq!(readable_in_code_page(name, KOREAN), name);
        }
        // 0xC8 0x20 is no CP949 character, so the CP437 text stays.
        assert_eq!(readable_in_code_page("╚ .jpg", KOREAN), "╚ .jpg");
    }

    #[test]
    fn split_characters_are_joined_only_when_a_lead_byte_owns_the_backslash() {
        // 表 is 95 5C and 十 is 8F 5C in Shift-JIS, 漫画 is 96 9F 89 E6.
        assert_eq!(
            decode_joining_split_characters(b"\x95\\.jpg", 0).as_deref(),
            Some("ò_.jpg")
        );
        assert_eq!(
            decode_joining_split_characters(b"\x91\xe6\x8f\\/001.jpg", 0).as_deref(),
            Some("æµÅ_/001.jpg")
        );
        assert_eq!(
            decode_joining_split_characters(b"\x96\x9f\x89\xe6\\.thumbs\\x.jpg", 0),
            None
        );
        assert_eq!(decode_joining_split_characters(b"a\\.b.jpg", 0), None);
        assert_eq!(
            decode_joining_split_characters("é\\.b.jpg".as_bytes(), 0),
            None
        );
        assert_eq!(
            decode_joining_split_characters(b"\x95\\.jpg", UTF8_NAME_FLAG),
            None
        );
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
