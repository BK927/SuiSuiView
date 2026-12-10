//! Pure Win32 -> egui input translation for the native host.
//!
//! The rules mirror egui-winit running on winit's Windows backend, so key
//! shortcuts, text, wheel steps and cursors behave the same under either host.
//! Everything here is side-effect free; the window procedure supplies the
//! Win32 state (key state, layout text) it reads.

use egui::Key;

/// One `WM_MOUSEWHEEL` notch.
const WHEEL_DELTA: f32 = 120.0;

/// A wheel message's delta in egui line units. winit reports
/// `delta / WHEEL_DELTA` lines, negating the horizontal wheel
/// (rust-windowing/winit#2105), and egui-winit forwards that unchanged as
/// `MouseWheelUnit::Line`.
pub(super) fn wheel_lines(raw_delta: i16, horizontal: bool) -> egui::Vec2 {
    let lines = f32::from(raw_delta) / WHEEL_DELTA;
    if horizontal {
        egui::vec2(-lines, 0.0)
    } else {
        egui::vec2(0.0, lines)
    }
}

/// The scancode of a key message, with `0xE000` added for extended keys
/// (winit's encoding). Zero when the device reported none.
pub(super) fn scancode_from_lparam(lparam: isize) -> u32 {
    let bits = lparam as usize;
    let scancode = ((bits >> 16) & 0xFF) as u32;
    if scancode == 0 {
        return 0;
    }
    let extended = (bits >> 24) & 1 == 1;
    if extended {
        0xE000 | scancode
    } else {
        scancode
    }
}

/// The physical key (US-position scancode) as egui names it, matching
/// winit's `scancode_to_physicalkey` followed by egui-winit's
/// `key_from_key_code`.
pub(super) fn key_from_scancode(scancode: u32) -> Option<Key> {
    Some(match scancode {
        0x0001 => Key::Escape,
        0x000F => Key::Tab,
        0x000E => Key::Backspace,
        0x001C | 0xE01C => Key::Enter,
        0x0039 => Key::Space,

        0xE052 => Key::Insert,
        0xE053 => Key::Delete,
        0xE047 => Key::Home,
        0xE04F => Key::End,
        0xE049 => Key::PageUp,
        0xE051 => Key::PageDown,
        0xE048 => Key::ArrowUp,
        0xE050 => Key::ArrowDown,
        0xE04B => Key::ArrowLeft,
        0xE04D => Key::ArrowRight,

        0x0033 => Key::Comma,
        0x0034 => Key::Period,
        0x0027 => Key::Semicolon,
        0x002B => Key::Backslash,
        0x0035 | 0xE035 => Key::Slash,
        0x001A => Key::OpenBracket,
        0x001B => Key::CloseBracket,
        0x0029 => Key::Backtick,
        0x0028 => Key::Quote,
        0x000C | 0x004A => Key::Minus,
        0x004E => Key::Plus,
        0x000D | 0x0059 => Key::Equals,

        0x000B | 0x0052 => Key::Num0,
        0x0002 | 0x004F => Key::Num1,
        0x0003 | 0x0050 => Key::Num2,
        0x0004 | 0x0051 => Key::Num3,
        0x0005 | 0x004B => Key::Num4,
        0x0006 | 0x004C => Key::Num5,
        0x0007 | 0x004D => Key::Num6,
        0x0008 | 0x0047 => Key::Num7,
        0x0009 | 0x0048 => Key::Num8,
        0x000A | 0x0049 => Key::Num9,

        0x001E => Key::A,
        0x0030 => Key::B,
        0x002E => Key::C,
        0x0020 => Key::D,
        0x0012 => Key::E,
        0x0021 => Key::F,
        0x0022 => Key::G,
        0x0023 => Key::H,
        0x0017 => Key::I,
        0x0024 => Key::J,
        0x0025 => Key::K,
        0x0026 => Key::L,
        0x0032 => Key::M,
        0x0031 => Key::N,
        0x0018 => Key::O,
        0x0019 => Key::P,
        0x0010 => Key::Q,
        0x0013 => Key::R,
        0x001F => Key::S,
        0x0014 => Key::T,
        0x0016 => Key::U,
        0x002F => Key::V,
        0x0011 => Key::W,
        0x002D => Key::X,
        0x0015 => Key::Y,
        0x002C => Key::Z,

        0x003B => Key::F1,
        0x003C => Key::F2,
        0x003D => Key::F3,
        0x003E => Key::F4,
        0x003F => Key::F5,
        0x0040 => Key::F6,
        0x0041 => Key::F7,
        0x0042 => Key::F8,
        0x0043 => Key::F9,
        0x0044 => Key::F10,
        0x0057 => Key::F11,
        0x0058 => Key::F12,
        0x0064 => Key::F13,
        0x0065 => Key::F14,
        0x0066 => Key::F15,
        0x0067 => Key::F16,
        0x0068 => Key::F17,
        0x0069 => Key::F18,
        0x006A => Key::F19,
        0x006B => Key::F20,
        0x006C => Key::F21,
        0x006D => Key::F22,
        0x006E => Key::F23,
        0x0076 => Key::F24,
        _ => return None,
    })
}

