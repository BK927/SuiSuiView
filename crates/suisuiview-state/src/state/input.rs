use serde::{Deserialize, Serialize};
use suisuiview_foundation::i18n::I18n;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandId {
    OpenFile,
    OpenFolder,
    CloseBook,
    Quit,
    QuitFromEsc,
    ToggleFullscreen,
    ToggleMaximized,
    Minimize,
    OpenSettings,
    OpenAbout,
    ToggleAlwaysOnTop,
    NextPage,
    PreviousPage,
    MoveForward10,
    MoveBackward10,
    MoveForward100,
    MoveBackward100,
    ForceNextPage,
    ForcePreviousPage,
    Home,
    End,
    RandomForward,
    RandomBackward,
    NextBook,
    PreviousBook,
    ToggleSlideshow,
    FitOriginal,
    FitPage,
    FitWidth,
    FitHeight,
    SetDoubleLeftToRight,
    SetDoubleRightToLeft,
    ToggleDouble,
    ToggleVerticalStrip,
    ToggleOverview,
    ZoomIn,
    ZoomOut,
    ZoomFineIn,
    ZoomFineOut,
    RotateClockwise,
    RotateCounterClockwise,
    Rotate0,
    Rotate90,
    Rotate180,
    Rotate270,
    FlipHorizontal,
    FlipVertical,
    ToggleInvert,
    FilterNone,
    FilterSmooth,
    FilterSmoothSharpen,
    ToggleGamma,
    DeleteRecycle,
    DeletePermanent,
    OpenExplorer,
    OpenInExternalEditor,
    Print,
    CopyPageImage,
    CopyDisplayImage,
    CopyPath,
    ToggleCurrentPageBookmark,
    ToggleBookmarkPopover,
}