/// How a virtual key resolves to its logical key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VirtualKeyKind {
    /// A non-character key (winit's `vkey_to_non_char_key`); `None` when egui
    /// has no name for it (modifiers, locks, IME process key, media keys).
    Named(Option<Key>),
    /// A key whose meaning comes from the active layout's text.
    Character,
}

/// Classify a virtual key the way winit does before it consults the layout.
pub(super) fn classify_virtual_key(vk: u16) -> VirtualKeyKind {
    use VirtualKeyKind::{Character, Named};
    match vk {
        0x08 => Named(Some(Key::Backspace)),
        0x09 => Named(Some(Key::Tab)),
        0x0D => Named(Some(Key::Enter)),
        0x1B => Named(Some(Key::Escape)),
        0x20 => Named(Some(Key::Space)),
        0x21 => Named(Some(Key::PageUp)),
        0x22 => Named(Some(Key::PageDown)),
        0x23 => Named(Some(Key::End)),
        0x24 => Named(Some(Key::Home)),
        0x25 => Named(Some(Key::ArrowLeft)),
        0x26 => Named(Some(Key::ArrowUp)),
        0x27 => Named(Some(Key::ArrowRight)),
        0x28 => Named(Some(Key::ArrowDown)),
        0x2D => Named(Some(Key::Insert)),
        0x2E => Named(Some(Key::Delete)),
        0x70..=0x87 => Named(function_key(vk - 0x70)),
        0xA6 => Named(Some(Key::BrowserBack)),
        // Mouse buttons, clear, modifiers, pause, caps lock, IME and
        // conversion keys, select/print/execute/snapshot/help.
        0x01..=0x07 | 0x0C | 0x10..=0x1A | 0x1C..=0x1F | 0x29..=0x2C | 0x2F => Named(None),
        // Windows/menu/sleep keys, navigation reserved, num/scroll lock,
        // left/right modifiers, browser/volume/media/launch keys.
        0x5B..=0x5F | 0x88..=0x91 | 0xA0..=0xA5 | 0xA7..=0xB7 => Named(None),
        // IME process key, packet (injected Unicode) and the OEM/attention
        // range at the top.
        0xE5 | 0xE7 | 0xF6..=0xFE => Named(None),
        _ => Character,
    }
}

fn function_key(index: u16) -> Option<Key> {
    const KEYS: [Key; 24] = [
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
        Key::F13,
        Key::F14,
        Key::F15,
        Key::F16,
        Key::F17,
        Key::F18,
        Key::F19,
        Key::F20,
        Key::F21,
        Key::F22,
        Key::F23,
        Key::F24,
    ];
    KEYS.get(usize::from(index)).copied()
}

/// egui's key for the text a character key produces (egui-winit's
/// `Key::Character` branch). Multi-character results have no key.
pub(super) fn key_from_layout_text(text: &str) -> Option<Key> {
    Key::from_name(text)
}

/// The key egui sees: logical first, then the physical position, so
/// non-Latin layouts still get C/X/V for clipboard chords (egui#3653).
pub(super) fn active_key(logical: Option<Key>, physical: Option<Key>) -> Option<Key> {
    logical.or(physical)
}

/// Modifier keys that are held, as read from `GetKeyState`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct HeldModifiers {
    pub(super) shift: bool,
    pub(super) control: bool,
    pub(super) alt: bool,
    /// Right Alt, which is AltGr on layouts that have one.
    pub(super) right_alt: bool,
}

/// winit's `get_agnostic_mods` mapped to egui: AltGr on a layout that has one
/// is neither Ctrl nor Alt, and `command` is Ctrl on Windows.
pub(super) fn egui_modifiers(held: HeldModifiers, layout_has_alt_graph: bool) -> egui::Modifiers {
    let filter_out_altgr = layout_has_alt_graph && held.right_alt;
    let ctrl = held.control && !filter_out_altgr;
    egui::Modifiers {
        alt: held.alt && !filter_out_altgr,
        ctrl,
        shift: held.shift,
        mac_cmd: false,
        command: ctrl,
    }
}

/// winit's `remove_only_ctrl`: the logical key ignores Ctrl unless Alt is
/// also held (Ctrl+Alt is AltGr on Windows).
pub(super) fn layout_state_drops_control(held: HeldModifiers) -> bool {
    held.control && !held.alt
}

/// egui-winit's filter for `Event::Text`: no private-use or control
/// characters (Enter, Tab and Backspace arrive as keys).
pub(super) fn is_printable_char(chr: char) -> bool {
    let is_in_private_use_area = ('\u{e000}'..='\u{f8ff}').contains(&chr)
        || ('\u{f0000}'..='\u{ffffd}').contains(&chr)
        || ('\u{100000}'..='\u{10fffd}').contains(&chr);
    !is_in_private_use_area && !chr.is_ascii_control()
}

/// Text from character messages reaches egui only without Ctrl, like
/// egui-winit (Ctrl+letter is a command, not typing).
pub(super) fn text_allowed(modifiers: egui::Modifiers) -> bool {
    !(modifiers.ctrl || modifiers.command || modifiers.mac_cmd)
}

/// The clipboard command a key press stands for, if any (egui-winit's
/// `is_cut_command`/`is_copy_command`/`is_paste_command` on Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClipboardCommand {
    Cut,
    Copy,
    Paste,
}

pub(super) fn clipboard_command(modifiers: egui::Modifiers, key: Key) -> Option<ClipboardCommand> {
    if key == Key::Cut
        || (modifiers.command && key == Key::X)
        || (modifiers.shift && key == Key::Delete)
    {
        return Some(ClipboardCommand::Cut);
    }
    if key == Key::Copy
        || (modifiers.command && key == Key::C)
        || (modifiers.ctrl && key == Key::Insert)
    {
        return Some(ClipboardCommand::Copy);
    }
    if key == Key::Paste
        || (modifiers.command && key == Key::V)
        || (modifiers.shift && key == Key::Insert)
    {
        return Some(ClipboardCommand::Paste);
    }
    None
}

/// Whether a clipboard chord keeps its original key event as well. egui-winit
/// turns these chords into Copy/Cut/Paste only; the winit host's
/// `clipboard_keys` restores the key so viewer shortcuts and shortcut
/// recording still see it. Dedicated Cut/Copy/Paste keys carry no key.
pub(super) fn clipboard_chord_keeps_key(key: Key) -> bool {
    matches!(key, Key::C | Key::X | Key::V | Key::Delete | Key::Insert)
}

/// Normalise pasted text the way egui-winit does.
pub(super) fn paste_text(contents: &str) -> Option<String> {
    let contents = contents.replace("\r\n", "\n");
    (!contents.is_empty()).then_some(contents)
}

/// Mouse buttons as egui names them; X1 is Back and X2 is Forward in winit.
pub(super) fn x_button(xbutton: u16) -> Option<egui::PointerButton> {
    match xbutton {
        1 => Some(egui::PointerButton::Extra1),
        2 => Some(egui::PointerButton::Extra2),
        _ => None,
    }
}