impl CommandId {
    pub const ALL: [Self; 62] = [
        Self::OpenFile,
        Self::OpenFolder,
        Self::CloseBook,
        Self::Quit,
        Self::QuitFromEsc,
        Self::ToggleFullscreen,
        Self::ToggleMaximized,
        Self::Minimize,
        Self::OpenSettings,
        Self::OpenAbout,
        Self::ToggleAlwaysOnTop,
        Self::NextPage,
        Self::PreviousPage,
        Self::MoveForward10,
        Self::MoveBackward10,
        Self::MoveForward100,
        Self::MoveBackward100,
        Self::ForceNextPage,
        Self::ForcePreviousPage,
        Self::Home,
        Self::End,
        Self::RandomForward,
        Self::RandomBackward,
        Self::NextBook,
        Self::PreviousBook,
        Self::ToggleSlideshow,
        Self::FitOriginal,
        Self::FitPage,
        Self::FitWidth,
        Self::FitHeight,
        Self::SetDoubleLeftToRight,
        Self::SetDoubleRightToLeft,
        Self::ToggleDouble,
        Self::ToggleVerticalStrip,
        Self::ToggleOverview,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ZoomFineIn,
        Self::ZoomFineOut,
        Self::RotateClockwise,
        Self::RotateCounterClockwise,
        Self::Rotate0,
        Self::Rotate90,
        Self::Rotate180,
        Self::Rotate270,
        Self::FlipHorizontal,
        Self::FlipVertical,
        Self::ToggleInvert,
        Self::FilterNone,
        Self::FilterSmooth,
        Self::FilterSmoothSharpen,
        Self::ToggleGamma,
        Self::DeleteRecycle,
        Self::DeletePermanent,
        Self::OpenExplorer,
        Self::OpenInExternalEditor,
        Self::Print,
        Self::CopyPageImage,
        Self::CopyDisplayImage,
        Self::CopyPath,
        Self::ToggleCurrentPageBookmark,
        Self::ToggleBookmarkPopover,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenFile => "파일 열기",
            Self::OpenFolder => "폴더 열기",
            Self::CloseBook => "현재 책 닫기",
            Self::Quit => "프로그램 종료",
            Self::QuitFromEsc => "ESC로 종료",
            Self::ToggleFullscreen => "전체화면 전환",
            Self::ToggleMaximized => "최대화/복원",
            Self::Minimize => "최소화",
            Self::OpenSettings => "설정",
            Self::OpenAbout => "정보",
            Self::ToggleAlwaysOnTop => "항상 위 전환",
            Self::NextPage => "다음 페이지",
            Self::PreviousPage => "이전 페이지",
            Self::MoveForward10 => "10페이지 앞으로",
            Self::MoveBackward10 => "10페이지 뒤로",
            Self::MoveForward100 => "100페이지 앞으로",
            Self::MoveBackward100 => "100페이지 뒤로",
            Self::ForceNextPage => "다음 페이지 강제 이동",
            Self::ForcePreviousPage => "이전 페이지 강제 이동",
            Self::Home => "첫 페이지",
            Self::End => "마지막 페이지",
            Self::RandomForward => "임의 페이지 앞으로",
            Self::RandomBackward => "임의 페이지 뒤로",
            Self::NextBook => "다음 책",
            Self::PreviousBook => "이전 책",
            Self::ToggleSlideshow => "슬라이드쇼 시작/중지",
            Self::FitOriginal => "원본 크기",
            Self::FitPage => "화면 맞춤",
            Self::FitWidth => "너비 맞춤",
            Self::FitHeight => "높이 맞춤",
            Self::SetDoubleLeftToRight => "2장 보기 L -> R",
            Self::SetDoubleRightToLeft => "2장 보기 R -> L",
            Self::ToggleDouble => "1장/2장 전환",
            Self::ToggleVerticalStrip => "세로 스크롤 전환",
            Self::ToggleOverview => "썸네일 보기",
            Self::ZoomIn => "확대",
            Self::ZoomOut => "축소",
            Self::ZoomFineIn => "미세 확대",
            Self::ZoomFineOut => "미세 축소",
            Self::RotateClockwise => "오른쪽 회전",
            Self::RotateCounterClockwise => "왼쪽 회전",
            Self::Rotate0 => "회전 0도",
            Self::Rotate90 => "회전 90도",
            Self::Rotate180 => "회전 180도",
            Self::Rotate270 => "회전 270도",
            Self::FlipHorizontal => "좌우 반전",
            Self::FlipVertical => "상하 반전",
            Self::ToggleInvert => "색 반전",
            Self::FilterNone => "필터 없음",
            Self::FilterSmooth => "부드럽게",
            Self::FilterSmoothSharpen => "부드럽게+선명하게",
            Self::ToggleGamma => "감마 보정",
            Self::DeleteRecycle => "휴지통으로 삭제",
            Self::DeletePermanent => "완전 삭제",
            Self::OpenExplorer => "탐색기에서 보기",
            Self::OpenInExternalEditor => "외부 편집기로 열기",
            Self::Print => "인쇄",
            Self::CopyPageImage => "현재 페이지 복사",
            Self::CopyDisplayImage => "현재 표시 복사",
            Self::CopyPath => "현재 경로 복사",
            Self::ToggleCurrentPageBookmark => "현재 페이지 책갈피",
            Self::ToggleBookmarkPopover => "책갈피 열기",
        }
    }

    pub fn label_i18n(self, i18n: I18n) -> String {
        i18n.text(self.label_key())
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::OpenFile => "label.command.open_file",
            Self::OpenFolder => "label.command.open_folder",
            Self::CloseBook => "label.command.close_book",
            Self::Quit => "label.command.quit",
            Self::QuitFromEsc => "label.command.quit_esc",
            Self::ToggleFullscreen => "label.command.fullscreen",
            Self::ToggleMaximized => "label.command.maximize",
            Self::Minimize => "label.command.minimize",
            Self::OpenSettings => "label.command.settings",
            Self::OpenAbout => "label.command.about",
            Self::ToggleAlwaysOnTop => "label.command.always_on_top",
            Self::NextPage => "label.command.next_page",
            Self::PreviousPage => "label.command.previous_page",
            Self::MoveForward10 => "label.command.forward_10",
            Self::MoveBackward10 => "label.command.backward_10",
            Self::MoveForward100 => "label.command.forward_100",
            Self::MoveBackward100 => "label.command.backward_100",
            Self::ForceNextPage => "label.command.force_next",
            Self::ForcePreviousPage => "label.command.force_previous",
            Self::Home => "label.command.home",
            Self::End => "label.command.end",
            Self::RandomForward => "label.command.random_forward",
            Self::RandomBackward => "label.command.random_backward",
            Self::NextBook => "label.command.next_book",
            Self::PreviousBook => "label.command.previous_book",
            Self::ToggleSlideshow => "label.command.slideshow",
            Self::FitOriginal => "label.command.fit_original",
            Self::FitPage => "label.command.fit_page",
            Self::FitWidth => "label.command.fit_width",
            Self::FitHeight => "label.command.fit_height",
            Self::SetDoubleLeftToRight => "label.command.double_ltr",
            Self::SetDoubleRightToLeft => "label.command.double_rtl",
            Self::ToggleDouble => "label.command.toggle_double",
            Self::ToggleVerticalStrip => "label.command.toggle_vertical_strip",
            Self::ToggleOverview => "label.command.overview",
            Self::ZoomIn => "label.command.zoom_in",
            Self::ZoomOut => "label.command.zoom_out",
            Self::ZoomFineIn => "label.command.zoom_fine_in",
            Self::ZoomFineOut => "label.command.zoom_fine_out",
            Self::RotateClockwise => "label.command.rotate_cw",
            Self::RotateCounterClockwise => "label.command.rotate_ccw",
            Self::Rotate0 => "label.command.rotate_0",
            Self::Rotate90 => "label.command.rotate_90",
            Self::Rotate180 => "label.command.rotate_180",
            Self::Rotate270 => "label.command.rotate_270",
            Self::FlipHorizontal => "label.command.flip_horizontal",
            Self::FlipVertical => "label.command.flip_vertical",
            Self::ToggleInvert => "label.command.invert",
            Self::FilterNone => "label.command.filter_none",
            Self::FilterSmooth => "label.command.filter_smooth",
            Self::FilterSmoothSharpen => "label.command.filter_smooth_sharpen",
            Self::ToggleGamma => "label.command.gamma",
            Self::DeleteRecycle => "label.command.delete_recycle",
            Self::DeletePermanent => "label.command.delete_permanent",
            Self::OpenExplorer => "label.command.open_explorer",
            Self::OpenInExternalEditor => "label.command.external_editor",
            Self::Print => "label.command.print",
            Self::CopyPageImage => "label.command.copy_page",
            Self::CopyDisplayImage => "label.command.copy_display",
            Self::CopyPath => "label.command.copy_path",
            Self::ToggleCurrentPageBookmark => "label.command.bookmark_page",
            Self::ToggleBookmarkPopover => "label.command.bookmark_popover",
        }
    }

    pub fn group(self) -> &'static str {
        match self {
            Self::OpenFile
            | Self::OpenFolder
            | Self::CloseBook
            | Self::Quit
            | Self::QuitFromEsc
            | Self::OpenSettings
            | Self::OpenAbout
            | Self::OpenExplorer
            | Self::OpenInExternalEditor
            | Self::Print
            | Self::CopyPath => "파일 / 앱",
            Self::ToggleFullscreen
            | Self::ToggleMaximized
            | Self::Minimize
            | Self::ToggleAlwaysOnTop => "창",
            Self::NextPage
            | Self::PreviousPage
            | Self::MoveForward10
            | Self::MoveBackward10
            | Self::MoveForward100
            | Self::MoveBackward100
            | Self::ForceNextPage
            | Self::ForcePreviousPage
            | Self::Home
            | Self::End
            | Self::RandomForward
            | Self::RandomBackward
            | Self::NextBook
            | Self::PreviousBook
            | Self::ToggleSlideshow => "이동",
            Self::FitOriginal
            | Self::FitPage
            | Self::FitWidth
            | Self::FitHeight
            | Self::SetDoubleLeftToRight
            | Self::SetDoubleRightToLeft
            | Self::ToggleDouble
            | Self::ToggleVerticalStrip
            | Self::ToggleOverview
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomFineIn
            | Self::ZoomFineOut => "보기",
            Self::RotateClockwise
            | Self::RotateCounterClockwise
            | Self::Rotate0
            | Self::Rotate90
            | Self::Rotate180
            | Self::Rotate270
            | Self::FlipHorizontal
            | Self::FlipVertical
            | Self::ToggleInvert
            | Self::FilterNone
            | Self::FilterSmooth
            | Self::FilterSmoothSharpen
            | Self::ToggleGamma => "이미지 보정",
            Self::DeleteRecycle
            | Self::DeletePermanent
            | Self::CopyPageImage
            | Self::CopyDisplayImage
            | Self::ToggleCurrentPageBookmark
            | Self::ToggleBookmarkPopover => "작업",
        }
    }

    pub fn group_i18n(self, i18n: I18n) -> String {
        let key = match self {
            Self::OpenFile
            | Self::OpenFolder
            | Self::CloseBook
            | Self::Quit
            | Self::QuitFromEsc
            | Self::OpenSettings
            | Self::OpenAbout
            | Self::OpenExplorer
            | Self::OpenInExternalEditor
            | Self::Print
            | Self::CopyPath => "label.command.group.file",
            Self::ToggleFullscreen
            | Self::ToggleMaximized
            | Self::Minimize
            | Self::ToggleAlwaysOnTop => "label.command.group.window",
            Self::NextPage
            | Self::PreviousPage
            | Self::MoveForward10
            | Self::MoveBackward10
            | Self::MoveForward100
            | Self::MoveBackward100
            | Self::ForceNextPage
            | Self::ForcePreviousPage
            | Self::Home
            | Self::End
            | Self::RandomForward
            | Self::RandomBackward
            | Self::NextBook
            | Self::PreviousBook
            | Self::ToggleSlideshow => "label.command.group.navigation",
            Self::FitOriginal
            | Self::FitPage
            | Self::FitWidth
            | Self::FitHeight
            | Self::SetDoubleLeftToRight
            | Self::SetDoubleRightToLeft
            | Self::ToggleDouble
            | Self::ToggleVerticalStrip
            | Self::ToggleOverview
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomFineIn
            | Self::ZoomFineOut => "label.command.group.view",
            Self::RotateClockwise
            | Self::RotateCounterClockwise
            | Self::Rotate0
            | Self::Rotate90
            | Self::Rotate180
            | Self::Rotate270
            | Self::FlipHorizontal
            | Self::FlipVertical
            | Self::ToggleInvert
            | Self::FilterNone
            | Self::FilterSmooth
            | Self::FilterSmoothSharpen
            | Self::ToggleGamma => "label.command.group.processing",
            Self::DeleteRecycle
            | Self::DeletePermanent
            | Self::CopyPageImage
            | Self::CopyDisplayImage
            | Self::ToggleCurrentPageBookmark
            | Self::ToggleBookmarkPopover => "label.command.group.action",
        };
        i18n.text(key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyCode {
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Escape,
    Enter,
    Space,
    Backspace,
    Delete,
    Insert,
    Tab,
    PageDown,
    PageUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Home,
    End,
    OpenBracket,
    CloseBracket,
    Backtick,
    Slash,
    Backslash,
    Comma,
    Period,
    Semicolon,
    Quote,
    Plus,
    Equals,
    Minus,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    Asterisk,
}

impl KeyCode {
    pub fn label(self) -> &'static str {
        match self {
            Self::F1 => "F1",
            Self::F2 => "F2",
            Self::F3 => "F3",
            Self::F4 => "F4",
            Self::F5 => "F5",
            Self::F6 => "F6",
            Self::F7 => "F7",
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
            Self::F12 => "F12",
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::F => "F",
            Self::G => "G",
            Self::H => "H",
            Self::I => "I",
            Self::J => "J",
            Self::K => "K",
            Self::L => "L",
            Self::M => "M",
            Self::N => "N",
            Self::O => "O",
            Self::P => "P",
            Self::Q => "Q",
            Self::R => "R",
            Self::S => "S",
            Self::T => "T",
            Self::U => "U",
            Self::V => "V",
            Self::W => "W",
            Self::X => "X",
            Self::Y => "Y",
            Self::Z => "Z",
            Self::Escape => "Esc",
            Self::Enter => "Enter",
            Self::Space => "Space",
            Self::Backspace => "Backspace",
            Self::Delete => "Delete",
            Self::Insert => "Insert",
            Self::Tab => "Tab",
            Self::PageDown => "PageDown",
            Self::PageUp => "PageUp",
            Self::ArrowDown => "Down",
            Self::ArrowLeft => "Left",
            Self::ArrowRight => "Right",
            Self::ArrowUp => "Up",
            Self::Home => "Home",
            Self::End => "End",
            Self::OpenBracket => "[",
            Self::CloseBracket => "]",
            Self::Backtick => "`",
            Self::Slash => "/",
            Self::Backslash => "\\",
            Self::Comma => ",",
            Self::Period => ".",
            Self::Semicolon => ";",
            Self::Quote => "'",
            Self::Plus => "+",
            Self::Equals => "=",
            Self::Minus => "-",
            Self::Num0 => "0",
            Self::Num1 => "1",
            Self::Num2 => "2",
            Self::Num3 => "3",
            Self::Num4 => "4",
            Self::Num5 => "5",
            Self::Num6 => "6",
            Self::Num7 => "7",
            Self::Num8 => "8",
            Self::Num9 => "9",
            Self::Asterisk => "*",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyShortcut {
    pub key: KeyCode,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
}

impl KeyShortcut {
    pub const fn new(key: KeyCode) -> Self {
        Self {
            key,
            ctrl: false,
            alt: false,
            shift: false,
        }
    }

    pub const fn ctrl(key: KeyCode) -> Self {
        Self {
            key,
            ctrl: true,
            alt: false,
            shift: false,
        }
    }

    pub const fn alt(key: KeyCode) -> Self {
        Self {
            key,
            ctrl: false,
            alt: true,
            shift: false,
        }
    }

    pub const fn shift(key: KeyCode) -> Self {
        Self {
            key,
            ctrl: false,
            alt: false,
            shift: true,
        }
    }

    pub const fn ctrl_alt(key: KeyCode) -> Self {
        Self {
            key,
            ctrl: true,
            alt: true,
            shift: false,
        }
    }

    pub const fn ctrl_shift(key: KeyCode) -> Self {
        Self {
            key,
            ctrl: true,
            alt: false,
            shift: true,
        }
    }

    pub const fn ctrl_alt_shift(key: KeyCode) -> Self {
        Self {
            key,
            ctrl: true,
            alt: true,
            shift: true,
        }
    }

    pub fn label(self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(self.key.label());
        parts.join("+")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub command: CommandId,
    pub shortcut: KeyShortcut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseGesture {
    DoubleClick,
    MiddleClick,
    CtrlMiddleClick,
    WheelUp,
    WheelDown,
    CtrlWheelUp,
    CtrlWheelDown,
}

impl MouseGesture {
    pub const ALL: [Self; 7] = [
        Self::DoubleClick,
        Self::MiddleClick,
        Self::CtrlMiddleClick,
        Self::WheelUp,
        Self::WheelDown,
        Self::CtrlWheelUp,
        Self::CtrlWheelDown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::DoubleClick => "더블클릭",
            Self::MiddleClick => "가운데 버튼",
            Self::CtrlMiddleClick => "Ctrl+가운데 버튼",
            Self::WheelUp => "휠 위",
            Self::WheelDown => "휠 아래",
            Self::CtrlWheelUp => "Ctrl+휠 위",
            Self::CtrlWheelDown => "Ctrl+휠 아래",
        }
    }

    pub fn label_i18n(self, i18n: I18n) -> String {
        let key = match self {
            Self::DoubleClick => "label.mouse.double_click",
            Self::MiddleClick => "label.mouse.middle_click",
            Self::CtrlMiddleClick => "label.mouse.ctrl_middle_click",
            Self::WheelUp => "label.mouse.wheel_up",
            Self::WheelDown => "label.mouse.wheel_down",
            Self::CtrlWheelUp => "label.mouse.ctrl_wheel_up",
            Self::CtrlWheelDown => "label.mouse.ctrl_wheel_down",
        };
        i18n.text(key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseBinding {
    pub gesture: MouseGesture,
    pub command: CommandId,
}

pub fn default_key_bindings() -> Vec<KeyBinding> {
    use CommandId as C;
    use KeyCode as K;
    let pairs: &[(C, KeyShortcut)] = &[
        (C::OpenFile, KeyShortcut::new(K::F2)),
        (C::OpenFile, KeyShortcut::ctrl(K::O)),
        (C::OpenFolder, KeyShortcut::new(K::F)),
        (C::CloseBook, KeyShortcut::new(K::F4)),
        (C::QuitFromEsc, KeyShortcut::new(K::Escape)),
        (C::Quit, KeyShortcut::new(K::X)),
        (C::Quit, KeyShortcut::ctrl(K::W)),
        (C::ToggleFullscreen, KeyShortcut::new(K::F11)),
        (C::ToggleFullscreen, KeyShortcut::alt(K::Enter)),
        (C::ToggleFullscreen, KeyShortcut::new(K::N)),
        (C::ToggleMaximized, KeyShortcut::new(K::M)),
        (C::Minimize, KeyShortcut::new(K::Q)),
        (C::OpenExplorer, KeyShortcut::ctrl(K::Enter)),
        (C::RandomForward, KeyShortcut::ctrl_alt(K::PageDown)),
        (C::RandomBackward, KeyShortcut::ctrl_alt(K::PageUp)),
        (C::MoveForward100, KeyShortcut::ctrl_shift(K::ArrowRight)),
        (C::MoveBackward100, KeyShortcut::ctrl_shift(K::ArrowLeft)),
        (C::MoveForward10, KeyShortcut::ctrl(K::PageDown)),
        (C::MoveBackward10, KeyShortcut::ctrl(K::PageUp)),
        (C::ForceNextPage, KeyShortcut::shift(K::PageDown)),
        (C::ForcePreviousPage, KeyShortcut::shift(K::PageUp)),
        (C::NextPage, KeyShortcut::new(K::PageDown)),
        (C::NextPage, KeyShortcut::new(K::ArrowDown)),
        (C::NextPage, KeyShortcut::new(K::ArrowRight)),
        (C::NextPage, KeyShortcut::new(K::Space)),
        (C::PreviousPage, KeyShortcut::shift(K::Space)),
        (C::PreviousPage, KeyShortcut::new(K::PageUp)),
        (C::PreviousPage, KeyShortcut::new(K::ArrowUp)),
        (C::PreviousPage, KeyShortcut::new(K::ArrowLeft)),
        (C::PreviousPage, KeyShortcut::new(K::Backspace)),
        (C::Home, KeyShortcut::new(K::Home)),
        (C::End, KeyShortcut::new(K::End)),
        (C::NextBook, KeyShortcut::new(K::CloseBracket)),
        (C::PreviousBook, KeyShortcut::new(K::OpenBracket)),
        (C::FitOriginal, KeyShortcut::new(K::Num0)),
        (C::FitOriginal, KeyShortcut::new(K::Asterisk)),
        (C::FitPage, KeyShortcut::new(K::Num1)),
        (C::FitPage, KeyShortcut::new(K::Num9)),
        (C::FitPage, KeyShortcut::new(K::Z)),
        (C::FitWidth, KeyShortcut::new(K::Num8)),
        (C::SetDoubleLeftToRight, KeyShortcut::new(K::Num7)),
        (C::SetDoubleRightToLeft, KeyShortcut::new(K::Num6)),
        (C::ToggleDouble, KeyShortcut::new(K::Num2)),
        (C::ToggleVerticalStrip, KeyShortcut::new(K::Num3)),
        (C::ZoomFineIn, KeyShortcut::ctrl(K::Plus)),
        (C::ZoomFineIn, KeyShortcut::ctrl(K::Equals)),
        (C::ZoomFineOut, KeyShortcut::ctrl(K::Minus)),
        (C::ZoomIn, KeyShortcut::new(K::Plus)),
        (C::ZoomIn, KeyShortcut::new(K::Equals)),
        (C::ZoomIn, KeyShortcut::shift(K::Plus)),
        (C::ZoomIn, KeyShortcut::shift(K::Equals)),
        (C::ZoomOut, KeyShortcut::new(K::Minus)),
        (C::ToggleInvert, KeyShortcut::ctrl(K::I)),
        (C::FlipHorizontal, KeyShortcut::ctrl(K::M)),
        (C::FlipVertical, KeyShortcut::ctrl(K::F)),
        (C::RotateCounterClockwise, KeyShortcut::ctrl(K::L)),
        (C::RotateClockwise, KeyShortcut::ctrl(K::R)),
        (C::Rotate0, KeyShortcut::alt(K::ArrowUp)),
        (C::Rotate270, KeyShortcut::alt(K::ArrowLeft)),
        (C::Rotate90, KeyShortcut::alt(K::ArrowRight)),
        (C::Rotate180, KeyShortcut::alt(K::ArrowDown)),
        (C::FilterNone, KeyShortcut::new(K::U)),
        (C::FilterSmooth, KeyShortcut::new(K::I)),
        (C::FilterSmoothSharpen, KeyShortcut::new(K::S)),
        (C::ToggleGamma, KeyShortcut::ctrl(K::G)),
        (C::DeletePermanent, KeyShortcut::shift(K::Delete)),
        (C::DeleteRecycle, KeyShortcut::new(K::Delete)),
        (C::CopyPath, KeyShortcut::ctrl_alt_shift(K::C)),
        (C::CopyDisplayImage, KeyShortcut::ctrl_alt(K::C)),
        (C::CopyPageImage, KeyShortcut::ctrl(K::C)),
        (C::OpenSettings, KeyShortcut::new(K::F5)),
        (C::OpenAbout, KeyShortcut::new(K::F1)),
        (C::ToggleCurrentPageBookmark, KeyShortcut::new(K::B)),
        (C::ToggleBookmarkPopover, KeyShortcut::ctrl(K::B)),
        (C::ToggleAlwaysOnTop, KeyShortcut::ctrl(K::A)),
        (C::Print, KeyShortcut::ctrl(K::P)),
        (C::OpenInExternalEditor, KeyShortcut::ctrl(K::E)),
        (C::ToggleSlideshow, KeyShortcut::new(K::P)),
        (C::ToggleOverview, KeyShortcut::new(K::T)),
    ];
    pairs
        .iter()
        .map(|(command, shortcut)| KeyBinding {
            command: *command,
            shortcut: *shortcut,
        })
        .collect()
}

/// A saved profile's `key_bindings` fully shadow `default_key_bindings()`, so a
/// command added in a newer build would stay unbound forever for existing
/// users. Append the default shortcuts of every command the profile has never
/// seen — unless the command already has bindings or a default shortcut is
/// already taken by the user — then record the full command set so a later
/// deliberate unbind is never resurrected.
pub fn adopt_default_bindings_for_new_commands(
    key_bindings: &mut Vec<KeyBinding>,
    seen_commands: &mut Vec<CommandId>,
) {
    let adopt: Vec<CommandId> = CommandId::ALL
        .iter()
        .copied()
        .filter(|command| !seen_commands.contains(command))
        .filter(|command| !key_bindings.iter().any(|b| b.command == *command))
        .collect();
    for default in default_key_bindings() {
        if !adopt.contains(&default.command) {
            continue;
        }
        if key_bindings.iter().any(|b| b.shortcut == default.shortcut) {
            continue;
        }
        key_bindings.push(default);
    }
    if seen_commands.as_slice() != CommandId::ALL {
        *seen_commands = CommandId::ALL.to_vec();
    }
}

pub fn default_mouse_bindings() -> Vec<MouseBinding> {
    use CommandId as C;
    use MouseGesture as M;
    [
        (M::DoubleClick, C::ToggleMaximized),
        (M::MiddleClick, C::ToggleFullscreen),
        (M::CtrlMiddleClick, C::FitOriginal),
        (M::WheelUp, C::PreviousPage),
        (M::WheelDown, C::NextPage),
        (M::CtrlWheelUp, C::ZoomIn),
        (M::CtrlWheelDown, C::ZoomOut),
    ]
    .into_iter()
    .map(|(gesture, command)| MouseBinding { gesture, command })
    .collect()
}