/// The stock cursor (`IDC_*` resource id) for an egui cursor, through
/// egui-winit's `translate_cursor` and winit's `to_windows_cursor`. `None`
/// hides the cursor.
pub(super) fn cursor_resource(icon: egui::CursorIcon) -> Option<u16> {
    use egui::CursorIcon as C;
    const IDC_ARROW: u16 = 32512;
    const IDC_IBEAM: u16 = 32513;
    const IDC_WAIT: u16 = 32514;
    const IDC_CROSS: u16 = 32515;
    const IDC_SIZENWSE: u16 = 32642;
    const IDC_SIZENESW: u16 = 32643;
    const IDC_SIZEWE: u16 = 32644;
    const IDC_SIZENS: u16 = 32645;
    const IDC_SIZEALL: u16 = 32646;
    const IDC_NO: u16 = 32648;
    const IDC_HAND: u16 = 32649;
    const IDC_APPSTARTING: u16 = 32650;
    const IDC_HELP: u16 = 32651;
    Some(match icon {
        C::None => return None,
        C::Default => IDC_ARROW,
        C::PointingHand => IDC_HAND,
        C::Crosshair => IDC_CROSS,
        C::Text | C::VerticalText => IDC_IBEAM,
        C::NotAllowed | C::NoDrop => IDC_NO,
        C::Grab | C::Grabbing | C::Move | C::AllScroll => IDC_SIZEALL,
        C::ResizeEast | C::ResizeWest | C::ResizeHorizontal | C::ResizeColumn => IDC_SIZEWE,
        C::ResizeNorth | C::ResizeSouth | C::ResizeVertical | C::ResizeRow => IDC_SIZENS,
        C::ResizeNorthEast | C::ResizeSouthWest | C::ResizeNeSw => IDC_SIZENESW,
        C::ResizeNorthWest | C::ResizeSouthEast | C::ResizeNwSe => IDC_SIZENWSE,
        C::Wait => IDC_WAIT,
        C::Progress => IDC_APPSTARTING,
        C::Help => IDC_HELP,
        _ => IDC_ARROW,
    })
}

/// IME notifications as winit reports them on Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WinitIme {
    Enabled,
    Preedit(String, Option<(usize, usize)>),
    Commit(String),
    Disabled,
}

/// Tracks whether egui was told IME is on, so `Enabled` is sent once per
/// composition (egui-winit's `has_sent_ime_enabled`).
#[derive(Debug, Default)]
pub(super) struct ImeEvents {
    sent_enabled: bool,
}

impl ImeEvents {
    /// egui-winit's `WindowEvent::Ime` translation.
    pub(super) fn translate(&mut self, ime: WinitIme, events: &mut Vec<egui::Event>) {
        match ime {
            WinitIme::Enabled => self.enable(events),
            WinitIme::Preedit(text, Some(_)) => {
                self.enable(events);
                events.push(egui::Event::Ime(egui::ImeEvent::Preedit(text)));
            }
            WinitIme::Commit(text) => {
                events.push(egui::Event::Ime(egui::ImeEvent::Commit(text)));
                self.disable(events);
            }
            WinitIme::Disabled | WinitIme::Preedit(_, None) => self.disable(events),
        }
    }

    fn enable(&mut self, events: &mut Vec<egui::Event>) {
        if !self.sent_enabled {
            events.push(egui::Event::Ime(egui::ImeEvent::Enabled));
            self.sent_enabled = true;
        }
    }

    fn disable(&mut self, events: &mut Vec<egui::Event>) {
        events.push(egui::Event::Ime(egui::ImeEvent::Disabled));
        self.sent_enabled = false;
    }
}

/// Byte range of the IME's target clause within the composition string,
/// from per-UTF-16-unit attributes (winit's `get_composing_text_and_cursor`).
/// Falls back to the caret when the IME has not selected a clause yet.
pub(super) fn composition_cursor(
    text: &str,
    attributes: &[u8],
    caret_utf16: Option<usize>,
) -> Option<(usize, usize)> {
    const ATTR_TARGET_CONVERTED: u8 = 1;
    const ATTR_TARGET_NOTCONVERTED: u8 = 3;
    let mut first = None;
    let mut last = None;
    let mut byte_offset = 0;
    let mut attr_index = 0;
    for chr in text.chars() {
        let Some(attr) = attributes.get(attr_index).copied() else {
            break;
        };
        let targeted = attr == ATTR_TARGET_CONVERTED || attr == ATTR_TARGET_NOTCONVERTED;
        if first.is_none() && targeted {
            first = Some(byte_offset);
        } else if first.is_some() && last.is_none() && !targeted {
            last = Some(byte_offset);
        }
        byte_offset += chr.len_utf8();
        attr_index += chr.len_utf16();
    }
    if first.is_some() && last.is_none() {
        last = Some(text.len());
    } else if first.is_none() {
        let caret = caret_utf16.map(|units| utf16_units_to_byte_offset(text, units));
        first = caret;
        last = caret;
    }
    first.map(|first| (first, last.unwrap_or(first)))
}

/// winit counts the caret in characters; IMEs report it in UTF-16 units,
/// which agree outside the supplementary planes.
fn utf16_units_to_byte_offset(text: &str, units: usize) -> usize {
    text.chars().take(units).map(char::len_utf8).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_notches_match_winit_line_deltas() {
        assert_eq!(wheel_lines(120, false), egui::vec2(0.0, 1.0));
        assert_eq!(wheel_lines(-240, false), egui::vec2(0.0, -2.0));
        // High-resolution wheels report fractions of a notch.
        assert_eq!(wheel_lines(30, false), egui::vec2(0.0, 0.25));
        // The horizontal wheel is inverted like winit's.
        assert_eq!(wheel_lines(120, true), egui::vec2(-1.0, 0.0));
        assert_eq!(wheel_lines(-60, true), egui::vec2(0.5, 0.0));
    }

    #[test]
    fn scancode_carries_the_extended_flag() {
        // Right arrow: scancode 0x4D with the extended bit (24).
        let lparam = (0x4D << 16) | (1 << 24) | 1;
        assert_eq!(scancode_from_lparam(lparam), 0xE04D);
        // Numpad 6 shares the scancode without the extended bit.
        assert_eq!(scancode_from_lparam((0x4D << 16) | 1), 0x004D);
        assert_eq!(scancode_from_lparam(1), 0);
    }

    #[test]
    fn navigation_scancodes_match_egui_winit_physical_keys() {
        assert_eq!(key_from_scancode(0xE049), Some(Key::PageUp));
        assert_eq!(key_from_scancode(0xE051), Some(Key::PageDown));
        assert_eq!(key_from_scancode(0xE047), Some(Key::Home));
        assert_eq!(key_from_scancode(0xE04F), Some(Key::End));
        assert_eq!(key_from_scancode(0xE04B), Some(Key::ArrowLeft));
        assert_eq!(key_from_scancode(0xE04D), Some(Key::ArrowRight));
        assert_eq!(key_from_scancode(0xE048), Some(Key::ArrowUp));
        assert_eq!(key_from_scancode(0xE050), Some(Key::ArrowDown));
        // The numpad block without the extended flag is the digit row.
        assert_eq!(key_from_scancode(0x0049), Some(Key::Num9));
        assert_eq!(key_from_scancode(0x0047), Some(Key::Num7));
        assert_eq!(key_from_scancode(0xE01C), Some(Key::Enter));
        // Numpad multiply and decimal have no egui key (text only).
        assert_eq!(key_from_scancode(0x0037), None);
        assert_eq!(key_from_scancode(0x0053), None);
        assert_eq!(key_from_scancode(0x002E), Some(Key::C));
        assert_eq!(key_from_scancode(0x0057), Some(Key::F11));
    }

    #[test]
    fn named_virtual_keys_bypass_the_layout() {
        use VirtualKeyKind::{Character, Named};
        assert_eq!(classify_virtual_key(0x21), Named(Some(Key::PageUp)));
        assert_eq!(classify_virtual_key(0x22), Named(Some(Key::PageDown)));
        assert_eq!(classify_virtual_key(0x24), Named(Some(Key::Home)));
        assert_eq!(classify_virtual_key(0x23), Named(Some(Key::End)));
        assert_eq!(classify_virtual_key(0x25), Named(Some(Key::ArrowLeft)));
        assert_eq!(classify_virtual_key(0x7A), Named(Some(Key::F11)));
        assert_eq!(classify_virtual_key(0x87), Named(Some(Key::F24)));
        assert_eq!(classify_virtual_key(0x1B), Named(Some(Key::Escape)));
        assert_eq!(classify_virtual_key(0x0D), Named(Some(Key::Enter)));
        assert_eq!(classify_virtual_key(0xA6), Named(Some(Key::BrowserBack)));
        // Modifiers, the IME process key and numpad 5 without NumLock have
        // no egui name, so the physical key decides.
        assert_eq!(classify_virtual_key(0x11), Named(None));
        assert_eq!(classify_virtual_key(0xE5), Named(None));
        assert_eq!(classify_virtual_key(0x0C), Named(None));
        assert_eq!(classify_virtual_key(0x15), Named(None));
        // Letters, digits, numpad operators and OEM keys use layout text.
        assert_eq!(classify_virtual_key(u16::from(b'A')), Character);
        assert_eq!(classify_virtual_key(u16::from(b'8')), Character);
        assert_eq!(classify_virtual_key(0x6A), Character);
        assert_eq!(classify_virtual_key(0xBB), Character);
    }

    #[test]
    fn layout_text_resolves_like_egui_winit() {
        assert_eq!(key_from_layout_text("a"), Some(Key::A));
        assert_eq!(key_from_layout_text("A"), Some(Key::A));
        assert_eq!(key_from_layout_text("+"), Some(Key::Plus));
        assert_eq!(key_from_layout_text("="), Some(Key::Equals));
        // Shift+8 is "*", which egui cannot name: the physical Num8 wins.
        assert_eq!(key_from_layout_text("*"), None);
        assert_eq!(
            active_key(key_from_layout_text("*"), key_from_scancode(0x09)),
            Some(Key::Num8)
        );
        // A Korean letter has no egui key: the physical C keeps Ctrl+C.
        assert_eq!(
            active_key(key_from_layout_text("ㅊ"), key_from_scancode(0x2E)),
            Some(Key::C)
        );
    }

    #[test]
    fn altgr_is_neither_ctrl_nor_alt_on_layouts_that_have_it() {
        let altgr = HeldModifiers {
            control: true,
            alt: true,
            right_alt: true,
            ..Default::default()
        };
        let mods = egui_modifiers(altgr, true);
        assert!(!mods.ctrl && !mods.alt && !mods.command);
        // On a US layout right Alt is plain Alt.
        let mods = egui_modifiers(altgr, false);
        assert!(mods.ctrl && mods.alt && mods.command);
        let ctrl_shift = HeldModifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        let mods = egui_modifiers(ctrl_shift, true);
        assert!(mods.ctrl && mods.command && mods.shift && !mods.alt && !mods.mac_cmd);
    }

    #[test]
    fn layout_text_ignores_ctrl_but_keeps_altgr() {
        let ctrl = HeldModifiers {
            control: true,
            ..Default::default()
        };
        assert!(layout_state_drops_control(ctrl));
        let ctrl_alt = HeldModifiers {
            control: true,
            alt: true,
            ..Default::default()
        };
        assert!(!layout_state_drops_control(ctrl_alt));
    }

    #[test]
    fn text_filter_drops_control_and_private_use_characters() {
        assert!(is_printable_char('a'));
        assert!(is_printable_char('한'));
        assert!(is_printable_char('*'));
        assert!(!is_printable_char('\r'));
        assert!(!is_printable_char('\u{8}'));
        assert!(!is_printable_char('\u{f728}'));
        assert!(text_allowed(egui::Modifiers::SHIFT));
        assert!(!text_allowed(
            egui::Modifiers::CTRL | egui::Modifiers::COMMAND
        ));
    }

    #[test]
    fn clipboard_chords_follow_windows_rules() {
        let ctrl = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
        assert_eq!(
            clipboard_command(ctrl, Key::C),
            Some(ClipboardCommand::Copy)
        );
        assert_eq!(clipboard_command(ctrl, Key::X), Some(ClipboardCommand::Cut));
        assert_eq!(
            clipboard_command(ctrl, Key::V),
            Some(ClipboardCommand::Paste)
        );
        assert_eq!(
            clipboard_command(egui::Modifiers::SHIFT, Key::Delete),
            Some(ClipboardCommand::Cut)
        );
        assert_eq!(
            clipboard_command(egui::Modifiers::SHIFT, Key::Insert),
            Some(ClipboardCommand::Paste)
        );
        assert_eq!(
            clipboard_command(ctrl, Key::Insert),
            Some(ClipboardCommand::Copy)
        );
        assert_eq!(clipboard_command(egui::Modifiers::NONE, Key::C), None);
        assert!(clipboard_chord_keeps_key(Key::V));
        assert!(!clipboard_chord_keeps_key(Key::Paste));
        assert_eq!(paste_text("a\r\nb"), Some("a\nb".to_owned()));
        assert_eq!(paste_text(""), None);
    }

    #[test]
    fn x_buttons_map_to_back_and_forward() {
        assert_eq!(x_button(1), Some(egui::PointerButton::Extra1));
        assert_eq!(x_button(2), Some(egui::PointerButton::Extra2));
        assert_eq!(x_button(3), None);
    }

    #[test]
    fn cursors_follow_winit_stock_shapes() {
        assert_eq!(cursor_resource(egui::CursorIcon::Default), Some(32512));
        assert_eq!(cursor_resource(egui::CursorIcon::PointingHand), Some(32649));
        assert_eq!(cursor_resource(egui::CursorIcon::Text), Some(32513));
        assert_eq!(cursor_resource(egui::CursorIcon::Help), Some(32651));
        assert_eq!(cursor_resource(egui::CursorIcon::ResizeEast), Some(32644));
        assert_eq!(cursor_resource(egui::CursorIcon::Grabbing), Some(32646));
        assert_eq!(cursor_resource(egui::CursorIcon::ZoomIn), Some(32512));
        assert_eq!(cursor_resource(egui::CursorIcon::None), None);
    }

    #[test]
    fn ime_events_match_egui_winit_for_a_hangul_syllable() {
        let mut ime = ImeEvents::default();
        let mut events = Vec::new();
        for event in [
            WinitIme::Enabled,
            WinitIme::Preedit("ㅎ".to_owned(), Some((0, 3))),
            WinitIme::Preedit("하".to_owned(), Some((0, 3))),
            WinitIme::Preedit(String::new(), None),
            WinitIme::Commit("한".to_owned()),
            WinitIme::Disabled,
        ] {
            ime.translate(event, &mut events);
        }
        use egui::ImeEvent as I;
        let expected: Vec<egui::Event> = [
            I::Enabled,
            I::Preedit("ㅎ".to_owned()),
            I::Preedit("하".to_owned()),
            I::Disabled,
            I::Commit("한".to_owned()),
            I::Disabled,
            I::Disabled,
        ]
        .into_iter()
        .map(egui::Event::Ime)
        .collect();
        assert_eq!(events, expected);
    }

    #[test]
    fn composition_cursor_uses_the_target_clause_or_the_caret() {
        // Japanese: "かんじ" with the middle clause targeted.
        let text = "かんじ";
        let attrs = [0u8, 1, 0];
        assert_eq!(composition_cursor(text, &attrs, Some(3)), Some((3, 6)));
        // Clause running to the end.
        assert_eq!(composition_cursor(text, &[0, 0, 1], None), Some((6, 9)));
        // No clause yet: fall back to the caret (in UTF-16 units).
        assert_eq!(composition_cursor("ㅎ", &[0], Some(1)), Some((3, 3)));
        assert_eq!(composition_cursor("ㅎ", &[0], None), None);
    }
}
